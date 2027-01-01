use crate::common::loopback::layout;
use crate::common::TempDir;
use lr_abstractions::{Clock, Frame, Listener, Sleep, Transport};
use lr_cli::commands::slot_cmd::{
    acquire_as, acquire_with, job_identity, release_as, release_with, HookJob, Hooked, JobOutput,
};
use lr_cli::commands::timefmt::format_time;
use lr_cli::paths::Layout;
use lr_core::Timestamp;
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{
    BrokerToHub, HubToBroker, SlotAcquire, SlotDenied, SlotGranted, SlotRelease, SlotReleased,
    SlotWaiting, Welcome, HEARTBEAT_INTERVAL_S, PROTOCOL_VERSION,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const START: Timestamp = Timestamp(1_795_459_151_000);
const HANG: Duration = Duration::from_secs(600);

struct PausedClock {
    base: tokio::time::Instant,
    lag: Duration,
}

impl PausedClock {
    fn new() -> PausedClock {
        PausedClock {
            base: tokio::time::Instant::now(),
            lag: Duration::ZERO,
        }
    }

    fn late() -> PausedClock {
        PausedClock {
            lag: Duration::from_millis(1),
            ..PausedClock::new()
        }
    }
}

impl Clock for PausedClock {
    fn now(&self) -> Timestamp {
        Timestamp(START.0 + self.base.elapsed().as_millis() as u64)
    }

    fn sleep(&self, duration: Duration) -> Sleep {
        Box::pin(tokio::time::sleep_until(
            tokio::time::Instant::now() + duration + self.lag,
        ))
    }
}

async fn bounded<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(HANG, f)
        .await
        .expect("the hook and the fake broker finish")
}

fn at(secs: u64) -> Timestamp {
    START.plus_secs(secs)
}

fn log_of(dir: &TempDir) -> PathBuf {
    dir.path().join("localrunner-hook.log")
}

fn log_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

struct Broker {
    listener: IpcListener,
}

struct Conn {
    t: Box<dyn Transport>,
}

impl Broker {
    async fn listen(layout: &Layout) -> Broker {
        layout.prepare_ipc().unwrap();
        let listener = IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
            .await
            .expect("broker IPC");
        Broker { listener }
    }

    async fn connected(&self) -> Conn {
        Conn {
            t: self.listener.accept().await.expect("a connection"),
        }
    }

    async fn hello(&self) -> Conn {
        let conn = self.connected().await;
        match conn.recv().await {
            HubToBroker::Hello(h) => assert!(h.capabilities.is_none() && h.slot_only, "{h:?}"),
            other => panic!("the first message is {other:?}"),
        }
        conn
    }

    async fn accept(&self) -> Conn {
        let conn = self.hello().await;
        conn.welcome().await;
        conn
    }

    async fn drop_after_acquire(&self) {
        let conn = self.accept().await;
        conn.expect_acquire("ci").await;
        conn.t.close().await;
    }
}

impl Conn {
    async fn welcome(&self) {
        self.send(BrokerToHub::Welcome(Welcome {
            version: PROTOCOL_VERSION,
            zone: None,
            heartbeat_s: HEARTBEAT_INTERVAL_S,
            broker_lost_kill_s: None,
            broker_version: None,
            exclusive_dir: false,
            variant_programs: false,
            speed_formulas: false,
        }))
        .await;
    }

    async fn welcome_at(&self, clock: &PausedClock, secs: u64) {
        tokio::time::sleep_until(clock.base + Duration::from_secs(secs)).await;
        self.welcome().await;
    }

    async fn dropped(&self) -> bool {
        self.t.recv().await.is_err()
    }

    async fn recv(&self) -> HubToBroker {
        loop {
            let frame = self.t.recv().await.expect("a frame of the hook");
            let msg: HubToBroker = lr_proto::decode(frame.as_bytes()).expect("a hub message");
            if msg != HubToBroker::Heartbeat {
                return msg;
            }
        }
    }

    async fn send(&self, msg: BrokerToHub) {
        self.t.send(Frame::json(&msg).unwrap()).await.unwrap();
    }

    async fn expect_acquire(&self, name: &str) {
        assert_eq!(
            self.recv().await,
            HubToBroker::SlotAcquire(SlotAcquire {
                name: name.into(),
                progress: true,
                job: None,
            })
        );
    }
}

fn assert_gave_up(out: &Hooked, log: &Path) {
    assert_eq!(out.code, 0);
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    let lines = log_lines(log);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("slot acquire ci")
            && lines[0].contains("60 s")
            && lines[0].contains("without a slot"),
        "{lines:?}"
    );
}

fn assert_exhausted(out: &Hooked, log: &Path, text: &str) {
    assert_eq!(
        out,
        &Hooked {
            code: 1,
            stdout: vec![],
            stderr: vec![text.into()],
        }
    );
    let lines = log_lines(log);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].ends_with(text), "{lines:?}");
}

#[tokio::test(start_paused = true)]
async fn acquire_prints_granted_and_exits_zero_and_leaves_the_refusal_log_empty() {
    let dir = TempDir::new("slot-granted");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let until = at(6 * 3600);
    let side = async {
        let conn = broker.accept().await;
        conn.expect_acquire("ci").await;
        conn.send(BrokerToHub::SlotGranted(SlotGranted {
            name: "ci".into(),
            expires_at: until,
        }))
        .await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", None, &log), side) })
            .await;
    assert_eq!(
        out,
        Hooked {
            code: 0,
            stdout: vec![format!("slot granted until {}", format_time(until))],
            stderr: vec![],
        }
    );
    assert!(log_lines(&log).is_empty(), "{:?}", log_lines(&log));
}

#[tokio::test(start_paused = true)]
async fn acquire_with_an_unreachable_broker_exits_zero_and_logs() {
    let dir = TempDir::new("slot-unreachable");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let clock = PausedClock::new();
    let out = bounded(acquire_with(&clock, &layout, "ci", None, &log)).await;
    assert_eq!(out.code, 0);
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    let lines = log_lines(&log);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("slot acquire ci")
            && lines[0].contains("cannot be reached")
            && lines[0].contains("without a slot"),
        "{lines:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn acquire_with_an_unknown_name_exits_zero_and_logs_the_denial() {
    let dir = TempDir::new("slot-denied");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let denial = "no unmanaged runner ci is registered at the broker; register it: localrunner unmanaged add ci";
    let side = async {
        let conn = broker.accept().await;
        conn.expect_acquire("ci").await;
        conn.send(BrokerToHub::SlotDenied(SlotDenied {
            name: "ci".into(),
            message: denial.into(),
            released: false,
        }))
        .await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", None, &log), side) })
            .await;
    assert_eq!(out.code, 0);
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    let lines = log_lines(&log);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains(denial), "{lines:?}");
}

#[tokio::test(start_paused = true)]
async fn acquire_ended_by_a_release_says_that_the_job_is_over_and_claims_no_start() {
    let dir = TempDir::new("slot-released-wait");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        let conn = broker.accept().await;
        conn.expect_acquire("ci").await;
        conn.send(BrokerToHub::SlotDenied(SlotDenied {
            name: "ci".into(),
            message: "the wait for ci was released".into(),
            released: true,
        }))
        .await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", None, &log), side) })
            .await;
    let said = "localrunner: the wait for the slot of ci was ended by a slot release, which the end of its job sends; no slot is held";
    assert_eq!(out.code, 0);
    assert_eq!(out.stdout, [said]);
    assert!(out.stderr.is_empty(), "{out:?}");
    let lines = log_lines(&log);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].ends_with(&format!("slot acquire ci: {said}")),
        "{lines:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn acquire_exits_one_after_max_wait_and_sends_a_release() {
    let dir = TempDir::new("slot-max-wait");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        let conn = broker.accept().await;
        conn.expect_acquire("ci").await;
        assert_eq!(
            conn.recv().await,
            HubToBroker::SlotRelease(SlotRelease {
                name: "ci".into(),
                job: None,
            })
        );
        assert_eq!(
            clock.now(),
            at(30),
            "the release comes when --max-wait ends"
        );
        conn.send(BrokerToHub::SlotReleased(SlotReleased {
            name: "ci".into(),
            held: false,
        }))
        .await;
        conn
    };
    let wait = Some(Duration::from_secs(30));
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", wait, &log), side) })
            .await;
    assert_exhausted(&out, &log, "no slot of ci within 30s: the pool stays busy");
}

#[tokio::test(start_paused = true)]
async fn acquire_reconnects_after_the_broker_drops_the_connection() {
    let dir = TempDir::new("slot-reconnect");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let until = at(6 * 3600);
    let side = async {
        broker.drop_after_acquire().await;
        let second = broker.accept().await;
        assert_eq!(clock.now(), at(1), "the first retry comes after 1 s");
        second.expect_acquire("ci").await;
        second
            .send(BrokerToHub::SlotGranted(SlotGranted {
                name: "ci".into(),
                expires_at: until,
            }))
            .await;
        second
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", None, &log), side) })
            .await;
    assert_eq!(out.code, 0);
    assert_eq!(
        out.stdout,
        vec![format!("slot granted until {}", format_time(until))]
    );
}

#[tokio::test(start_paused = true)]
async fn acquire_gives_up_after_sixty_seconds_without_contact() {
    let dir = TempDir::new("slot-give-up");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        broker.drop_after_acquire().await;
        broker.listener.closed().await;
        std::future::pending::<()>().await
    };
    let out = bounded(async {
        tokio::select! {
            out = acquire_with(&clock, &layout, "ci", None, &log) => out,
            _ = side => unreachable!(),
        }
    })
    .await;
    assert_eq!(
        clock.now(),
        at(60),
        "it gives up 60 s after the last contact"
    );
    assert_gave_up(&out, &log);
}

#[tokio::test(start_paused = true)]
async fn acquire_makes_no_attempt_on_the_sixty_second_boundary() {
    let dir = TempDir::new("slot-boundary");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let late = std::cell::Cell::new(None);
    let side = async {
        broker.drop_after_acquire().await;
        loop {
            let conn = broker.connected().await;
            if clock.now() >= at(60) {
                late.set(Some(clock.now()));
            }
            conn.t.close().await;
        }
    };
    let out = bounded(async {
        tokio::select! {
            out = acquire_with(&clock, &layout, "ci", None, &log) => out,
            _ = side => unreachable!(),
        }
    })
    .await;
    assert_eq!(late.get(), None, "no attempt once 60 s have passed");
    assert_eq!(clock.now(), at(60));
    assert_gave_up(&out, &log);
    let queued = tokio::time::timeout(Duration::from_secs(1), broker.connected()).await;
    assert!(queued.is_err(), "no connection waits in the queue");
}

#[tokio::test(start_paused = true)]
async fn a_welcome_on_the_sixty_second_boundary_is_not_accepted() {
    let dir = TempDir::new("slot-welcome-boundary");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::late();
    let side = async {
        broker.drop_after_acquire().await;
        loop {
            let conn = broker.hello().await;
            if clock.now() >= at(55) {
                conn.welcome_at(&clock, 60).await;
                return conn.dropped().await;
            }
            conn.t.close().await;
        }
    };
    let (out, dropped) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", None, &log), side) })
            .await;
    assert!(
        dropped,
        "the link welcomed at 60 s is closed without a request"
    );
    assert_eq!(clock.now(), at(60));
    assert_gave_up(&out, &log);
}

#[tokio::test(start_paused = true)]
async fn a_reconnect_welcomed_when_max_wait_ends_exits_one() {
    let dir = TempDir::new("slot-welcome-max-wait");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::late();
    let side = async {
        broker.drop_after_acquire().await;
        let conn = broker.hello().await;
        conn.welcome_at(&clock, 5).await;
        conn.dropped().await
    };
    let wait = Some(Duration::from_secs(5));
    let (out, dropped) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", wait, &log), side) })
            .await;
    assert!(
        dropped,
        "the link welcomed at --max-wait is closed without a request"
    );
    assert_eq!(clock.now(), at(5));
    assert_exhausted(&out, &log, "no slot of ci within 5s: the pool stays busy");
}

#[tokio::test(start_paused = true)]
async fn a_first_connection_welcomed_when_max_wait_ends_exits_one() {
    let dir = TempDir::new("slot-first-max-wait");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::late();
    let side = async {
        let conn = broker.hello().await;
        conn.welcome_at(&clock, 5).await;
        conn.dropped().await
    };
    let wait = Some(Duration::from_secs(5));
    let (out, dropped) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", wait, &log), side) })
            .await;
    assert!(
        dropped,
        "the link welcomed at --max-wait is closed without a request"
    );
    assert_eq!(clock.now(), at(5));
    assert_exhausted(&out, &log, "no slot of ci within 5s: the pool stays busy");
}

#[tokio::test(start_paused = true)]
async fn a_reconnect_without_a_welcome_gives_up_after_sixty_seconds() {
    let dir = TempDir::new("slot-no-welcome");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        broker.drop_after_acquire().await;
        let mut silent = Vec::new();
        loop {
            silent.push(broker.hello().await);
        }
    };
    let out = bounded(async {
        tokio::select! {
            out = acquire_with(&clock, &layout, "ci", None, &log) => out,
            _ = side => unreachable!(),
        }
    })
    .await;
    assert_eq!(
        clock.now(),
        at(60),
        "a broker that never answers ends at 60 s"
    );
    assert_gave_up(&out, &log);
}

#[tokio::test(start_paused = true)]
async fn a_reconnect_without_a_welcome_ends_when_max_wait_ends() {
    let dir = TempDir::new("slot-no-welcome-wait");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        broker.drop_after_acquire().await;
        let mut silent = Vec::new();
        loop {
            silent.push(broker.hello().await);
        }
    };
    let wait = Some(Duration::from_secs(5));
    let out = bounded(async {
        tokio::select! {
            out = acquire_with(&clock, &layout, "ci", wait, &log) => out,
            _ = side => unreachable!(),
        }
    })
    .await;
    assert_eq!(
        clock.now(),
        at(5),
        "the hanging attempt is cut at --max-wait"
    );
    assert_exhausted(&out, &log, "no slot of ci within 5s: the pool stays busy");
}

#[tokio::test(start_paused = true)]
async fn release_exits_zero_when_the_broker_is_gone() {
    let dir = TempDir::new("slot-release-gone");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let clock = PausedClock::new();
    let out = bounded(release_with(&clock, &layout, "ci", &log)).await;
    assert_eq!(out, Hooked::default());
    let lines = log_lines(&log);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("slot release ci") && lines[0].contains("cannot be reached"),
        "{lines:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn release_sends_the_release_and_prints_nothing_and_leaves_the_refusal_log_empty() {
    let dir = TempDir::new("slot-release");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        let conn = broker.accept().await;
        assert_eq!(
            conn.recv().await,
            HubToBroker::SlotRelease(SlotRelease {
                name: "ci".into(),
                job: None,
            })
        );
        conn.send(BrokerToHub::SlotReleased(SlotReleased {
            name: "ci".into(),
            held: true,
        }))
        .await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(release_with(&clock, &layout, "ci", &log), side) }).await;
    assert_eq!(out, Hooked::default());
    assert!(log_lines(&log).is_empty(), "{:?}", log_lines(&log));
}

fn waiting(position: u32, of: u32, waited_s: u64, holder: &str) -> SlotWaiting {
    SlotWaiting {
        name: "ci".into(),
        position,
        of,
        waited_s,
        reason: Some("needs 4096 MB, 3584 free".into()),
        holders: vec![holder.into()],
    }
}

#[tokio::test(start_paused = true)]
async fn acquire_says_what_it_waits_for_each_time_the_broker_tells_it_and_when_it_is_granted() {
    let dir = TempDir::new("slot-waiting-lines");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        let conn = broker.accept().await;
        conn.expect_acquire("ci").await;
        conn.send(BrokerToHub::SlotWaiting(waiting(
            2,
            3,
            0,
            "job of laptop, running 4 min",
        )))
        .await;
        conn.send(BrokerToHub::SlotWaiting(waiting(
            1,
            3,
            40,
            "job of laptop, running 5 min",
        )))
        .await;
        conn.send(BrokerToHub::SlotGranted(SlotGranted {
            name: "ci".into(),
            expires_at: at(3600),
        }))
        .await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", None, &log), side) })
            .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.stdout.len(), 3, "{out:?}");
    assert!(out.stdout[0].contains("place 2 of 3"), "{out:?}");
    assert!(
        out.stdout[0].contains("held by: job of laptop, running 4 min"),
        "{out:?}"
    );
    assert!(out.stdout[0].contains("needs 4096 MB"), "{out:?}");
    assert!(out.stdout[1].contains("place 1 of 3"), "{out:?}");
    assert!(out.stdout[2].starts_with("slot granted until"), "{out:?}");
}

#[tokio::test(start_paused = true)]
async fn acquire_repeats_the_line_while_nothing_changes() {
    let dir = TempDir::new("slot-waiting-repeat");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        let conn = broker.accept().await;
        conn.expect_acquire("ci").await;
        conn.send(BrokerToHub::SlotWaiting(waiting(
            1,
            1,
            0,
            "job of laptop, running 1 min",
        )))
        .await;
        for _ in 0..21 {
            tokio::time::sleep(Duration::from_secs(HEARTBEAT_INTERVAL_S)).await;
            conn.send(BrokerToHub::Heartbeat).await;
        }
        conn.send(BrokerToHub::SlotGranted(SlotGranted {
            name: "ci".into(),
            expires_at: at(36000),
        }))
        .await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", None, &log), side) })
            .await;
    assert_eq!(out.stdout.len(), 3, "{out:?}");
    assert!(out.stdout[1].contains("waited 5m"), "{out:?}");
    assert!(out.stdout[2].starts_with("slot granted until"), "{out:?}");
}

#[tokio::test(start_paused = true)]
async fn the_exhausted_wait_names_the_slot_the_holder_and_the_wait() {
    let dir = TempDir::new("slot-waiting-exhausted");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        let conn = broker.accept().await;
        conn.expect_acquire("ci").await;
        conn.send(BrokerToHub::SlotWaiting(waiting(
            1,
            1,
            0,
            "job of laptop, running 1 min",
        )))
        .await;
        let _ = conn.recv().await;
        conn.send(BrokerToHub::SlotReleased(SlotReleased {
            name: "ci".into(),
            held: false,
        }))
        .await;
        conn
    };
    let wait = Some(Duration::from_secs(30));
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_with(&clock, &layout, "ci", wait, &log), side) })
            .await;
    assert_eq!(out.code, 1, "{out:?}");
    assert!(
        out.stderr[0].starts_with("no slot of ci within 30s"),
        "{out:?}"
    );
    assert!(
        out.stderr[0].contains("held by: job of laptop, running 1 min"),
        "{out:?}"
    );
}

const JOB: &str = "77/2/build";
const WITHDRAWN: &str = "localrunner: the job of this hook no longer exists: nobody reads its output; the request is withdrawn";
const RELEASED: &str = "localrunner: the job of this hook no longer exists: nobody reads its output; the slot is released";

#[derive(Default)]
struct Reader {
    lines: Mutex<Vec<String>>,
    closed: AtomicBool,
    noticed: AtomicBool,
}

impl JobOutput for Reader {
    fn line(&self, line: &str) -> std::io::Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.lines.lock().unwrap().push(line.into());
        Ok(())
    }

    fn reader_gone(&self) -> bool {
        self.noticed.load(Ordering::SeqCst)
    }
}

fn job_read_by(reader: &Arc<Reader>) -> HookJob {
    HookJob {
        id: Some(JOB.into()),
        output: Some(reader.clone()),
    }
}

async fn acquired_by_the_job(conn: &Conn) {
    assert_eq!(
        conn.recv().await,
        HubToBroker::SlotAcquire(SlotAcquire {
            name: "ci".into(),
            progress: true,
            job: Some(JOB.into()),
        })
    );
}

async fn released_by_the_job(conn: &Conn, held: bool) {
    assert_eq!(
        conn.recv().await,
        HubToBroker::SlotRelease(SlotRelease {
            name: "ci".into(),
            job: Some(JOB.into()),
        })
    );
    conn.send(BrokerToHub::SlotReleased(SlotReleased {
        name: "ci".into(),
        held,
    }))
    .await;
}

fn assert_job_gone(out: &Hooked, log: &Path, said: &str) {
    assert_eq!(out, &Hooked::default());
    let lines = log_lines(log);
    let last = lines.last().expect("a line of the hook log");
    assert!(
        last.ends_with(&format!("slot acquire ci: {said}")),
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|l| !l.contains("without a slot")),
        "{lines:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn acquire_whose_reader_is_gone_withdraws_and_says_that_the_job_is_gone() {
    let dir = TempDir::new("slot-reader-gone");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let reader = Arc::new(Reader::default());
    let job = job_read_by(&reader);
    let side = async {
        let conn = broker.accept().await;
        acquired_by_the_job(&conn).await;
        reader.noticed.store(true, Ordering::SeqCst);
        released_by_the_job(&conn, false).await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_as(&clock, &layout, "ci", None, &log, &job), side) })
            .await;
    assert_job_gone(&out, &log, WITHDRAWN);
    assert!(clock.now() < at(10), "it is noticed soon");
}

#[tokio::test(start_paused = true)]
async fn acquire_that_cannot_write_its_waiting_line_withdraws() {
    let dir = TempDir::new("slot-unwritable");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let reader = Arc::new(Reader::default());
    let job = job_read_by(&reader);
    let side = async {
        let conn = broker.accept().await;
        acquired_by_the_job(&conn).await;
        reader.closed.store(true, Ordering::SeqCst);
        conn.send(BrokerToHub::SlotWaiting(waiting(1, 1, 0, "job of laptop")))
            .await;
        released_by_the_job(&conn, false).await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_as(&clock, &layout, "ci", None, &log, &job), side) })
            .await;
    assert_job_gone(&out, &log, WITHDRAWN);
}

#[tokio::test(start_paused = true)]
async fn a_slot_granted_to_a_hook_whose_reader_is_gone_is_released() {
    let dir = TempDir::new("slot-granted-unread");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let reader = Arc::new(Reader::default());
    let job = job_read_by(&reader);
    let side = async {
        let conn = broker.accept().await;
        acquired_by_the_job(&conn).await;
        reader.closed.store(true, Ordering::SeqCst);
        conn.send(BrokerToHub::SlotGranted(SlotGranted {
            name: "ci".into(),
            expires_at: at(3600),
        }))
        .await;
        released_by_the_job(&conn, true).await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_as(&clock, &layout, "ci", None, &log, &job), side) })
            .await;
    assert_job_gone(&out, &log, RELEASED);
}

#[tokio::test(start_paused = true)]
async fn a_denial_to_a_hook_whose_reader_is_gone_claims_no_job_start() {
    let dir = TempDir::new("slot-denied-unread");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let reader = Arc::new(Reader::default());
    let job = job_read_by(&reader);
    let side = async {
        let conn = broker.accept().await;
        acquired_by_the_job(&conn).await;
        reader.noticed.store(true, Ordering::SeqCst);
        conn.send(BrokerToHub::SlotDenied(SlotDenied {
            name: "ci".into(),
            message: "unmanaged runner ci was removed".into(),
            released: false,
        }))
        .await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(acquire_as(&clock, &layout, "ci", None, &log, &job), side) })
            .await;
    assert_job_gone(
        &out,
        &log,
        "localrunner: the job of this hook no longer exists: nobody reads its output; no slot is held",
    );
}

#[tokio::test(start_paused = true)]
async fn release_names_the_job_that_ends() {
    let dir = TempDir::new("slot-release-job");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let clock = PausedClock::new();
    let side = async {
        let conn = broker.accept().await;
        released_by_the_job(&conn, true).await;
        conn
    };
    let (out, _conn) =
        bounded(async { tokio::join!(release_as(&clock, &layout, "ci", &log, Some(JOB)), side) })
            .await;
    assert_eq!(out, Hooked::default());
}

#[test]
fn the_identity_of_a_job_is_its_run_its_attempt_and_its_name() {
    let of = |vars: &[(&str, &str)]| {
        job_identity(|name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        })
    };
    let run = ("GITHUB_RUN_ID", "77");
    let attempt = ("GITHUB_RUN_ATTEMPT", "2");
    let name = ("GITHUB_JOB", "build");
    assert_eq!(of(&[run, attempt, name]).as_deref(), Some(JOB));
    assert_eq!(of(&[]), None);
    assert_eq!(of(&[run, attempt]), None);
    assert_eq!(of(&[run, attempt, ("GITHUB_JOB", "")]), None);
}

async fn close_reader(
    reader: std::io::PipeReader,
    mut writer: std::io::PipeWriter,
) -> std::io::PipeWriter {
    use std::io::Write;
    let (closed, last_reader_closed) = tokio::sync::oneshot::channel();
    drop(reader);
    std::thread::spawn(move || {
        while writer.write_all(&[0; 4096]).is_ok() {}
        let _ = closed.send(writer);
    });
    bounded(last_reader_closed).await.unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn only_a_pipe_without_a_reader_has_a_gone_reader() {
    use lr_cli::commands::slot_cmd::pipe_reader_gone;
    use std::os::fd::AsFd;
    let (reader, writer) = std::io::pipe().unwrap();
    assert!(!pipe_reader_gone(writer.as_fd()));
    let writer = close_reader(reader, writer).await;
    assert!(pipe_reader_gone(writer.as_fd()));
    let null = std::fs::File::options()
        .write(true)
        .open("/dev/null")
        .unwrap();
    assert!(!pipe_reader_gone(null.as_fd()));
}

fn hook_process(
    layout: &Layout,
    log: &Path,
    stdout: impl Into<std::process::Stdio>,
) -> tokio::process::Child {
    tokio::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .arg("--state-dir")
        .arg(&layout.root)
        .arg("--config-dir")
        .arg(&layout.config)
        .args(["slot", "acquire", "ci", "--log"])
        .arg(log)
        .env("GITHUB_RUN_ID", "77")
        .env("GITHUB_RUN_ATTEMPT", "2")
        .env("GITHUB_JOB", "build")
        .stdin(std::process::Stdio::null())
        .stdout(stdout)
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("the binary runs")
}

#[tokio::test]
async fn a_hook_process_whose_output_pipe_is_closed_withdraws_its_request() {
    let dir = TempDir::new("slot-closed-pipe");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let mut hook = hook_process(&layout, &log, std::process::Stdio::piped());
    let conn = bounded(broker.accept()).await;
    bounded(acquired_by_the_job(&conn)).await;
    drop(hook.stdout.take());
    if !cfg!(unix) {
        conn.send(BrokerToHub::SlotWaiting(waiting(1, 1, 0, "job of laptop")))
            .await;
    }
    bounded(released_by_the_job(&conn, false)).await;
    let ended = bounded(hook.wait_with_output()).await.unwrap();
    assert!(ended.status.success(), "{ended:?}");
    assert_job_gone(&Hooked::default(), &log, WITHDRAWN);
}

#[tokio::test]
async fn a_hook_process_granted_after_its_output_pipe_closed_releases_the_slot() {
    let dir = TempDir::new("slot-closed-grant");
    let layout = layout(&dir);
    let log = log_of(&dir);
    let broker = Broker::listen(&layout).await;
    let (reader, writer) = std::io::pipe().unwrap();
    let hook = hook_process(&layout, &log, writer.try_clone().unwrap());
    let conn = bounded(broker.accept()).await;
    bounded(acquired_by_the_job(&conn)).await;
    let _writer = close_reader(reader, writer).await;
    conn.send(BrokerToHub::SlotGranted(SlotGranted {
        name: "ci".into(),
        expires_at: at(3600),
    }))
    .await;
    bounded(released_by_the_job(&conn, true)).await;
    let ended = bounded(hook.wait_with_output()).await.unwrap();
    assert!(ended.status.success(), "{ended:?}");
    let lines = log_lines(&log);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("the job of this hook no longer exists")),
        "{lines:?}"
    );
}
