//! Programs of others (`claude`, `codex`, `docker`) that a command waits for only so long.

use std::io::Read;
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a program may take to list something.
pub const LIST_WITHIN: Duration = Duration::from_secs(60);

/// How long a program may take to update something.
pub const UPDATE_WITHIN: Duration = Duration::from_secs(300);

const LOOK_EVERY: Duration = Duration::from_millis(25);

const REST_WITHIN: Duration = Duration::from_secs(2);

/// The time a wait is measured with.
pub trait Pace {
    /// The time since some fixed moment.
    fn now(&self) -> Duration;

    /// Lets `time` pass.
    fn rest(&self, time: Duration);
}

/// The time of this machine.
pub struct RealPace(Instant);

impl RealPace {
    /// Counts from now.
    pub fn new() -> RealPace {
        RealPace(Instant::now())
    }
}

impl Default for RealPace {
    fn default() -> RealPace {
        RealPace::new()
    }
}

impl Pace for RealPace {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    fn rest(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// Asks `look` until it has an answer; `None` when `limit` passed first.
pub fn within<T>(
    limit: Duration,
    pace: &dyn Pace,
    mut look: impl FnMut() -> Option<T>,
) -> Option<T> {
    let began = pace.now();
    loop {
        if let Some(answer) = look() {
            return Some(answer);
        }
        if pace.now().saturating_sub(began) >= limit {
            return None;
        }
        pace.rest(LOOK_EVERY);
    }
}

struct Reading {
    kept: Arc<Mutex<Vec<u8>>>,
    thread: JoinHandle<()>,
}

fn read(mut from: impl Read + Send + 'static) -> Reading {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let into = kept.clone();
    let thread = std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n @ 1..) = from.read(&mut chunk) {
            into.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(&chunk[..n]);
        }
    });
    Reading { kept, thread }
}

impl Reading {
    fn ended(&self) -> bool {
        self.thread.is_finished()
    }

    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.kept.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

fn kill(child: &mut Child) {
    #[cfg(windows)]
    if let Ok(taskkill) = crate::os_service::programs::program_path("taskkill") {
        let _ = Command::new(taskkill)
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    if let Ok(group) = libc::pid_t::try_from(child.id()) {
        unsafe {
            libc::killpg(group, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Runs `command` without standard input and collects its output. A program that has not ended
/// after `limit` is killed with the processes it started and the error says that it gave no answer.
/// For that it runs in a process group of its own on Unix, and the signals of the terminal (Ctrl+C)
/// are passed on to that group. A process it leaves behind that keeps its output open is not waited
/// for.
pub fn output_within(
    command: &mut Command,
    limit: Duration,
    pace: &dyn Pace,
) -> Result<Output, String> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    #[cfg(unix)]
    let signals = super::group_signals::Forwarding::new();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    if let Ok(group) = libc::pid_t::try_from(child.id()) {
        signals.to(group);
    }
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        kill(&mut child);
        return Err("its output cannot be read".into());
    };
    let (out, err) = (read(out), read(err));
    let ended = within(limit, pace, || child.try_wait().transpose());
    let Some(status) = ended else {
        kill(&mut child);
        return Err(format!("no answer within {} s", limit.as_secs()));
    };
    #[cfg(unix)]
    drop(signals);
    let status = status.map_err(|e| e.to_string())?;
    within(REST_WITHIN, pace, || {
        (out.ended() && err.ended()).then_some(())
    });
    Ok(Output {
        status,
        stdout: out.take(),
        stderr: err.take(),
    })
}
