use async_trait::async_trait;
use lr_abstractions::console::{self, OemDecoder};
use lr_abstractions::{Clock, OutputStream};
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// How long a line without its end waits for it where the whole line decides its encoding.
pub(crate) const FLUSH_AFTER: Duration = Duration::from_millis(300);

/// Takes the decoded text of a step.
#[async_trait]
pub(crate) trait TextSink: Sync {
    async fn send(&self, index: usize, text: &str);
}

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
        let Some(oem) = self.oem.map(|o| o.decode) else {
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
            Some(oem) => console::decode_line(&tail, oem.decode),
            None => String::from_utf8_lossy(&tail).into_owned(),
        }
    }
}

/// The decoded output of the steps of a job.
pub(crate) struct Lines {
    oem: OemDecoder,
    streams: Mutex<HashMap<usize, LineStream>>,
}

impl Lines {
    pub(crate) fn new(_clock: Arc<dyn Clock>, oem: OemDecoder) -> Lines {
        Lines {
            oem,
            streams: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) async fn output(
        &self,
        index: usize,
        _stream: OutputStream,
        data: &[u8],
        sink: &dyn TextSink,
    ) {
        let text = self
            .streams
            .lock()
            .await
            .entry(index)
            .or_insert_with(|| LineStream::new(self.oem))
            .feed(data);
        if !text.is_empty() {
            sink.send(index, &text).await;
        }
    }

    pub(crate) async fn finish(&self, index: usize, sink: &dyn TextSink) {
        let text = match self.streams.lock().await.get_mut(&index) {
            Some(s) => s.finish(),
            None => return,
        };
        if !text.is_empty() {
            sink.send(index, &text).await;
        }
    }

    pub(crate) async fn drive<T>(&self, main: impl Future<Output = T>, _sink: &dyn TextSink) -> T {
        main.await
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
