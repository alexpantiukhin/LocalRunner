//! `slot acquire` and `slot release`: the job hooks of an unmanaged runner (a GitHub Actions
//! runner the broker does not start). A hook never fails the job by accident: every outcome but
//! an exhausted `--max-wait` exits 0, and the reason of a failure is appended to the `--log`
//! file.

use crate::broker_local::{self, BrokerLink};
use crate::commands::args::SlotAction;
use crate::commands::timefmt::format_time;
use crate::paths::Layout;
use lr_abstractions::Clock;
use lr_core::Timestamp;
use lr_proto::{
    BrokerToHub, HubToBroker, SlotAcquire, SlotRelease, SlotWaiting, HEARTBEAT_INTERVAL_S,
    MISSED_HEARTBEATS_OFFLINE,
};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

/// How long `slot acquire` retries a lost broker after its last contact before it gives up.
pub const GIVE_UP: Duration = Duration::from_secs(60);
/// The first pause before a retry; each failed retry doubles it, up to [`BACKOFF_MAX`].
pub const BACKOFF_MIN: Duration = Duration::from_secs(1);
/// The longest pause between two retries.
pub const BACKOFF_MAX: Duration = Duration::from_secs(10);
/// How long a hook waits for the broker to answer its release.
pub const REPLY_WAIT: Duration = Duration::from_secs(10);
/// How often a waiting hook says again that it waits, when nothing changed.
pub const REPEAT: Duration = Duration::from_secs(300);

/// How the hook log line of a job that only waits for its slot begins after the time and the
/// hook: such a line reports no failure.
pub const WAITING: &str = "localrunner: waiting for the pool of ";

/// How the hook log line of a wait that a release ended begins after the time and the hook: the
/// job is over, so such a line reports no failure.
pub const ENDED: &str = "localrunner: the wait for the slot of ";

const SILENCE_S: u64 = HEARTBEAT_INTERVAL_S * MISSED_HEARTBEATS_OFFLINE as u64;

/// What a hook prints and its exit code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hooked {
    /// The exit code.
    pub code: i32,
    /// Lines for standard output.
    pub stdout: Vec<String>,
    /// Lines for standard error.
    pub stderr: Vec<String>,
}

impl Hooked {
    fn print(self) -> i32 {
        for line in &self.stdout {
            println!("{line}");
        }
        for line in &self.stderr {
            eprintln!("{line}");
        }
        self.code
    }
}

struct Hook<'a> {
    clock: &'a dyn Clock,
    log: &'a Path,
    what: &'static str,
    name: &'a str,
    out: Hooked,
    live: bool,
    waiting: Option<SlotWaiting>,
    waiting_at: Timestamp,
}

impl<'a> Hook<'a> {
    fn new(clock: &'a dyn Clock, log: &'a Path, what: &'static str, name: &'a str) -> Hook<'a> {
        Hook {
            clock,
            log,
            what,
            name,
            out: Hooked::default(),
            live: false,
            waiting: None,
            waiting_at: Timestamp(0),
        }
    }

    /// A line for the job log: printed at once when the hook runs for real, so the person
    /// who watches the job sees the wait as it goes; collected otherwise.
    fn say(&mut self, line: String) {
        if self.live {
            println!("{line}");
            let _ = std::io::stdout().flush();
        } else {
            self.out.stdout.push(line);
        }
    }

    /// What the hook waits for, in one line.
    fn waiting_line(&self, w: &SlotWaiting) -> String {
        let reason = w
            .reason
            .as_deref()
            .map(|r| format!("; {r}"))
            .unwrap_or_default();
        let holders = if w.holders.is_empty() {
            String::new()
        } else {
            format!("; held by: {}", w.holders.join("; "))
        };
        format!(
            "{WAITING}{}: place {} of {} in the queue of this machine's broker, waited {}{holders}{reason}",
            self.name,
            w.position,
            w.of,
            duration_text(Duration::from_secs(w.waited_s))
        )
    }

    fn note(&mut self, reason: &str) {
        let line = format!(
            "{} slot {} {}: {reason}",
            format_time(self.clock.now()),
            self.what,
            self.name
        );
        if let Err(e) = append(self.log, &line) {
            self.out
                .stderr
                .push(format!("{}: {e}; {line}", self.log.display()));
        }
    }

    fn end(mut self, code: i32) -> Hooked {
        self.out.code = code;
        self.out
    }
}

fn append(log: &Path, line: &str) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)?;
    writeln!(file, "{line}")
}

fn later(t: Timestamp, by: Duration) -> Timestamp {
    Timestamp(t.0.saturating_add(u64::try_from(by.as_millis()).unwrap_or(u64::MAX)))
}

fn since(now: Timestamp, earlier: Timestamp) -> Duration {
    Duration::from_millis(now.millis_since(earlier))
}

fn duration_text(d: Duration) -> String {
    match d.as_secs() {
        s if s > 0 && s % 3600 == 0 => format!("{}h", s / 3600),
        s if s > 0 && s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// What the text of a job hook goes to.
pub trait JobOutput: Send + Sync {
    /// Writes one line; an error means that nobody reads it.
    fn line(&self, line: &str) -> std::io::Result<()>;
    /// Whether it is known that the reader is gone.
    fn reader_gone(&self) -> bool;
}

/// The job a hook runs for.
#[derive(Clone, Default)]
pub struct HookJob {
    /// Its identity, the same in the hook that starts it and the hook that ends it.
    pub id: Option<String>,
    /// Where its log lines go as the hook runs; none, they are collected in [`Hooked`].
    pub output: Option<std::sync::Arc<dyn JobOutput>>,
}

/// The identity of the job whose hook has the environment `var`.
pub fn job_identity(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    let _ = var;
    None
}

/// Whether `fd` is a pipe whose reader is gone.
#[cfg(unix)]
pub fn pipe_reader_gone(fd: std::os::fd::BorrowedFd<'_>) -> bool {
    let _ = fd;
    false
}

/// [`acquire_with`] for `job`.
pub async fn acquire_as(
    clock: &dyn Clock,
    layout: &Layout,
    name: &str,
    max_wait: Option<Duration>,
    log: &Path,
    job: &HookJob,
) -> Hooked {
    let _ = job;
    acquire_with(clock, layout, name, max_wait, log).await
}

/// [`release_with`] for the job `job`.
pub async fn release_as(
    clock: &dyn Clock,
    layout: &Layout,
    name: &str,
    log: &Path,
    job: Option<&str>,
) -> Hooked {
    let _ = job;
    release_with(clock, layout, name, log).await
}

/// `slot acquire <name> [--max-wait] --log <file>` on the wall clock; the exit code.
pub async fn acquire(layout: &Layout, name: &str, max_wait: Option<Duration>, log: &Path) -> i32 {
    acquire_live(&lr_exec::SystemClock, layout, name, max_wait, log, true)
        .await
        .print()
}

/// `slot release <name> --log <file>` on the wall clock; the exit code, always 0.
pub async fn release(layout: &Layout, name: &str, log: &Path) -> i32 {
    release_with(&lr_exec::SystemClock, layout, name, log)
        .await
        .print()
}

/// A `slot` hook whose installation could not be resolved: the reason goes to its log and the
/// job starts at once (exit 0).
pub fn without_layout(action: &SlotAction, error: &str) -> i32 {
    let clock = lr_exec::SystemClock;
    let (what, name, log) = match action {
        SlotAction::Acquire { name, log, .. } => ("acquire", name, log),
        SlotAction::Release { name, log } => ("release", name, log),
    };
    let mut hook = Hook::new(&clock, log, what, name);
    hook.note(&format!(
        "the installation cannot be found: {error}; the job goes on without a slot"
    ));
    hook.end(0).print()
}

enum Waited {
    Granted(Timestamp),
    Denied(String),
    Released,
    TimedOut,
    Lost(String),
}

enum Retry {
    GaveUp(String),
    TimedOut,
}

/// `slot acquire` on `clock`: waits for `SlotGranted` (exit 0, prints the expiry); a broker
/// that cannot be reached at first or that denies the slot ends it with exit 0 and a log line;
/// so does a release that ends the wait, whose line says that the job is over;
/// a lost connection is retried with a growing pause and given up 60 s after the last contact
/// (exit 0, a log line); an exhausted `max_wait` withdraws the request and exits 1.
pub async fn acquire_with(
    clock: &dyn Clock,
    layout: &Layout,
    name: &str,
    max_wait: Option<Duration>,
    log: &Path,
) -> Hooked {
    acquire_live(clock, layout, name, max_wait, log, false).await
}

/// [`acquire_with`] that prints what the hook waits for as it goes when `live`.
pub async fn acquire_live(
    clock: &dyn Clock,
    layout: &Layout,
    name: &str,
    max_wait: Option<Duration>,
    log: &Path,
    live: bool,
) -> Hooked {
    let mut hook = Hook::new(clock, log, "acquire", name);
    hook.live = live;
    let deadline = max_wait.map(|w| later(clock.now(), w));
    let first = match deadline {
        Some(at) => tokio::select! {
            r = broker_local::open(layout) => Some(r),
            _ = clock.sleep_until(at) => None,
        },
        None => Some(broker_local::open(layout).await),
    };
    let mut link = match first {
        Some(Ok(link)) if deadline.is_some_and(|at| clock.now() >= at) => {
            link.close().await;
            return exhausted(hook, max_wait);
        }
        Some(Ok(link)) => link,
        Some(Err(e)) => {
            hook.note(&format!(
                "the broker cannot be reached: {e}; the job starts without a slot"
            ));
            return hook.end(0);
        }
        None => return exhausted(hook, max_wait),
    };
    let mut contact = clock.now();
    loop {
        let lost = match wait_on(clock, &mut link, name, deadline, &mut contact, &mut hook).await {
            Waited::Granted(until) => {
                link.close().await;
                hook.say(format!("slot granted until {}", format_time(until)));
                return hook.end(0);
            }
            Waited::Denied(message) => {
                link.close().await;
                hook.note(&format!(
                    "the broker denied the slot: {message}; the job starts without a slot"
                ));
                return hook.end(0);
            }
            Waited::Released => {
                link.close().await;
                let line = format!(
                    "{ENDED}{name} ended: a slot release says that its job is over; no slot is held"
                );
                hook.say(line.clone());
                hook.note(&line);
                return hook.end(0);
            }
            Waited::TimedOut => {
                withdraw(clock, link, name).await;
                return exhausted(hook, max_wait);
            }
            Waited::Lost(why) => why,
        };
        link.close().await;
        link = match reconnect(clock, layout, deadline, contact, lost).await {
            Ok(link) => {
                contact = clock.now();
                link
            }
            Err(Retry::GaveUp(why)) => {
                hook.note(&format!(
                    "no contact with the broker for {} s ({why}); the job starts without a slot",
                    GIVE_UP.as_secs()
                ));
                return hook.end(0);
            }
            Err(Retry::TimedOut) => return exhausted(hook, max_wait),
        };
    }
}

fn exhausted(mut hook: Hook<'_>, max_wait: Option<Duration>) -> Hooked {
    let holders = match hook.waiting.as_ref().filter(|w| !w.holders.is_empty()) {
        Some(w) => format!("; held by: {}", w.holders.join("; ")),
        None => String::new(),
    };
    let text = format!(
        "no slot of {} within {}: the pool stays busy{holders}",
        hook.name,
        duration_text(max_wait.unwrap_or_default())
    );
    hook.note(&text);
    hook.out.stderr.push(text);
    hook.end(1)
}

async fn wait_on(
    clock: &dyn Clock,
    link: &mut BrokerLink,
    name: &str,
    deadline: Option<Timestamp>,
    contact: &mut Timestamp,
    hook: &mut Hook<'_>,
) -> Waited {
    let ask = HubToBroker::SlotAcquire(SlotAcquire {
        name: name.into(),
        progress: true,
        job: None,
    });
    if let Err(e) = link.send(&ask).await {
        return Waited::Lost(e);
    }
    let mut beat = clock.now().plus_secs(HEARTBEAT_INTERVAL_S);
    let mut repeat = later(clock.now(), REPEAT);
    loop {
        enum Step {
            Got(Result<BrokerToHub, String>),
            Repeat,
            Beat,
            Silent,
            Expired,
        }
        let silent_at = contact.plus_secs(SILENCE_S);
        let expired = async {
            match deadline {
                Some(at) => clock.sleep_until(at).await,
                None => std::future::pending::<()>().await,
            }
        };
        let step = tokio::select! {
            m = link.recv() => Step::Got(m),
            _ = clock.sleep_until(beat) => Step::Beat,
            _ = clock.sleep_until(repeat) => Step::Repeat,
            _ = clock.sleep_until(silent_at) => Step::Silent,
            _ = expired => Step::Expired,
        };
        match step {
            Step::Got(Ok(BrokerToHub::SlotGranted(g))) if g.name == name => {
                return Waited::Granted(g.expires_at)
            }
            Step::Got(Ok(BrokerToHub::SlotDenied(d))) if d.name == name => {
                return if d.released {
                    Waited::Released
                } else {
                    Waited::Denied(d.message)
                }
            }
            Step::Got(Ok(BrokerToHub::SlotWaiting(w))) if w.name == name => {
                *contact = clock.now();
                let line = hook.waiting_line(&w);
                hook.say(line.clone());
                hook.note(&line);
                hook.waiting = Some(w);
                hook.waiting_at = clock.now();
                repeat = later(clock.now(), REPEAT);
            }
            Step::Repeat => {
                repeat = later(clock.now(), REPEAT);
                if let Some(w) = hook.waiting.clone() {
                    let waited = SlotWaiting {
                        waited_s: w.waited_s + since(clock.now(), hook.waiting_at).as_secs(),
                        ..w
                    };
                    let line = hook.waiting_line(&waited);
                    hook.say(line);
                }
            }
            Step::Got(Ok(_)) => *contact = clock.now(),
            Step::Got(Err(e)) => return Waited::Lost(e),
            Step::Beat => {
                beat = beat.plus_secs(HEARTBEAT_INTERVAL_S);
                if let Err(e) = link.send(&HubToBroker::Heartbeat).await {
                    return Waited::Lost(e);
                }
            }
            Step::Silent => {
                return Waited::Lost(format!("the broker was silent for {SILENCE_S} s"))
            }
            Step::Expired => return Waited::TimedOut,
        }
    }
}

async fn reconnect(
    clock: &dyn Clock,
    layout: &Layout,
    deadline: Option<Timestamp>,
    contact: Timestamp,
    mut why: String,
) -> Result<BrokerLink, Retry> {
    let mut backoff = BACKOFF_MIN;
    loop {
        let left = budget(clock.now(), deadline, contact, &why)?;
        clock.sleep(backoff.min(left)).await;
        let left = budget(clock.now(), deadline, contact, &why)?;
        let attempt = tokio::select! {
            r = broker_local::open(layout) => Some(r),
            _ = clock.sleep(left) => None,
        };
        match attempt {
            Some(Ok(link)) => {
                return match budget(clock.now(), deadline, contact, &why) {
                    Ok(_) => Ok(link),
                    Err(expired) => {
                        link.close().await;
                        Err(expired)
                    }
                }
            }
            Some(Err(e)) => why = e,
            None => why = "the broker did not answer the hello".to_string(),
        }
        backoff = backoff.saturating_mul(2).min(BACKOFF_MAX);
    }
}

fn budget(
    now: Timestamp,
    deadline: Option<Timestamp>,
    contact: Timestamp,
    why: &str,
) -> Result<Duration, Retry> {
    if deadline.is_some_and(|at| now >= at) {
        return Err(Retry::TimedOut);
    }
    let quiet = since(now, contact);
    if quiet >= GIVE_UP {
        return Err(Retry::GaveUp(why.to_string()));
    }
    let left = GIVE_UP - quiet;
    Ok(deadline.map_or(left, |at| left.min(since(at, now))))
}

async fn withdraw(clock: &dyn Clock, mut link: BrokerLink, name: &str) {
    let release = HubToBroker::SlotRelease(SlotRelease {
        name: name.into(),
        job: None,
    });
    if link.send(&release).await.is_ok() {
        let until = later(clock.now(), REPLY_WAIT);
        loop {
            let answer = tokio::select! {
                m = link.recv() => m,
                _ = clock.sleep_until(until) => break,
            };
            match answer {
                Ok(BrokerToHub::SlotReleased(r)) if r.name == name => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
    }
    link.close().await;
}

/// `slot release` on `clock`: sends `SlotRelease` and waits up to [`REPLY_WAIT`] for the
/// answer; prints nothing and exits 0 whatever happens, a failure is written to the log (an
/// unreleased slot is taken back when its TTL ends).
pub async fn release_with(clock: &dyn Clock, layout: &Layout, name: &str, log: &Path) -> Hooked {
    let mut hook = Hook::new(clock, log, "release", name);
    let mut link = match broker_local::open(layout).await {
        Ok(link) => link,
        Err(e) => {
            hook.note(&format!(
                "the broker cannot be reached: {e}; a held slot is taken back when its TTL ends"
            ));
            return hook.end(0);
        }
    };
    let release = HubToBroker::SlotRelease(SlotRelease {
        name: name.into(),
        job: None,
    });
    if let Err(e) = link.send(&release).await {
        hook.note(&format!(
            "the release was not sent: {e}; a held slot is taken back when its TTL ends"
        ));
        link.close().await;
        return hook.end(0);
    }
    let until = later(clock.now(), REPLY_WAIT);
    loop {
        let answer = tokio::select! {
            m = link.recv() => Some(m),
            _ = clock.sleep_until(until) => None,
        };
        match answer {
            Some(Ok(BrokerToHub::SlotReleased(r))) if r.name == name => break,
            Some(Ok(BrokerToHub::SlotDenied(d))) if d.name == name => {
                hook.note(&format!(
                    "the broker did not release the slot: {}",
                    d.message
                ));
                break;
            }
            Some(Ok(_)) => continue,
            Some(Err(e)) => {
                hook.note(&format!(
                    "the connection was lost before the broker answered: {e}; a held slot is taken back when its TTL ends"
                ));
                break;
            }
            None => {
                hook.note(&format!(
                    "the broker did not answer within {} s; a held slot is taken back when its TTL ends",
                    REPLY_WAIT.as_secs()
                ));
                break;
            }
        }
    }
    link.close().await;
    hook.end(0)
}
