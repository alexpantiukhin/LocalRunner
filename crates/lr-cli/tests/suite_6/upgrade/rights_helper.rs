use super::*;
use async_trait::async_trait;
use clap::{CommandFactory, Parser};
use lr_abstractions::fakes::ManualClock;
use lr_cli::commands::rights_helper::{
    serve, sha256_of, start, CopiesStep, HelperArgs, Message, Phase, Pinned, Signals, Steps, Work,
    LOOK_EVERY,
};
use lr_cli::commands::upgrade_copies::{Finished, Found};
use lr_cli::commands::{Cli, Command};
use lr_cli::config_edit::{ElevatedOutput, Elevator, NotElevated};
use lr_cli::render::Level;
use lr_core::Timestamp;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Gives the rights without any prompt: the helper runs on a thread of the test, and its steps are
/// only recorded.
#[derive(Default)]
pub struct FakeElevator {
    pub events: Arc<Mutex<Vec<String>>>,
    pub refuses: Option<NotElevated>,
    pub fails: Option<Phase>,
    /// The binary changes after the rights were given.
    pub changed: bool,
    /// The prompt is answered when this says so.
    pub answered: Option<Mutex<mpsc::Receiver<()>>>,
    /// The exit codes of the helpers.
    pub codes: Mutex<Vec<i32>>,
    pub steps: Mutex<Vec<Steps>>,
    /// Told when a helper has ended.
    pub ended: Option<mpsc::Sender<i32>>,
}

impl FakeElevator {
    fn event(&self, line: &str) {
        self.events.lock().unwrap().push(line.to_string());
    }

    fn step(&self, phase: Phase) -> Result<(), String> {
        self.event(&format!("with rights: {phase:?}"));
        match self.fails == Some(phase) {
            true => Err("it went wrong".into()),
            false => Ok(()),
        }
    }

    fn codes(&self) -> Vec<i32> {
        self.codes.lock().unwrap().clone()
    }
}

#[async_trait]
impl Work for FakeElevator {
    fn unchanged(&self) -> Result<(), String> {
        match self.changed {
            true => Err("another file".into()),
            false => Ok(()),
        }
    }

    async fn broker(&self) -> Result<(), String> {
        self.step(Phase::Broker)
    }

    async fn runners(&self, _names: &[String]) -> Result<(), String> {
        self.step(Phase::Runners)
    }

    async fn copies(&self, step: &CopiesStep) -> Finished {
        self.event("with rights: Copies");
        let mut done = Finished::untouched(step.found.registrations.clone());
        done.lines
            .push((Level::Info, "copies updated by the helper".into()));
        done
    }
}

fn parsed(argv: &[String]) -> HelperArgs {
    let line = std::iter::once("localrunner".to_string()).chain(argv.iter().cloned());
    match Cli::try_parse_from(line).unwrap().command {
        Command::UpgradeHelper(args) => args,
        _ => panic!("{argv:?}"),
    }
}

impl Elevator for FakeElevator {
    fn run_elevated(&self, _exe: &Path, args: &[String]) -> Result<i32, String> {
        panic!("no step asks for the rights itself: {args:?}")
    }

    fn run_elevated_to(
        &self,
        exe: &Path,
        args: &[String],
        mut output: ElevatedOutput,
    ) -> Result<i32, NotElevated> {
        self.event("prompt");
        if let Some(answered) = &self.answered {
            answered.lock().unwrap().recv().unwrap();
        }
        if let Some(why) = &self.refuses {
            return Err(why.clone());
        }
        let args = parsed(args);
        assert_eq!(args.sha256, sha256_of(exe).unwrap());
        assert_eq!(args.parent, std::process::id());
        let steps = args.steps().unwrap();
        self.steps.lock().unwrap().push(steps.clone());
        let code = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(serve(
                &steps,
                &Signals::at(args.signals),
                &|| true,
                self,
                &lr_exec::SystemClock,
                &mut *output.out,
            ));
        self.codes.lock().unwrap().push(code);
        if let Some(ended) = &self.ended {
            ended.send(code).unwrap();
        }
        Ok(code)
    }
}

const UNANSWERED: &str = "nobody pressed yes";

/// A node whose broker and runner `r1` are OS services.
fn services(elevator: FakeElevator) -> (Arc<FakeElevator>, Case) {
    let mut c = whole_node_case();
    c.running = running(true, true, &["r1"]);
    c.broker_service = true;
    c.service_runners = service("r1", true);
    c.update_fails = true;
    c.service_rights = false;
    let elevator = Arc::new(FakeElevator {
        events: c.events.clone(),
        ..elevator
    });
    c.helper = Some(elevator.clone());
    (elevator, c)
}

fn steps_of(o: &Outcome) -> Vec<&str> {
    let steps = [
        "agree",
        "prompt",
        "drain",
        "replace",
        "with rights",
        "update service",
        "start services",
    ];
    let events = o.events.iter().map(String::as_str);
    events
        .filter(|e| steps.iter().any(|s| e.starts_with(s)))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn the_rights_are_asked_for_once_and_before_anything_is_stopped() {
    let (elevator, c) = services(FakeElevator::default());
    let o = run(c).await;
    assert_eq!(o.result, Ok(0), "{:?} {:?}", o.said, o.said_err);
    assert_eq!(
        steps_of(&o),
        [
            "agree rights: broker update-service, runner restart-service",
            "prompt",
            "drain r1",
            "replace",
            "with rights: Broker",
            "with rights: Runners",
        ]
    );
    assert_eq!(elevator.codes(), [0]);
    let wanted = Steps {
        broker: true,
        runners: vec!["r1".into()],
        copies: None,
    };
    assert_eq!(*elevator.steps.lock().unwrap(), [wanted]);
}

#[tokio::test(start_paused = true)]
async fn a_refused_prompt_leaves_the_services_running_and_the_rest_is_upgraded() {
    let (_, mut c) = services(FakeElevator {
        refuses: Some(NotElevated::Refused(UNANSWERED.into())),
        ..FakeElevator::default()
    });
    c.running = running(true, true, &["r1", "r2"]);
    c.after_restart
        .push(peer("local:r2", "local:alex", Some("0.1.1"), true));
    let o = run(c).await;
    let said = [o.said.join("\n"), o.said_err.join("\n")].join("\n");
    assert_eq!(o.result, Ok(2), "{said}");
    assert_eq!(
        steps_of(&o),
        [
            "agree rights: broker update-service, runner restart-service",
            "prompt",
            "drain r2",
            "replace",
        ]
    );
    let report = o.report.join("\n");
    assert!(report.contains("broker service not updated"), "{report}");
    assert!(report.contains("runner r1"), "{report}");
    assert!(report.contains(UNANSWERED), "{report}");
    for hidden in ["upgrade-helper", "--steps", "--signals"] {
        assert!(!said.contains(hidden), "{said}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_upgrade_that_is_given_up_runs_no_step_with_the_rights() {
    let interrupted: fn(&mut Case) = |c| {
        c.answers = usize::MAX;
        c.interrupted = true;
    };
    let late: fn(&mut Case) = |c| {
        c.answers = usize::MAX;
        c.wait_timeout = Some(Duration::from_secs(90));
    };
    let not_replaced: fn(&mut Case) = |c| c.copy_fails = true;
    for given_up in [interrupted, late, not_replaced] {
        let (elevator, mut c) = services(FakeElevator::default());
        c.activity = busy();
        given_up(&mut c);
        let o = run(c).await;
        assert_ne!(o.result, Ok(0));
        let steps = steps_of(&o);
        assert_eq!(steps[1], "prompt", "{steps:?}");
        assert!(
            !steps.iter().any(|s| s.starts_with("with rights")),
            "{steps:?}"
        );
        assert_eq!(elevator.codes(), [1], "{steps:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_session_that_cannot_start_the_helper_asks_at_each_step() {
    let (_, mut c) = services(FakeElevator {
        refuses: Some(NotElevated::Unavailable("no terminal".into())),
        ..FakeElevator::default()
    });
    c.update_fails = false;
    c.service_rights = true;
    let o = run(c).await;
    assert_eq!(o.result, Ok(0), "{:?} {:?}", o.said, o.said_err);
    assert_eq!(
        steps_of(&o)[2..],
        [
            "drain r1",
            "replace",
            "update service",
            "start services r1"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_step_that_fails_with_the_rights_is_reported_like_one_that_asks_for_them() {
    let (_, c) = services(FakeElevator {
        fails: Some(Phase::Broker),
        ..FakeElevator::default()
    });
    let o = run(c).await;
    assert_eq!(o.result, Ok(2));
    let report = o.report.join("\n");
    assert!(
        report.contains("broker service not updated: it went wrong"),
        "{report}"
    );
    let (_, c) = services(FakeElevator {
        fails: Some(Phase::Runners),
        ..FakeElevator::default()
    });
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    let report = o.report.join("\n");
    assert!(report.contains("but runner service r1 stopped"), "{report}");
}

#[tokio::test(start_paused = true)]
async fn nothing_is_asked_when_no_step_needs_the_rights_or_nothing_is_done() {
    let plain: fn(&mut Case) = |c| {
        c.broker_service = false;
        c.service_runners.clear();
    };
    let dry: fn(&mut Case) = |c| c.dry_run = true;
    let nobody: fn(&mut Case) = |c| c.agrees = false;
    let current: fn(&mut Case) = |c| {
        c.old = Some("0.1.1 (protocol 1.0)");
        c.new = "0.1.1 (protocol 1.0)";
        c.update_fails = false;
    };
    for change in [plain, dry, nobody, current] {
        let (elevator, mut c) = services(FakeElevator::default());
        change(&mut c);
        let o = run(c).await;
        assert!(o.result.is_ok(), "{:?}", o.result);
        assert!(!steps_of(&o).contains(&"prompt"), "{:?}", o.events);
        assert!(elevator.codes().is_empty());
    }
}

fn all_steps() -> Steps {
    Steps {
        broker: true,
        runners: vec!["r1".into(), "r 2".into()],
        copies: Some(CopiesStep {
            user: 1000,
            installed: "/home/a \"b\"/localrunner".into(),
            found: Found::nothing(),
        }),
    }
}

struct Told {
    clock: ManualClock,
    signals: Signals,
    _dir: TempDir,
    lives: AtomicBool,
    work: FakeElevator,
}

fn told(work: FakeElevator) -> Told {
    let clock = ManualClock::new(Timestamp(1));
    let dir = TempDir::new("signals");
    Told {
        signals: Signals::open(dir.path(), &clock).unwrap(),
        clock,
        _dir: dir,
        lives: AtomicBool::new(true),
        work,
    }
}

impl Told {
    /// The helper for every step while `user` acts; its exit code and its output.
    async fn serve(&self, user: impl std::future::Future<Output = ()>) -> (i32, String) {
        let mut out = Vec::new();
        let lives = || self.lives.load(Ordering::SeqCst);
        let steps = all_steps();
        let signals = Signals::at(self.signals.dir().to_path_buf());
        let helper = serve(&steps, &signals, &lives, &self.work, &self.clock, &mut out);
        let (code, ()) = tokio::join!(helper, user);
        (code, String::from_utf8(out).unwrap())
    }

    async fn look_again(&self) {
        self.clock.wait_for_sleepers(1).await;
        self.clock.advance(LOOK_EVERY);
    }

    fn ran(&self) -> Vec<String> {
        self.work.events.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn the_helper_runs_each_step_once_when_it_is_told_to_and_then_ends() {
    let t = told(FakeElevator::default());
    let (code, out) = t
        .serve(async {
            t.look_again().await;
            assert!(t.ran().is_empty());
            t.signals.go(Phase::Runners).unwrap();
            t.look_again().await;
            t.clock.wait_for_sleepers(1).await;
            assert_eq!(t.ran(), ["with rights: Runners"]);
            t.look_again().await;
            t.signals.go(Phase::Copies).unwrap();
            t.signals.go(Phase::Broker).unwrap();
            t.look_again().await;
        })
        .await;
    assert_eq!(code, 0);
    assert_eq!(
        t.ran(),
        [
            "with rights: Runners",
            "with rights: Broker",
            "with rights: Copies"
        ]
    );
    let ready = serde_json::to_string(&Message::Ready).unwrap();
    assert!(out.lines().next().unwrap().ends_with(&ready), "{out}");
}

#[tokio::test]
async fn the_helper_leaves_without_a_change_when_nobody_waits_for_it() {
    let dies: fn(&Told) = |t| t.lives.store(false, Ordering::SeqCst);
    let aborts: fn(&Told) = |t| std::fs::write(t.signals.dir().join("abort"), "").unwrap();
    let gone: fn(&Told) = |t| t.signals.abort();
    for ends in [dies, aborts, gone] {
        let t = told(FakeElevator::default());
        let (code, _) = t
            .serve(async {
                t.clock.wait_for_sleepers(1).await;
                let _ = t.signals.go(Phase::Broker);
                ends(&t);
                t.look_again().await;
            })
            .await;
        assert_eq!((code, t.ran()), (1, Vec::new()));
    }
}

#[tokio::test]
async fn a_binary_that_changed_since_the_prompt_is_not_used() {
    let t = told(FakeElevator {
        changed: true,
        ..FakeElevator::default()
    });
    for phase in [Phase::Broker, Phase::Runners, Phase::Copies] {
        t.signals.go(phase).unwrap();
    }
    let (_, out) = t.serve(async {}).await;
    assert!(t.ran().is_empty());
    assert_eq!(out.matches("another file").count(), 3, "{out}");
}

#[test]
fn the_new_binary_is_pinned_by_its_hash() {
    let dir = TempDir::new("pinned");
    let exe = dir.path().join("localrunner");
    put(&exe, "new");
    let sha256 = sha256_of(&exe).unwrap();
    assert_eq!(
        sha256,
        "11507a0e2f5e69d5dfa40a62a1bd7b6ee57e6bcd85c67c9b8431b36fff21c437"
    );
    let refused = Pinned::take(&exe, "11507a");
    assert!(refused.unwrap_err().contains("nothing was changed"));
    let pinned = Pinned::take(&exe, &sha256).unwrap();
    assert_eq!(text(pinned.path()), "new");
    pinned.unchanged().unwrap();
    let written = std::fs::write(&exe, "other");
    if cfg!(windows) {
        assert!(written.is_err(), "nobody can write it while it is pinned");
        assert!(std::fs::remove_file(&exe).is_err());
    } else {
        written.unwrap();
        pinned.unchanged().unwrap_err();
    }
    assert_eq!(text(pinned.path()), "new");
    let kept = pinned.path().to_path_buf();
    drop(pinned);
    assert_eq!(kept.exists(), cfg!(windows));
}

#[tokio::test]
async fn a_prompt_nobody_answers_ends_the_question_and_a_late_answer_changes_nothing() {
    let dir = TempDir::new("late");
    let exe = dir.path().join("localrunner");
    put(&exe, "new");
    let (answer, answered) = mpsc::channel();
    let (ended, code) = mpsc::channel();
    let elevator = Arc::new(FakeElevator {
        answered: Some(Mutex::new(answered)),
        ended: Some(ended),
        ..FakeElevator::default()
    });
    let clock = ManualClock::new(Timestamp(1));
    let steps = all_steps();
    let started = start(
        elevator.clone(),
        Arc::new(clock.clone()),
        dir.path(),
        &exe,
        &steps,
    );
    let (started, ()) = tokio::join!(started, async {
        clock.wait_for_sleepers(1).await;
        clock.advance(Duration::from_secs(300));
    });
    let why = started.map(|_| ()).unwrap_err();
    assert!(why.contains("no answer within 300 s"), "{why}");
    let left = names_in(dir.path());
    assert_eq!(left, ["localrunner"], "the signals are gone");
    answer.send(()).unwrap();
    assert_eq!(code.recv(), Ok(1));
    assert_eq!(*elevator.events.lock().unwrap(), ["prompt"]);
}

#[test]
fn the_arguments_of_the_helper_survive_the_command_line_and_stay_out_of_the_help() {
    let args = HelperArgs {
        parent: 7,
        parent_start: u64::MAX,
        sha256: "ab".into(),
        signals: "/home/a b/upgrade-helper-7-1".into(),
        steps: serde_json::to_string(&all_steps()).unwrap(),
    };
    let read = parsed(&args.argv());
    assert_eq!(read, args);
    let mut steps = all_steps();
    steps.runners = vec!["r1".into()];
    let good = HelperArgs {
        steps: serde_json::to_string(&steps).unwrap(),
        ..args.clone()
    };
    assert_eq!(good.steps(), Ok(steps.clone()));
    steps.runners = vec!["../r1".into()];
    let bad = HelperArgs {
        steps: serde_json::to_string(&steps).unwrap(),
        ..args
    };
    bad.steps().unwrap_err();
    let help = Cli::command().render_long_help().to_string();
    assert!(!help.contains("upgrade-helper"), "{help}");
}

#[tokio::test]
async fn the_helper_without_administrator_rights_is_refused() {
    let args = HelperArgs {
        parent: 7,
        parent_start: 7,
        sha256: String::new(),
        signals: "/x".into(),
        steps: serde_json::to_string(&Steps::default()).unwrap(),
    };
    let refused = lr_cli::commands::rights_helper::run(&args, false).await;
    assert!(refused.unwrap_err().contains("administrator rights"));
}
