use crate::agent::Shared;
use crate::background::marker_text;
use crate::outbox::Outbox;
use async_trait::async_trait;
use lr_abstractions::console::{self, OemDecoder};
use lr_abstractions::{JobEvent, JobOutcome, JobOutput, Level, ProcessRef, StepOutcome};
use lr_core::JobId;
use lr_proto::{split_text, Chunk, RunnerToBroker, StepResult, CHUNK_TEXT_LIMIT};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// The output of one step as text. A line that is not UTF-8 is read in the OEM code page where
/// there is one. A line without its end is passed on at once, except an unfinished character.
pub(crate) struct LineStream {
    held: Vec<u8>,
    oem: OemDecoder,
    oem_line: bool,
}

impl LineStream {
    pub(crate) fn new(oem: OemDecoder) -> LineStream {
        LineStream {
            held: Vec::new(),
            oem,
            oem_line: false,
        }
    }

    pub(crate) fn feed(&mut self, data: &[u8]) -> String {
        self.held.extend_from_slice(data);
        let buf = std::mem::take(&mut self.held);
        let mut out = String::new();
        let Some(oem) = self.oem else {
            self.utf8(&buf, &mut out);
            return out;
        };
        for piece in buf.split_inclusive(|&b| b == b'\n' || b == b'\r') {
            let ended = piece.ends_with(b"\n") || piece.ends_with(b"\r");
            if self.oem_line {
                out.push_str(&oem(piece));
            } else if ended {
                out.push_str(&console::decode_line(piece, oem));
            } else {
                match std::str::from_utf8(piece) {
                    Err(e) if e.error_len().is_some() => {
                        out.push_str(&oem(piece));
                        self.oem_line = true;
                    }
                    _ => self.utf8(piece, &mut out),
                }
            }
            if ended {
                self.oem_line = false;
            }
        }
        out
    }

    fn utf8(&mut self, mut rest: &[u8], out: &mut String) {
        loop {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    out.push_str(s);
                    return;
                }
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    out.push_str(std::str::from_utf8(good).unwrap_or_default());
                    match e.error_len() {
                        Some(n) => {
                            out.push('\u{FFFD}');
                            rest = &bad[n..];
                        }
                        None => {
                            self.held = bad.to_vec();
                            return;
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn finish(&mut self) -> String {
        let tail = std::mem::take(&mut self.held);
        self.oem_line = false;
        match self.oem {
            Some(oem) => console::decode_line(&tail, oem),
            None => String::from_utf8_lossy(&tail).into_owned(),
        }
    }
}

pub(crate) struct Forward<'a> {
    pub(crate) shared: &'a Shared,
    pub(crate) outbox: &'a Outbox,
    pub(crate) job: JobId,
    pub(crate) ords: Vec<Option<u32>>,
    pub(crate) streams: Mutex<HashMap<usize, LineStream>>,
    pub(crate) reported: Mutex<HashSet<usize>>,
    pub(crate) disk_window: Mutex<(Option<usize>, String)>,
    pub(crate) disk_full: std::sync::atomic::AtomicBool,
    pub(crate) line_open: std::sync::atomic::AtomicBool,
}

const DISK_FULL_MARKERS: [&str; 5] = [
    "no space left on device",
    "not enough space on the disk",
    "os error 28",
    "os error 112",
    "enospc",
];
const DISK_WINDOW: usize = 64;

impl<'a> Forward<'a> {
    pub(crate) fn new(shared: &'a Shared, job: JobId, ords: Vec<Option<u32>>) -> Forward<'a> {
        Forward {
            shared,
            outbox: &shared.outbox,
            job,
            ords,
            streams: Mutex::new(HashMap::new()),
            reported: Mutex::new(HashSet::new()),
            disk_window: Mutex::new((None, String::new())),
            disk_full: std::sync::atomic::AtomicBool::new(false),
            line_open: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub(crate) async fn report_rest(&self, outcome: &JobOutcome) {
        for (index, step) in outcome.steps.iter().enumerate() {
            let done = self.reported.lock().map_or(true, |r| r.contains(&index));
            if !done {
                self.finished(index, step.clone()).await;
            }
        }
    }

    fn decode(&self, index: usize, data: Option<&[u8]>) -> String {
        let Ok(mut streams) = self.streams.lock() else {
            return String::new();
        };
        let s = streams
            .entry(index)
            .or_insert_with(|| LineStream::new(console::oem_decoder()));
        match data {
            Some(d) => s.feed(d),
            None => s.finish(),
        }
    }

    pub(crate) fn ran_out_of_disk(&self) -> bool {
        self.disk_full.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn watch_disk(&self, index: usize, text: &str) {
        let Ok(mut window) = self.disk_window.lock() else {
            return;
        };
        if window.0 != Some(index) {
            *window = (Some(index), String::new());
            self.disk_full
                .store(false, std::sync::atomic::Ordering::Relaxed);
        }
        let window = &mut window.1;
        window.push_str(&text.to_ascii_lowercase());
        if DISK_FULL_MARKERS.iter().any(|m| window.contains(m)) {
            self.disk_full
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let mut keep = window.len().saturating_sub(DISK_WINDOW);
        while !window.is_char_boundary(keep) {
            keep += 1;
        }
        window.drain(..keep);
    }

    async fn chunks(&self, index: usize, text: &str) {
        self.watch_disk(index, text);
        if !text.is_empty() {
            self.line_open
                .store(!text.ends_with('\n'), std::sync::atomic::Ordering::Relaxed);
        }
        let step = self.ords.get(index).copied().flatten();
        for piece in split_text(text, CHUNK_TEXT_LIMIT) {
            let msg = RunnerToBroker::Chunk(Chunk {
                job: self.job.clone(),
                seq: 0,
                step,
                text: piece.to_string(),
            });
            self.outbox.push_or_log(&self.job, &msg).await;
        }
    }

    /// Writes `text` as lines of its own after what the step `index` wrote.
    pub(crate) async fn line(&self, index: usize, text: &str) {
        let open = self.line_open.load(std::sync::atomic::Ordering::Relaxed);
        let text = if open {
            format!("\n{text}")
        } else {
            text.to_string()
        };
        self.chunks(index, &text).await;
    }

    async fn remember(&self, process: &ProcessRef) {
        let marker = self.shared.marker();
        let text = marker_text(&self.job, Some(process));
        if let Err(e) = self.shared.deps.files.write(&marker, &text).await {
            self.shared.diag.event(
                Level::Error,
                "step process not recorded in the active job marker",
                &[("job", &self.job.0), ("error", &e.to_string())],
            );
        }
    }

    async fn finished(&self, index: usize, outcome: StepOutcome) {
        if let Ok(mut r) = self.reported.lock() {
            r.insert(index);
        }
        let tail = self.decode(index, None);
        self.chunks(index, &tail).await;
        let Some(ord) = self.ords.get(index).copied().flatten() else {
            return;
        };
        let duration_ms = match (outcome.started_at, outcome.finished_at) {
            (Some(a), Some(b)) => b.millis_since(a),
            _ => 0,
        };
        let msg = RunnerToBroker::StepResult(StepResult {
            job: self.job.clone(),
            seq: 0,
            ord,
            name: outcome.name,
            state: outcome.state,
            exit_code: outcome.exit_code,
            duration_ms,
        });
        self.outbox.push_or_log(&self.job, &msg).await;
    }
}

#[async_trait]
impl JobOutput for Forward<'_> {
    async fn emit(&self, event: JobEvent) {
        match event {
            JobEvent::StepStarted { .. } => {}
            JobEvent::StepProcess { process, .. } => self.remember(&process).await,
            JobEvent::Output { index, data } => {
                let text = self.decode(index, Some(&data));
                self.chunks(index, &text).await;
            }
            JobEvent::StepFinished { index, outcome } => self.finished(index, outcome).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LineStream;

    fn cp866(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|&b| match b {
                0x80..=0xAF => char::from_u32(0x410 + u32::from(b - 0x80)),
                0xE0..=0xEF => char::from_u32(0x440 + u32::from(b - 0xE0)),
                _ => Some(char::from(b)),
            })
            .map(Option::unwrap_or_default)
            .collect()
    }

    const OBR: [u8; 3] = [0x8E, 0xA1, 0xE0];

    #[test]
    fn a_utf8_character_split_between_reads_stays_intact() {
        let mut s = LineStream::new(Some(cp866));
        let bytes = "Привет\n".as_bytes();
        let first = s.feed(&bytes[..3]);
        assert_eq!(first, "П");
        assert_eq!(first + &s.feed(&bytes[3..]), "Привет\n");
    }

    #[test]
    fn a_line_in_the_oem_code_page_is_read_in_it() {
        let mut s = LineStream::new(Some(cp866));
        let mut data = OBR.to_vec();
        data.extend_from_slice(b" ok\r\n");
        data.extend_from_slice("да\n".as_bytes());
        assert_eq!(s.feed(&data), "Обр ok\r\nда\n");
    }

    #[test]
    fn the_rest_of_an_oem_line_is_read_in_the_same_code_page() {
        let mut s = LineStream::new(Some(cp866));
        assert_eq!(s.feed(&OBR), "Обр");
        assert_eq!(s.feed(&[0xE0, 0xA0, 0xA0]), "раа");
        assert_eq!(s.feed(b"\n"), "\n");
        assert_eq!(s.feed("да\n".as_bytes()), "да\n");
    }

    #[test]
    fn a_partial_line_arrives_without_its_newline() {
        let mut s = LineStream::new(Some(cp866));
        assert_eq!(s.feed("шаг 1".as_bytes()), "шаг 1");
        assert_eq!(s.feed(&[b' ', 0x8E, b'.']), " О.");
    }

    #[test]
    fn a_tail_that_never_completes_is_flushed_in_the_oem_code_page() {
        let mut s = LineStream::new(Some(cp866));
        assert_eq!(s.feed(&[b'a', 0xE0]), "a");
        assert_eq!(s.finish(), "р");
    }

    #[test]
    fn without_an_oem_code_page_bad_bytes_are_replaced_one_by_one() {
        let mut s = LineStream::new(None);
        assert_eq!(s.feed(&[0xFF, b'a', 0xD0]), "\u{FFFD}a");
        assert_eq!(s.feed(&[0xB0, b'\n']), "а\n");
        assert_eq!(s.feed(&[0xD0]), "");
        assert_eq!(s.finish(), "\u{FFFD}");
    }
}
