use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::net::TcpStream;

#[cfg(target_os = "linux")]
const NOTSENT_LOWAT: libc::c_int = libc::TCP_NOTSENT_LOWAT;
#[cfg(target_os = "macos")]
const NOTSENT_LOWAT: libc::c_int = 0x201;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const UNSENT_BYTES: libc::c_int = 16 * 1024;

/// Takes the warning that the operating system refused to limit the unsent data of a
/// connection. A refusal repeats with every connection, so only the first one is reported.
pub struct SocketWarnings {
    report: Box<dyn Fn(&str) + Send + Sync>,
    said: AtomicBool,
}

impl SocketWarnings {
    /// Warnings that go to `report`.
    pub fn new(report: impl Fn(&str) + Send + Sync + 'static) -> SocketWarnings {
        SocketWarnings {
            report: Box::new(report),
            said: AtomicBool::new(false),
        }
    }

    /// Warnings that nobody reads.
    pub fn silent() -> SocketWarnings {
        SocketWarnings::new(|_| {})
    }

    fn note(&self, result: io::Result<()>) {
        if let Err(e) = result {
            if !self.said.swap(true, Ordering::SeqCst) {
                (self.report)(&format!(
                    "the unsent data of a connection cannot be limited (TCP_NOTSENT_LOWAT): {e}; \
                     on a slow link answers to queries may wait behind job output"
                ));
            }
        }
    }
}

pub(crate) fn bound_unsent(stream: &TcpStream, warnings: &SocketWarnings) {
    warnings.note(set_lowat(stream));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn set_lowat(stream: &TcpStream) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let rc = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::IPPROTO_TCP,
            NOTSENT_LOWAT,
            (&UNSENT_BYTES as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    match rc {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn set_lowat(_stream: &TcpStream) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_refused_option_is_reported_once() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let warnings = SocketWarnings::new(move |text| sink.lock().unwrap().push(text.to_string()));
        warnings.note(Ok(()));
        assert!(seen.lock().unwrap().is_empty());
        for _ in 0..3 {
            warnings.note(Err(io::Error::other("no such option")));
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].contains("no such option"), "{}", seen[0]);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn the_kernel_holds_little_unsent_data() {
        use std::os::fd::AsRawFd;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        bound_unsent(&stream, &SocketWarnings::new(|text| panic!("{text}")));
        let mut value: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::IPPROTO_TCP,
                NOTSENT_LOWAT,
                (&mut value as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        assert_eq!((rc, value), (0, UNSENT_BYTES));
    }
}
