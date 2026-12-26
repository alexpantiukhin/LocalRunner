use async_trait::async_trait;
use lr_abstractions::console::{self, OemDecoder};
use lr_abstractions::{Clock, OutputStream};
use lr_core::Timestamp;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify};

/// How long a line without its end waits for it where the whole line decides its encoding.
pub(crate) const FLUSH_AFTER: Duration = Duration::from_millis(300);
/// The longest unfinished line that is held.
const MAX_HELD: usize = 64 * 1024;

/// Takes the decoded text of a step.
#[async_trait]
pub(crate) trait TextSink: Sync {
    async fn send(&self, index: usize, text: &str);
}

/// One stream of a step as text. With an OEM code page a line is decided as a whole, so it is
/// held until its end or a forced [`LineStream::flush`]; without one it is passed on at once.
struct LineStream {
    held: Vec<u8>,
    oem: OemDecoder,
    oem_line: bool,
}

impl LineStream {
    fn new(oem: OemDecoder) -> LineStream {
        LineStream {
            held: Vec::new(),
            oem,
            oem_line: false,
        }
    }

    fn feed(&mut self, data: &[u8]) -> String {
        self.held.extend_from_slice(data);
        let mut out = String::new();
        let Some(oem) = self.oem else {
            self.utf8(&mut out);
            return out;
        };
        if let Some(end) = self.held.iter().rposition(|&b| is_line_end(b)) {
            let rest = self.held.split_off(end + 1);
            for line in self.held.split_inclusive(|&b| is_line_end(b)) {
                if self.oem_line {
                    out.push_str(&(oem.decode)(line));
                    self.oem_line = false;
                } else {
                    out.push_str(&console::decode_line(line, oem.decode));
                }
            }
            self.held = rest;
        }
        if self.held.len() > MAX_HELD {
            out.push_str(&self.flush());
        }
        out
    }

    /// Passes on what an unfinished line holds, except an unfinished character.
    fn flush(&mut self) -> String {
        let mut out = String::new();
        let Some(oem) = self.oem else {
            return out;
        };
        let invalid = matches!(std::str::from_utf8(&self.held), Err(e) if e.error_len().is_some());
        if self.oem_line || invalid {
            let mut whole = 0;
            while let Some(&b) = self.held.get(whole) {
                let next = whole + if (oem.is_lead_byte)(b) { 2 } else { 1 };
                if next > self.held.len() {
                    break;
                }
                whole = next;
            }
            if whole > 0 {
                out = (oem.decode)(&self.held[..whole]);
                self.held.drain(..whole);
                self.oem_line = true;
            }
        } else {
            self.utf8(&mut out);
        }
        out
    }

    fn utf8(&mut self, out: &mut String) {
        let buf = std::mem::take(&mut self.held);
        let mut rest: &[u8] = &buf;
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

    fn finish(&mut self) -> String {
        let tail = std::mem::take(&mut self.held);
        let oem_line = std::mem::take(&mut self.oem_line);
        match self.oem {
            Some(oem) if oem_line => (oem.decode)(&tail),
            Some(oem) => console::decode_line(&tail, oem.decode),
            None => String::from_utf8_lossy(&tail).into_owned(),
        }
    }
}

fn is_line_end(byte: u8) -> bool {
    byte == b'\n' || byte == b'\r'
}

struct Source {
    line: LineStream,
    flush_at: Option<Timestamp>,
}

#[derive(Default)]
struct Sources {
    held: BTreeMap<(usize, OutputStream), Source>,
    open: bool,
}

impl Sources {
    async fn send(&mut self, index: usize, text: &str, sink: &dyn TextSink) {
        if !text.is_empty() {
            self.open = !text.ends_with('\n');
            sink.send(index, text).await;
        }
    }

    async fn flush(&mut self, index: usize, due: Option<Timestamp>, sink: &dyn TextSink) {
        let keys: Vec<_> = self
            .held
            .iter()
            .filter(|((i, _), s)| {
                *i == index && due.is_none_or(|now| s.flush_at.is_some_and(|at| at <= now))
            })
            .map(|(key, _)| *key)
            .collect();
        for key in keys {
            let Some(source) = self.held.get_mut(&key) else {
                continue;
            };
            source.flush_at = None;
            let text = source.line.flush();
            self.send(index, &text, sink).await;
        }
    }
}

/// The decoded output of the steps of a job, each stream of a step apart.
pub(crate) struct Lines {
    clock: Arc<dyn Clock>,
    oem: OemDecoder,
    sources: Mutex<Sources>,
    armed: Notify,
}

impl Lines {
    pub(crate) fn new(clock: Arc<dyn Clock>, oem: OemDecoder) -> Lines {
        Lines {
            clock,
            oem,
            sources: Mutex::new(Sources::default()),
            armed: Notify::new(),
        }
    }

    pub(crate) async fn output(
        &self,
        index: usize,
        stream: OutputStream,
        data: &[u8],
        sink: &dyn TextSink,
    ) {
        let mut sources = self.sources.lock().await;
        if stream == OutputStream::Note {
            sources.flush(index, None, sink).await;
            let mut text = String::from_utf8_lossy(data).into_owned();
            if sources.open && !text.starts_with('\n') {
                text.insert(0, '\n');
            }
            sources.send(index, &text, sink).await;
            return;
        }
        let source = sources
            .held
            .entry((index, stream))
            .or_insert_with(|| Source {
                line: LineStream::new(self.oem),
                flush_at: None,
            });
        let text = source.line.feed(data);
        if self.oem.is_none() || source.line.held.is_empty() {
            source.flush_at = None;
        } else if source.flush_at.is_none() || text.ends_with(['\n', '\r']) {
            source.flush_at = Some(self.clock.now().plus_millis(FLUSH_AFTER.as_millis() as u64));
            self.armed.notify_one();
        }
        sources.send(index, &text, sink).await;
    }

    pub(crate) async fn finish(&self, index: usize, sink: &dyn TextSink) {
        let mut sources = self.sources.lock().await;
        for stream in [OutputStream::Stdout, OutputStream::Stderr] {
            let Some(mut source) = sources.held.remove(&(index, stream)) else {
                continue;
            };
            let text = source.line.finish();
            sources.send(index, &text, sink).await;
        }
    }

    /// Runs `main`, which writes output here, and passes on in time the lines that wait for
    /// their end.
    pub(crate) async fn drive<T>(&self, main: impl Future<Output = T>, sink: &dyn TextSink) -> T {
        let done = Notify::new();
        let main = async {
            let out = main.await;
            done.notify_one();
            out
        };
        tokio::join!(main, self.flush_in_time(&done, sink)).0
    }

    async fn flush_in_time(&self, done: &Notify, sink: &dyn TextSink) {
        loop {
            let next = {
                let sources = self.sources.lock().await;
                sources
                    .held
                    .iter()
                    .filter_map(|((index, _), s)| Some((s.flush_at?, *index)))
                    .min()
            };
            let Some((at, index)) = next else {
                tokio::select! {
                    () = done.notified() => return,
                    () = self.armed.notified() => continue,
                }
            };
            tokio::select! {
                () = done.notified() => return,
                () = self.clock.sleep_until(at) => {}
            }
            let now = self.clock.now();
            self.sources
                .lock()
                .await
                .flush(index, Some(now), sink)
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Lines, TextSink};
    use async_trait::async_trait;
    use lr_abstractions::console::{Oem, OemDecoder};
    use lr_abstractions::fakes::ManualClock;
    use lr_abstractions::OutputStream::{self, Note, Stderr, Stdout};
    use lr_core::Timestamp;
    use std::sync::Arc;
    use tokio::sync::{mpsc, oneshot};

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

    fn double_byte(bytes: &[u8]) -> String {
        let mut out = String::new();
        let mut bytes = bytes.iter();
        while let Some(&b) = bytes.next() {
            match b {
                0x81 => match bytes.next() {
                    Some(&t) => out.push_str(&format!("<{t:02x}>")),
                    None => out.push('?'),
                },
                0xFF => out.push('!'),
                _ => out.push(char::from(b)),
            }
        }
        out
    }

    const SINGLE: OemDecoder = Some(Oem {
        decode: cp866,
        is_lead_byte: |_| false,
    });
    const DOUBLE: OemDecoder = Some(Oem {
        decode: double_byte,
        is_lead_byte: |b| b == 0x81,
    });

    struct Sink(mpsc::UnboundedSender<String>);

    #[async_trait]
    impl TextSink for Sink {
        async fn send(&self, _index: usize, text: &str) {
            let _ = self.0.send(text.to_string());
        }
    }

    fn lines(oem: OemDecoder) -> (Lines, ManualClock, Sink, mpsc::UnboundedReceiver<String>) {
        let clock = ManualClock::new(Timestamp(1_000));
        let (tx, rx) = mpsc::unbounded_channel();
        let lines = Lines::new(Arc::new(clock.clone()), oem);
        (lines, clock, Sink(tx), rx)
    }

    fn sent(rx: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    async fn feed(lines: &Lines, sink: &Sink, stream: OutputStream, data: &[u8]) {
        lines.output(0, stream, data, sink).await;
    }

    #[tokio::test]
    async fn a_line_split_between_reads_is_decided_as_a_whole() {
        let (lines, _clock, sink, mut rx) = lines(SINGLE);
        feed(&lines, &sink, Stdout, &[0xE0, 0xA0, 0xA0]).await;
        assert_eq!(sent(&mut rx), Vec::<String>::new());
        feed(&lines, &sink, Stdout, &[0x8E, b'\n']).await;
        assert_eq!(sent(&mut rx).concat(), "рааО\n");
    }

    #[tokio::test]
    async fn a_line_without_its_end_arrives_after_the_flush_delay() {
        let (lines, clock, sink, mut rx) = lines(SINGLE);
        let (release, released) = oneshot::channel::<()>();
        let main = async {
            feed(&lines, &sink, Stdout, "шаг 1".as_bytes()).await;
            let _ = released.await;
        };
        let test = async {
            clock.wait_for_sleepers(1).await;
            assert_eq!(sent(&mut rx), Vec::<String>::new());
            clock.advance(super::FLUSH_AFTER);
            assert_eq!(rx.recv().await.as_deref(), Some("шаг 1"));
            let _ = release.send(());
        };
        tokio::join!(lines.drive(main, &sink), test);
    }

    #[tokio::test]
    async fn a_two_byte_character_split_between_reads_stays_whole() {
        let (lines, _clock, sink, mut rx) = lines(DOUBLE);
        feed(&lines, &sink, Stdout, &[0xFF, 0x81]).await;
        feed(&lines, &sink, Stdout, &[0x41, b'\n']).await;
        assert_eq!(sent(&mut rx).concat(), "!<41>\n");
    }

    #[tokio::test]
    async fn a_timed_flush_does_not_cut_a_two_byte_character() {
        let (lines, clock, sink, mut rx) = lines(DOUBLE);
        let (release, released) = oneshot::channel::<()>();
        let main = async {
            feed(&lines, &sink, Stdout, &[0xFF, 0x81]).await;
            let _ = released.await;
            feed(&lines, &sink, Stdout, &[0x41, b'\n']).await;
        };
        let test = async {
            clock.wait_for_sleepers(1).await;
            clock.advance(super::FLUSH_AFTER);
            assert_eq!(rx.recv().await.as_deref(), Some("!"));
            let _ = release.send(());
        };
        tokio::join!(lines.drive(main, &sink), test);
        assert_eq!(sent(&mut rx).concat(), "<41>\n");
    }

    #[tokio::test]
    async fn an_unfinished_line_of_one_stream_does_not_touch_the_other() {
        let (lines, _clock, sink, mut rx) = lines(SINGLE);
        feed(&lines, &sink, Stdout, &[b'c', b'a', b'f', 0xC3]).await;
        feed(&lines, &sink, Stderr, "да\n".as_bytes()).await;
        feed(&lines, &sink, Stdout, &[0xA9, b'\n']).await;
        assert_eq!(sent(&mut rx), ["да\n", "café\n"]);
    }

    #[tokio::test]
    async fn a_line_of_localrunner_follows_what_the_step_left_unfinished() {
        let (lines, _clock, sink, mut rx) = lines(SINGLE);
        feed(&lines, &sink, Stdout, b"half").await;
        feed(&lines, &sink, Note, b"warning\n").await;
        assert_eq!(sent(&mut rx).concat(), "half\nwarning\n");
    }

    #[tokio::test]
    async fn the_end_of_a_step_flushes_what_is_held() {
        let (lines, _clock, sink, mut rx) = lines(SINGLE);
        feed(&lines, &sink, Stdout, &[b'a', 0xE0]).await;
        lines.finish(0, &sink).await;
        assert_eq!(sent(&mut rx).concat(), "aр");
    }

    #[tokio::test]
    async fn without_an_oem_code_page_output_is_passed_on_at_once() {
        let (lines, _clock, sink, mut rx) = lines(None);
        feed(&lines, &sink, Stdout, &[0xFF, b'a', 0xD0]).await;
        feed(&lines, &sink, Stdout, &[0xB0]).await;
        assert_eq!(sent(&mut rx), ["\u{FFFD}a", "а"]);
    }
}
