use crate::common::loopback::layout;
use crate::common::TempDir;
use lr_abstractions::fakes::ManualClock;
use lr_abstractions::{Frame, Listener, Transport};
use lr_cli::actions_runner::freezer::{Event, Freezer};
use lr_cli::actions_runner::record::{self, Frozen};
use lr_cli::actions_runner::watch::{watch, Ended, ANSWER_WAIT, IDLE_RESCAN, RESCAN};
use lr_cli::actions_runner::{diag, runs_in, ProcessTable, LISTENER, WORKER};
use lr_cli::broker_local;
use lr_cli::commands::timefmt::format_time;
use lr_cli::os_service::Os;
use lr_core::Timestamp;
use lr_exec::{ControlError, RunState, RunningProcess};
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{
    BrokerToHub, HubToBroker, PausedRunner, PausedRunners, UnmanagedKind, Welcome,
    HEARTBEAT_INTERVAL_S, MISSED_HEARTBEATS_OFFLINE, PROTOCOL_VERSION,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const START: Timestamp = Timestamp(1_795_459_151_000);
const HANG: Duration = Duration::from_secs(20);
const JOB_A: &str = "2d364ce8-55e9-562e-baa0-aac169b5f99a";
const JOB_B: &str = "6f93e04b-3659-5c38-9933-6d5ea12b9f65";

fn line(at: Timestamp, source: &str, message: &str) -> String {
    format!("[{} INFO {source}] {message}\n", format_time(at))
}

fn terminal(at: Timestamp, message: &str) -> String {
    let message = format!("WRITE LINE: {}: {message}", format_time(at));
    line(at, "Terminal", &message)
}

fn began(at: Timestamp) -> String {
    line(at, "Listener", "Version: 2.339.1") + &line(at, "Listener", "Commit: 2c08e0f2")
}

pub(crate) fn idle(at: Timestamp) -> String {
    began(at)
        + &line(at, "BrokerMessageListener", "Session created.")
        + &terminal(at, "Listening for Jobs")
}

fn acknowledged(at: Timestamp, id: &str) -> String {
    let message = format!("Acknowledging runner request '{id}'.");
    line(at, "BrokerMessageListener", &message)
}

fn received(at: Timestamp, job: &str) -> String {
    let message = format!("Job request 0 for plan 19cd8294-5254-4ad9 job {job} received.");
    line(at, "JobDispatcher", &message)
}

fn running(at: Timestamp) -> String {
    terminal(at, "Running job: probe")
}

fn finished(at: Timestamp, job: &str) -> String {
    let message = format!("finish job request for job {job} with result: Succeeded");
    line(at, "JobDispatcher", &message)
        + &terminal(at, "Job probe completed with result: Succeeded")
}

pub(crate) fn at(secs: u64) -> Timestamp {
    START.plus_secs(secs)
}

#[test]
fn the_log_of_a_listener_tells_since_when_it_works_on_a_request() {
    let taken = acknowledged(at(10), JOB_A) + &received(at(12), JOB_A) + &running(at(12));
    let skipped = line(
        at(11),
        "Runner",
        "Skipping message Job. Job message already acquired 'x'. job assignment is invalid",
    );
    let not_renewed = line(
        at(13),
        "JobDispatcher",
        &format!("Unable to renew job request for job {JOB_A} for the first time, stop dispatching job to worker."),
    );
    let processed = line(
        at(22),
        "JobDispatcher",
        &format!("Job request {JOB_A} processed succeed."),
    );
    let cases = [
        ("idle", String::new(), None),
        ("acknowledged", acknowledged(at(10), JOB_A), Some(at(10))),
        ("taken", taken.clone(), Some(at(10))),
        ("finished", taken.clone() + &finished(at(20), JOB_A), None),
        (
            "another runner got it",
            acknowledged(at(10), JOB_A) + &skipped,
            None,
        ),
        (
            "delivered again under another id",
            acknowledged(at(10), "b71218f4")
                + &received(at(12), JOB_A)
                + &running(at(12))
                + &finished(at(20), JOB_A),
            None,
        ),
        (
            "the next request came before the end of the last job",
            taken.clone() + &acknowledged(at(19), JOB_B) + &finished(at(20), JOB_A),
            Some(at(19)),
        ),
        ("the job was gone", taken.clone() + &not_renewed, None),
        (
            "a late line about the last job",
            taken.clone()
                + &not_renewed
                + &acknowledged(at(20), JOB_B)
                + &received(at(21), JOB_B)
                + &processed,
            Some(at(20)),
        ),
        (
            "no acknowledgement in this flow",
            received(at(12), JOB_A),
            Some(at(12)),
        ),
    ];
    for (what, tail, open) in cases {
        assert_eq!(diag::parse(&(idle(at(0)) + &tail)), Ok(open), "{what}");
    }
}

#[test]
fn a_log_that_is_not_understood_is_an_error() {
    for (what, text) in [
        ("empty", String::new()),
        ("not listening yet", began(at(0))),
        ("a job without a request", idle(at(0)) + &running(at(5))),
        ("other words", "2026-12-29 listener ready\n".to_string()),
        (
            "a request in another line format",
            idle(at(0)) + "2026-12-29 06:54:51 info: Acknowledging runner request 'x'.\n",
        ),
        (
            "a job in another line format",
            idle(at(0)) + &format!("06:54:51 Job request 0 for plan p job {JOB_A} received.\n"),
        ),
        (
            "other words about a request",
            idle(at(0))
                + &line(
                    at(5),
                    "BrokerMessageListener",
                    "Acknowledging the request x.",
                ),
        ),
        (
            "other words about a job",
            idle(at(0)) + &line(at(5), "JobDispatcher", "Job request x was accepted."),
        ),
        (
            "a line cut short",
            idle(at(0)) + "[2026-12-29 06:54:51Z INFO BrokerMessageListener] Ackn",
        ),
    ] {
        assert!(diag::parse(&text).is_err(), "{what}");
    }
}

#[test]
fn the_newest_log_counts_and_a_log_that_goes_on_is_read_from_its_beginning() {
    let dir = TempDir::new("diag");
    assert!(diag::open_request(dir.path()).is_err(), "no log at all");
    let put = |name: &str, text: &str| {
        let diag = dir.path().join("_diag");
        std::fs::create_dir_all(&diag).unwrap();
        std::fs::write(diag.join(name), text).unwrap();
    };
    put("Worker_20261229-090000-utc.log", "");
    put(
        "Runner_20261229-070000-utc.log",
        &(idle(at(0)) + &acknowledged(at(5), JOB_A)),
    );
    assert_eq!(diag::open_request(dir.path()), Ok(Some(at(5))));
    let goes_on = line(at(6), "BrokerMessageListener", "Received job status event.");
    put("Runner_20261229-080000-utc.log", &goes_on);
    assert_eq!(diag::open_request(dir.path()), Ok(Some(at(5))));
    put("Runner_20261229-081000-utc.log", &idle(at(9)));
    assert_eq!(diag::open_request(dir.path()), Ok(None));
}

fn program(dir: &Path, bin: &str, name: &str) -> PathBuf {
    let file = match cfg!(windows) {
        true => format!("{name}.exe"),
        false => name.to_string(),
    };
    dir.join(bin).join(file)
}

#[test]
fn a_program_belongs_to_the_runner_whose_bin_it_is_in() {
    let os = Os::current();
    let temp = TempDir::new("runner");
    let dir = temp.path();
    let ours = |exe: &Path| runs_in(os, dir, exe, LISTENER);
    assert!(ours(&program(dir, "bin", LISTENER)));
    assert!(ours(&program(dir, "bin.2.339.1", LISTENER)));
    assert!(!ours(&program(dir, "bin", WORKER)));
    assert!(!ours(&program(dir, "binaries", LISTENER)));
    assert!(!ours(&program(&dir.join("sub"), "bin", LISTENER)));
    assert!(!ours(&program(&dir.with_extension("2"), "bin", LISTENER)));
    let resolved = dir.canonicalize().unwrap();
    assert!(ours(&program(&resolved, "bin", LISTENER)));
}

#[derive(Clone)]
struct Fake {
    pid: u32,
    exe: PathBuf,
    state: RunState,
}

type Hook = Box<dyn FnMut(&mut Vec<Fake>) + Send>;

#[derive(Default)]
pub(crate) struct Table {
    processes: Mutex<Vec<Fake>>,
    on_suspend: Mutex<Option<Hook>>,
    pub(crate) refuse_resume: Mutex<bool>,
    refuse_suspend: Mutex<bool>,
    unsure_suspend: Mutex<bool>,
    unknown: Mutex<bool>,
    calls: Mutex<Vec<String>>,
}

impl Table {
    fn add(&self, pid: u32, exe: PathBuf) {
        self.processes.lock().unwrap().push(Fake {
            pid,
            exe,
            state: RunState::Running,
        });
    }

    fn end(&self, pid: u32) {
        self.processes.lock().unwrap().retain(|p| p.pid != pid);
    }

    pub(crate) fn state_of(&self, pid: u32) -> RunState {
        self.state(pid, start_of(pid))
    }

    pub(crate) fn set(&self, pid: u32, state: RunState) {
        let mut all = self.processes.lock().unwrap();
        all.iter_mut().find(|p| p.pid == pid).unwrap().state = state;
    }

    fn when_suspended(&self, f: impl FnMut(&mut Vec<Fake>) + Send + 'static) {
        *self.on_suspend.lock().unwrap() = Some(Box::new(f));
    }

    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut self.calls.lock().unwrap())
    }

    fn change(&self, what: &str, pid: u32, start: u64, to: RunState) -> Result<(), ControlError> {
        self.calls.lock().unwrap().push(format!("{what} {pid}"));
        let mut all = self.processes.lock().unwrap();
        match all
            .iter_mut()
            .find(|p| (p.pid, start_of(p.pid)) == (pid, start))
        {
            Some(p) if p.state != RunState::Gone => p.state = to,
            _ => return Err(ControlError::Gone),
        }
        Ok(())
    }
}

pub(crate) fn start_of(pid: u32) -> u64 {
    u64::from(pid) * 1000
}

impl ProcessTable for Table {
    fn processes(&self) -> Vec<RunningProcess> {
        let all = self.processes.lock().unwrap();
        all.iter()
            .filter(|p| p.state != RunState::Gone)
            .map(|p| RunningProcess {
                pid: p.pid,
                start: start_of(p.pid),
                exe: p.exe.clone(),
            })
            .collect()
    }

    fn state(&self, pid: u32, start: u64) -> RunState {
        if *self.unknown.lock().unwrap() {
            return RunState::Unknown;
        }
        let all = self.processes.lock().unwrap();
        all.iter()
            .find(|p| (p.pid, start_of(p.pid)) == (pid, start))
            .map_or(RunState::Gone, |p| p.state)
    }

    fn suspend(&self, pid: u32, start: u64) -> Result<(), ControlError> {
        if let Some(hook) = self.on_suspend.lock().unwrap().as_mut() {
            hook(&mut self.processes.lock().unwrap());
        }
        if *self.refuse_suspend.lock().unwrap() {
            return Err(ControlError::Failed("access denied".into()));
        }
        self.change("suspend", pid, start, RunState::Suspended)?;
        match *self.unsure_suspend.lock().unwrap() {
            true => Err(ControlError::MaybeSuspended("no state to read".into())),
            false => Ok(()),
        }
    }

    fn resume(&self, pid: u32, start: u64) -> Result<(), ControlError> {
        if *self.refuse_resume.lock().unwrap() {
            return Err(ControlError::Failed("access denied".into()));
        }
        self.change("resume", pid, start, RunState::Running)
    }

    fn kill(&self, pid: u32, start: u64) -> Result<(), ControlError> {
        self.change("kill", pid, start, RunState::Gone)
    }
}

pub(crate) struct Machine {
    pub(crate) dir: TempDir,
    pub(crate) table: Arc<Table>,
    pub(crate) clock: ManualClock,
}

impl Machine {
    pub(crate) fn new() -> Machine {
        Machine {
            dir: TempDir::new("freeze"),
            table: Arc::new(Table::default()),
            clock: ManualClock::new(START),
        }
    }

    pub(crate) fn runner_dir(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn log_file(&self, name: &str) -> PathBuf {
        let diag = self.runner_dir(name).join("_diag");
        diag.join("Runner_20261229-070000-utc.log")
    }

    fn log(&self, name: &str, text: &str) {
        let path = self.log_file(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// An idle runner `name` whose listener has the pid `pid`.
    pub(crate) fn runner(&self, name: &str, pid: u32) -> PausedRunner {
        self.log(name, &idle(at(0)));
        let dir = self.runner_dir(name);
        self.table.add(pid, program(&dir, "bin", LISTENER));
        PausedRunner {
            name: name.into(),
            kind: UnmanagedKind::Actions,
            dir: dir.display().to_string(),
        }
    }

    pub(crate) fn record(&self) -> PathBuf {
        self.dir.path().join("state").join("frozen.json")
    }

    fn start(&self) -> (Freezer, Vec<Event>) {
        Freezer::start(
            self.table.clone(),
            Arc::new(self.clock.clone()),
            self.record(),
        )
    }

    fn freezer(&self) -> Freezer {
        let (freezer, events) = self.start();
        assert_eq!(events, []);
        freezer
    }

    pub(crate) fn left_frozen(&self, name: &str, pid: u32) {
        self.table.set(pid, RunState::Suspended);
        let frozen = Frozen {
            runner: name.into(),
            dir: self.runner_dir(name),
            pid,
            start: start_of(pid),
            since: START,
        };
        let mut all = record::read(&self.record()).unwrap();
        all.push(frozen);
        record::write(&self.record(), &all).unwrap();
    }

    pub(crate) fn recorded(&self) -> Vec<u32> {
        let all = record::read(&self.record()).unwrap();
        all.iter().map(|f| f.pid).collect()
    }
}

pub(crate) fn frozen(runner: &str, pid: u32) -> Event {
    Event::Frozen {
        runner: runner.into(),
        pid,
    }
}

pub(crate) fn resumed(events: &[Event]) -> Vec<u32> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Resumed { pid, .. } => Some(*pid),
            _ => None,
        })
        .collect()
}

fn skipped(events: &[Event]) -> Vec<u32> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Skipped { pid, .. } => Some(*pid),
            _ => None,
        })
        .collect()
}

#[test]
fn an_idle_listener_is_recorded_frozen_and_let_go_with_the_pause() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    m.runner("b", 12);
    let record = m.record();
    m.table.when_suspended(move |_| {
        let known = record::read(&record).unwrap();
        assert_eq!(known.len(), 1, "the record is written before the stop");
        assert_eq!((known[0].pid, known[0].start), (11, start_of(11)));
    });
    let mut f = m.freezer();
    assert_eq!(f.apply(std::slice::from_ref(&a)), [frozen("a", 11)]);
    assert_eq!(m.table.state_of(11), RunState::Suspended);
    assert_eq!(m.table.state_of(12), RunState::Running);
    assert_eq!(m.table.calls(), ["suspend 11"]);
    assert_eq!(f.apply(&[a]), [], "it is frozen once");
    assert_eq!(m.table.calls(), Vec::<String>::new());
    assert_eq!(resumed(&f.apply(&[])), [11]);
    assert_eq!(m.table.state_of(11), RunState::Running);
    assert!(f.held().is_empty() && !m.record().exists());
}

#[test]
fn a_runner_of_another_kind_is_left_alone() {
    let m = Machine::new();
    let mut a = m.runner("a", 11);
    a.kind = UnmanagedKind::Unknown;
    assert_eq!(m.freezer().apply(&[a]), []);
    assert_eq!(m.table.calls(), Vec::<String>::new());
}

#[test]
fn a_runner_with_a_job_or_a_log_that_is_not_understood_is_not_stopped_at_all() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    m.table
        .add(21, program(&m.runner_dir("a"), "bin.2.340.0", WORKER));
    let b = m.runner("b", 12);
    m.log("b", &(idle(at(0)) + &acknowledged(at(1), JOB_A)));
    let c = m.runner("c", 13);
    m.log("c", "a new format\n");
    let d = m.runner("d", 14);
    std::fs::remove_file(m.log_file("d")).unwrap();
    let all = [a, b, c, d];
    let mut f = m.freezer();
    assert_eq!(skipped(&f.apply(&all)), [11, 12, 13, 14]);
    assert_eq!(m.table.calls(), Vec::<String>::new());
    assert_eq!(f.apply(&all), [], "the same reason is told once");
}

#[test]
fn a_listener_that_got_a_job_as_it_was_stopped_runs_again_at_once() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let worker = program(&m.runner_dir("a"), "bin", WORKER);
    m.table.when_suspended(move |all| {
        all.push(Fake {
            pid: 21,
            exe: worker.clone(),
            state: RunState::Running,
        })
    });
    let mut f = m.freezer();
    assert_eq!(resumed(&f.apply(&[a])), [11]);
    assert_eq!(m.table.calls(), ["suspend 11", "resume 11"]);
    assert!(f.held().is_empty() && !m.record().exists());

    let b = m.runner("b", 12);
    let (path, text) = (m.log_file("b"), idle(at(0)) + &acknowledged(at(1), JOB_A));
    m.table
        .when_suspended(move |_| std::fs::write(&path, &text).unwrap());
    assert_eq!(resumed(&f.apply(&[b])), [12]);
    assert_eq!(m.table.calls(), ["suspend 12", "resume 12"]);
    assert_eq!(m.table.state_of(12), RunState::Running);
}

#[test]
fn a_listener_that_cannot_be_recorded_is_not_stopped() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let mut f = m.freezer();
    std::fs::write(m.dir.path().join("state"), "a file in the way").unwrap();
    assert_eq!(skipped(&f.apply(&[a])), [11]);
    assert_eq!(m.table.calls(), Vec::<String>::new());
}

#[test]
fn a_new_listener_is_frozen_too_and_one_that_ended_is_forgotten() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let mut f = m.freezer();
    f.apply(std::slice::from_ref(&a));
    m.table.end(11);
    m.table
        .add(15, program(&m.runner_dir("a"), "bin.2.340.0", LISTENER));
    assert_eq!(f.apply(&[a]), [frozen("a", 15)]);
    assert_eq!(m.recorded(), [15]);
}

#[test]
fn a_frozen_listener_whose_worker_runs_is_let_go() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let mut f = m.freezer();
    f.apply(std::slice::from_ref(&a));
    m.table.add(21, program(&m.runner_dir("a"), "bin", WORKER));
    assert_eq!(resumed(&f.apply(&[a])), [11]);
}

#[test]
fn a_listener_that_does_not_resume_stays_recorded_and_is_tried_again() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let mut f = m.freezer();
    f.apply(&[a]);
    *m.table.refuse_resume.lock().unwrap() = true;
    assert!(matches!(f.apply(&[])[..], [Event::Failed { pid: 11, .. }]));
    assert_eq!(f.apply(&[]), [], "the same failure is told once");
    assert_eq!(m.recorded(), [11]);
    *m.table.refuse_resume.lock().unwrap() = false;
    assert_eq!(resumed(&f.apply(&[])), [11]);
    assert!(!m.record().exists());
}

#[test]
fn a_listener_that_may_have_stopped_and_is_not_let_go_stays_recorded() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    *m.table.unsure_suspend.lock().unwrap() = true;
    *m.table.unknown.lock().unwrap() = true;
    *m.table.refuse_resume.lock().unwrap() = true;
    let mut f = m.freezer();
    let events = f.apply(&[a]);
    assert!(
        matches!(events[..], [Event::Failed { pid: 11, .. }]),
        "{events:?}"
    );
    assert_eq!(m.recorded(), [11]);
    *m.table.unknown.lock().unwrap() = false;
    *m.table.refuse_resume.lock().unwrap() = false;
    assert_eq!(resumed(&f.apply(&[])), [11]);
    assert_eq!(m.table.state_of(11), RunState::Running);
    assert!(!m.record().exists());
}

#[test]
fn a_dropped_freezer_leaves_nothing_frozen() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let mut f = m.freezer();
    f.apply(&[a]);
    drop(f);
    assert_eq!(m.table.state_of(11), RunState::Running);
    assert!(!m.record().exists());
}

#[test]
fn a_start_lets_go_what_an_earlier_process_left_frozen() {
    let m = Machine::new();
    m.runner("a", 11);
    m.runner("b", 12);
    m.runner("c", 13);
    for (name, pid) in [("a", 11), ("b", 12), ("c", 13)] {
        m.left_frozen(name, pid);
    }
    m.table.set(12, RunState::Running);
    m.table.end(13);
    let (f, events) = m.start();
    assert_eq!(resumed(&events), [11]);
    assert_eq!(m.table.calls(), ["resume 11"]);
    assert!(f.held().is_empty() && !m.record().exists());
}

#[test]
fn a_listener_left_frozen_on_a_request_for_nine_minutes_is_killed_and_never_resumed() {
    for (age, calls) in [(539, "resume 11"), (540, "kill 11")] {
        let m = Machine::new();
        m.runner("a", 11);
        let taken = acknowledged(at(1), JOB_A) + &received(at(3), JOB_A);
        m.log("a", &(idle(at(0)) + &taken));
        m.left_frozen("a", 11);
        m.clock.advance(Duration::from_secs(age));
        let (_f, events) = m.start();
        assert_eq!(m.table.calls(), [calls], "{events:?}");
        assert!(!m.record().exists());
    }
}

fn start_after(m: &Machine, secs: u64) -> Vec<String> {
    m.left_frozen("a", 11);
    m.clock.advance(Duration::from_secs(secs));
    let (_f, events) = m.start();
    assert!(!m.record().exists(), "{events:?}");
    m.table.calls()
}

#[test]
fn a_listener_frozen_briefly_on_a_long_job_is_let_go() {
    let m = Machine::new();
    m.runner("a", 11);
    let taken = acknowledged(at(1), JOB_A) + &received(at(3), JOB_A) + &running(at(3));
    m.log("a", &(idle(at(0)) + &taken));
    m.clock.advance(Duration::from_secs(3600));
    m.table.set(11, RunState::Suspended);
    let frozen = Frozen {
        runner: "a".into(),
        dir: m.runner_dir("a"),
        pid: 11,
        start: start_of(11),
        since: at(3590),
    };
    record::write(&m.record(), &[frozen]).unwrap();
    let (_f, events) = m.start();
    assert_eq!(m.table.calls(), ["resume 11"], "{events:?}");
}

#[test]
fn a_listener_left_frozen_for_nine_minutes_is_let_go_only_when_its_log_says_that_it_is_idle() {
    for (what, log, calls) in [
        ("idle", Some(idle(at(0))), "resume 11"),
        ("not understood", Some("a new format\n".into()), "kill 11"),
        ("no log", None, "kill 11"),
    ] {
        for (age, calls) in [(539, "resume 11"), (540, calls)] {
            let m = Machine::new();
            m.runner("a", 11);
            match &log {
                Some(text) => m.log("a", text),
                None => std::fs::remove_file(m.log_file("a")).unwrap(),
            }
            assert_eq!(start_after(&m, age), [calls], "{what} after {age} s");
        }
    }
}

#[test]
fn a_listener_whose_state_is_unknown_for_nine_minutes_is_killed() {
    for (age, calls) in [(539, "resume 11"), (540, "kill 11")] {
        let m = Machine::new();
        m.runner("a", 11);
        *m.table.unknown.lock().unwrap() = true;
        assert_eq!(start_after(&m, age), [calls]);
    }
}

#[test]
fn listeners_are_frozen_one_per_step_so_a_newer_set_waits_for_one_only() {
    let m = Machine::new();
    let all = [m.runner("a", 11), m.runner("b", 12)];
    let mut f = m.freezer();
    let mut seen = Default::default();
    assert_eq!(f.step(&all, &mut seen), Some(vec![frozen("a", 11)]));
    assert_eq!(m.table.state_of(12), RunState::Running);
    let mut newer = Default::default();
    assert_eq!(resumed(&f.step(&[], &mut newer).unwrap()), [11]);
    assert_eq!(f.step(&[], &mut newer), None);
    assert_eq!(m.table.state_of(12), RunState::Running);
}

#[test]
fn an_unreadable_record_keeps_the_freezer_from_freezing() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let record = m.record();
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&record, "{").unwrap();
    let (mut f, events) = m.start();
    assert!(matches!(events[..], [Event::Record(_)]));
    assert!(matches!(
        f.apply(std::slice::from_ref(&a))[..],
        [Event::Record(_)]
    ));
    assert_eq!(m.table.calls(), Vec::<String>::new());
    std::fs::remove_file(&record).unwrap();
    assert_eq!(f.apply(&[a]), [frozen("a", 11)]);
}

pub(crate) struct Broker {
    pub(crate) listener: IpcListener,
}

pub(crate) struct Conn(pub(crate) Box<dyn Transport>);

impl Conn {
    pub(crate) async fn recv(&self) -> HubToBroker {
        let frame = self.0.recv().await.expect("a frame of the helper");
        lr_proto::decode(frame.as_bytes()).expect("a hub message")
    }

    pub(crate) async fn send(&self, msg: BrokerToHub) {
        self.0.send(Frame::json(&msg).unwrap()).await.unwrap();
    }

    pub(crate) async fn paused(&self, runners: &[PausedRunner]) {
        self.told(runners, &[]).await;
    }

    pub(crate) async fn told(&self, runners: &[PausedRunner], freezable: &[PausedRunner]) {
        self.send(BrokerToHub::Paused(PausedRunners {
            runners: runners.to_vec(),
            freezable: freezable.to_vec(),
        }))
        .await;
    }

    pub(crate) async fn freezing(&self) -> Vec<(String, bool)> {
        match self.recv().await {
            HubToBroker::Freezing(f) => f.runners.into_iter().map(|r| (r.name, r.frozen)).collect(),
            other => panic!("expected freezing, got {other:?}"),
        }
    }
}

impl Broker {
    pub(crate) async fn accept(&self) -> Conn {
        let conn = Conn(self.listener.accept().await.expect("a connection"));
        assert!(matches!(conn.recv().await, HubToBroker::Hello(h) if h.slot_only));
        conn.send(BrokerToHub::Welcome(Welcome {
            version: PROTOCOL_VERSION,
            zone: None,
            heartbeat_s: HEARTBEAT_INTERVAL_S,
            broker_lost_kill_s: None,
            broker_version: None,
            exclusive_dir: false,
            variant_programs: false,
        }))
        .await;
        assert_eq!(conn.recv().await, HubToBroker::WatchPaused);
        conn
    }
}

struct Watched {
    conn: Conn,
    events: mpsc::UnboundedReceiver<Event>,
    stop: oneshot::Sender<()>,
}

impl Watched {
    async fn event(&mut self) -> Event {
        self.events.recv().await.expect("an event of the freezer")
    }
}

async fn watched<Fut: std::future::Future<Output = Watched>>(
    m: &Machine,
    script: impl FnOnce(Watched) -> Fut,
) -> (Ended, Vec<Event>) {
    let layout = layout(&m.dir);
    layout.prepare_ipc().unwrap();
    let listener = IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
        .await
        .expect("broker IPC");
    let broker = Broker { listener };
    let (tell, events) = mpsc::unbounded_channel();
    let (stop, stopped) = oneshot::channel::<()>();
    let clock = m.clock.clone();
    let mut freezer = m.freezer();
    let helper = async {
        let mut link = broker_local::open(&layout)
            .await
            .expect("the broker answers");
        let mut report = |e: Event| {
            let _ = tell.send(e);
        };
        let stop = async {
            if stopped.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        let ended = watch(&clock, &mut link, &mut freezer, &mut report, stop).await;
        assert!(freezer.held().is_empty());
        ended
    };
    let side = async {
        let conn = broker.accept().await;
        script(Watched { conn, events, stop }).await
    };
    let both = async { tokio::join!(helper, side) };
    let (ended, mut rest) = tokio::time::timeout(HANG, both)
        .await
        .expect("the helper and the fake broker finish");
    let mut left = Vec::new();
    while let Ok(e) = rest.events.try_recv() {
        left.push(e);
    }
    (ended, left)
}

#[tokio::test]
async fn the_set_of_the_broker_freezes_and_its_end_lets_go() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let (ended, left) = watched(&m, |mut w| async move {
        w.conn.paused(&[]).await;
        w.conn.paused(&[a]).await;
        assert_eq!(w.event().await, frozen("a", 11));
        w.conn.paused(&[]).await;
        assert_eq!(resumed(&[w.event().await]), [11]);
        let (stop, _) = oneshot::channel();
        let _ = std::mem::replace(&mut w.stop, stop).send(());
        w
    })
    .await;
    assert_eq!((ended, left), (Ended::Stopped, vec![]));
}

#[tokio::test]
async fn a_lost_broker_leaves_nothing_frozen() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let (ended, left) = watched(&m, |mut w| async move {
        w.conn.paused(&[a]).await;
        assert_eq!(w.event().await, frozen("a", 11));
        w.conn.0.close().await;
        w
    })
    .await;
    assert!(matches!(ended, Ended::Lost(_)), "{ended:?}");
    assert_eq!(resumed(&left), [11]);
    assert_eq!(m.table.state_of(11), RunState::Running);
}

#[tokio::test]
async fn a_stop_leaves_nothing_frozen() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let (ended, left) = watched(&m, |mut w| async move {
        w.conn.paused(&[a]).await;
        assert_eq!(w.event().await, frozen("a", 11));
        let (stop, _) = oneshot::channel();
        let _ = std::mem::replace(&mut w.stop, stop).send(());
        w
    })
    .await;
    assert_eq!(ended, Ended::Stopped);
    assert_eq!(resumed(&left), [11]);
}

#[tokio::test]
async fn a_silent_broker_leaves_nothing_frozen() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let clock = m.clock.clone();
    let (ended, left) = watched(&m, |mut w| async move {
        w.conn.paused(&[a]).await;
        assert_eq!(w.event().await, frozen("a", 11));
        clock.wait_for_sleepers(3).await;
        let silence = HEARTBEAT_INTERVAL_S * u64::from(MISSED_HEARTBEATS_OFFLINE);
        clock.advance(Duration::from_secs(silence));
        assert_eq!(resumed(&[w.event().await]), [11]);
        w
    })
    .await;
    assert!(
        matches!(&ended, Ended::Lost(why) if why.contains("silent")),
        "{ended:?}"
    );
    assert_eq!(left, []);
}

#[tokio::test]
async fn the_processes_are_looked_at_again_while_a_runner_is_paused() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let (clock, table) = (m.clock.clone(), m.table.clone());
    let restarted = program(&m.runner_dir("a"), "bin.2.340.0", LISTENER);
    let (_, left) = watched(&m, |mut w| async move {
        w.conn.paused(&[a]).await;
        assert_eq!(w.event().await, frozen("a", 11));
        table.end(11);
        table.add(15, restarted);
        clock.wait_for_sleepers(3).await;
        clock.advance(RESCAN);
        assert_eq!(w.event().await, frozen("a", 15));
        w.conn.0.close().await;
        w
    })
    .await;
    assert_eq!(resumed(&left), [15]);
}

#[tokio::test]
async fn an_older_broker_that_does_not_answer_is_named_as_such() {
    let m = Machine::new();
    let clock = m.clock.clone();
    let (ended, left) = watched(&m, |w| async move {
        clock.wait_for_sleepers(3).await;
        clock.advance(ANSWER_WAIT);
        w
    })
    .await;
    assert_eq!((ended, left), (Ended::Unsupported, vec![]));
}

fn covered(list: &[(&str, bool)]) -> Vec<(String, bool)> {
    list.iter().map(|(n, f)| (n.to_string(), *f)).collect()
}

#[tokio::test]
async fn the_broker_is_told_which_listeners_can_be_frozen_and_which_are() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let stopped = PausedRunner {
        name: "b".into(),
        kind: UnmanagedKind::Actions,
        dir: m.runner_dir("b").display().to_string(),
    };
    let (ended, _) = watched(&m, |mut w| async move {
        let all = [a.clone(), stopped];
        w.conn.told(&[], &all).await;
        assert_eq!(w.conn.freezing().await, covered(&[("a", false)]));
        w.conn.told(&[a], &all).await;
        assert_eq!(w.conn.freezing().await, covered(&[("a", true)]));
        let (stop, _) = oneshot::channel();
        let _ = std::mem::replace(&mut w.stop, stop).send(());
        assert_eq!(
            w.conn.freezing().await,
            covered(&[("a", false)]),
            "the last word before a stop is that nothing is frozen"
        );
        w
    })
    .await;
    assert_eq!(ended, Ended::Stopped);
}

#[tokio::test]
async fn a_listener_that_starts_while_nobody_is_paused_is_told_within_a_minute() {
    let m = Machine::new();
    let a = m.runner("a", 11);
    let (clock, table) = (m.clock.clone(), m.table.clone());
    let exe = program(&m.runner_dir("a"), "bin", LISTENER);
    table.end(11);
    let beat = Duration::from_secs(HEARTBEAT_INTERVAL_S);
    watched(&m, |w| async move {
        w.conn.told(&[], &[a]).await;
        assert_eq!(w.conn.freezing().await, covered(&[]));
        table.add(12, exe);
        let mut waited = Duration::ZERO;
        loop {
            w.conn.send(BrokerToHub::Heartbeat).await;
            clock.wait_for_sleepers(3).await;
            clock.advance(beat);
            waited += beat;
            match w.conn.recv().await {
                HubToBroker::Heartbeat => assert!(waited <= IDLE_RESCAN + beat, "never told"),
                HubToBroker::Freezing(f) => {
                    assert_eq!(f.runners[0].name, "a");
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        w.conn.0.close().await;
        w
    })
    .await;
}

#[test]
fn a_listener_that_may_not_be_suspended_is_not_one_that_can_be_frozen() {
    let m = Machine::new();
    let all = [m.runner("a", 11)];
    let mut f = m.freezer();
    let names = |f: &Freezer| -> Vec<(String, bool)> {
        let found = f.coverage(&all);
        found.into_iter().map(|r| (r.name, r.frozen)).collect()
    };
    assert_eq!(names(&f), covered(&[("a", false)]));
    *m.table.refuse_suspend.lock().unwrap() = true;
    f.apply(&all);
    assert_eq!(names(&f), covered(&[]));
    *m.table.refuse_suspend.lock().unwrap() = false;
    f.apply(&all);
    assert_eq!(names(&f), covered(&[("a", true)]));
}
