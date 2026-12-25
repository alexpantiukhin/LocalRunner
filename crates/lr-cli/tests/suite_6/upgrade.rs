use crate::common::fake_roles::{with_runner, FakeRoles, Update, LIVE_END};
use crate::common::TempDir;
use lr_cli::commands::confirm::Console;
#[cfg(unix)]
use lr_cli::commands::down_cmd::{IpcRoles, Roles};
use lr_cli::commands::up_cmd::RunningRoles;
use lr_cli::commands::upgrade_cmd::RECONNECT_WITHIN;
use lr_cli::commands::upgrade_cmd::{
    parse_duration, parse_version, restart_roles, restart_summary, stop_names, verdict, Job,
    Verdict,
};
use lr_cli::commands::upgrade_hooks::{
    first_known, from_db, from_pool, Registration, Registrations,
};
use lr_cli::commands::upgrade_jobs::{
    after_wait_line, pages, spinner_line, Activity, RunningJob, WaitProgress,
};
use lr_cli::commands::upgrade_pool::{
    channel_failure, plan_lines, report_lines, unset_secret_lines, Kind, LinkAnswer, PoolRunner,
    Reconnected,
};
use lr_cli::commands::RoleArg;
use lr_cli::os_service::runner_service::definition_user;
use lr_cli::os_service::{Action, Os, System};
use lr_cli::unmanaged_hooks::{hook_texts, write_hooks_with, HookFiles, HookFlags};
use lr_proto::{DownMode, DrainReason};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn v(text: &str) -> lr_cli::commands::upgrade_cmd::Version {
    parse_version(text).expect(text)
}

#[test]
fn version_lines_of_the_binary_and_of_the_build_are_read() {
    let a = v("localrunner 0.1.1 (protocol 1.0)");
    assert_eq!(a.number, (0, 1, 1));
    assert_eq!(a.text, "0.1.1");
    assert_eq!(a.protocol_major, Some(1));
    let rc = v("0.2.0-rc1");
    assert_eq!((rc.number, rc.text.as_str()), ((0, 2, 0), "0.2.0-rc1"));
    assert_eq!(rc.protocol_major, None);
    assert!(parse_version("localrunner (protocol 1.0)").is_none());
    assert!(parse_version("").is_none());
}

#[test]
fn the_verdict_separates_same_older_newer_and_a_protocol_change() {
    let old = v("0.1.0 (protocol 1.0)");
    assert_eq!(
        verdict(Some(&old), &v("0.1.1 (protocol 1.0)")),
        Verdict::Upgrade {
            protocol_changed: false
        }
    );
    assert_eq!(
        verdict(Some(&old), &v("0.2.0 (protocol 2.0)")),
        Verdict::Upgrade {
            protocol_changed: true
        }
    );
    assert_eq!(verdict(Some(&old), &old), Verdict::UpToDate);
    assert_eq!(
        verdict(Some(&v("0.1.1 (protocol 1.0)")), &old),
        Verdict::Downgrade
    );
    assert_eq!(
        verdict(
            Some(&v("0.1.1-rc1 (protocol 1.0)")),
            &v("0.1.1 (protocol 1.0)")
        ),
        Verdict::Upgrade {
            protocol_changed: false
        },
        "a release replaces its release candidate"
    );
    assert_eq!(
        verdict(None, &old),
        Verdict::Upgrade {
            protocol_changed: false
        }
    );
}

fn running(hub: bool, broker: bool, runners: &[&str]) -> RunningRoles {
    RunningRoles {
        hub,
        broker,
        runners: runners.iter().map(|r| r.to_string()).collect(),
    }
}

#[test]
fn the_service_broker_is_neither_stopped_nor_started() {
    let all = running(true, true, &["r1", "r2"]);
    assert_eq!(stop_names(&all, false), ["r1", "r2", "hub", "broker"]);
    assert_eq!(stop_names(&all, true), ["r1", "r2", "hub"]);
    assert_eq!(
        restart_roles(&all, false),
        [RoleArg::Broker, RoleArg::Hub, RoleArg::Runner]
    );
    assert_eq!(restart_roles(&all, true), [RoleArg::Hub, RoleArg::Runner]);
    assert!(stop_names(&running(false, false, &[]), false).is_empty());
    assert!(restart_roles(&running(false, false, &[]), false).is_empty());
}

#[test]
fn the_plan_names_the_runners_that_start_again() {
    let all = running(true, false, &["r1", "r2"]);
    assert_eq!(restart_summary(&all, false), "hub, runner (r1, r2)");
    assert_eq!(restart_summary(&running(false, false, &[]), false), "");
}

#[derive(Default)]
struct Recorder {
    applied: Mutex<Vec<String>>,
    fail: bool,
    events: Arc<Mutex<Vec<String>>>,
}

impl System for Recorder {
    fn apply(&self, action: &Action) -> Result<(), String> {
        self.applied.lock().unwrap().push(action.to_string());
        self.events.lock().unwrap().push("replace".into());
        match self.fail {
            true => Err("the file is busy".into()),
            false => Ok(()),
        }
    }
}

struct Case {
    old: Option<&'static str>,
    new: &'static str,
    running: RunningRoles,
    activity: Activity,
    yes: bool,
    cancel: bool,
    dry_run: bool,
    terminal: bool,
    typed: &'static str,
    answers: usize,
    interrupted: bool,
    wait_timeout: Option<std::time::Duration>,
    copy_fails: bool,
    pool: Vec<PoolRunner>,
    after_restart: Vec<PoolRunner>,
    service_runner: Option<Option<bool>>,
    pool_hangs: bool,
    back_after: Option<std::time::Duration>,
    service_rights: bool,
    dashboard: bool,
    dashboard_fails: bool,
    link: LinkAnswer,
    link_hangs: Option<&'static str>,
    link_once: bool,
    unmanaged: Registrations,
    listed: Option<Vec<RunningJob>>,
    unreadable: Vec<String>,
    outcomes: Vec<(&'static str, &'static str)>,
    live: bool,
    broker_service: bool,
    agrees: bool,
    update_fails: bool,
    starts_answer: bool,
    update: Option<Update>,
    events: Arc<Mutex<Vec<String>>>,
    owner: Owner,
    env: Vec<(String, String)>,
}

#[derive(Clone, Copy)]
enum Owner {
    Unknown,
    This,
    Another,
}

fn service_definition(owner: Owner, layout: &lr_cli::paths::Layout) -> Option<String> {
    let state = match owner {
        Owner::Unknown => return None,
        Owner::This => layout.root.clone(),
        Owner::Another => layout.root.join("another"),
    };
    let os = Os::current();
    let plan =
        lr_cli::os_service::plans::install_service(&lr_cli::os_service::plans::ServiceInputs {
            os,
            exe: "localrunner".into(),
            binary: "service/localrunner".into(),
            root: "service".into(),
            configs: state.clone(),
            user: "alex".into(),
            owner: Some(state),
        });
    plan.into_iter().find_map(|a| match a {
        Action::WriteFile { contents, .. } => Some(contents),
        Action::Run { args, .. } if args.first().is_some_and(|w| w == "create") => {
            let at = args.iter().position(|w| w == "DisplayName=")?;
            args.get(at + 1).cloned()
        }
        _ => None,
    })
}

struct Outcome {
    result: Result<i32, String>,
    copies: Vec<String>,
    told: Vec<(String, DownMode)>,
    reasons: Vec<Option<DrainReason>>,
    lock_seen: Vec<bool>,
    lock_left: bool,
    started: Vec<Vec<String>>,
    hub_stops: usize,
    broker_stops: usize,
    out: String,
    said: Vec<String>,
    said_err: Vec<String>,
    service_starts: Vec<Vec<String>>,
    dashboard_starts: usize,
    started_from: Vec<std::path::PathBuf>,
    lived: Vec<String>,
    events: Vec<String>,
    unmanaged_asked: Vec<bool>,
}

async fn run(case: Case) -> Outcome {
    let dir = TempDir::new("upgrade");
    let layout = with_runner(&dir);
    for name in &case.running.runners {
        std::fs::create_dir_all(layout.runner_dir(name)).unwrap();
    }
    let mut roles = FakeRoles::new(case.broker_service, case.answers);
    roles.agrees = case.agrees;
    roles.env = case.env.clone();
    roles.definition = service_definition(case.owner, &layout);
    roles.events = case.events.clone();
    roles.update = Mutex::new(case.update);
    roles.update_fails = case.update_fails;
    roles.service_runner = case.service_runner;
    roles.pool_hangs = case.pool_hangs;
    roles.back_after = case.back_after;
    roles.service_rights = case.service_rights;
    roles.dashboard = case.dashboard;
    roles.dashboard_fails = case.dashboard_fails;
    roles.is_live = case.live;
    roles.link = case.link.clone();
    roles.link_hangs = case.link_hangs.map(str::to_string);
    roles.link_once = case.link_once;
    roles.unmanaged = case.unmanaged.clone();
    *roles.listed.lock().unwrap() = case.listed.clone();
    *roles.unreadable.lock().unwrap() = case.unreadable.clone();
    *roles.outcomes.lock().unwrap() = case
        .outcomes
        .iter()
        .map(|(j, o)| (j.to_string(), o.to_string()))
        .collect();
    let lock = lr_cli::upgrade_lock::lock_path(&layout);
    *roles.lock_file.lock().unwrap() = Some(lock.clone());
    *roles.after_restart.lock().unwrap() = case.after_restart.clone();
    let system = Recorder {
        fail: case.copy_fails,
        events: roles.events.clone(),
        ..Recorder::default()
    };
    let started = Mutex::new(Vec::new());
    let start = |argv: &[String]| -> std::io::Result<u32> {
        started.lock().unwrap().push(argv.to_vec());
        let mut events = roles.events.lock().unwrap();
        events.push(format!("start {}", argv[0]));
        if case.starts_answer {
            let mut now = roles.answering.lock().unwrap();
            match argv[0].as_str() {
                "broker" => now.broker = true,
                "hub" => now.hub = true,
                _ => now.runners.extend(argv.get(3).cloned()),
            }
        }
        Ok(1)
    };
    let (old, new) = (case.old.map(v), v(case.new));
    let job = Job {
        layout: &layout,
        dir: Path::new("bin"),
        exe: Path::new("new/localrunner"),
        old: old.as_ref(),
        new: &new,
        running: &case.running,
        activity: &case.activity,
        pool: &case.pool,
        yes: case.yes,
        cancel: case.cancel,
        dry_run: case.dry_run,
        wait_timeout: case.wait_timeout,
    };
    let mut input = case.typed.as_bytes();
    let mut out = Vec::new();
    let mut console = Console {
        terminal: case.terminal,
        input: &mut input,
        out: &mut out,
    };
    let result = job
        .run(&roles, &system, &start, &mut console, async {
            if !case.interrupted {
                std::future::pending::<()>().await;
            }
        })
        .await;
    let told = roles.told.lock().unwrap().clone();
    let reasons = roles.reasons.lock().unwrap().clone();
    let lock_seen = roles.lock_seen.lock().unwrap().clone();
    let copies = system.applied.lock().unwrap().clone();
    let started = started.lock().unwrap().clone();
    let (hub_stops, broker_stops) = (
        roles.hub_stops.load(std::sync::atomic::Ordering::SeqCst),
        roles.broker_stops(),
    );
    let out = String::from_utf8_lossy(&out).into_owned();
    let service_starts = roles.service_starts.lock().unwrap().clone();
    let lived = roles.lived.lock().unwrap().clone();
    let mut events = roles.events.lock().unwrap().clone();
    events.dedup();
    let started_from = roles.started_from.lock().unwrap().clone();
    let unmanaged_asked = roles.unmanaged_asked.lock().unwrap().clone();
    Outcome {
        unmanaged_asked,
        started_from,
        result,
        copies,
        told,
        reasons,
        lock_seen,
        lock_left: lock.exists(),
        started,
        hub_stops,
        broker_stops,
        out,
        said: roles.said(),
        lived,
        events,
        said_err: roles.said_err(),
        service_starts,
        dashboard_starts: roles
            .dashboard_starts
            .load(std::sync::atomic::Ordering::SeqCst),
    }
}

fn answered(connected: bool, version: Option<&str>) -> LinkAnswer {
    LinkAnswer::Link {
        connected,
        version: version.map(str::to_string),
        unset_secrets: Vec::new(),
    }
}

fn case(old: &'static str, new: &'static str) -> Case {
    Case {
        old: Some(old),
        new,
        running: running(false, false, &["r1"]),
        activity: Activity::default(),
        yes: true,
        cancel: false,
        dry_run: false,
        terminal: false,
        typed: "",
        answers: 0,
        interrupted: false,
        wait_timeout: None,
        copy_fails: false,
        pool: Vec::new(),
        after_restart: Vec::new(),
        service_runner: None,
        pool_hangs: false,
        back_after: None,
        service_rights: true,
        dashboard: false,
        dashboard_fails: false,
        link: answered(true, new.split_whitespace().next()),
        link_hangs: None,
        link_once: false,
        unmanaged: Registrations::Known(Vec::new()),
        listed: Some(Vec::new()),
        unreadable: Vec::new(),
        outcomes: Vec::new(),
        live: false,
        broker_service: false,
        agrees: true,
        update_fails: false,
        starts_answer: false,
        update: None,
        events: Arc::default(),
        owner: Owner::Unknown,
        env: Vec::new(),
    }
}

fn hub_case() -> Case {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.running = running(true, false, &["r1"]);
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    c
}

#[tokio::test(start_paused = true)]
async fn a_running_dashboard_is_named_in_the_plan_and_started_again_and_the_old_link_is_not_repeated(
) {
    let mut c = hub_case();
    c.dashboard = true;
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert_eq!(o.dashboard_starts, 1);
    assert!(
        o.said
            .iter()
            .any(|l| l.contains("dashboard: started again") && l.contains("localrunner dashboard")),
        "{:?}",
        o.said
    );
    assert!(
        !o.said.join("\n").contains("token="),
        "the link with its secret is not printed again: {:?}",
        o.said
    );
}

#[tokio::test(start_paused = true)]
async fn a_dashboard_that_cannot_start_again_is_a_warning_with_the_command() {
    let mut c = hub_case();
    c.dashboard = true;
    c.dashboard_fails = true;
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(
        o.said.iter().any(
            |l| l.contains("dashboard: not started again (the port is busy)")
                && l.contains("localrunner dashboard")
        ),
        "{:?}",
        o.said
    );
}

#[tokio::test(start_paused = true)]
async fn no_dashboard_is_started_when_none_ran_or_on_a_dry_run() {
    let o = run(hub_case()).await;
    assert_eq!(o.dashboard_starts, 0);
    let mut c = hub_case();
    c.dashboard = true;
    c.dry_run = true;
    let o = run(c).await;
    assert_eq!(o.dashboard_starts, 0);
}

#[tokio::test(start_paused = true)]
async fn an_up_to_date_node_and_a_downgrade_change_nothing() {
    let same = run(case("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert_eq!(same.result, Ok(0));
    assert!(same.copies.is_empty() && same.told.is_empty());
    let back = run(case("0.1.1 (protocol 1.0)", "0.1.0 (protocol 1.0)")).await;
    assert!(back.result.unwrap_err().contains("older"));
    assert!(back.copies.is_empty() && back.told.is_empty());
}

#[tokio::test(start_paused = true)]
async fn without_yes_and_without_a_terminal_nothing_is_stopped() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.yes = false;
    let o = run(c).await;
    assert!(o.result.unwrap_err().ends_with("confirm with --yes"));
    assert!(o.copies.is_empty() && o.told.is_empty() && o.started.is_empty());
}

#[tokio::test(start_paused = true)]
async fn dry_run_prints_the_copy_and_touches_nothing() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.dry_run = true;
    c.yes = false;
    let o = run(c).await;
    assert_eq!(o.result, Ok(0));
    assert!(o.copies.is_empty() && o.told.is_empty() && o.started.is_empty());
}

#[tokio::test(start_paused = true)]
async fn upgrade_drains_the_runner_replaces_the_binary_and_starts_it_from_the_installed_one() {
    let o = run(case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert_eq!(o.told, vec![("r1".to_string(), DownMode::Drain)]);
    assert_eq!(
        o.copies.len(),
        if cfg!(windows) { 2 } else { 1 },
        "{:?}",
        o.copies
    );
    assert!(o.copies[0].contains("new") && o.copies[0].contains("bin"));
    assert_eq!(o.started.len(), 1, "{:?}", o.started);
    assert_eq!(&o.started[0][..3], ["runner", "run", "--name"]);
}

#[tokio::test(start_paused = true)]
async fn an_idle_node_is_only_replaced() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.running = running(false, false, &[]);
    let o = run(c).await;
    assert_eq!(o.result, Ok(0));
    assert!(o.told.is_empty() && o.started.is_empty());
    assert!(!o.copies.is_empty());
}

fn busy() -> Activity {
    Activity {
        running: vec!["j1 on r1 (tests)".into()],
        running_jobs: vec![RunningJob {
            job: "j1".into(),
            runner: Some("local:r1".into()),
            running_ms: Some(0),
        }],
        queued: vec!["j2".into(), "j3".into()],
        note: None,
        ..Activity::default()
    }
}

fn busy_case() -> Case {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.activity = busy();
    c
}

#[test]
fn the_activity_lines_name_running_jobs_and_the_waiting_orders() {
    let lines = busy().lines();
    assert_eq!(lines[0], "running jobs: 1");
    assert!(lines[1].contains("j1 on r1"));
    assert!(lines[2].starts_with("waiting orders: 2"));
    assert_eq!(Activity::default().lines(), ["no job runs or waits"]);
    let unknown = Activity {
        note: Some("the hub is not running".into()),
        ..Activity::default()
    };
    assert!(unknown.lines()[0].contains("hub"));
}

#[tokio::test(start_paused = true)]
async fn running_jobs_without_yes_and_without_a_terminal_stop_nothing() {
    let mut c = busy_case();
    c.yes = false;
    let o = run(c).await;
    let e = o.result.unwrap_err();
    assert!(e.contains("--yes") && e.contains("--cancel"), "{e}");
    assert!(o.told.is_empty() && o.copies.is_empty());
}

#[tokio::test(start_paused = true)]
async fn yes_waits_for_the_running_jobs_and_yes_cancel_cancels_them() {
    let wait = run(busy_case()).await;
    assert_eq!(wait.told, vec![("r1".to_string(), DownMode::Drain)]);
    let mut c = busy_case();
    c.cancel = true;
    let cancel = run(c).await;
    assert_eq!(cancel.told, vec![("r1".to_string(), DownMode::Cancel)]);
}

#[tokio::test(start_paused = true)]
async fn at_a_terminal_the_user_picks_wait_cancel_or_abort() {
    for (typed, told) in [
        ("w\n", Some(DownMode::Drain)),
        ("cancel\n", Some(DownMode::Cancel)),
        ("a\n", None),
        ("\n", None),
    ] {
        let mut c = busy_case();
        c.yes = false;
        c.terminal = true;
        c.typed = typed;
        let o = run(c).await;
        assert_eq!(o.told.first().map(|t| t.1), told, "{typed:?}: {:?}", o.out);
        assert!(o.out.contains("[w/c/N]: "), "{}", o.out);
        if told.is_none() {
            assert_eq!(o.result, Ok(1));
            assert!(o.out.ends_with("aborted\n"), "{}", o.out);
            assert!(o.copies.is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn ctrl_c_while_waiting_leaves_the_hub_the_broker_and_the_binary_alone() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = usize::MAX;
    c.interrupted = true;
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert!(!o.told.is_empty());
    assert!(o
        .told
        .iter()
        .all(|t| *t == ("r1".to_string(), DownMode::Drain)));
    assert_eq!((o.hub_stops, o.broker_stops), (0, 0));
    assert!(o.copies.is_empty());
    assert_eq!(
        o.started.len(),
        1,
        "runners that left come back: {:?}",
        o.started
    );
}

#[tokio::test(start_paused = true)]
async fn the_hub_and_the_broker_stop_after_the_runners_are_gone() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    let o = run(c).await;
    assert_eq!((o.hub_stops, o.broker_stops), (1, 1));
    assert!(!o.copies.is_empty());
}

#[tokio::test(start_paused = true)]
async fn upgrade_writes_the_lock_before_stopping_and_removes_it_after() {
    let o = run(case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(!o.lock_seen.is_empty() && o.lock_seen.iter().all(|seen| *seen));
    assert!(!o.lock_left);
}

#[tokio::test(start_paused = true)]
async fn the_lock_is_removed_after_a_failed_replacement() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.copy_fails = true;
    let o = run(c).await;
    assert!(o.result.is_err());
    assert!(!o.lock_left);
}

#[tokio::test(start_paused = true)]
async fn the_lock_is_removed_when_the_wait_is_interrupted() {
    let mut c = busy_case();
    c.answers = usize::MAX;
    c.interrupted = true;
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert!(o.lock_seen.iter().all(|seen| *seen));
    assert!(!o.lock_left);
}

#[tokio::test(start_paused = true)]
async fn no_lock_is_written_for_a_dry_run_or_an_up_to_date_node() {
    let mut dry = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    dry.dry_run = true;
    assert!(run(dry).await.lock_seen.is_empty());
    let same = run(case("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert!(same.lock_seen.is_empty() && !same.lock_left);
}

#[tokio::test(start_paused = true)]
async fn runners_are_stopped_with_the_upgrade_reason() {
    let o = run(case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert_eq!(o.reasons, vec![Some(DrainReason::Upgrade)]);
}

#[tokio::test(start_paused = true)]
async fn a_runner_that_answers_again_is_told_to_stop_again() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.answers = usize::MAX;
    c.wait_timeout = Some(std::time::Duration::from_secs(2));
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert!(o.told.len() > 1, "{:?}", o.told);
    assert!(o
        .told
        .iter()
        .all(|t| *t == ("r1".to_string(), DownMode::Drain)));
    assert!(o.reasons.iter().all(|r| *r == Some(DrainReason::Upgrade)));
}

#[tokio::test(start_paused = true)]
async fn wait_timeout_stops_the_wait_with_code_1_and_replaces_nothing() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = usize::MAX;
    c.wait_timeout = Some(std::time::Duration::from_secs(90));
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert_eq!((o.hub_stops, o.broker_stops), (0, 0));
    assert!(o.copies.is_empty());
    assert_eq!(
        o.started.len(),
        1,
        "runners that left come back: {:?}",
        o.started
    );
    assert!(!o.lock_left);
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_ends_before_the_timeout_replaces_the_binary() {
    let mut c = busy_case();
    c.answers = 3;
    c.wait_timeout = Some(std::time::Duration::from_secs(90));
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(!o.copies.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_outcome_of_each_awaited_job_is_printed_when_the_wait_ends() {
    let mut c = busy_case();
    c.answers = 3;
    c.outcomes = vec![("j1", "passed, -")];
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(o.said.iter().any(|l| l == "j1: passed, -"), "{:?}", o.said);
    assert!(!o.copies.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_job_still_listed_as_running_after_its_runner_went_keeps_the_hub_and_the_broker_up() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = 3;
    c.listed = Some(vec![RunningJob {
        job: "j1".into(),
        runner: Some("local:r1".into()),
        running_ms: Some(0),
    }]);
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert_eq!((o.hub_stops, o.broker_stops), (0, 0));
    assert!(o.copies.is_empty(), "nothing is replaced: {:?}", o.copies);
    assert!(
        o.said_err
            .iter()
            .any(|l| l.contains("j1 still listed as running")),
        "{:?}",
        o.said_err
    );
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_job_list_after_the_wait_is_not_taken_for_an_empty_one() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = 3;
    c.listed = None;
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert_eq!((o.hub_stops, o.broker_stops), (0, 0));
    assert!(o.copies.is_empty(), "nothing is replaced: {:?}", o.copies);
    assert!(
        o.said_err.iter().any(|l| l.contains("could not be read")),
        "{:?}",
        o.said_err
    );
}

#[tokio::test(start_paused = true)]
async fn the_unreadable_broker_is_named_when_the_job_list_cannot_be_read() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = 3;
    c.listed = None;
    c.unreadable = vec!["broker vps2 is unreachable".into()];
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert!(
        o.said_err
            .iter()
            .any(|l| l.contains("broker vps2 is unreachable")),
        "{:?}",
        o.said_err
    );
}

#[tokio::test(start_paused = true)]
async fn a_broker_that_does_not_answer_does_not_stop_the_upgrade_when_the_others_say_the_jobs_ended(
) {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = 3;
    c.listed = Some(Vec::new());
    c.unreadable = vec!["broker vps2 is unreachable".into()];
    let o = run(c).await;
    assert!(
        !o.copies.is_empty(),
        "the binary is replaced: {:?}",
        o.said_err
    );
    assert!(
        o.said_err
            .iter()
            .any(|l| l.contains("broker vps2 is unreachable")),
        "the broker is named: {:?}",
        o.said_err
    );
}

#[test]
fn parse_duration_rejects_zero_and_garbage() {
    use std::time::Duration;
    assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
    assert_eq!(parse_duration("15m"), Ok(Duration::from_secs(900)));
    assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7200)));
    for bad in [
        "", "0s", "0m", "0h", "15", "m", "abc", "-5m", "1.5h", "5d", "1h30m",
    ] {
        assert!(parse_duration(bad).is_err(), "{bad:?} must be rejected");
    }
}

fn job(id: &str, running_min: u64) -> RunningJob {
    RunningJob {
        job: id.into(),
        runner: Some("local:r1".into()),
        running_ms: Some(running_min * 60_000),
    }
}

#[test]
fn the_wait_starts_with_the_count_the_pause_of_new_jobs_and_the_jobs() {
    let (_, lines) = WaitProgress::start(&busy());
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].starts_with("waiting for 1 job to finish"),
        "{lines:?}"
    );
    assert!(lines[0].contains("new jobs are not taken while upgrade waits"));
    assert_eq!(lines[1], "  j1 on r1 (tests)");
}

#[test]
fn the_wait_prints_on_a_change_and_once_a_minute_in_one_line() {
    use std::time::Duration;
    let secs = Duration::from_secs;
    let (mut progress, _) = WaitProgress::start(&busy());
    let one = [job("j1", 12)];
    assert_eq!(progress.observe(&one, secs(5)), None);
    assert_eq!(progress.observe(&one, secs(59)), None);
    assert_eq!(
        progress.observe(&one, secs(60)).as_deref(),
        Some("waiting for 1 job, running 12 min")
    );
    assert_eq!(progress.observe(&one, secs(119)), None);
    assert_eq!(
        progress.observe(&one, secs(120)).as_deref(),
        Some("waiting for 1 job, running 12 min")
    );
    let two = [job("j1", 13), job("j2", 1)];
    assert_eq!(
        progress.observe(&two, secs(125)).as_deref(),
        Some("waiting for 2 jobs, running 13 min"),
        "a new job prints at once, the longest run time is named"
    );
    assert_eq!(progress.observe(&two, secs(130)), None);
    assert_eq!(
        progress.observe(&[job("j2", 1)], secs(135)).as_deref(),
        Some("waiting for 1 job, running 1 min")
    );
    assert_eq!(
        progress.observe(&[], secs(140)).as_deref(),
        Some("the jobs have finished, waiting for the runners to stop")
    );
    assert_eq!(progress.observe(&[], secs(145)), None);
}

#[test]
fn a_long_wait_prints_few_lines_and_the_run_time_has_a_short_unit() {
    use std::time::Duration;
    let (mut progress, _) = WaitProgress::start(&busy());
    let lines = (1..=1800u64)
        .filter_map(|s| progress.observe(&[job("j1", 0)], Duration::from_secs(s)))
        .count();
    assert_eq!(lines, 30, "half an hour is one line a minute");
    let (mut p, _) = WaitProgress::start(&Activity::default());
    let long = RunningJob {
        running_ms: Some(3_900_000),
        ..job("j", 0)
    };
    assert_eq!(
        p.observe(&[long], Duration::from_secs(1)).as_deref(),
        Some("waiting for 1 job, running 1 h 05 min")
    );
    let short = RunningJob {
        running_ms: Some(40_000),
        ..job("k", 0)
    };
    assert_eq!(
        p.observe(&[short], Duration::from_secs(2)).as_deref(),
        Some("waiting for 1 job, running 40 s")
    );
}

fn put(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn replace_binary_puts_the_new_file_in_place_and_keeps_the_old_aside() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace");
    let (from, to) = (dir.path().join("new"), dir.path().join("localrunner"));
    put(&from, "new");
    put(&to, "old");
    OsSystem
        .apply(&Action::ReplaceBinary {
            from,
            to: to.clone(),
        })
        .unwrap();
    assert_eq!(text(&to), "new");
    assert_eq!(text(&dir.path().join("localrunner.old")), "old");
}

#[test]
fn replace_binary_removes_a_previous_aside_file_first() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace_twice");
    let (from, to) = (dir.path().join("new"), dir.path().join("localrunner"));
    put(&from, "new");
    put(&to, "old");
    put(&dir.path().join("localrunner.old"), "ancient");
    OsSystem
        .apply(&Action::ReplaceBinary {
            from,
            to: to.clone(),
        })
        .unwrap();
    assert_eq!(text(&to), "new");
    assert_eq!(text(&dir.path().join("localrunner.old")), "old");
}

#[test]
fn replace_binary_restores_the_old_file_when_the_copy_fails() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace_fails");
    let to = dir.path().join("localrunner");
    put(&to, "old");
    let failed = OsSystem.apply(&Action::ReplaceBinary {
        from: dir.path().join("missing"),
        to: to.clone(),
    });
    assert!(failed.is_err());
    assert_eq!(text(&to), "old");
    assert!(!dir.path().join("localrunner.old").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn replace_binary_replaces_a_file_that_a_process_is_executing() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace_busy");
    let (from, to) = (dir.path().join("new"), dir.path().join("localrunner"));
    put(&from, "new");
    std::fs::copy("/bin/sleep", &to).unwrap();
    let mut running = std::process::Command::new(&to).arg("30").spawn().unwrap();
    let busy = OsSystem.apply(&Action::Copy {
        from: from.clone(),
        to: to.clone(),
    });
    let replaced = OsSystem.apply(&Action::ReplaceBinary {
        from,
        to: to.clone(),
    });
    running.kill().unwrap();
    running.wait().unwrap();
    assert!(
        busy.is_err(),
        "a plain copy over the running file is refused"
    );
    replaced.unwrap();
    assert_eq!(text(&to), "new");
}

#[test]
fn replace_binary_installs_when_nothing_is_there_yet() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace_fresh");
    let (from, to) = (dir.path().join("new"), dir.path().join("localrunner"));
    put(&from, "new");
    OsSystem
        .apply(&Action::ReplaceBinary {
            from,
            to: to.clone(),
        })
        .unwrap();
    assert_eq!(text(&to), "new");
    assert!(!dir.path().join("localrunner.old").exists());
}

#[test]
fn a_leftover_aside_file_is_removed_and_a_missing_one_is_not_an_error() {
    use lr_cli::os_service::remove_leftover;
    let dir = TempDir::new("leftover");
    let binary = dir.path().join("localrunner");
    remove_leftover(&binary);
    put(&dir.path().join("localrunner.old"), "old");
    remove_leftover(&binary);
    assert!(!dir.path().join("localrunner.old").exists());
}

#[test]
fn the_plan_says_open_clients_keep_the_old_version() {
    assert!(
        lr_cli::commands::upgrade_cmd::KEEP_OLD_NOTE.contains("keep running on the old version")
    );
}

#[test]
fn the_upgrade_plan_replaces_the_binary_and_never_copies_over_it() {
    use lr_cli::commands::setup::upgrade_plan;
    let plan = upgrade_plan(PathBuf::from("/new/localrunner"), PathBuf::from("/bin"));
    assert!(!plan.is_empty());
    assert!(plan
        .iter()
        .all(|a| matches!(a, Action::ReplaceBinary { .. })));
    assert!(upgrade_plan(PathBuf::from("/bin/localrunner"), PathBuf::from("/bin")).is_empty());
}

fn peer(name: &str, machine: &str, version: Option<&str>, online: bool) -> PoolRunner {
    PoolRunner {
        name: name.into(),
        machine: Some(machine.into()),
        version: version.map(String::from),
        online,
        kind: Kind::Unknown,
        unset_secrets: Vec::new(),
    }
}

fn with_unset(mut r: PoolRunner, secrets: &[(&str, &str)]) -> PoolRunner {
    r.unset_secrets = secrets
        .iter()
        .map(|(n, s)| (n.to_string(), s.to_string()))
        .collect();
    r
}

#[test]
fn plan_lines_list_other_machines_with_versions_and_say_they_are_not_touched() {
    let pool = [
        peer("linux", "ci-1", Some("0.1.0"), true),
        peer("old", "ci-2", None, true),
    ];
    let lines = plan_lines(&pool, "0.1.1");
    let all = lines.join("\n");
    assert!(all.contains("not touched"), "{all}");
    assert!(
        all.contains("linux") && all.contains("ci-1") && all.contains("0.1.0"),
        "{all}"
    );
    assert!(all.contains("old") && all.contains("unknown"), "{all}");
    assert!(plan_lines(&[], "0.1.1").is_empty());
}

#[test]
fn a_runner_that_joined_from_another_machine_is_not_called_an_unknown_machine() {
    let joined = PoolRunner {
        name: "dock".into(),
        machine: None,
        version: Some("0.12.0".into()),
        online: true,
        kind: Kind::Unknown,
        unset_secrets: Vec::new(),
    };
    let planned = plan_lines(std::slice::from_ref(&joined), "0.14.0").join("\n");
    assert!(
        planned.contains(
            "dock: version 0.12.0 (joined from another machine), run `localrunner upgrade` there"
        ),
        "{planned}"
    );
    let reported = report_lines(&[joined], &[], &v("0.14.0 (protocol 2.0)"), false).join("\n");
    assert!(!reported.contains("unknown machine"), "{reported}");
    assert!(reported.contains("joined"), "{reported}");
}

#[test]
fn report_lines_name_runners_still_on_another_version() {
    let pool = [
        peer("linux", "ci-1", Some("0.1.0"), true),
        peer("same", "ci-2", Some("0.1.1"), true),
    ];
    let lines = report_lines(&pool, &[], &v("0.1.1 (protocol 1.0)"), false);
    let all = lines.join("\n");
    assert!(
        all.contains("linux") && all.contains("0.1.0") && all.contains("ci-1"),
        "{all}"
    );
    assert!(all.contains("localrunner upgrade"), "{all}");
    assert!(!all.contains("same"), "{all}");
}

#[test]
fn report_lines_say_a_protocol_change_breaks_them() {
    let pool = [peer("linux", "ci-1", Some("0.1.0"), true)];
    let all = report_lines(&pool, &[], &v("0.2.0 (protocol 2.0)"), true).join("\n");
    assert!(all.contains("protocol"), "{all}");
    let quiet = report_lines(&pool, &[], &v("0.1.1 (protocol 1.0)"), false).join("\n");
    assert!(!quiet.contains("protocol"), "{quiet}");
}

#[test]
fn report_lines_mark_container_and_offline_runners_manual_step() {
    let mut boxed = peer("box", "172.17.0.2", Some("0.1.0"), true);
    boxed.kind = Kind::Container;
    let pool = [boxed, peer("away", "ci-3", Some("0.1.0"), false)];
    let all = report_lines(&pool, &[], &v("0.1.1 (protocol 1.0)"), false).join("\n");
    assert!(all.contains("box") && all.contains("manual step"), "{all}");
    assert!(
        all.contains("away") && all.contains("not updated: offline"),
        "{all}"
    );
}

#[test]
fn plan_lines_list_only_the_runners_that_are_not_on_the_new_version() {
    let pool = [
        peer("done", "ci-1", Some("0.1.1"), true),
        peer("away", "ci-2", Some("0.1.0"), false),
        peer("late", "ci-3", Some("0.1.0"), true),
        peer("parked", "ci-4", Some("0.1.1"), false),
    ];
    let all = plan_lines(&pool, "0.1.1").join("\n");
    assert!(all.contains("away") && all.contains("offline"), "{all}");
    assert!(all.contains("late"), "{all}");
    assert!(!all.contains("done") && !all.contains("parked"), "{all}");
}

#[test]
fn no_lines_when_every_runner_is_on_the_new_version() {
    let pool = [peer("a", "m1", Some("0.1.1"), true)];
    assert!(plan_lines(&pool, "0.1.1").is_empty());
    assert!(report_lines(&pool, &[], &v("0.1.1 (protocol 1.0)"), true).is_empty());
    assert!(report_lines(&[], &[], &v("0.1.1 (protocol 1.0)"), false).is_empty());
}

fn report_of(o: &Outcome) -> String {
    let at = o
        .said
        .iter()
        .position(|l| {
            l.trim_start_matches("ok")
                .trim_start_matches("fail")
                .trim_start()
                .starts_with("upgraded to")
        })
        .unwrap_or_else(|| panic!("no report in {:?}", o.said));
    o.said[at..].join("\n")
}

#[tokio::test(start_paused = true)]
async fn a_restarted_runner_of_this_installation_is_not_reported_as_still_on_the_old_version() {
    let mut c = hub_case();
    c.pool = vec![
        peer("local:r1", "local:alex", Some("0.1.0"), true),
        peer("linux", "ci-1", Some("0.1.0"), true),
    ];
    c.after_restart = vec![
        peer("local:r1", "local:alex", Some("0.1.1"), true),
        peer("linux", "ci-1", Some("0.1.0"), true),
    ];
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    let said = report_of(&o);
    assert!(!said.contains("r1"), "{said}");
    assert!(said.contains("linux on ci-1: still on 0.1.0"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_restarted_runner_is_warned_about_a_secret_it_reports_without_a_value_and_only_then() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![with_unset(
        peer("local:r1", "local:alex", Some("0.1.1"), true),
        &[("cargo_token", "env")],
    )];
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    let said = report_of(&o);
    assert!(
        said.contains("runner r1: secret cargo_token (source env) has no value after the restart"),
        "{said}"
    );
    assert!(!said.contains("not set here"), "{said}");
    let mut quiet = hub_case();
    quiet.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    quiet.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    let o = run(quiet).await;
    assert!(!report_of(&o).contains("has no value"), "{:?}", o.said);
    assert!(
        !o.said.join("\n").contains("warning: runner r1: secret"),
        "no warning before the restart: {:?}",
        o.said
    );
}

#[test]
fn a_runner_that_did_not_come_back_or_keeps_its_secret_in_the_keychain_is_not_judged_on_secrets() {
    let listed = [with_unset(
        peer("local:r1", "local:alex", Some("0.1.1"), true),
        &[("t", "env")],
    )];
    let back = unset_secret_lines(&listed, &[("r1".into(), Reconnected::No)]);
    assert!(back.is_empty(), "{back:?}");
    let other = unset_secret_lines(
        &listed,
        &[("r1".into(), Reconnected::OtherVersion("0.1.0".into()))],
    );
    assert_eq!(other.len(), 1, "{other:?}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_service_is_not_started_again_nor_waited_for_and_its_restart_is_named() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.service_runner = Some(Some(true));
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    let started = tokio::time::Instant::now();
    let o = run(c).await;
    assert_eq!(o.result, Ok(0), "the upgrade itself succeeded");
    assert!(
        started.elapsed() < RECONNECT_WITHIN,
        "{:?}",
        started.elapsed()
    );
    assert!(o.started.is_empty(), "no user copy: {:?}", o.started);
    let said = o.said.join("\n");
    assert!(
        said.contains("runner r1 runs as the OS service")
            && said.contains("asks for administrator rights"),
        "{said}"
    );
    assert!(!said.contains("did not reconnect"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_service_is_started_again_after_the_binary_is_replaced_and_the_summary_says_so() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.service_runner = Some(Some(false));
    let o = run(c).await;
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.service_starts, vec![vec!["r1".to_string()]]);
    let said = report_of(&o);
    assert!(said.contains("runner r1: OS service"), "{said}");
    assert!(said.contains("restarted"), "{said}");
    assert!(said.trim_start().starts_with("ok"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_service_left_stopped_ends_with_code_1_a_failed_result_and_the_command_to_start_it(
) {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.service_runner = Some(Some(false));
    c.service_rights = false;
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert_eq!(o.service_starts, vec![vec!["r1".to_string()]]);
    let said = report_of(&o);
    assert!(said.trim_start().starts_with("fail"), "{said}");
    assert!(!said.contains("\nok"), "{said}");
    let last = said.lines().rfind(|l| l.contains("is stopped")).unwrap();
    assert!(
        last.contains("runner r1")
            && last.contains("is stopped")
            && last.contains("as administrator:"),
        "{last}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_runner_that_did_not_reconnect_is_named() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.0"), false)];
    let started = tokio::time::Instant::now();
    let o = run(c).await;
    assert!(
        started.elapsed() >= RECONNECT_WITHIN,
        "{:?}",
        started.elapsed()
    );
    let said = report_of(&o);
    assert!(said.contains("r1: did not reconnect within 60 s"), "{said}");
    assert!(!said.contains("still on"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_that_needs_longer_than_the_old_limit_to_start_is_not_reported_missing() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    c.back_after = Some(std::time::Duration::from_secs(30));
    let o = run(c).await;
    let said = report_of(&o);
    assert!(!said.contains("did not reconnect"), "{said}");
    assert!(said.trim_start().starts_with("ok"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_hub_that_does_not_answer_ends_the_reconnect_check_within_the_bound() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    let mut silent = hub_case();
    silent.pool = c.pool.clone();
    silent.after_restart = Vec::new();
    let started = tokio::time::Instant::now();
    run(silent).await;
    let never_back = started.elapsed();
    c.pool_hangs = true;
    let started = tokio::time::Instant::now();
    let o = run(c).await;
    let took = started.elapsed();
    assert!(took >= RECONNECT_WITHIN, "{took:?}");
    assert!(
        took <= never_back,
        "a hub that does not answer ends the check like a runner that is not back: {took:?} against {never_back:?}"
    );
    let said = report_of(&o);
    assert!(
        said.contains("r1: not known whether it reconnected"),
        "{said}"
    );
    assert!(said.contains("could not read the pool"), "{said}");
    assert!(!said.contains("did not reconnect"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_missing_from_a_readable_pool_did_not_reconnect() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:other", "local:alex", Some("0.1.1"), true)];
    let o = run(c).await;
    let said = report_of(&o);
    assert!(said.contains("r1: did not reconnect within 60 s"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_back_on_another_version_is_named_with_it() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("r1: reconnected on version 0.1.0, not 0.1.1"),
        "{said}"
    );
    assert!(!said.contains("did not reconnect"), "{said}");
}

#[test]
fn report_lines_name_a_restarted_runner_that_did_not_reconnect() {
    let new = v("0.1.1 (protocol 1.0)");
    let lines = report_lines(
        &[],
        &[
            ("r1".to_string(), Reconnected::No),
            ("r2".to_string(), Reconnected::Yes),
        ],
        &new,
        true,
    );
    let all = lines.join("\n");
    assert!(all.contains("r1: did not reconnect within 60 s"), "{all}");
    assert!(!all.contains("r2") && !all.contains("protocol"), "{all}");
}

#[test]
fn report_lines_give_the_reason_a_restarted_runner_was_refused() {
    let new = v("0.1.1 (protocol 1.0)");
    let lines = report_lines(
        &[],
        &[(
            "r1".to_string(),
            Reconnected::Refused("the runner refuses to start: same OS user".into()),
        )],
        &new,
        false,
    );
    let all = lines.join("\n");
    assert!(
        all.contains("r1: did not reconnect within 60 s after the restart: the runner refuses to start: same OS user"),
        "{all}"
    );
}

fn runner_info(name: &str, machine: &str, version: Option<&str>) -> lr_proto::RunnerInfo {
    let caps = lr_proto::WireCapabilities {
        environment: None,
        os: None,
        secrets: Default::default(),
        job_env: Default::default(),
        platforms: Default::default(),
        mem_mb: 0,
        cpu: 0,
        disk_mb: 0,
        programs: Default::default(),
        tags: Default::default(),
        max_job_timeout_s: None,
        services: Default::default(),
        machine: Some(lr_core::MachineRef(machine.into())),
        accept_min_mem_mb: None,
        accept_min_free_disk_mb: None,
        cache_max_mb: None,
        cache_used_mb: None,
        cache_free_mb: None,
        service_mem_mb: Default::default(),
        commands: Default::default(),
        enforcement: None,
        version: version.map(String::from),
        enforce_limit: false,
        programs_missing: Default::default(),
    };
    lr_proto::RunnerInfo {
        zone: None,
        name: name.into(),
        online: true,
        caps,
        last_seen: None,
        free_mem_mb: 0,
        free_cpu: 0,
        held_tags: Vec::new(),
        services: Vec::new(),
        unmet: Vec::new(),
        liveness: None,
        silent_for_s: None,
        kind: None,
        pool: None,
        can_start_now: None,
        busy: None,
        unmanaged: None,
    }
}

#[test]
fn the_runners_of_this_installation_are_not_part_of_the_pool() {
    use lr_cli::commands::upgrade_pool::rows;
    let info = |name, machine, version| runner_info(name, machine, Some(version));
    let got = rows(
        vec![
            info("r1", "local:alex", "0.1.0"),
            info("local:r1", "local:alex", "0.1.0"),
            info("r1", "ci-9", "0.1.0"),
            info("peer", "ci-1", "0.1.0"),
        ],
        &["r1".to_string()],
    );
    let names: Vec<(&str, Option<&str>)> = got
        .iter()
        .map(|p| (p.name.as_str(), p.machine.as_deref()))
        .collect();
    assert_eq!(names, [("r1", Some("ci-9")), ("peer", Some("ci-1"))]);
    let mut declared = info("s1", "ci-1", "0.1.0");
    for (name, source, set) in [
        ("kc", "keychain", false),
        ("f", "file", false),
        ("e", "env", true),
    ] {
        declared.caps.secrets.insert(
            name.into(),
            lr_proto::WireSecret {
                source: source.into(),
                set,
                checked_at: None,
            },
        );
    }
    let got = rows(vec![declared], &[]);
    assert_eq!(
        got[0].unset_secrets,
        vec![("f".to_string(), "file".to_string())],
        "only a secret that has no value and is not in the keychain"
    );
}

struct BusySecond {
    applied: Mutex<Vec<String>>,
    busy_left: Mutex<usize>,
}

impl System for BusySecond {
    fn apply(&self, action: &Action) -> Result<(), String> {
        let text = action.to_string();
        if text.contains("second") {
            let mut left = self.busy_left.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Err("the file is busy".into());
            }
        }
        self.applied.lock().unwrap().push(text);
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn a_busy_second_binary_does_not_make_the_first_one_replaced_again() {
    let copy = |name: &str| Action::ReplaceBinary {
        from: std::path::PathBuf::from("new").join(name),
        to: std::path::PathBuf::from("installed").join(name),
    };
    let system = BusySecond {
        applied: Mutex::new(Vec::new()),
        busy_left: Mutex::new(3),
    };
    lr_cli::commands::upgrade_cmd::replace_binary(&system, &[copy("first"), copy("second")])
        .await
        .unwrap();
    let applied = system.applied.lock().unwrap().clone();
    assert_eq!(applied.len(), 2, "{applied:?}");
    assert!(applied[0].contains("first") && applied[1].contains("second"));
}

#[tokio::test(start_paused = true)]
async fn upgrade_cancel_lists_the_cancelled_and_the_queued_orders() {
    let mut c = busy_case();
    c.cancel = true;
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(o.said.iter().any(|l| l == "cancelling: j1"), "{:?}", o.said);
    assert!(
        o.said.iter().any(|l| l == "staying queued: j2, j3"),
        "{:?}",
        o.said
    );
    let waited = run(busy_case()).await;
    assert!(
        !waited.said.iter().any(|l| l.starts_with("cancelling:")),
        "{:?}",
        waited.said
    );
    let lines = busy().lines().join("\n");
    assert!(lines.contains("waiting orders: 2"), "{lines}");
    assert!(lines.contains("j2, j3"), "{lines}");
}

#[tokio::test(start_paused = true)]
async fn upgrade_cancel_names_only_the_jobs_of_the_runners_it_stops() {
    let mut c = busy_case();
    c.cancel = true;
    c.activity.running.push("j9 on r7 (tests)".into());
    c.activity.running_jobs.push(RunningJob {
        job: "j9".into(),
        runner: Some("r7".into()),
        running_ms: None,
    });
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(o.said.iter().any(|l| l == "cancelling: j1"), "{:?}", o.said);
    assert!(
        o.said.iter().any(|l| l == "still running elsewhere: j9"),
        "{:?}",
        o.said
    );
    let local = run({
        let mut c = busy_case();
        c.cancel = true;
        c
    })
    .await;
    assert!(
        !local
            .said
            .iter()
            .any(|l| l.starts_with("still running elsewhere")),
        "{:?}",
        local.said
    );
}

#[tokio::test(start_paused = true)]
async fn every_page_of_the_queue_is_read_and_listed() {
    let ids: Vec<String> = (1..=120).map(|i| format!("q{i}")).collect();
    let asked = Mutex::new(Vec::new());
    let (all, asked_ref) = (&ids, &asked);
    let read = pages(|cursor: Option<String>| async move {
        asked_ref.lock().unwrap().push(cursor.clone());
        let from: usize = cursor.map_or(0, |c| c.parse().unwrap());
        let to = (from + 50).min(all.len());
        let next = (to < all.len()).then(|| to.to_string());
        Ok((all[from..to].to_vec(), next))
    })
    .await
    .unwrap();
    assert_eq!(read.concat(), ids);
    assert_eq!(
        asked.lock().unwrap().clone(),
        vec![None, Some("50".to_string()), Some("100".to_string())]
    );
    let activity = Activity {
        queued: read.concat(),
        ..Activity::default()
    };
    let lines = activity.cancel_lines(&Default::default());
    assert_eq!(
        lines.last().unwrap(),
        &format!("staying queued: {}", ids.join(", "))
    );
    let stuck = pages(|_cursor: Option<String>| async {
        Ok((vec!["x".to_string()], Some("same".to_string())))
    })
    .await
    .unwrap();
    assert_eq!(
        stuck.len(),
        2,
        "a token that comes back unchanged ends the reading"
    );
}

#[test]
fn unmanaged_runners_are_not_part_of_the_pool() {
    use lr_cli::commands::upgrade_pool::rows;
    let mut actions = runner_info("gh-actions", "local:ci", None);
    actions.kind = Some(lr_proto::RunnerKind::Unmanaged);
    let mut joined = runner_info("dock", "ci-9", Some("0.1.0"));
    joined.kind = Some(lr_proto::RunnerKind::Joined);
    let got = rows(vec![actions, joined], &[]);
    let names: Vec<&str> = got.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["dock"]);
    let planned = plan_lines(&got, "0.22.0").join("\n");
    assert!(!planned.contains("gh-actions"), "{planned}");
    let reported = report_lines(&got, &[], &v("0.22.0 (protocol 2.0)"), false).join("\n");
    assert!(!reported.contains("gh-actions"), "{reported}");
}

#[test]
fn plan_lines_name_the_runners_that_do_not_report_secret_and_variable_names() {
    let pool = [
        peer("old", "ci-1", Some("0.17.2"), true),
        peer("unknown", "ci-2", None, true),
        peer("new", "ci-3", Some("0.21.0"), true),
        peer("gone", "ci-4", Some("0.10.0"), false),
    ];
    let planned = plan_lines(&pool, "0.22.0").join("\n");
    let line = planned
        .lines()
        .find(|l| l.contains("do not report the names of secrets and variables"))
        .unwrap_or_else(|| panic!("{planned}"));
    assert!(line.contains("old") && line.contains("unknown"), "{line}");
    assert!(!line.contains("new") && !line.contains("gone"), "{line}");
    let reported = report_lines(&pool, &[], &v("0.22.0 (protocol 2.0)"), false).join("\n");
    assert!(
        reported.contains("do not report the names of secrets and variables"),
        "{reported}"
    );
}

#[test]
fn the_plan_says_the_service_update_follows_and_what_agrees_to_it() {
    use lr_cli::commands::upgrade_cmd::BROKER_SERVICE_PLAN as plan;
    assert!(plan.contains("broker update-service"), "{plan}");
    assert!(
        plan.contains("while the roles are stopped this command updates it"),
        "{plan}"
    );
    assert!(
        plan.contains("--yes") && plan.contains("--no-elevate"),
        "{plan}"
    );
    assert!(!plan.contains("does not touch"), "{plan}");
}

#[test]
fn a_second_console_made_on_another_thread_does_not_wait_for_the_first() {
    use lr_cli::commands::confirm::Stdio;
    let _held = Stdio::new();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _other = Stdio::new();
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_secs(60)).is_ok(),
        "the rights prompt of the service step deadlocked on the standard input held by upgrade"
    );
}

#[tokio::test(start_paused = true)]
async fn a_step_that_never_answers_ends_after_its_limit() {
    use lr_cli::commands::down_cmd::within;
    use std::time::Duration;
    let (release, stuck) = std::sync::mpsc::channel::<()>();
    let started = tokio::time::Instant::now();
    let never = within(Duration::from_secs(300), move || {
        let _ = stuck.recv();
        7
    })
    .await;
    assert_eq!(never, None);
    assert_eq!(started.elapsed(), Duration::from_secs(300));
    drop(release);
}

#[tokio::test]
async fn a_step_that_finishes_returns_its_result_to_the_caller() {
    use lr_cli::commands::down_cmd::within;
    assert_eq!(
        within(std::time::Duration::from_secs(300), || 5).await,
        Some(5)
    );
}

#[test]
fn the_wait_names_the_runners_that_still_drain() {
    use std::time::Duration;
    let secs = Duration::from_secs;
    let (mut progress, _) = WaitProgress::start(&busy());
    let r1 = ["r1".to_string()];
    assert_eq!(
        progress
            .observe_with(&[job("j1", 12)], secs(60), &r1)
            .as_deref(),
        Some("waiting for 1 job, running 12 min; still draining: r1")
    );
    let line = progress.observe_with(&[], secs(70), &r1).unwrap();
    assert!(
        line.starts_with("the jobs have finished, waiting for the runners to stop: r1")
            && line.contains("cleanup hooks"),
        "{line}"
    );
}

#[test]
fn the_spinner_names_the_jobs_and_turns() {
    let jobs = [job("j1", 0), job("j2", 0)];
    assert_eq!(spinner_line(0, &jobs), "| waiting for 2 jobs: j1, j2");
    assert_eq!(spinner_line(1, &jobs[..1]), "/ waiting for 1 job: j1");
    assert_eq!(spinner_line(4, &[]), "| waiting for the runners to stop");
}

#[test]
fn the_line_after_the_wait_says_what_follows() {
    assert_eq!(
        after_wait_line(false, "hub, runner (r1)"),
        "after the jobs: the binary is replaced, then these start again: hub, runner (r1)"
    );
    assert_eq!(
        after_wait_line(true, "runner (r1)"),
        "after the jobs: the binary is replaced and the broker service updated, then these start again: runner (r1)"
    );
}

#[tokio::test(start_paused = true)]
async fn on_a_terminal_the_wait_shows_a_spinner_and_says_what_follows() {
    let mut c = busy_case();
    c.live = true;
    c.answers = 60;
    c.listed = Some(Vec::new());
    let o = run(c).await;
    assert!(!o.copies.is_empty(), "{:?}", o.result);
    assert!(
        o.said
            .iter()
            .any(|l| l.starts_with("after the jobs: the binary is replaced")),
        "{:?}",
        o.said
    );
    assert!(
        o.lived.iter().any(|l| l.starts_with('|')) && o.lived.iter().any(|l| l.starts_with('/')),
        "{:?}",
        o.lived
    );
    assert!(
        o.lived.iter().any(|l| l.ends_with("waiting for 1 job: j1")),
        "{:?}",
        o.lived
    );
    assert!(
        o.said
            .iter()
            .any(|l| l.starts_with("the jobs have finished")),
        "{:?}",
        o.said
    );
    assert!(
        o.lived
            .iter()
            .any(|l| l.ends_with("waiting for the runners to stop")),
        "{:?}",
        o.lived
    );
    assert_eq!(
        o.lived.last().map(String::as_str),
        Some(LIVE_END),
        "{:?}",
        o.lived
    );
}

#[tokio::test(start_paused = true)]
async fn on_a_terminal_the_wait_without_a_terminal_has_no_spinner() {
    let mut c = busy_case();
    c.answers = 60;
    let o = run(c).await;
    assert!(!o.copies.is_empty(), "{:?}", o.result);
    assert!(o.lived.is_empty(), "{:?}", o.lived);
    assert!(
        o.said
            .iter()
            .any(|l| l.starts_with("waiting for 1 job to finish")),
        "{:?}",
        o.said
    );
    assert!(
        !o.said.iter().any(|l| l.starts_with("after the jobs")),
        "{:?}",
        o.said
    );
}

fn service_case() -> Case {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.broker_service = true;
    c.starts_answer = true;
    c.answers = 3;
    c.listed = Some(Vec::new());
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    c
}

#[tokio::test(start_paused = true)]
async fn one_wait_and_the_service_is_updated_while_everything_is_stopped() {
    let o = run(service_case()).await;
    assert_eq!(o.result, Ok(0));
    assert_eq!(
        o.events,
        [
            "agree service",
            "drain r1",
            "stop hub",
            "replace",
            "update service",
            "start hub",
            "start runner"
        ]
    );
    assert_eq!((o.hub_stops, o.broker_stops), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn a_refused_service_update_still_starts_the_node() {
    let mut c = service_case();
    c.update_fails = true;
    let o = run(c).await;
    assert_eq!(
        o.result,
        Ok(0),
        "the exit code 2 comes from the service version"
    );
    assert!(
        o.said
            .iter()
            .any(|l| l.starts_with("warn  broker service not updated")),
        "{:?}",
        o.said
    );
    assert!(
        o.events
            .ends_with(&["start hub".into(), "start runner".into()]),
        "{:?}",
        o.events
    );
}

#[tokio::test(start_paused = true)]
async fn no_service_update_when_the_wait_is_interrupted_or_nobody_agreed() {
    let update = "update service".to_string();
    let mut c = service_case();
    c.answers = usize::MAX;
    c.interrupted = true;
    let o = run(c).await;
    assert!(!o.events.contains(&update), "{:?}", o.events);
    let mut c = service_case();
    c.agrees = false;
    let o = run(c).await;
    assert!(!o.copies.is_empty(), "the node itself is upgraded");
    assert!(!o.events.contains(&update), "{:?}", o.events);
}

#[tokio::test(start_paused = true)]
async fn a_failed_copy_leaves_the_service_alone_and_starts_the_node() {
    let mut c = service_case();
    c.copy_fails = true;
    let o = run(c).await;
    assert!(o.result.is_err());
    assert!(
        !o.events.contains(&"update service".to_string()),
        "{:?}",
        o.events
    );
    assert!(
        o.events
            .ends_with(&["start hub".into(), "start runner".into()]),
        "{:?}",
        o.events
    );
}

#[tokio::test(start_paused = true)]
async fn an_up_to_date_node_still_updates_an_old_service() {
    let mut c = case("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.broker_service = true;
    assert_eq!(run(c).await.events, ["agree service", "update service"]);
    let mut c = case("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.broker_service = true;
    c.dry_run = true;
    let o = run(c).await;
    assert!(o.events.is_empty(), "{:?}", o.events);
}

#[tokio::test(start_paused = true)]
async fn the_wait_promises_the_service_update_only_when_it_was_agreed() {
    for (agrees, promised) in [(true, true), (false, false)] {
        let mut c = service_case();
        c.live = true;
        c.agrees = agrees;
        c.answers = 60;
        let o = run(c).await;
        let line = o
            .said
            .iter()
            .find(|l| l.starts_with("after the jobs"))
            .unwrap_or_else(|| panic!("{:?}", o.said));
        assert_eq!(line.contains("the broker service updated"), promised);
        assert!(line.ends_with("hub, runner (r1)"), "{line}");
    }
}

struct SlowService {
    events: Arc<Mutex<Vec<String>>>,
    steps: std::sync::atomic::AtomicUsize,
    stopped: tokio::sync::mpsc::UnboundedSender<()>,
    go_on: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl System for SlowService {
    fn apply(&self, _action: &Action) -> Result<(), String> {
        match self.steps.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => {
                self.events.lock().unwrap().push("service stops".into());
                let _ = self.stopped.send(());
                let _ = self.go_on.lock().unwrap().recv();
            }
            1 => {}
            _ => self.events.lock().unwrap().push("service runs".into()),
        }
        Ok(())
    }
}

struct Prompt {
    clock: lr_abstractions::fakes::ManualClock,
    events: Arc<Mutex<Vec<String>>>,
    asked: tokio::sync::mpsc::UnboundedReceiver<()>,
    answer: std::sync::mpsc::Sender<()>,
    stopped: tokio::sync::mpsc::UnboundedReceiver<()>,
    go_on: std::sync::mpsc::Sender<()>,
    elevated: std::sync::mpsc::Receiver<Result<(), String>>,
    root: TempDir,
}

fn prompted_update() -> (Update, Prompt) {
    use lr_cli::commands::args::BrokerAction;
    use lr_cli::commands::down_cmd::{update_service_args, update_service_within};
    use lr_cli::commands::service_cmd::{update_service_before, Deadline};
    use lr_cli::commands::stop_window::StopWindow;
    use lr_cli::commands::{Cli, Command};
    let clock = lr_abstractions::fakes::ManualClock::new(lr_core::Timestamp(1_795_459_151_000));
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let root = TempDir::new("stop-window");
    let (asked_tx, asked) = tokio::sync::mpsc::unbounded_channel();
    let (answer, answered) = std::sync::mpsc::channel();
    let (stopped_tx, stopped) = tokio::sync::mpsc::unbounded_channel();
    let (go_on, wait) = std::sync::mpsc::channel();
    let (elevated_tx, elevated) = std::sync::mpsc::channel();
    let system = SlowService {
        events: events.clone(),
        steps: Default::default(),
        stopped: stopped_tx,
        go_on: Mutex::new(wait),
    };
    let (own, childs, dir) = (clock.clone(), clock.clone(), root.path().to_path_buf());
    let update = Box::pin(async move {
        update_service_within(&own, &dir, move |window| {
            let _ = asked_tx.send(());
            let _ = answered.recv();
            let layout = lr_cli::paths::Layout::new("state".into(), "config".into());
            let argv = update_service_args(&layout, window);
            let cli = <Cli as clap::Parser>::try_parse_from(
                std::iter::once("localrunner".to_string()).chain(argv),
            )
            .map_err(|e| e.to_string())?;
            let Command::Broker {
                action:
                    BrokerAction::UpdateService {
                        not_after: Some(not_after),
                        window: Some(dir),
                        ..
                    },
            } = cli.command
            else {
                return Err("another command".into());
            };
            let window = StopWindow {
                not_after: lr_core::Timestamp(not_after),
                dir,
            };
            let done = update_service_before(
                &Deadline {
                    window: Some(&window),
                    clock: &childs,
                },
                &system,
                lr_cli::os_service::Os::Linux,
                Path::new("new/localrunner"),
                Path::new("service/localrunner"),
                &|_| Some("0.1.0".into()),
                "0.1.1",
            )
            .map(|_| ());
            let _ = elevated_tx.send(done.clone());
            done.map(|()| 0)
        })
        .await
    });
    let prompt = Prompt {
        clock,
        events,
        asked,
        answer,
        stopped,
        go_on,
        elevated,
        root,
    };
    (update, prompt)
}

fn prompted_case() -> (Case, Prompt) {
    let (update, prompt) = prompted_update();
    let mut c = service_case();
    c.events = prompt.events.clone();
    c.update = Some(update);
    (c, prompt)
}

fn after_replace(events: &[String]) -> Vec<&str> {
    events
        .iter()
        .map(String::as_str)
        .skip_while(|e| *e != "replace")
        .skip_while(|e| *e == "replace")
        .collect()
}

#[tokio::test(start_paused = true)]
async fn the_roles_wait_for_an_update_of_the_service_that_outlasts_the_window() {
    use lr_cli::commands::down_cmd::SERVICES_WITHIN;
    let (case, mut p) = prompted_case();
    let (o, ()) = tokio::join!(run(case), async {
        p.asked.recv().await.unwrap();
        p.answer.send(()).unwrap();
        p.stopped.recv().await.unwrap();
        p.clock.wait_for_sleepers(1).await;
        p.clock.advance(SERVICES_WITHIN);
        p.clock.wait_for_sleepers(1).await;
        let so_far = p.events.lock().unwrap().clone();
        assert_eq!(after_replace(&so_far), ["update service", "service stops"]);
        p.go_on.send(()).unwrap();
    });
    assert_eq!(o.result, Ok(0));
    assert_eq!(
        after_replace(&o.events),
        [
            "update service",
            "service stops",
            "service runs",
            "start hub",
            "start runner"
        ]
    );
    assert!(
        !o.said.iter().any(|l| l.contains("service not updated")),
        "{:?}",
        o.said
    );
    assert_eq!(std::fs::read_dir(p.root.path()).unwrap().count(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_update_that_never_ends_is_reported_and_the_roles_start() {
    use lr_cli::commands::down_cmd::{SERVICES_WITHIN, SERVICE_UPDATE_WITHIN};
    let (case, mut p) = prompted_case();
    let (o, ()) = tokio::join!(run(case), async {
        p.asked.recv().await.unwrap();
        p.answer.send(()).unwrap();
        p.stopped.recv().await.unwrap();
        p.clock.wait_for_sleepers(1).await;
        p.clock.advance(SERVICES_WITHIN);
        p.clock.wait_for_sleepers(1).await;
        p.clock.advance(SERVICE_UPDATE_WITHIN);
    });
    assert_eq!(
        after_replace(&o.events),
        [
            "update service",
            "service stops",
            "start hub",
            "start runner"
        ]
    );
    assert!(
        o.said.iter().any(
            |l| l.contains("service not updated") && l.contains("did not finish within 1200 s")
        ),
        "{:?}",
        o.said
    );
    p.go_on.send(()).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_prompt_answered_after_the_roles_started_does_not_touch_the_service() {
    use lr_cli::commands::down_cmd::SERVICES_WITHIN;
    let (case, mut p) = prompted_case();
    let (o, ()) = tokio::join!(run(case), async {
        p.asked.recv().await.unwrap();
        p.clock.wait_for_sleepers(1).await;
        p.clock.advance(SERVICES_WITHIN);
    });
    let started = ["update service", "start hub", "start runner"];
    assert_eq!(after_replace(&o.events), started);
    assert!(
        o.said.iter().any(|l| l.contains("no answer within 300 s")),
        "{:?}",
        o.said
    );
    p.answer.send(()).unwrap();
    let late = p
        .elevated
        .recv_timeout(std::time::Duration::from_secs(60))
        .unwrap();
    assert!(late.unwrap_err().contains("the service was not touched"));
    assert_eq!(after_replace(&p.events.lock().unwrap()), started);
}

#[tokio::test(start_paused = true)]
async fn a_prompt_answered_in_time_updates_the_service_before_the_roles_start() {
    let (case, p) = prompted_case();
    p.answer.send(()).unwrap();
    p.go_on.send(()).unwrap();
    let o = run(case).await;
    assert_eq!(
        after_replace(&o.events),
        [
            "update service",
            "service stops",
            "service runs",
            "start hub",
            "start runner"
        ]
    );
}

#[test]
fn only_one_side_gets_the_stop_window() {
    use lr_cli::commands::stop_window::StopWindow;
    let clock = lr_abstractions::fakes::ManualClock::new(lr_core::Timestamp(1_795_459_151_000));
    let root = TempDir::new("stop-window-sides");
    let open =
        || StopWindow::open(root.path(), &clock, std::time::Duration::from_secs(300)).unwrap();
    let begun = open();
    assert_eq!(begun.begin(&clock), Ok(()));
    assert!(!begun.close(), "an update has begun");
    begun.remove();
    let closed = open();
    assert!(closed.close());
    let refused = closed.begin(&clock).unwrap_err();
    assert!(refused.contains("the service was not touched"), "{refused}");
    let removed = open();
    removed.clone().remove();
    assert!(removed.begin(&clock).is_err(), "no window, no update");
    for _ in 0..200 {
        let window = open();
        let gate = std::sync::Barrier::new(2);
        let (begins, closes) = std::thread::scope(|s| {
            let step = s.spawn(|| {
                gate.wait();
                window.begin(&clock).is_ok()
            });
            gate.wait();
            let closes = window.close();
            (step.join().unwrap(), closes)
        });
        assert!(begins != closes, "begins {begins}, closes {closes}");
        window.remove();
    }
}

#[test]
fn a_window_that_cannot_be_claimed_is_closed_and_no_update_begins() {
    use lr_cli::commands::stop_window::StopWindow;
    let clock = lr_abstractions::fakes::ManualClock::new(lr_core::Timestamp(1_795_459_151_000));
    let root = TempDir::new("stop-window-unclaimed");
    let window =
        StopWindow::open(root.path(), &clock, std::time::Duration::from_secs(300)).unwrap();
    std::fs::remove_dir(&window.dir).unwrap();
    std::fs::write(&window.dir, "").unwrap();
    assert!(window.close(), "no update has begun");
    let refused = window.begin(&clock).unwrap_err();
    assert!(refused.contains("has stopped waiting"), "{refused}");
}

fn hubless() -> Case {
    case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)")
}

#[tokio::test(start_paused = true)]
async fn the_dashboard_and_the_runner_services_start_from_the_installed_binary() {
    let installed = Path::new("bin").join(format!("localrunner{}", std::env::consts::EXE_SUFFIX));
    let mut c = hub_case();
    c.dashboard = true;
    let o = run(c).await;
    assert_eq!(o.started_from, vec![installed.clone()]);
    let mut c = hubless();
    c.service_runner = Some(Some(false));
    let o = run(c).await;
    assert_eq!(o.started_from, vec![installed]);
}

#[test]
fn a_channel_that_refuses_access_cannot_be_asked_and_keeps_the_reason() {
    for error in [
        "pipe: unreachable: pipe: Access is denied. (os error 5)",
        "/s.sock: unreachable: /s.sock: Permission denied (os error 13)",
        "pipe: refused: untrusted_server: the IPC endpoint belongs to S-1-5-80-1",
    ] {
        let LinkAnswer::Unaskable(why) = channel_failure(error) else {
            panic!("{error}");
        };
        assert!(
            why.contains("cannot be accessed") && why.contains(error),
            "{why}"
        );
    }
    for error in [
        "pipe: unreachable: pipe: The system cannot find the file specified. (os error 2)",
        "/s.sock: unreachable: /s.sock: Connection refused (os error 111)",
        "the server did not open the channel in time",
    ] {
        assert_eq!(channel_failure(error), LinkAnswer::Silent, "{error}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_control_socket_this_user_may_not_open_is_not_taken_for_a_starting_runner() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("denied-socket");
    let layout = with_runner(&dir);
    layout.prepare_own_ipc().unwrap();
    let principal = lr_net::current_os_principal().unwrap();
    let address = layout.runner_ipc(&principal, "r1");
    let _socket = std::os::unix::net::UnixListener::bind(&address).unwrap();
    std::fs::set_permissions(&address, std::fs::Permissions::from_mode(0o0)).unwrap();
    if std::os::unix::net::UnixStream::connect(&address).is_ok() {
        return;
    }
    let roles = IpcRoles {
        layout: &layout,
        principal,
        no_elevate: true,
        elevated_child: false,
        yes: false,
    };
    let answer = roles.runner_link("r1").await;
    assert!(
        matches!(&answer, LinkAnswer::Unaskable(why) if why.contains("cannot be accessed")),
        "{answer:?}"
    );
}

#[test]
fn the_user_of_a_runner_service_is_read_from_its_definition() {
    let unit = "[Service]\nType=simple\nUser=builder\nExecStart=/bin/x\n";
    assert_eq!(definition_user(Os::Linux, unit).as_deref(), Some("builder"));
    let plist = "<key>UserName</key>\n  <string>a&amp;b</string>\n";
    assert_eq!(definition_user(Os::MacOs, plist).as_deref(), Some("a&b"));
    assert_eq!(definition_user(Os::Linux, "[Service]\n"), None);
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_hanging_runner_does_not_hide_the_answer_of_the_next_one() {
    let mut c = hubless();
    c.running = running(false, false, &["r1", "r2"]);
    c.link_hangs = Some("r1");
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains(
            "r1: not known whether it reconnected: there is no hub, and its control channel did not answer within 60 s"
        ),
        "{said}"
    );
    assert!(!said.contains("r2:"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_secret_the_restarted_runner_has_no_value_for_is_named() {
    let mut c = hubless();
    c.link = LinkAnswer::Link {
        connected: true,
        version: Some("0.1.1".into()),
        unset_secrets: vec![("cargo_token".into(), "env".into())],
    };
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("runner r1: secret cargo_token (source env) has no value after the restart"),
        "{said}"
    );
    assert!(said.contains("localrunner doctor"), "{said}");
    assert!(!said.contains("localrunner runners"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_runner_that_says_it_is_back_ends_the_check_at_once() {
    let started = tokio::time::Instant::now();
    let o = run(hubless()).await;
    assert!(
        started.elapsed() < RECONNECT_WITHIN,
        "{:?}",
        started.elapsed()
    );
    let said = report_of(&o);
    assert!(said.trim_start().starts_with("ok"), "{said}");
    assert!(!said.contains("reconnect"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_runner_that_cannot_be_asked_is_reported_at_once() {
    for (link, why) in [
        (
            LinkAnswer::Unaskable("its service runs under its own account".into()),
            "its service runs under its own account",
        ),
        (
            answered(true, None),
            "its control channel does not report a version",
        ),
    ] {
        let mut c = hubless();
        c.link = link;
        let started = tokio::time::Instant::now();
        let o = run(c).await;
        assert!(
            started.elapsed() < RECONNECT_WITHIN,
            "{:?}",
            started.elapsed()
        );
        let said = report_of(&o);
        assert!(
            said.contains(&format!(
                "r1: not known whether it reconnected: there is no hub, and {why}"
            )),
            "{said}"
        );
        assert!(!said.contains("broker"), "{said}");
    }
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_silent_or_unconnected_runner_is_waited_for_and_named_as_asked() {
    for (link, line) in [
        (
            LinkAnswer::Silent,
            "r1: not known whether it reconnected: there is no hub, and its control channel did not answer within 60 s",
        ),
        (
            answered(false, Some("0.1.1")),
            "r1: did not reconnect within 60 s",
        ),
    ] {
        let mut c = hubless();
        c.link = link;
        let started = tokio::time::Instant::now();
        let o = run(c).await;
        assert!(
            started.elapsed() >= RECONNECT_WITHIN,
            "{:?}",
            started.elapsed()
        );
        let said = report_of(&o);
        assert!(said.contains(line), "{said}");
        assert!(!said.contains("listed no runners"), "{said}");
    }
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_runner_on_another_version_is_named_with_it() {
    let mut c = hubless();
    c.link = answered(true, Some("0.1.0"));
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("r1: reconnected on version 0.1.0, not 0.1.1"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_missing_secret_is_named_whatever_the_link_and_the_version() {
    for (connected, version) in [
        (false, Some("0.1.1")),
        (false, None),
        (true, None),
        (true, Some("0.1.0")),
    ] {
        let mut c = hubless();
        c.link = LinkAnswer::Link {
            connected,
            version: version.map(str::to_string),
            unset_secrets: vec![("cargo_token".into(), "env".into())],
        };
        let o = run(c).await;
        let said = report_of(&o);
        assert!(
            said.contains(
                "runner r1: secret cargo_token (source env) has no value after the restart"
            ),
            "connected={connected} version={version:?}: {said}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_missing_secret_is_not_lost_when_the_runner_falls_silent() {
    let mut c = hubless();
    c.link = LinkAnswer::Link {
        connected: false,
        version: Some("0.1.1".into()),
        unset_secrets: vec![("cargo_token".into(), "env".into())],
    };
    c.link_once = true;
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("runner r1: secret cargo_token (source env) has no value after the restart"),
        "{said}"
    );
}

fn installed_binary() -> PathBuf {
    Path::new("bin").join(format!("localrunner{}", std::env::consts::EXE_SUFFIX))
}

fn registered(dir: &Path) -> Registrations {
    Registrations::Known(vec![Registration {
        name: "gh".into(),
        dir: dir.display().to_string(),
        ttl_s: 7200,
    }])
}

fn hooks_of(dir: &Path) -> [String; 2] {
    let files = HookFiles::of(Os::current(), dir);
    [text(&files.started), text(&files.completed)]
}

fn old_hooks(dir: &Path, exe: &Path, flags: &HookFlags) {
    let files = write_hooks_with(Os::current(), dir, exe, "gh", flags).unwrap();
    let old = text(&files.started).replace(" --max-wait 3600s", "");
    assert!(!old.contains("--max-wait"), "{old}");
    put(&files.started, &old);
}

#[tokio::test(start_paused = true)]
async fn an_outdated_hook_is_written_again_with_its_directories_after_the_replacement() {
    let dir = TempDir::new("upgrade-hooks");
    let flags = HookFlags {
        state_dir: Some(dir.path().join("a state")),
        config_dir: Some(dir.path().join("it's config")),
        max_wait: None,
    };
    old_hooks(dir.path(), &installed_binary(), &flags);
    let mut c = hub_case();
    c.unmanaged = registered(dir.path());
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    let wanted = hook_texts(Os::current(), dir.path(), &installed_binary(), "gh", &flags);
    assert_eq!(hooks_of(dir.path()), wanted.map(|(_, text)| text));
    assert!(hooks_of(dir.path())[0].contains("--max-wait 3600s"));
    let said = report_of(&o);
    assert!(
        said.contains("unmanaged runner gh: job hooks written again"),
        "{said}"
    );
    let at = |what: &str| o.events.iter().position(|e| e == what).expect(what);
    assert!(at("replace") < at("read registrations"), "{:?}", o.events);
    assert_eq!(o.unmanaged_asked, [true]);
}

#[tokio::test(start_paused = true)]
async fn a_current_hook_is_left_alone_and_not_named() {
    let dir = TempDir::new("upgrade-hooks-current");
    let flags = HookFlags {
        max_wait: Some(std::time::Duration::from_secs(120)),
        ..HookFlags::default()
    };
    write_hooks_with(Os::current(), dir.path(), &installed_binary(), "gh", &flags).unwrap();
    let before = hooks_of(dir.path());
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    let o = run(c).await;
    assert_eq!(hooks_of(dir.path()), before);
    assert!(!report_of(&o).contains("gh"), "{}", report_of(&o));
    assert_eq!(o.unmanaged_asked, [false]);
}

#[tokio::test(start_paused = true)]
async fn a_hook_of_another_binary_is_not_touched_and_the_command_is_printed() {
    let dir = TempDir::new("upgrade-hooks-other");
    let other = Path::new("other").join("localrunner");
    old_hooks(dir.path(), &other, &HookFlags::default());
    let before = hooks_of(dir.path());
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    let o = run(c).await;
    assert_eq!(hooks_of(dir.path()), before);
    let said = report_of(&o);
    assert!(
        said.contains(&format!("another binary, {}", other.display())),
        "{said}"
    );
    assert!(
        said.contains("run: localrunner unmanaged add gh --kind actions --dir ")
            && said.contains("--ttl 7200s --max-wait 3600s"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_hook_edited_by_hand_is_not_touched_and_the_command_is_printed() {
    let dir = TempDir::new("upgrade-hooks-edited");
    old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
    let files = HookFiles::of(Os::current(), dir.path());
    put(
        &files.started,
        &format!("{}echo mine\n", text(&files.started)),
    );
    let before = hooks_of(dir.path());
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    let o = run(c).await;
    assert_eq!(hooks_of(dir.path()), before);
    let said = report_of(&o);
    assert!(
        said.contains("or it was edited") && said.contains("run: localrunner unmanaged add gh"),
        "{said}"
    );
}

#[cfg(windows)]
struct Locked(#[allow(dead_code)] std::fs::File);

#[cfg(windows)]
impl Locked {
    fn new(file: &Path) -> Locked {
        use std::os::windows::fs::OpenOptionsExt;
        let read_only = 1;
        let mut open = std::fs::OpenOptions::new();
        Locked(open.read(true).share_mode(read_only).open(file).unwrap())
    }
}

#[cfg(unix)]
struct Locked(PathBuf);

#[cfg(unix)]
impl Locked {
    fn new(file: &Path) -> Locked {
        let dir = file.parent().unwrap().to_path_buf();
        Locked::mode(&dir, 0o555);
        Locked(dir)
    }

    fn mode(dir: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

#[cfg(unix)]
impl Drop for Locked {
    fn drop(&mut self) {
        Locked::mode(&self.0, 0o755);
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test(start_paused = true)]
async fn a_file_next_to_a_hook_survives_its_rewrite() {
    let dir = TempDir::new("upgrade-hooks-neighbour");
    old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
    let files = HookFiles::of(Os::current(), dir.path());
    let hooks = files.started.parent().unwrap();
    let mut mine = files.started.as_os_str().to_owned();
    mine.push(".new");
    let mine = PathBuf::from(mine);
    put(&mine, "my draft");
    let names = names_in(hooks);
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    run(c).await;
    assert!(text(&files.started).contains("--max-wait 3600s"));
    assert_eq!(names_in(hooks), names);
    assert_eq!(text(&mine), "my draft");
}

#[tokio::test(start_paused = true)]
async fn a_hook_with_a_changed_log_or_a_repeated_flag_is_not_touched() {
    let changes = [
        ("localrunner-hook.log", "my.log"),
        (" --log ", " --max-wait 60s --max-wait 90s --log "),
        (" --log ", " --max-wait 1h --log "),
    ];
    for (from, to) in changes {
        let dir = TempDir::new("upgrade-hooks-changed");
        old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
        let files = HookFiles::of(Os::current(), dir.path());
        put(&files.started, &text(&files.started).replace(from, to));
        let before = hooks_of(dir.path());
        assert!(before[0].contains(to), "{}", before[0]);
        let mut c = hubless();
        c.unmanaged = registered(dir.path());
        let o = run(c).await;
        assert_eq!(hooks_of(dir.path()), before);
        let said = report_of(&o);
        assert!(
            said.contains("or it was edited") && said.contains("run: localrunner unmanaged add gh"),
            "{to}: {said}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_hook_that_cannot_be_written_is_named_with_the_command() {
    let dir = TempDir::new("upgrade-hooks-denied");
    old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
    let files = HookFiles::of(Os::current(), dir.path());
    let before = hooks_of(dir.path());
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    let locked = Locked::new(&files.started);
    let o = run(c).await;
    drop(locked);
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert_eq!(hooks_of(dir.path()), before);
    assert_eq!(names_in(files.started.parent().unwrap()).len(), 2);
    let said = report_of(&o);
    assert!(
        said.contains("job hooks not updated")
            && said.contains("run: localrunner unmanaged add gh"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn registrations_that_cannot_be_read_leave_a_hint() {
    let mut c = hubless();
    c.unmanaged = Registrations::Unknown("broker.db: access denied".into());
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("were not checked (broker.db: access denied)")
            && said.contains("localrunner doctor"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn no_hook_is_looked_at_when_nothing_is_replaced() {
    let mut dry = hubless();
    dry.dry_run = true;
    assert!(run(dry).await.unmanaged_asked.is_empty());
    let mut failed = hubless();
    failed.copy_fails = true;
    assert!(run(failed).await.unmanaged_asked.is_empty());
}

fn gh() -> Vec<Registration> {
    vec![Registration {
        name: "gh".into(),
        dir: "/opt/runner".into(),
        ttl_s: 60,
    }]
}

#[tokio::test(start_paused = true)]
async fn the_hub_is_asked_first_and_again_while_the_database_cannot_be_read() {
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let third = || {
        let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move { (n >= 2).then(gh) }
    };
    let denied = || Err("denied".to_string());
    let within = Some(std::time::Duration::from_secs(5));
    let found = first_known(third, denied, within).await;
    assert_eq!(found, Registrations::Known(gh()));
    let found = first_known(|| async { None }, denied, within).await;
    assert_eq!(found, Registrations::Unknown("denied".into()));
    let hangs = || std::future::pending::<Option<Vec<Registration>>>();
    let found = first_known(hangs, || Ok(gh()), within).await;
    assert_eq!(found, Registrations::Known(gh()));
    let found = first_known(|| async { panic!("no hub runs") }, || Ok(gh()), None).await;
    assert_eq!(found, Registrations::Known(gh()));
}

#[test]
fn a_pool_without_the_broker_of_this_machine_tells_no_registrations() {
    assert_eq!(from_pool(&[("vps".to_string(), Vec::new())]), None);
    let here = (lr_hub::LOCAL_BROKER.to_string(), Vec::new());
    assert_eq!(from_pool(&[here]), Some(Vec::new()));
}

#[tokio::test]
async fn registrations_are_read_from_the_database_and_an_unreadable_one_is_an_error() {
    use lr_abstractions::{BrokerStore, UnmanagedRow};
    let dir = TempDir::new("upgrade-hooks-db");
    assert_eq!(from_db(dir.path()), Ok(Vec::new()));
    assert!(!dir.path().join("broker.db").exists());
    let store = lr_store::SqliteBrokerStore::open(&dir.path().join("broker.db")).unwrap();
    let row = UnmanagedRow {
        name: "gh".into(),
        kind: "actions".into(),
        dir: Some("/opt/runner".into()),
        ttl_s: 60,
        registered_at: lr_core::Timestamp(1),
        last_hook_at: None,
        last_hook: None,
        label: None,
    };
    store.put_unmanaged(row).await.unwrap();
    drop(store);
    assert_eq!(from_db(dir.path()), Ok(gh()));
    let bad = TempDir::new("upgrade-hooks-bad-db");
    put(&bad.path().join("broker.db"), "not a database, only a text");
    assert!(from_db(bad.path()).unwrap_err().contains("broker.db"));
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_shell_that_reads_the_old_hook_keeps_reading_it_after_the_rewrite() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("upgrade-hooks-open");
    old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
    let files = HookFiles::of(Os::current(), dir.path());
    let before = text(&files.started);
    let mut open = std::fs::File::open(&files.started).unwrap();
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    run(c).await;
    assert_ne!(text(&files.started), before);
    let mut read = String::new();
    open.read_to_string(&mut read).unwrap();
    assert_eq!(read, before);
    let mode = std::fs::metadata(&files.started)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111, "{mode:o}");
}

fn whole_node_case() -> Case {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.running = running(true, true, &["r1"]);
    c.starts_answer = true;
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    c
}

fn proot_warnings(o: &Outcome) -> usize {
    o.said_err
        .iter()
        .filter(|l| l.contains("runs under proot"))
        .count()
}

#[tokio::test(start_paused = true)]
async fn upgrade_under_proot_warns_once_for_all_the_roles_it_starts() {
    let mut c = whole_node_case();
    c.env = vec![("PD_CONTAINER".to_string(), "proot-distro".to_string())];
    let o = run(c).await;
    assert!(o.started.len() >= 3, "{:?}", o.started);
    assert_eq!(proot_warnings(&o), 1, "{:?}", o.said_err);
    let plain = run(whole_node_case()).await;
    assert_eq!(proot_warnings(&plain), 0, "{:?}", plain.said_err);
}

#[tokio::test(start_paused = true)]
async fn a_node_without_a_hub_is_told_to_run_doctor_as_an_administrator() {
    let mut c = hubless();
    c.unmanaged = Registrations::Unknown("broker.db: access denied".into());
    let said = report_of(&run(c).await);
    assert!(
        said.contains("as an administrator") && said.contains("localrunner doctor --elevate"),
        "{said}"
    );
    assert!(!said.contains("while the hub runs"), "{said}");
    let mut c = hub_case();
    c.unmanaged = Registrations::Unknown("broker.db: access denied".into());
    let said = report_of(&run(c).await);
    assert!(said.contains("while the hub runs"), "{said}");
}

fn installed_service_case(owner: Owner) -> Case {
    let mut c = whole_node_case();
    c.broker_service = true;
    c.owner = owner;
    c
}

#[tokio::test(start_paused = true)]
async fn the_broker_service_of_another_installation_is_only_named() {
    use lr_cli::commands::upgrade_cmd::{BROKER_SERVICE_PLAN, FOREIGN_BROKER_SERVICE};
    for (old, new) in [
        ("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)"),
        ("0.1.0 (protocol 1.0)", "0.2.0 (protocol 2.0)"),
        ("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)"),
    ] {
        let mut c = installed_service_case(Owner::Another);
        (c.old, c.new) = (Some(old), new);
        let o = run(c).await;
        assert!(o.result.is_ok(), "{:?}", o.result);
        let named = o
            .said
            .iter()
            .filter(|l| *l == FOREIGN_BROKER_SERVICE)
            .count();
        assert_eq!(named, 1, "{:?}", o.said);
        assert!(
            !o.said.iter().any(|l| l == BROKER_SERVICE_PLAN),
            "{:?}",
            o.said
        );
        assert!(
            !o.events.iter().any(|e| e.contains("service")),
            "{:?}",
            o.events
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_broker_service_of_this_installation_is_offered_an_update() {
    use lr_cli::commands::upgrade_cmd::{BROKER_SERVICE_PLAN, FOREIGN_BROKER_SERVICE};
    for owner in [Owner::This, Owner::Unknown] {
        let o = run(installed_service_case(owner)).await;
        assert!(
            o.said.iter().any(|l| l == BROKER_SERVICE_PLAN),
            "{:?}",
            o.said
        );
        assert!(
            !o.said.iter().any(|l| l == FOREIGN_BROKER_SERVICE),
            "{:?}",
            o.said
        );
        assert!(
            o.events.iter().any(|e| e == "update service"),
            "{:?}",
            o.events
        );
    }
}

#[test]
fn the_real_roles_read_the_environment_of_this_shell() {
    use lr_cli::commands::down_cmd::{IpcRoles, Roles};
    let dir = TempDir::new("ipc-roles-env");
    let layout = with_runner(&dir);
    let roles = IpcRoles {
        layout: &layout,
        principal: lr_net::current_os_principal().unwrap(),
        no_elevate: true,
        elevated_child: false,
        yes: false,
    };
    assert!(std::env::var("PATH").is_ok());
    assert_eq!(roles.env("PATH"), std::env::var("PATH").ok());
    assert_eq!(roles.env("LOCALRUNNER_TEST_UNSET_VARIABLE"), None);
}    Some(definition_naming(state))
}

fn definition_naming(state: PathBuf) -> String {
struct Outcome {
    result: Result<i32, String>,
    copies: Vec<String>,
    told: Vec<(String, DownMode)>,
    reasons: Vec<Option<DrainReason>>,
    lock_seen: Vec<bool>,
    lock_left: bool,
    started: Vec<Vec<String>>,
    hub_stops: usize,
    broker_stops: usize,
    out: String,
    said: Vec<String>,
    said_err: Vec<String>,
    service_starts: Vec<Vec<String>>,
    dashboard_starts: usize,
    started_from: Vec<std::path::PathBuf>,
    lived: Vec<String>,
    events: Vec<String>,
    unmanaged_asked: Vec<bool>,
}

async fn run(case: Case) -> Outcome {
    let dir = TempDir::new("upgrade");
    let layout = with_runner(&dir);
    for name in &case.running.runners {
        std::fs::create_dir_all(layout.runner_dir(name)).unwrap();
    }
    let mut roles = FakeRoles::new(case.broker_service, case.answers);
    roles.agrees = case.agrees;
    roles.env = case.env.clone();
    roles.definition = service_definition(case.owner, &layout);
    roles.events = case.events.clone();
    roles.update = Mutex::new(case.update);
    roles.update_fails = case.update_fails;
    roles.service_runner = case.service_runner;
    roles.pool_hangs = case.pool_hangs;
    roles.back_after = case.back_after;
    roles.service_rights = case.service_rights;
    roles.dashboard = case.dashboard;
    roles.dashboard_fails = case.dashboard_fails;
    roles.is_live = case.live;
    roles.link = case.link.clone();
    roles.link_hangs = case.link_hangs.map(str::to_string);
    roles.link_once = case.link_once;
    roles.unmanaged = case.unmanaged.clone();
    *roles.listed.lock().unwrap() = case.listed.clone();
    *roles.unreadable.lock().unwrap() = case.unreadable.clone();
    *roles.outcomes.lock().unwrap() = case
        .outcomes
        .iter()
        .map(|(j, o)| (j.to_string(), o.to_string()))
        .collect();
    let lock = lr_cli::upgrade_lock::lock_path(&layout);
    *roles.lock_file.lock().unwrap() = Some(lock.clone());
    *roles.after_restart.lock().unwrap() = case.after_restart.clone();
    let system = Recorder {
        fail: case.copy_fails,
        events: roles.events.clone(),
        ..Recorder::default()
    };
    let started = Mutex::new(Vec::new());
    let start = |argv: &[String]| -> std::io::Result<u32> {
        started.lock().unwrap().push(argv.to_vec());
        let mut events = roles.events.lock().unwrap();
        events.push(format!("start {}", argv[0]));
        if case.starts_answer {
            let mut now = roles.answering.lock().unwrap();
            match argv[0].as_str() {
                "broker" => now.broker = true,
                "hub" => now.hub = true,
                _ => now.runners.extend(argv.get(3).cloned()),
            }
        }
        Ok(1)
    };
    let (old, new) = (case.old.map(v), v(case.new));
    let job = Job {
        layout: &layout,
        dir: Path::new("bin"),
        exe: Path::new("new/localrunner"),
        old: old.as_ref(),
        new: &new,
        running: &case.running,
        activity: &case.activity,
        pool: &case.pool,
        yes: case.yes,
        cancel: case.cancel,
        dry_run: case.dry_run,
        wait_timeout: case.wait_timeout,
    };
    let mut input = case.typed.as_bytes();
    let mut out = Vec::new();
    let mut console = Console {
        terminal: case.terminal,
        input: &mut input,
        out: &mut out,
    };
    let result = job
        .run(&roles, &system, &start, &mut console, async {
            if !case.interrupted {
                std::future::pending::<()>().await;
            }
        })
        .await;
    let told = roles.told.lock().unwrap().clone();
    let reasons = roles.reasons.lock().unwrap().clone();
    let lock_seen = roles.lock_seen.lock().unwrap().clone();
    let copies = system.applied.lock().unwrap().clone();
    let started = started.lock().unwrap().clone();
    let (hub_stops, broker_stops) = (
        roles.hub_stops.load(std::sync::atomic::Ordering::SeqCst),
        roles.broker_stops(),
    );
    let out = String::from_utf8_lossy(&out).into_owned();
    let service_starts = roles.service_starts.lock().unwrap().clone();
    let lived = roles.lived.lock().unwrap().clone();
    let mut events = roles.events.lock().unwrap().clone();
    events.dedup();
    let started_from = roles.started_from.lock().unwrap().clone();
    let unmanaged_asked = roles.unmanaged_asked.lock().unwrap().clone();
    Outcome {
        unmanaged_asked,
        started_from,
        result,
        copies,
        told,
        reasons,
        lock_seen,
        lock_left: lock.exists(),
        started,
        hub_stops,
        broker_stops,
        out,
        said: roles.said(),
        lived,
        events,
        said_err: roles.said_err(),
        service_starts,
        dashboard_starts: roles
            .dashboard_starts
            .load(std::sync::atomic::Ordering::SeqCst),
    }
}

fn answered(connected: bool, version: Option<&str>) -> LinkAnswer {
    LinkAnswer::Link {
        connected,
        version: version.map(str::to_string),
        unset_secrets: Vec::new(),
    }
}

fn case(old: &'static str, new: &'static str) -> Case {
    Case {
        old: Some(old),
        new,
        running: running(false, false, &["r1"]),
        activity: Activity::default(),
        yes: true,
        cancel: false,
        dry_run: false,
        terminal: false,
        typed: "",
        answers: 0,
        interrupted: false,
        wait_timeout: None,
        copy_fails: false,
        pool: Vec::new(),
        after_restart: Vec::new(),
        service_runner: None,
        pool_hangs: false,
        back_after: None,
        service_rights: true,
        dashboard: false,
        dashboard_fails: false,
        link: answered(true, new.split_whitespace().next()),
        link_hangs: None,
        link_once: false,
        unmanaged: Registrations::Known(Vec::new()),
        listed: Some(Vec::new()),
        unreadable: Vec::new(),
        outcomes: Vec::new(),
        live: false,
        broker_service: false,
        agrees: true,
        update_fails: false,
        starts_answer: false,
        update: None,
        events: Arc::default(),
        owner: Owner::Unknown,
        env: Vec::new(),
    }
}

fn hub_case() -> Case {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.running = running(true, false, &["r1"]);
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    c
}

#[tokio::test(start_paused = true)]
async fn a_running_dashboard_is_named_in_the_plan_and_started_again_and_the_old_link_is_not_repeated(
) {
    let mut c = hub_case();
    c.dashboard = true;
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert_eq!(o.dashboard_starts, 1);
    assert!(
        o.said
            .iter()
            .any(|l| l.contains("dashboard: started again") && l.contains("localrunner dashboard")),
        "{:?}",
        o.said
    );
    assert!(
        !o.said.join("\n").contains("token="),
        "the link with its secret is not printed again: {:?}",
        o.said
    );
}

#[tokio::test(start_paused = true)]
async fn a_dashboard_that_cannot_start_again_is_a_warning_with_the_command() {
    let mut c = hub_case();
    c.dashboard = true;
    c.dashboard_fails = true;
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(
        o.said.iter().any(
            |l| l.contains("dashboard: not started again (the port is busy)")
                && l.contains("localrunner dashboard")
        ),
        "{:?}",
        o.said
    );
}

#[tokio::test(start_paused = true)]
async fn no_dashboard_is_started_when_none_ran_or_on_a_dry_run() {
    let o = run(hub_case()).await;
    assert_eq!(o.dashboard_starts, 0);
    let mut c = hub_case();
    c.dashboard = true;
    c.dry_run = true;
    let o = run(c).await;
    assert_eq!(o.dashboard_starts, 0);
}

#[tokio::test(start_paused = true)]
async fn an_up_to_date_node_and_a_downgrade_change_nothing() {
    let same = run(case("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert_eq!(same.result, Ok(0));
    assert!(same.copies.is_empty() && same.told.is_empty());
    let back = run(case("0.1.1 (protocol 1.0)", "0.1.0 (protocol 1.0)")).await;
    assert!(back.result.unwrap_err().contains("older"));
    assert!(back.copies.is_empty() && back.told.is_empty());
}

#[tokio::test(start_paused = true)]
async fn without_yes_and_without_a_terminal_nothing_is_stopped() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.yes = false;
    let o = run(c).await;
    assert!(o.result.unwrap_err().ends_with("confirm with --yes"));
    assert!(o.copies.is_empty() && o.told.is_empty() && o.started.is_empty());
}

#[tokio::test(start_paused = true)]
async fn dry_run_prints_the_copy_and_touches_nothing() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.dry_run = true;
    c.yes = false;
    let o = run(c).await;
    assert_eq!(o.result, Ok(0));
    assert!(o.copies.is_empty() && o.told.is_empty() && o.started.is_empty());
}

#[tokio::test(start_paused = true)]
async fn upgrade_drains_the_runner_replaces_the_binary_and_starts_it_from_the_installed_one() {
    let o = run(case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert_eq!(o.told, vec![("r1".to_string(), DownMode::Drain)]);
    assert_eq!(
        o.copies.len(),
        if cfg!(windows) { 2 } else { 1 },
        "{:?}",
        o.copies
    );
    assert!(o.copies[0].contains("new") && o.copies[0].contains("bin"));
    assert_eq!(o.started.len(), 1, "{:?}", o.started);
    assert_eq!(&o.started[0][..3], ["runner", "run", "--name"]);
}

#[tokio::test(start_paused = true)]
async fn an_idle_node_is_only_replaced() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.running = running(false, false, &[]);
    let o = run(c).await;
    assert_eq!(o.result, Ok(0));
    assert!(o.told.is_empty() && o.started.is_empty());
    assert!(!o.copies.is_empty());
}

fn busy() -> Activity {
    Activity {
        running: vec!["j1 on r1 (tests)".into()],
        running_jobs: vec![RunningJob {
            job: "j1".into(),
            runner: Some("local:r1".into()),
            running_ms: Some(0),
        }],
        queued: vec!["j2".into(), "j3".into()],
        note: None,
        ..Activity::default()
    }
}

fn busy_case() -> Case {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.activity = busy();
    c
}

#[test]
fn the_activity_lines_name_running_jobs_and_the_waiting_orders() {
    let lines = busy().lines();
    assert_eq!(lines[0], "running jobs: 1");
    assert!(lines[1].contains("j1 on r1"));
    assert!(lines[2].starts_with("waiting orders: 2"));
    assert_eq!(Activity::default().lines(), ["no job runs or waits"]);
    let unknown = Activity {
        note: Some("the hub is not running".into()),
        ..Activity::default()
    };
    assert!(unknown.lines()[0].contains("hub"));
}

#[tokio::test(start_paused = true)]
async fn running_jobs_without_yes_and_without_a_terminal_stop_nothing() {
    let mut c = busy_case();
    c.yes = false;
    let o = run(c).await;
    let e = o.result.unwrap_err();
    assert!(e.contains("--yes") && e.contains("--cancel"), "{e}");
    assert!(o.told.is_empty() && o.copies.is_empty());
}

#[tokio::test(start_paused = true)]
async fn yes_waits_for_the_running_jobs_and_yes_cancel_cancels_them() {
    let wait = run(busy_case()).await;
    assert_eq!(wait.told, vec![("r1".to_string(), DownMode::Drain)]);
    let mut c = busy_case();
    c.cancel = true;
    let cancel = run(c).await;
    assert_eq!(cancel.told, vec![("r1".to_string(), DownMode::Cancel)]);
}

#[tokio::test(start_paused = true)]
async fn at_a_terminal_the_user_picks_wait_cancel_or_abort() {
    for (typed, told) in [
        ("w\n", Some(DownMode::Drain)),
        ("cancel\n", Some(DownMode::Cancel)),
        ("a\n", None),
        ("\n", None),
    ] {
        let mut c = busy_case();
        c.yes = false;
        c.terminal = true;
        c.typed = typed;
        let o = run(c).await;
        assert_eq!(o.told.first().map(|t| t.1), told, "{typed:?}: {:?}", o.out);
        assert!(o.out.contains("[w/c/N]: "), "{}", o.out);
        if told.is_none() {
            assert_eq!(o.result, Ok(1));
            assert!(o.out.ends_with("aborted\n"), "{}", o.out);
            assert!(o.copies.is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn ctrl_c_while_waiting_leaves_the_hub_the_broker_and_the_binary_alone() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = usize::MAX;
    c.interrupted = true;
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert!(!o.told.is_empty());
    assert!(o
        .told
        .iter()
        .all(|t| *t == ("r1".to_string(), DownMode::Drain)));
    assert_eq!((o.hub_stops, o.broker_stops), (0, 0));
    assert!(o.copies.is_empty());
    assert_eq!(
        o.started.len(),
        1,
        "runners that left come back: {:?}",
        o.started
    );
}

#[tokio::test(start_paused = true)]
async fn the_hub_and_the_broker_stop_after_the_runners_are_gone() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    let o = run(c).await;
    assert_eq!((o.hub_stops, o.broker_stops), (1, 1));
    assert!(!o.copies.is_empty());
}

#[tokio::test(start_paused = true)]
async fn upgrade_writes_the_lock_before_stopping_and_removes_it_after() {
    let o = run(case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(!o.lock_seen.is_empty() && o.lock_seen.iter().all(|seen| *seen));
    assert!(!o.lock_left);
}

#[tokio::test(start_paused = true)]
async fn the_lock_is_removed_after_a_failed_replacement() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.copy_fails = true;
    let o = run(c).await;
    assert!(o.result.is_err());
    assert!(!o.lock_left);
}

#[tokio::test(start_paused = true)]
async fn the_lock_is_removed_when_the_wait_is_interrupted() {
    let mut c = busy_case();
    c.answers = usize::MAX;
    c.interrupted = true;
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert!(o.lock_seen.iter().all(|seen| *seen));
    assert!(!o.lock_left);
}

#[tokio::test(start_paused = true)]
async fn no_lock_is_written_for_a_dry_run_or_an_up_to_date_node() {
    let mut dry = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    dry.dry_run = true;
    assert!(run(dry).await.lock_seen.is_empty());
    let same = run(case("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert!(same.lock_seen.is_empty() && !same.lock_left);
}

#[tokio::test(start_paused = true)]
async fn runners_are_stopped_with_the_upgrade_reason() {
    let o = run(case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)")).await;
    assert_eq!(o.reasons, vec![Some(DrainReason::Upgrade)]);
}

#[tokio::test(start_paused = true)]
async fn a_runner_that_answers_again_is_told_to_stop_again() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.answers = usize::MAX;
    c.wait_timeout = Some(std::time::Duration::from_secs(2));
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert!(o.told.len() > 1, "{:?}", o.told);
    assert!(o
        .told
        .iter()
        .all(|t| *t == ("r1".to_string(), DownMode::Drain)));
    assert!(o.reasons.iter().all(|r| *r == Some(DrainReason::Upgrade)));
}

#[tokio::test(start_paused = true)]
async fn wait_timeout_stops_the_wait_with_code_1_and_replaces_nothing() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = usize::MAX;
    c.wait_timeout = Some(std::time::Duration::from_secs(90));
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert_eq!((o.hub_stops, o.broker_stops), (0, 0));
    assert!(o.copies.is_empty());
    assert_eq!(
        o.started.len(),
        1,
        "runners that left come back: {:?}",
        o.started
    );
    assert!(!o.lock_left);
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_ends_before_the_timeout_replaces_the_binary() {
    let mut c = busy_case();
    c.answers = 3;
    c.wait_timeout = Some(std::time::Duration::from_secs(90));
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(!o.copies.is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_outcome_of_each_awaited_job_is_printed_when_the_wait_ends() {
    let mut c = busy_case();
    c.answers = 3;
    c.outcomes = vec![("j1", "passed, -")];
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(o.said.iter().any(|l| l == "j1: passed, -"), "{:?}", o.said);
    assert!(!o.copies.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_job_still_listed_as_running_after_its_runner_went_keeps_the_hub_and_the_broker_up() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = 3;
    c.listed = Some(vec![RunningJob {
        job: "j1".into(),
        runner: Some("local:r1".into()),
        running_ms: Some(0),
    }]);
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert_eq!((o.hub_stops, o.broker_stops), (0, 0));
    assert!(o.copies.is_empty(), "nothing is replaced: {:?}", o.copies);
    assert!(
        o.said_err
            .iter()
            .any(|l| l.contains("j1 still listed as running")),
        "{:?}",
        o.said_err
    );
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_job_list_after_the_wait_is_not_taken_for_an_empty_one() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = 3;
    c.listed = None;
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert_eq!((o.hub_stops, o.broker_stops), (0, 0));
    assert!(o.copies.is_empty(), "nothing is replaced: {:?}", o.copies);
    assert!(
        o.said_err.iter().any(|l| l.contains("could not be read")),
        "{:?}",
        o.said_err
    );
}

#[tokio::test(start_paused = true)]
async fn the_unreadable_broker_is_named_when_the_job_list_cannot_be_read() {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = 3;
    c.listed = None;
    c.unreadable = vec!["broker vps2 is unreachable".into()];
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert!(
        o.said_err
            .iter()
            .any(|l| l.contains("broker vps2 is unreachable")),
        "{:?}",
        o.said_err
    );
}

#[tokio::test(start_paused = true)]
async fn a_broker_that_does_not_answer_does_not_stop_the_upgrade_when_the_others_say_the_jobs_ended(
) {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.answers = 3;
    c.listed = Some(Vec::new());
    c.unreadable = vec!["broker vps2 is unreachable".into()];
    let o = run(c).await;
    assert!(
        !o.copies.is_empty(),
        "the binary is replaced: {:?}",
        o.said_err
    );
    assert!(
        o.said_err
            .iter()
            .any(|l| l.contains("broker vps2 is unreachable")),
        "the broker is named: {:?}",
        o.said_err
    );
}

#[test]
fn parse_duration_rejects_zero_and_garbage() {
    use std::time::Duration;
    assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
    assert_eq!(parse_duration("15m"), Ok(Duration::from_secs(900)));
    assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7200)));
    for bad in [
        "", "0s", "0m", "0h", "15", "m", "abc", "-5m", "1.5h", "5d", "1h30m",
    ] {
        assert!(parse_duration(bad).is_err(), "{bad:?} must be rejected");
    }
}

fn job(id: &str, running_min: u64) -> RunningJob {
    RunningJob {
        job: id.into(),
        runner: Some("local:r1".into()),
        running_ms: Some(running_min * 60_000),
    }
}

#[test]
fn the_wait_starts_with_the_count_the_pause_of_new_jobs_and_the_jobs() {
    let (_, lines) = WaitProgress::start(&busy());
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].starts_with("waiting for 1 job to finish"),
        "{lines:?}"
    );
    assert!(lines[0].contains("new jobs are not taken while upgrade waits"));
    assert_eq!(lines[1], "  j1 on r1 (tests)");
}

#[test]
fn the_wait_prints_on_a_change_and_once_a_minute_in_one_line() {
    use std::time::Duration;
    let secs = Duration::from_secs;
    let (mut progress, _) = WaitProgress::start(&busy());
    let one = [job("j1", 12)];
    assert_eq!(progress.observe(&one, secs(5)), None);
    assert_eq!(progress.observe(&one, secs(59)), None);
    assert_eq!(
        progress.observe(&one, secs(60)).as_deref(),
        Some("waiting for 1 job, running 12 min")
    );
    assert_eq!(progress.observe(&one, secs(119)), None);
    assert_eq!(
        progress.observe(&one, secs(120)).as_deref(),
        Some("waiting for 1 job, running 12 min")
    );
    let two = [job("j1", 13), job("j2", 1)];
    assert_eq!(
        progress.observe(&two, secs(125)).as_deref(),
        Some("waiting for 2 jobs, running 13 min"),
        "a new job prints at once, the longest run time is named"
    );
    assert_eq!(progress.observe(&two, secs(130)), None);
    assert_eq!(
        progress.observe(&[job("j2", 1)], secs(135)).as_deref(),
        Some("waiting for 1 job, running 1 min")
    );
    assert_eq!(
        progress.observe(&[], secs(140)).as_deref(),
        Some("the jobs have finished, waiting for the runners to stop")
    );
    assert_eq!(progress.observe(&[], secs(145)), None);
}

#[test]
fn a_long_wait_prints_few_lines_and_the_run_time_has_a_short_unit() {
    use std::time::Duration;
    let (mut progress, _) = WaitProgress::start(&busy());
    let lines = (1..=1800u64)
        .filter_map(|s| progress.observe(&[job("j1", 0)], Duration::from_secs(s)))
        .count();
    assert_eq!(lines, 30, "half an hour is one line a minute");
    let (mut p, _) = WaitProgress::start(&Activity::default());
    let long = RunningJob {
        running_ms: Some(3_900_000),
        ..job("j", 0)
    };
    assert_eq!(
        p.observe(&[long], Duration::from_secs(1)).as_deref(),
        Some("waiting for 1 job, running 1 h 05 min")
    );
    let short = RunningJob {
        running_ms: Some(40_000),
        ..job("k", 0)
    };
    assert_eq!(
        p.observe(&[short], Duration::from_secs(2)).as_deref(),
        Some("waiting for 1 job, running 40 s")
    );
}

fn put(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn replace_binary_puts_the_new_file_in_place_and_keeps_the_old_aside() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace");
    let (from, to) = (dir.path().join("new"), dir.path().join("localrunner"));
    put(&from, "new");
    put(&to, "old");
    OsSystem
        .apply(&Action::ReplaceBinary {
            from,
            to: to.clone(),
        })
        .unwrap();
    assert_eq!(text(&to), "new");
    assert_eq!(text(&dir.path().join("localrunner.old")), "old");
}

#[test]
fn replace_binary_removes_a_previous_aside_file_first() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace_twice");
    let (from, to) = (dir.path().join("new"), dir.path().join("localrunner"));
    put(&from, "new");
    put(&to, "old");
    put(&dir.path().join("localrunner.old"), "ancient");
    OsSystem
        .apply(&Action::ReplaceBinary {
            from,
            to: to.clone(),
        })
        .unwrap();
    assert_eq!(text(&to), "new");
    assert_eq!(text(&dir.path().join("localrunner.old")), "old");
}

#[test]
fn replace_binary_restores_the_old_file_when_the_copy_fails() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace_fails");
    let to = dir.path().join("localrunner");
    put(&to, "old");
    let failed = OsSystem.apply(&Action::ReplaceBinary {
        from: dir.path().join("missing"),
        to: to.clone(),
    });
    assert!(failed.is_err());
    assert_eq!(text(&to), "old");
    assert!(!dir.path().join("localrunner.old").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn replace_binary_replaces_a_file_that_a_process_is_executing() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace_busy");
    let (from, to) = (dir.path().join("new"), dir.path().join("localrunner"));
    put(&from, "new");
    std::fs::copy("/bin/sleep", &to).unwrap();
    let mut running = std::process::Command::new(&to).arg("30").spawn().unwrap();
    let busy = OsSystem.apply(&Action::Copy {
        from: from.clone(),
        to: to.clone(),
    });
    let replaced = OsSystem.apply(&Action::ReplaceBinary {
        from,
        to: to.clone(),
    });
    running.kill().unwrap();
    running.wait().unwrap();
    assert!(
        busy.is_err(),
        "a plain copy over the running file is refused"
    );
    replaced.unwrap();
    assert_eq!(text(&to), "new");
}

#[test]
fn replace_binary_installs_when_nothing_is_there_yet() {
    use lr_cli::os_service::OsSystem;
    let dir = TempDir::new("replace_fresh");
    let (from, to) = (dir.path().join("new"), dir.path().join("localrunner"));
    put(&from, "new");
    OsSystem
        .apply(&Action::ReplaceBinary {
            from,
            to: to.clone(),
        })
        .unwrap();
    assert_eq!(text(&to), "new");
    assert!(!dir.path().join("localrunner.old").exists());
}

#[test]
fn a_leftover_aside_file_is_removed_and_a_missing_one_is_not_an_error() {
    use lr_cli::os_service::remove_leftover;
    let dir = TempDir::new("leftover");
    let binary = dir.path().join("localrunner");
    remove_leftover(&binary);
    put(&dir.path().join("localrunner.old"), "old");
    remove_leftover(&binary);
    assert!(!dir.path().join("localrunner.old").exists());
}

#[test]
fn the_plan_says_open_clients_keep_the_old_version() {
    assert!(
        lr_cli::commands::upgrade_cmd::KEEP_OLD_NOTE.contains("keep running on the old version")
    );
}

#[test]
fn the_upgrade_plan_replaces_the_binary_and_never_copies_over_it() {
    use lr_cli::commands::setup::upgrade_plan;
    let plan = upgrade_plan(PathBuf::from("/new/localrunner"), PathBuf::from("/bin"));
    assert!(!plan.is_empty());
    assert!(plan
        .iter()
        .all(|a| matches!(a, Action::ReplaceBinary { .. })));
    assert!(upgrade_plan(PathBuf::from("/bin/localrunner"), PathBuf::from("/bin")).is_empty());
}

fn peer(name: &str, machine: &str, version: Option<&str>, online: bool) -> PoolRunner {
    PoolRunner {
        name: name.into(),
        machine: Some(machine.into()),
        version: version.map(String::from),
        online,
        kind: Kind::Unknown,
        unset_secrets: Vec::new(),
    }
}

fn with_unset(mut r: PoolRunner, secrets: &[(&str, &str)]) -> PoolRunner {
    r.unset_secrets = secrets
        .iter()
        .map(|(n, s)| (n.to_string(), s.to_string()))
        .collect();
    r
}

#[test]
fn plan_lines_list_other_machines_with_versions_and_say_they_are_not_touched() {
    let pool = [
        peer("linux", "ci-1", Some("0.1.0"), true),
        peer("old", "ci-2", None, true),
    ];
    let lines = plan_lines(&pool, "0.1.1");
    let all = lines.join("\n");
    assert!(all.contains("not touched"), "{all}");
    assert!(
        all.contains("linux") && all.contains("ci-1") && all.contains("0.1.0"),
        "{all}"
    );
    assert!(all.contains("old") && all.contains("unknown"), "{all}");
    assert!(plan_lines(&[], "0.1.1").is_empty());
}

#[test]
fn a_runner_that_joined_from_another_machine_is_not_called_an_unknown_machine() {
    let joined = PoolRunner {
        name: "dock".into(),
        machine: None,
        version: Some("0.12.0".into()),
        online: true,
        kind: Kind::Unknown,
        unset_secrets: Vec::new(),
    };
    let planned = plan_lines(std::slice::from_ref(&joined), "0.14.0").join("\n");
    assert!(
        planned.contains(
            "dock: version 0.12.0 (joined from another machine), run `localrunner upgrade` there"
        ),
        "{planned}"
    );
    let reported = report_lines(&[joined], &[], &v("0.14.0 (protocol 2.0)"), false).join("\n");
    assert!(!reported.contains("unknown machine"), "{reported}");
    assert!(reported.contains("joined"), "{reported}");
}

#[test]
fn report_lines_name_runners_still_on_another_version() {
    let pool = [
        peer("linux", "ci-1", Some("0.1.0"), true),
        peer("same", "ci-2", Some("0.1.1"), true),
    ];
    let lines = report_lines(&pool, &[], &v("0.1.1 (protocol 1.0)"), false);
    let all = lines.join("\n");
    assert!(
        all.contains("linux") && all.contains("0.1.0") && all.contains("ci-1"),
        "{all}"
    );
    assert!(all.contains("localrunner upgrade"), "{all}");
    assert!(!all.contains("same"), "{all}");
}

#[test]
fn report_lines_say_a_protocol_change_breaks_them() {
    let pool = [peer("linux", "ci-1", Some("0.1.0"), true)];
    let all = report_lines(&pool, &[], &v("0.2.0 (protocol 2.0)"), true).join("\n");
    assert!(all.contains("protocol"), "{all}");
    let quiet = report_lines(&pool, &[], &v("0.1.1 (protocol 1.0)"), false).join("\n");
    assert!(!quiet.contains("protocol"), "{quiet}");
}

#[test]
fn report_lines_mark_container_and_offline_runners_manual_step() {
    let mut boxed = peer("box", "172.17.0.2", Some("0.1.0"), true);
    boxed.kind = Kind::Container;
    let pool = [boxed, peer("away", "ci-3", Some("0.1.0"), false)];
    let all = report_lines(&pool, &[], &v("0.1.1 (protocol 1.0)"), false).join("\n");
    assert!(all.contains("box") && all.contains("manual step"), "{all}");
    assert!(
        all.contains("away") && all.contains("not updated: offline"),
        "{all}"
    );
}

#[test]
fn plan_lines_list_only_the_runners_that_are_not_on_the_new_version() {
    let pool = [
        peer("done", "ci-1", Some("0.1.1"), true),
        peer("away", "ci-2", Some("0.1.0"), false),
        peer("late", "ci-3", Some("0.1.0"), true),
        peer("parked", "ci-4", Some("0.1.1"), false),
    ];
    let all = plan_lines(&pool, "0.1.1").join("\n");
    assert!(all.contains("away") && all.contains("offline"), "{all}");
    assert!(all.contains("late"), "{all}");
    assert!(!all.contains("done") && !all.contains("parked"), "{all}");
}

#[test]
fn no_lines_when_every_runner_is_on_the_new_version() {
    let pool = [peer("a", "m1", Some("0.1.1"), true)];
    assert!(plan_lines(&pool, "0.1.1").is_empty());
    assert!(report_lines(&pool, &[], &v("0.1.1 (protocol 1.0)"), true).is_empty());
    assert!(report_lines(&[], &[], &v("0.1.1 (protocol 1.0)"), false).is_empty());
}

fn report_of(o: &Outcome) -> String {
    let at = o
        .said
        .iter()
        .position(|l| {
            l.trim_start_matches("ok")
                .trim_start_matches("fail")
                .trim_start()
                .starts_with("upgraded to")
        })
        .unwrap_or_else(|| panic!("no report in {:?}", o.said));
    o.said[at..].join("\n")
}

#[tokio::test(start_paused = true)]
async fn a_restarted_runner_of_this_installation_is_not_reported_as_still_on_the_old_version() {
    let mut c = hub_case();
    c.pool = vec![
        peer("local:r1", "local:alex", Some("0.1.0"), true),
        peer("linux", "ci-1", Some("0.1.0"), true),
    ];
    c.after_restart = vec![
        peer("local:r1", "local:alex", Some("0.1.1"), true),
        peer("linux", "ci-1", Some("0.1.0"), true),
    ];
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    let said = report_of(&o);
    assert!(!said.contains("r1"), "{said}");
    assert!(said.contains("linux on ci-1: still on 0.1.0"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_restarted_runner_is_warned_about_a_secret_it_reports_without_a_value_and_only_then() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![with_unset(
        peer("local:r1", "local:alex", Some("0.1.1"), true),
        &[("cargo_token", "env")],
    )];
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    let said = report_of(&o);
    assert!(
        said.contains("runner r1: secret cargo_token (source env) has no value after the restart"),
        "{said}"
    );
    assert!(!said.contains("not set here"), "{said}");
    let mut quiet = hub_case();
    quiet.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    quiet.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    let o = run(quiet).await;
    assert!(!report_of(&o).contains("has no value"), "{:?}", o.said);
    assert!(
        !o.said.join("\n").contains("warning: runner r1: secret"),
        "no warning before the restart: {:?}",
        o.said
    );
}

#[test]
fn a_runner_that_did_not_come_back_or_keeps_its_secret_in_the_keychain_is_not_judged_on_secrets() {
    let listed = [with_unset(
        peer("local:r1", "local:alex", Some("0.1.1"), true),
        &[("t", "env")],
    )];
    let back = unset_secret_lines(&listed, &[("r1".into(), Reconnected::No)]);
    assert!(back.is_empty(), "{back:?}");
    let other = unset_secret_lines(
        &listed,
        &[("r1".into(), Reconnected::OtherVersion("0.1.0".into()))],
    );
    assert_eq!(other.len(), 1, "{other:?}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_service_is_not_started_again_nor_waited_for_and_its_restart_is_named() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.service_runner = Some(Some(true));
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    let started = tokio::time::Instant::now();
    let o = run(c).await;
    assert_eq!(o.result, Ok(0), "the upgrade itself succeeded");
    assert!(
        started.elapsed() < RECONNECT_WITHIN,
        "{:?}",
        started.elapsed()
    );
    assert!(o.started.is_empty(), "no user copy: {:?}", o.started);
    let said = o.said.join("\n");
    assert!(
        said.contains("runner r1 runs as the OS service")
            && said.contains("asks for administrator rights"),
        "{said}"
    );
    assert!(!said.contains("did not reconnect"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_service_is_started_again_after_the_binary_is_replaced_and_the_summary_says_so() {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.service_runner = Some(Some(false));
    let o = run(c).await;
    assert_eq!(o.result, Ok(0));
    assert_eq!(o.service_starts, vec![vec!["r1".to_string()]]);
    let said = report_of(&o);
    assert!(said.contains("runner r1: OS service"), "{said}");
    assert!(said.contains("restarted"), "{said}");
    assert!(said.trim_start().starts_with("ok"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_service_left_stopped_ends_with_code_1_a_failed_result_and_the_command_to_start_it(
) {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.service_runner = Some(Some(false));
    c.service_rights = false;
    let o = run(c).await;
    assert_eq!(o.result, Ok(1));
    assert_eq!(o.service_starts, vec![vec!["r1".to_string()]]);
    let said = report_of(&o);
    assert!(said.trim_start().starts_with("fail"), "{said}");
    assert!(!said.contains("\nok"), "{said}");
    let last = said.lines().rfind(|l| l.contains("is stopped")).unwrap();
    assert!(
        last.contains("runner r1")
            && last.contains("is stopped")
            && last.contains("as administrator:"),
        "{last}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_runner_that_did_not_reconnect_is_named() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.0"), false)];
    let started = tokio::time::Instant::now();
    let o = run(c).await;
    assert!(
        started.elapsed() >= RECONNECT_WITHIN,
        "{:?}",
        started.elapsed()
    );
    let said = report_of(&o);
    assert!(said.contains("r1: did not reconnect within 60 s"), "{said}");
    assert!(!said.contains("still on"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_that_needs_longer_than_the_old_limit_to_start_is_not_reported_missing() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    c.back_after = Some(std::time::Duration::from_secs(30));
    let o = run(c).await;
    let said = report_of(&o);
    assert!(!said.contains("did not reconnect"), "{said}");
    assert!(said.trim_start().starts_with("ok"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_hub_that_does_not_answer_ends_the_reconnect_check_within_the_bound() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    let mut silent = hub_case();
    silent.pool = c.pool.clone();
    silent.after_restart = Vec::new();
    let started = tokio::time::Instant::now();
    run(silent).await;
    let never_back = started.elapsed();
    c.pool_hangs = true;
    let started = tokio::time::Instant::now();
    let o = run(c).await;
    let took = started.elapsed();
    assert!(took >= RECONNECT_WITHIN, "{took:?}");
    assert!(
        took <= never_back,
        "a hub that does not answer ends the check like a runner that is not back: {took:?} against {never_back:?}"
    );
    let said = report_of(&o);
    assert!(
        said.contains("r1: not known whether it reconnected"),
        "{said}"
    );
    assert!(said.contains("could not read the pool"), "{said}");
    assert!(!said.contains("did not reconnect"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_missing_from_a_readable_pool_did_not_reconnect() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:other", "local:alex", Some("0.1.1"), true)];
    let o = run(c).await;
    let said = report_of(&o);
    assert!(said.contains("r1: did not reconnect within 60 s"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_runner_back_on_another_version_is_named_with_it() {
    let mut c = hub_case();
    c.pool = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.0"), true)];
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("r1: reconnected on version 0.1.0, not 0.1.1"),
        "{said}"
    );
    assert!(!said.contains("did not reconnect"), "{said}");
}

#[test]
fn report_lines_name_a_restarted_runner_that_did_not_reconnect() {
    let new = v("0.1.1 (protocol 1.0)");
    let lines = report_lines(
        &[],
        &[
            ("r1".to_string(), Reconnected::No),
            ("r2".to_string(), Reconnected::Yes),
        ],
        &new,
        true,
    );
    let all = lines.join("\n");
    assert!(all.contains("r1: did not reconnect within 60 s"), "{all}");
    assert!(!all.contains("r2") && !all.contains("protocol"), "{all}");
}

#[test]
fn report_lines_give_the_reason_a_restarted_runner_was_refused() {
    let new = v("0.1.1 (protocol 1.0)");
    let lines = report_lines(
        &[],
        &[(
            "r1".to_string(),
            Reconnected::Refused("the runner refuses to start: same OS user".into()),
        )],
        &new,
        false,
    );
    let all = lines.join("\n");
    assert!(
        all.contains("r1: did not reconnect within 60 s after the restart: the runner refuses to start: same OS user"),
        "{all}"
    );
}

fn runner_info(name: &str, machine: &str, version: Option<&str>) -> lr_proto::RunnerInfo {
    let caps = lr_proto::WireCapabilities {
        environment: None,
        os: None,
        secrets: Default::default(),
        job_env: Default::default(),
        platforms: Default::default(),
        mem_mb: 0,
        cpu: 0,
        disk_mb: 0,
        programs: Default::default(),
        tags: Default::default(),
        max_job_timeout_s: None,
        services: Default::default(),
        machine: Some(lr_core::MachineRef(machine.into())),
        accept_min_mem_mb: None,
        accept_min_free_disk_mb: None,
        cache_max_mb: None,
        cache_used_mb: None,
        cache_free_mb: None,
        service_mem_mb: Default::default(),
        commands: Default::default(),
        enforcement: None,
        version: version.map(String::from),
        enforce_limit: false,
        programs_missing: Default::default(),
    };
    lr_proto::RunnerInfo {
        zone: None,
        name: name.into(),
        online: true,
        caps,
        last_seen: None,
        free_mem_mb: 0,
        free_cpu: 0,
        held_tags: Vec::new(),
        services: Vec::new(),
        unmet: Vec::new(),
        liveness: None,
        silent_for_s: None,
        kind: None,
        pool: None,
        can_start_now: None,
        busy: None,
        unmanaged: None,
    }
}

#[test]
fn the_runners_of_this_installation_are_not_part_of_the_pool() {
    use lr_cli::commands::upgrade_pool::rows;
    let info = |name, machine, version| runner_info(name, machine, Some(version));
    let got = rows(
        vec![
            info("r1", "local:alex", "0.1.0"),
            info("local:r1", "local:alex", "0.1.0"),
            info("r1", "ci-9", "0.1.0"),
            info("peer", "ci-1", "0.1.0"),
        ],
        &["r1".to_string()],
    );
    let names: Vec<(&str, Option<&str>)> = got
        .iter()
        .map(|p| (p.name.as_str(), p.machine.as_deref()))
        .collect();
    assert_eq!(names, [("r1", Some("ci-9")), ("peer", Some("ci-1"))]);
    let mut declared = info("s1", "ci-1", "0.1.0");
    for (name, source, set) in [
        ("kc", "keychain", false),
        ("f", "file", false),
        ("e", "env", true),
    ] {
        declared.caps.secrets.insert(
            name.into(),
            lr_proto::WireSecret {
                source: source.into(),
                set,
                checked_at: None,
            },
        );
    }
    let got = rows(vec![declared], &[]);
    assert_eq!(
        got[0].unset_secrets,
        vec![("f".to_string(), "file".to_string())],
        "only a secret that has no value and is not in the keychain"
    );
}

struct BusySecond {
    applied: Mutex<Vec<String>>,
    busy_left: Mutex<usize>,
}

impl System for BusySecond {
    fn apply(&self, action: &Action) -> Result<(), String> {
        let text = action.to_string();
        if text.contains("second") {
            let mut left = self.busy_left.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Err("the file is busy".into());
            }
        }
        self.applied.lock().unwrap().push(text);
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn a_busy_second_binary_does_not_make_the_first_one_replaced_again() {
    let copy = |name: &str| Action::ReplaceBinary {
        from: std::path::PathBuf::from("new").join(name),
        to: std::path::PathBuf::from("installed").join(name),
    };
    let system = BusySecond {
        applied: Mutex::new(Vec::new()),
        busy_left: Mutex::new(3),
    };
    lr_cli::commands::upgrade_cmd::replace_binary(&system, &[copy("first"), copy("second")])
        .await
        .unwrap();
    let applied = system.applied.lock().unwrap().clone();
    assert_eq!(applied.len(), 2, "{applied:?}");
    assert!(applied[0].contains("first") && applied[1].contains("second"));
}

#[tokio::test(start_paused = true)]
async fn upgrade_cancel_lists_the_cancelled_and_the_queued_orders() {
    let mut c = busy_case();
    c.cancel = true;
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(o.said.iter().any(|l| l == "cancelling: j1"), "{:?}", o.said);
    assert!(
        o.said.iter().any(|l| l == "staying queued: j2, j3"),
        "{:?}",
        o.said
    );
    let waited = run(busy_case()).await;
    assert!(
        !waited.said.iter().any(|l| l.starts_with("cancelling:")),
        "{:?}",
        waited.said
    );
    let lines = busy().lines().join("\n");
    assert!(lines.contains("waiting orders: 2"), "{lines}");
    assert!(lines.contains("j2, j3"), "{lines}");
}

#[tokio::test(start_paused = true)]
async fn upgrade_cancel_names_only_the_jobs_of_the_runners_it_stops() {
    let mut c = busy_case();
    c.cancel = true;
    c.activity.running.push("j9 on r7 (tests)".into());
    c.activity.running_jobs.push(RunningJob {
        job: "j9".into(),
        runner: Some("r7".into()),
        running_ms: None,
    });
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert!(o.said.iter().any(|l| l == "cancelling: j1"), "{:?}", o.said);
    assert!(
        o.said.iter().any(|l| l == "still running elsewhere: j9"),
        "{:?}",
        o.said
    );
    let local = run({
        let mut c = busy_case();
        c.cancel = true;
        c
    })
    .await;
    assert!(
        !local
            .said
            .iter()
            .any(|l| l.starts_with("still running elsewhere")),
        "{:?}",
        local.said
    );
}

#[tokio::test(start_paused = true)]
async fn every_page_of_the_queue_is_read_and_listed() {
    let ids: Vec<String> = (1..=120).map(|i| format!("q{i}")).collect();
    let asked = Mutex::new(Vec::new());
    let (all, asked_ref) = (&ids, &asked);
    let read = pages(|cursor: Option<String>| async move {
        asked_ref.lock().unwrap().push(cursor.clone());
        let from: usize = cursor.map_or(0, |c| c.parse().unwrap());
        let to = (from + 50).min(all.len());
        let next = (to < all.len()).then(|| to.to_string());
        Ok((all[from..to].to_vec(), next))
    })
    .await
    .unwrap();
    assert_eq!(read.concat(), ids);
    assert_eq!(
        asked.lock().unwrap().clone(),
        vec![None, Some("50".to_string()), Some("100".to_string())]
    );
    let activity = Activity {
        queued: read.concat(),
        ..Activity::default()
    };
    let lines = activity.cancel_lines(&Default::default());
    assert_eq!(
        lines.last().unwrap(),
        &format!("staying queued: {}", ids.join(", "))
    );
    let stuck = pages(|_cursor: Option<String>| async {
        Ok((vec!["x".to_string()], Some("same".to_string())))
    })
    .await
    .unwrap();
    assert_eq!(
        stuck.len(),
        2,
        "a token that comes back unchanged ends the reading"
    );
}

#[test]
fn unmanaged_runners_are_not_part_of_the_pool() {
    use lr_cli::commands::upgrade_pool::rows;
    let mut actions = runner_info("gh-actions", "local:ci", None);
    actions.kind = Some(lr_proto::RunnerKind::Unmanaged);
    let mut joined = runner_info("dock", "ci-9", Some("0.1.0"));
    joined.kind = Some(lr_proto::RunnerKind::Joined);
    let got = rows(vec![actions, joined], &[]);
    let names: Vec<&str> = got.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["dock"]);
    let planned = plan_lines(&got, "0.22.0").join("\n");
    assert!(!planned.contains("gh-actions"), "{planned}");
    let reported = report_lines(&got, &[], &v("0.22.0 (protocol 2.0)"), false).join("\n");
    assert!(!reported.contains("gh-actions"), "{reported}");
}

#[test]
fn plan_lines_name_the_runners_that_do_not_report_secret_and_variable_names() {
    let pool = [
        peer("old", "ci-1", Some("0.17.2"), true),
        peer("unknown", "ci-2", None, true),
        peer("new", "ci-3", Some("0.21.0"), true),
        peer("gone", "ci-4", Some("0.10.0"), false),
    ];
    let planned = plan_lines(&pool, "0.22.0").join("\n");
    let line = planned
        .lines()
        .find(|l| l.contains("do not report the names of secrets and variables"))
        .unwrap_or_else(|| panic!("{planned}"));
    assert!(line.contains("old") && line.contains("unknown"), "{line}");
    assert!(!line.contains("new") && !line.contains("gone"), "{line}");
    let reported = report_lines(&pool, &[], &v("0.22.0 (protocol 2.0)"), false).join("\n");
    assert!(
        reported.contains("do not report the names of secrets and variables"),
        "{reported}"
    );
}

#[test]
fn the_plan_says_the_service_update_follows_and_what_agrees_to_it() {
    use lr_cli::commands::upgrade_cmd::BROKER_SERVICE_PLAN as plan;
    assert!(plan.contains("broker update-service"), "{plan}");
    assert!(
        plan.contains("while the roles are stopped this command updates it"),
        "{plan}"
    );
    assert!(
        plan.contains("--yes") && plan.contains("--no-elevate"),
        "{plan}"
    );
    assert!(!plan.contains("does not touch"), "{plan}");
}

#[test]
fn a_second_console_made_on_another_thread_does_not_wait_for_the_first() {
    use lr_cli::commands::confirm::Stdio;
    let _held = Stdio::new();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _other = Stdio::new();
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_secs(60)).is_ok(),
        "the rights prompt of the service step deadlocked on the standard input held by upgrade"
    );
}

#[tokio::test(start_paused = true)]
async fn a_step_that_never_answers_ends_after_its_limit() {
    use lr_cli::commands::down_cmd::within;
    use std::time::Duration;
    let (release, stuck) = std::sync::mpsc::channel::<()>();
    let started = tokio::time::Instant::now();
    let never = within(Duration::from_secs(300), move || {
        let _ = stuck.recv();
        7
    })
    .await;
    assert_eq!(never, None);
    assert_eq!(started.elapsed(), Duration::from_secs(300));
    drop(release);
}

#[tokio::test]
async fn a_step_that_finishes_returns_its_result_to_the_caller() {
    use lr_cli::commands::down_cmd::within;
    assert_eq!(
        within(std::time::Duration::from_secs(300), || 5).await,
        Some(5)
    );
}

#[test]
fn the_wait_names_the_runners_that_still_drain() {
    use std::time::Duration;
    let secs = Duration::from_secs;
    let (mut progress, _) = WaitProgress::start(&busy());
    let r1 = ["r1".to_string()];
    assert_eq!(
        progress
            .observe_with(&[job("j1", 12)], secs(60), &r1)
            .as_deref(),
        Some("waiting for 1 job, running 12 min; still draining: r1")
    );
    let line = progress.observe_with(&[], secs(70), &r1).unwrap();
    assert!(
        line.starts_with("the jobs have finished, waiting for the runners to stop: r1")
            && line.contains("cleanup hooks"),
        "{line}"
    );
}

#[test]
fn the_spinner_names_the_jobs_and_turns() {
    let jobs = [job("j1", 0), job("j2", 0)];
    assert_eq!(spinner_line(0, &jobs), "| waiting for 2 jobs: j1, j2");
    assert_eq!(spinner_line(1, &jobs[..1]), "/ waiting for 1 job: j1");
    assert_eq!(spinner_line(4, &[]), "| waiting for the runners to stop");
}

#[test]
fn the_line_after_the_wait_says_what_follows() {
    assert_eq!(
        after_wait_line(false, "hub, runner (r1)"),
        "after the jobs: the binary is replaced, then these start again: hub, runner (r1)"
    );
    assert_eq!(
        after_wait_line(true, "runner (r1)"),
        "after the jobs: the binary is replaced and the broker service updated, then these start again: runner (r1)"
    );
}

#[tokio::test(start_paused = true)]
async fn on_a_terminal_the_wait_shows_a_spinner_and_says_what_follows() {
    let mut c = busy_case();
    c.live = true;
    c.answers = 60;
    c.listed = Some(Vec::new());
    let o = run(c).await;
    assert!(!o.copies.is_empty(), "{:?}", o.result);
    assert!(
        o.said
            .iter()
            .any(|l| l.starts_with("after the jobs: the binary is replaced")),
        "{:?}",
        o.said
    );
    assert!(
        o.lived.iter().any(|l| l.starts_with('|')) && o.lived.iter().any(|l| l.starts_with('/')),
        "{:?}",
        o.lived
    );
    assert!(
        o.lived.iter().any(|l| l.ends_with("waiting for 1 job: j1")),
        "{:?}",
        o.lived
    );
    assert!(
        o.said
            .iter()
            .any(|l| l.starts_with("the jobs have finished")),
        "{:?}",
        o.said
    );
    assert!(
        o.lived
            .iter()
            .any(|l| l.ends_with("waiting for the runners to stop")),
        "{:?}",
        o.lived
    );
    assert_eq!(
        o.lived.last().map(String::as_str),
        Some(LIVE_END),
        "{:?}",
        o.lived
    );
}

#[tokio::test(start_paused = true)]
async fn on_a_terminal_the_wait_without_a_terminal_has_no_spinner() {
    let mut c = busy_case();
    c.answers = 60;
    let o = run(c).await;
    assert!(!o.copies.is_empty(), "{:?}", o.result);
    assert!(o.lived.is_empty(), "{:?}", o.lived);
    assert!(
        o.said
            .iter()
            .any(|l| l.starts_with("waiting for 1 job to finish")),
        "{:?}",
        o.said
    );
    assert!(
        !o.said.iter().any(|l| l.starts_with("after the jobs")),
        "{:?}",
        o.said
    );
}

fn service_case() -> Case {
    let mut c = busy_case();
    c.running = running(true, true, &["r1"]);
    c.broker_service = true;
    c.starts_answer = true;
    c.answers = 3;
    c.listed = Some(Vec::new());
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    c
}

#[tokio::test(start_paused = true)]
async fn one_wait_and_the_service_is_updated_while_everything_is_stopped() {
    let o = run(service_case()).await;
    assert_eq!(o.result, Ok(0));
    assert_eq!(
        o.events,
        [
            "agree service",
            "drain r1",
            "stop hub",
            "replace",
            "update service",
            "start hub",
            "start runner"
        ]
    );
    assert_eq!((o.hub_stops, o.broker_stops), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn a_refused_service_update_still_starts_the_node() {
    let mut c = service_case();
    c.update_fails = true;
    let o = run(c).await;
    assert_eq!(
        o.result,
        Ok(0),
        "the exit code 2 comes from the service version"
    );
    assert!(
        o.said
            .iter()
            .any(|l| l.starts_with("warn  broker service not updated")),
        "{:?}",
        o.said
    );
    assert!(
        o.events
            .ends_with(&["start hub".into(), "start runner".into()]),
        "{:?}",
        o.events
    );
}

#[tokio::test(start_paused = true)]
async fn no_service_update_when_the_wait_is_interrupted_or_nobody_agreed() {
    let update = "update service".to_string();
    let mut c = service_case();
    c.answers = usize::MAX;
    c.interrupted = true;
    let o = run(c).await;
    assert!(!o.events.contains(&update), "{:?}", o.events);
    let mut c = service_case();
    c.agrees = false;
    let o = run(c).await;
    assert!(!o.copies.is_empty(), "the node itself is upgraded");
    assert!(!o.events.contains(&update), "{:?}", o.events);
}

#[tokio::test(start_paused = true)]
async fn a_failed_copy_leaves_the_service_alone_and_starts_the_node() {
    let mut c = service_case();
    c.copy_fails = true;
    let o = run(c).await;
    assert!(o.result.is_err());
    assert!(
        !o.events.contains(&"update service".to_string()),
        "{:?}",
        o.events
    );
    assert!(
        o.events
            .ends_with(&["start hub".into(), "start runner".into()]),
        "{:?}",
        o.events
    );
}

#[tokio::test(start_paused = true)]
async fn an_up_to_date_node_still_updates_an_old_service() {
    let mut c = case("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.broker_service = true;
    assert_eq!(run(c).await.events, ["agree service", "update service"]);
    let mut c = case("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.broker_service = true;
    c.dry_run = true;
    let o = run(c).await;
    assert!(o.events.is_empty(), "{:?}", o.events);
}

#[tokio::test(start_paused = true)]
async fn the_wait_promises_the_service_update_only_when_it_was_agreed() {
    for (agrees, promised) in [(true, true), (false, false)] {
        let mut c = service_case();
        c.live = true;
        c.agrees = agrees;
        c.answers = 60;
        let o = run(c).await;
        let line = o
            .said
            .iter()
            .find(|l| l.starts_with("after the jobs"))
            .unwrap_or_else(|| panic!("{:?}", o.said));
        assert_eq!(line.contains("the broker service updated"), promised);
        assert!(line.ends_with("hub, runner (r1)"), "{line}");
    }
}

struct SlowService {
    events: Arc<Mutex<Vec<String>>>,
    steps: std::sync::atomic::AtomicUsize,
    stopped: tokio::sync::mpsc::UnboundedSender<()>,
    go_on: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl System for SlowService {
    fn apply(&self, _action: &Action) -> Result<(), String> {
        match self.steps.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => {
                self.events.lock().unwrap().push("service stops".into());
                let _ = self.stopped.send(());
                let _ = self.go_on.lock().unwrap().recv();
            }
            1 => {}
            _ => self.events.lock().unwrap().push("service runs".into()),
        }
        Ok(())
    }
}

struct Prompt {
    clock: lr_abstractions::fakes::ManualClock,
    events: Arc<Mutex<Vec<String>>>,
    asked: tokio::sync::mpsc::UnboundedReceiver<()>,
    answer: std::sync::mpsc::Sender<()>,
    stopped: tokio::sync::mpsc::UnboundedReceiver<()>,
    go_on: std::sync::mpsc::Sender<()>,
    elevated: std::sync::mpsc::Receiver<Result<(), String>>,
    root: TempDir,
}

fn prompted_update() -> (Update, Prompt) {
    use lr_cli::commands::args::BrokerAction;
    use lr_cli::commands::down_cmd::{update_service_args, update_service_within};
    use lr_cli::commands::service_cmd::{update_service_before, Deadline};
    use lr_cli::commands::stop_window::StopWindow;
    use lr_cli::commands::{Cli, Command};
    let clock = lr_abstractions::fakes::ManualClock::new(lr_core::Timestamp(1_795_459_151_000));
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let root = TempDir::new("stop-window");
    let (asked_tx, asked) = tokio::sync::mpsc::unbounded_channel();
    let (answer, answered) = std::sync::mpsc::channel();
    let (stopped_tx, stopped) = tokio::sync::mpsc::unbounded_channel();
    let (go_on, wait) = std::sync::mpsc::channel();
    let (elevated_tx, elevated) = std::sync::mpsc::channel();
    let system = SlowService {
        events: events.clone(),
        steps: Default::default(),
        stopped: stopped_tx,
        go_on: Mutex::new(wait),
    };
    let (own, childs, dir) = (clock.clone(), clock.clone(), root.path().to_path_buf());
    let update = Box::pin(async move {
        update_service_within(&own, &dir, move |window| {
            let _ = asked_tx.send(());
            let _ = answered.recv();
            let layout = lr_cli::paths::Layout::new("state".into(), "config".into());
            let argv = update_service_args(&layout, window);
            let cli = <Cli as clap::Parser>::try_parse_from(
                std::iter::once("localrunner".to_string()).chain(argv),
            )
            .map_err(|e| e.to_string())?;
            let Command::Broker {
                action:
                    BrokerAction::UpdateService {
                        not_after: Some(not_after),
                        window: Some(dir),
                        ..
                    },
            } = cli.command
            else {
                return Err("another command".into());
            };
            let window = StopWindow {
                not_after: lr_core::Timestamp(not_after),
                dir,
            };
            let done = update_service_before(
                &Deadline {
                    window: Some(&window),
                    clock: &childs,
                },
                &system,
                lr_cli::os_service::Os::Linux,
                Path::new("new/localrunner"),
                Path::new("service/localrunner"),
                &|_| Some("0.1.0".into()),
                "0.1.1",
            )
            .map(|_| ());
            let _ = elevated_tx.send(done.clone());
            done.map(|()| 0)
        })
        .await
    });
    let prompt = Prompt {
        clock,
        events,
        asked,
        answer,
        stopped,
        go_on,
        elevated,
        root,
    };
    (update, prompt)
}

fn prompted_case() -> (Case, Prompt) {
    let (update, prompt) = prompted_update();
    let mut c = service_case();
    c.events = prompt.events.clone();
    c.update = Some(update);
    (c, prompt)
}

fn after_replace(events: &[String]) -> Vec<&str> {
    events
        .iter()
        .map(String::as_str)
        .skip_while(|e| *e != "replace")
        .skip_while(|e| *e == "replace")
        .collect()
}

#[tokio::test(start_paused = true)]
async fn the_roles_wait_for_an_update_of_the_service_that_outlasts_the_window() {
    use lr_cli::commands::down_cmd::SERVICES_WITHIN;
    let (case, mut p) = prompted_case();
    let (o, ()) = tokio::join!(run(case), async {
        p.asked.recv().await.unwrap();
        p.answer.send(()).unwrap();
        p.stopped.recv().await.unwrap();
        p.clock.wait_for_sleepers(1).await;
        p.clock.advance(SERVICES_WITHIN);
        p.clock.wait_for_sleepers(1).await;
        let so_far = p.events.lock().unwrap().clone();
        assert_eq!(after_replace(&so_far), ["update service", "service stops"]);
        p.go_on.send(()).unwrap();
    });
    assert_eq!(o.result, Ok(0));
    assert_eq!(
        after_replace(&o.events),
        [
            "update service",
            "service stops",
            "service runs",
            "start hub",
            "start runner"
        ]
    );
    assert!(
        !o.said.iter().any(|l| l.contains("service not updated")),
        "{:?}",
        o.said
    );
    assert_eq!(std::fs::read_dir(p.root.path()).unwrap().count(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_update_that_never_ends_is_reported_and_the_roles_start() {
    use lr_cli::commands::down_cmd::{SERVICES_WITHIN, SERVICE_UPDATE_WITHIN};
    let (case, mut p) = prompted_case();
    let (o, ()) = tokio::join!(run(case), async {
        p.asked.recv().await.unwrap();
        p.answer.send(()).unwrap();
        p.stopped.recv().await.unwrap();
        p.clock.wait_for_sleepers(1).await;
        p.clock.advance(SERVICES_WITHIN);
        p.clock.wait_for_sleepers(1).await;
        p.clock.advance(SERVICE_UPDATE_WITHIN);
    });
    assert_eq!(
        after_replace(&o.events),
        [
            "update service",
            "service stops",
            "start hub",
            "start runner"
        ]
    );
    assert!(
        o.said.iter().any(
            |l| l.contains("service not updated") && l.contains("did not finish within 1200 s")
        ),
        "{:?}",
        o.said
    );
    p.go_on.send(()).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_prompt_answered_after_the_roles_started_does_not_touch_the_service() {
    use lr_cli::commands::down_cmd::SERVICES_WITHIN;
    let (case, mut p) = prompted_case();
    let (o, ()) = tokio::join!(run(case), async {
        p.asked.recv().await.unwrap();
        p.clock.wait_for_sleepers(1).await;
        p.clock.advance(SERVICES_WITHIN);
    });
    let started = ["update service", "start hub", "start runner"];
    assert_eq!(after_replace(&o.events), started);
    assert!(
        o.said.iter().any(|l| l.contains("no answer within 300 s")),
        "{:?}",
        o.said
    );
    p.answer.send(()).unwrap();
    let late = p
        .elevated
        .recv_timeout(std::time::Duration::from_secs(60))
        .unwrap();
    assert!(late.unwrap_err().contains("the service was not touched"));
    assert_eq!(after_replace(&p.events.lock().unwrap()), started);
}

#[tokio::test(start_paused = true)]
async fn a_prompt_answered_in_time_updates_the_service_before_the_roles_start() {
    let (case, p) = prompted_case();
    p.answer.send(()).unwrap();
    p.go_on.send(()).unwrap();
    let o = run(case).await;
    assert_eq!(
        after_replace(&o.events),
        [
            "update service",
            "service stops",
            "service runs",
            "start hub",
            "start runner"
        ]
    );
}

#[test]
fn only_one_side_gets_the_stop_window() {
    use lr_cli::commands::stop_window::StopWindow;
    let clock = lr_abstractions::fakes::ManualClock::new(lr_core::Timestamp(1_795_459_151_000));
    let root = TempDir::new("stop-window-sides");
    let open =
        || StopWindow::open(root.path(), &clock, std::time::Duration::from_secs(300)).unwrap();
    let begun = open();
    assert_eq!(begun.begin(&clock), Ok(()));
    assert!(!begun.close(), "an update has begun");
    begun.remove();
    let closed = open();
    assert!(closed.close());
    let refused = closed.begin(&clock).unwrap_err();
    assert!(refused.contains("the service was not touched"), "{refused}");
    let removed = open();
    removed.clone().remove();
    assert!(removed.begin(&clock).is_err(), "no window, no update");
    for _ in 0..200 {
        let window = open();
        let gate = std::sync::Barrier::new(2);
        let (begins, closes) = std::thread::scope(|s| {
            let step = s.spawn(|| {
                gate.wait();
                window.begin(&clock).is_ok()
            });
            gate.wait();
            let closes = window.close();
            (step.join().unwrap(), closes)
        });
        assert!(begins != closes, "begins {begins}, closes {closes}");
        window.remove();
    }
}

#[test]
fn a_window_that_cannot_be_claimed_is_closed_and_no_update_begins() {
    use lr_cli::commands::stop_window::StopWindow;
    let clock = lr_abstractions::fakes::ManualClock::new(lr_core::Timestamp(1_795_459_151_000));
    let root = TempDir::new("stop-window-unclaimed");
    let window =
        StopWindow::open(root.path(), &clock, std::time::Duration::from_secs(300)).unwrap();
    std::fs::remove_dir(&window.dir).unwrap();
    std::fs::write(&window.dir, "").unwrap();
    assert!(window.close(), "no update has begun");
    let refused = window.begin(&clock).unwrap_err();
    assert!(refused.contains("has stopped waiting"), "{refused}");
}

fn hubless() -> Case {
    case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)")
}

#[tokio::test(start_paused = true)]
async fn the_dashboard_and_the_runner_services_start_from_the_installed_binary() {
    let installed = Path::new("bin").join(format!("localrunner{}", std::env::consts::EXE_SUFFIX));
    let mut c = hub_case();
    c.dashboard = true;
    let o = run(c).await;
    assert_eq!(o.started_from, vec![installed.clone()]);
    let mut c = hubless();
    c.service_runner = Some(Some(false));
    let o = run(c).await;
    assert_eq!(o.started_from, vec![installed]);
}

#[test]
fn a_channel_that_refuses_access_cannot_be_asked_and_keeps_the_reason() {
    for error in [
        "pipe: unreachable: pipe: Access is denied. (os error 5)",
        "/s.sock: unreachable: /s.sock: Permission denied (os error 13)",
        "pipe: refused: untrusted_server: the IPC endpoint belongs to S-1-5-80-1",
    ] {
        let LinkAnswer::Unaskable(why) = channel_failure(error) else {
            panic!("{error}");
        };
        assert!(
            why.contains("cannot be accessed") && why.contains(error),
            "{why}"
        );
    }
    for error in [
        "pipe: unreachable: pipe: The system cannot find the file specified. (os error 2)",
        "/s.sock: unreachable: /s.sock: Connection refused (os error 111)",
        "the server did not open the channel in time",
    ] {
        assert_eq!(channel_failure(error), LinkAnswer::Silent, "{error}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_control_socket_this_user_may_not_open_is_not_taken_for_a_starting_runner() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("denied-socket");
    let layout = with_runner(&dir);
    layout.prepare_own_ipc().unwrap();
    let principal = lr_net::current_os_principal().unwrap();
    let address = layout.runner_ipc(&principal, "r1");
    let _socket = std::os::unix::net::UnixListener::bind(&address).unwrap();
    std::fs::set_permissions(&address, std::fs::Permissions::from_mode(0o0)).unwrap();
    if std::os::unix::net::UnixStream::connect(&address).is_ok() {
        return;
    }
    let roles = IpcRoles {
        layout: &layout,
        principal,
        no_elevate: true,
        elevated_child: false,
        yes: false,
    };
    let answer = roles.runner_link("r1").await;
    assert!(
        matches!(&answer, LinkAnswer::Unaskable(why) if why.contains("cannot be accessed")),
        "{answer:?}"
    );
}

#[test]
fn the_user_of_a_runner_service_is_read_from_its_definition() {
    let unit = "[Service]\nType=simple\nUser=builder\nExecStart=/bin/x\n";
    assert_eq!(definition_user(Os::Linux, unit).as_deref(), Some("builder"));
    let plist = "<key>UserName</key>\n  <string>a&amp;b</string>\n";
    assert_eq!(definition_user(Os::MacOs, plist).as_deref(), Some("a&b"));
    assert_eq!(definition_user(Os::Linux, "[Service]\n"), None);
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_hanging_runner_does_not_hide_the_answer_of_the_next_one() {
    let mut c = hubless();
    c.running = running(false, false, &["r1", "r2"]);
    c.link_hangs = Some("r1");
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains(
            "r1: not known whether it reconnected: there is no hub, and its control channel did not answer within 60 s"
        ),
        "{said}"
    );
    assert!(!said.contains("r2:"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_secret_the_restarted_runner_has_no_value_for_is_named() {
    let mut c = hubless();
    c.link = LinkAnswer::Link {
        connected: true,
        version: Some("0.1.1".into()),
        unset_secrets: vec![("cargo_token".into(), "env".into())],
    };
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("runner r1: secret cargo_token (source env) has no value after the restart"),
        "{said}"
    );
    assert!(said.contains("localrunner doctor"), "{said}");
    assert!(!said.contains("localrunner runners"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_runner_that_says_it_is_back_ends_the_check_at_once() {
    let started = tokio::time::Instant::now();
    let o = run(hubless()).await;
    assert!(
        started.elapsed() < RECONNECT_WITHIN,
        "{:?}",
        started.elapsed()
    );
    let said = report_of(&o);
    assert!(said.trim_start().starts_with("ok"), "{said}");
    assert!(!said.contains("reconnect"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_runner_that_cannot_be_asked_is_reported_at_once() {
    for (link, why) in [
        (
            LinkAnswer::Unaskable("its service runs under its own account".into()),
            "its service runs under its own account",
        ),
        (
            answered(true, None),
            "its control channel does not report a version",
        ),
    ] {
        let mut c = hubless();
        c.link = link;
        let started = tokio::time::Instant::now();
        let o = run(c).await;
        assert!(
            started.elapsed() < RECONNECT_WITHIN,
            "{:?}",
            started.elapsed()
        );
        let said = report_of(&o);
        assert!(
            said.contains(&format!(
                "r1: not known whether it reconnected: there is no hub, and {why}"
            )),
            "{said}"
        );
        assert!(!said.contains("broker"), "{said}");
    }
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_silent_or_unconnected_runner_is_waited_for_and_named_as_asked() {
    for (link, line) in [
        (
            LinkAnswer::Silent,
            "r1: not known whether it reconnected: there is no hub, and its control channel did not answer within 60 s",
        ),
        (
            answered(false, Some("0.1.1")),
            "r1: did not reconnect within 60 s",
        ),
    ] {
        let mut c = hubless();
        c.link = link;
        let started = tokio::time::Instant::now();
        let o = run(c).await;
        assert!(
            started.elapsed() >= RECONNECT_WITHIN,
            "{:?}",
            started.elapsed()
        );
        let said = report_of(&o);
        assert!(said.contains(line), "{said}");
        assert!(!said.contains("listed no runners"), "{said}");
    }
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_runner_on_another_version_is_named_with_it() {
    let mut c = hubless();
    c.link = answered(true, Some("0.1.0"));
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("r1: reconnected on version 0.1.0, not 0.1.1"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_missing_secret_is_named_whatever_the_link_and_the_version() {
    for (connected, version) in [
        (false, Some("0.1.1")),
        (false, None),
        (true, None),
        (true, Some("0.1.0")),
    ] {
        let mut c = hubless();
        c.link = LinkAnswer::Link {
            connected,
            version: version.map(str::to_string),
            unset_secrets: vec![("cargo_token".into(), "env".into())],
        };
        let o = run(c).await;
        let said = report_of(&o);
        assert!(
            said.contains(
                "runner r1: secret cargo_token (source env) has no value after the restart"
            ),
            "connected={connected} version={version:?}: {said}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn without_a_hub_a_missing_secret_is_not_lost_when_the_runner_falls_silent() {
    let mut c = hubless();
    c.link = LinkAnswer::Link {
        connected: false,
        version: Some("0.1.1".into()),
        unset_secrets: vec![("cargo_token".into(), "env".into())],
    };
    c.link_once = true;
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("runner r1: secret cargo_token (source env) has no value after the restart"),
        "{said}"
    );
}

fn installed_binary() -> PathBuf {
    Path::new("bin").join(format!("localrunner{}", std::env::consts::EXE_SUFFIX))
}

fn registered(dir: &Path) -> Registrations {
    Registrations::Known(vec![Registration {
        name: "gh".into(),
        dir: dir.display().to_string(),
        ttl_s: 7200,
    }])
}

fn hooks_of(dir: &Path) -> [String; 2] {
    let files = HookFiles::of(Os::current(), dir);
    [text(&files.started), text(&files.completed)]
}

fn old_hooks(dir: &Path, exe: &Path, flags: &HookFlags) {
    let files = write_hooks_with(Os::current(), dir, exe, "gh", flags).unwrap();
    let old = text(&files.started).replace(" --max-wait 3600s", "");
    assert!(!old.contains("--max-wait"), "{old}");
    put(&files.started, &old);
}

#[tokio::test(start_paused = true)]
async fn an_outdated_hook_is_written_again_with_its_directories_after_the_replacement() {
    let dir = TempDir::new("upgrade-hooks");
    let flags = HookFlags {
        state_dir: Some(dir.path().join("a state")),
        config_dir: Some(dir.path().join("it's config")),
        max_wait: None,
    };
    old_hooks(dir.path(), &installed_binary(), &flags);
    let mut c = hub_case();
    c.unmanaged = registered(dir.path());
    let o = run(c).await;
    assert!(o.result.is_ok(), "{:?}", o.result);
    let wanted = hook_texts(Os::current(), dir.path(), &installed_binary(), "gh", &flags);
    assert_eq!(hooks_of(dir.path()), wanted.map(|(_, text)| text));
    assert!(hooks_of(dir.path())[0].contains("--max-wait 3600s"));
    let said = report_of(&o);
    assert!(
        said.contains("unmanaged runner gh: job hooks written again"),
        "{said}"
    );
    let at = |what: &str| o.events.iter().position(|e| e == what).expect(what);
    assert!(at("replace") < at("read registrations"), "{:?}", o.events);
    assert_eq!(o.unmanaged_asked, [true]);
}

#[tokio::test(start_paused = true)]
async fn a_current_hook_is_left_alone_and_not_named() {
    let dir = TempDir::new("upgrade-hooks-current");
    let flags = HookFlags {
        max_wait: Some(std::time::Duration::from_secs(120)),
        ..HookFlags::default()
    };
    write_hooks_with(Os::current(), dir.path(), &installed_binary(), "gh", &flags).unwrap();
    let before = hooks_of(dir.path());
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    let o = run(c).await;
    assert_eq!(hooks_of(dir.path()), before);
    assert!(!report_of(&o).contains("gh"), "{}", report_of(&o));
    assert_eq!(o.unmanaged_asked, [false]);
}

#[tokio::test(start_paused = true)]
async fn a_hook_of_another_binary_is_not_touched_and_the_command_is_printed() {
    let dir = TempDir::new("upgrade-hooks-other");
    let other = Path::new("other").join("localrunner");
    old_hooks(dir.path(), &other, &HookFlags::default());
    let before = hooks_of(dir.path());
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    let o = run(c).await;
    assert_eq!(hooks_of(dir.path()), before);
    let said = report_of(&o);
    assert!(
        said.contains(&format!("another binary, {}", other.display())),
        "{said}"
    );
    assert!(
        said.contains("run: localrunner unmanaged add gh --kind actions --dir ")
            && said.contains("--ttl 7200s --max-wait 3600s"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_hook_edited_by_hand_is_not_touched_and_the_command_is_printed() {
    let dir = TempDir::new("upgrade-hooks-edited");
    old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
    let files = HookFiles::of(Os::current(), dir.path());
    put(
        &files.started,
        &format!("{}echo mine\n", text(&files.started)),
    );
    let before = hooks_of(dir.path());
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    let o = run(c).await;
    assert_eq!(hooks_of(dir.path()), before);
    let said = report_of(&o);
    assert!(
        said.contains("or it was edited") && said.contains("run: localrunner unmanaged add gh"),
        "{said}"
    );
}

#[cfg(windows)]
struct Locked(#[allow(dead_code)] std::fs::File);

#[cfg(windows)]
impl Locked {
    fn new(file: &Path) -> Locked {
        use std::os::windows::fs::OpenOptionsExt;
        let read_only = 1;
        let mut open = std::fs::OpenOptions::new();
        Locked(open.read(true).share_mode(read_only).open(file).unwrap())
    }
}

#[cfg(unix)]
struct Locked(PathBuf);

#[cfg(unix)]
impl Locked {
    fn new(file: &Path) -> Locked {
        let dir = file.parent().unwrap().to_path_buf();
        Locked::mode(&dir, 0o555);
        Locked(dir)
    }

    fn mode(dir: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

#[cfg(unix)]
impl Drop for Locked {
    fn drop(&mut self) {
        Locked::mode(&self.0, 0o755);
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test(start_paused = true)]
async fn a_file_next_to_a_hook_survives_its_rewrite() {
    let dir = TempDir::new("upgrade-hooks-neighbour");
    old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
    let files = HookFiles::of(Os::current(), dir.path());
    let hooks = files.started.parent().unwrap();
    let mut mine = files.started.as_os_str().to_owned();
    mine.push(".new");
    let mine = PathBuf::from(mine);
    put(&mine, "my draft");
    let names = names_in(hooks);
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    run(c).await;
    assert!(text(&files.started).contains("--max-wait 3600s"));
    assert_eq!(names_in(hooks), names);
    assert_eq!(text(&mine), "my draft");
}

#[tokio::test(start_paused = true)]
async fn a_hook_with_a_changed_log_or_a_repeated_flag_is_not_touched() {
    let changes = [
        ("localrunner-hook.log", "my.log"),
        (" --log ", " --max-wait 60s --max-wait 90s --log "),
        (" --log ", " --max-wait 1h --log "),
    ];
    for (from, to) in changes {
        let dir = TempDir::new("upgrade-hooks-changed");
        old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
        let files = HookFiles::of(Os::current(), dir.path());
        put(&files.started, &text(&files.started).replace(from, to));
        let before = hooks_of(dir.path());
        assert!(before[0].contains(to), "{}", before[0]);
        let mut c = hubless();
        c.unmanaged = registered(dir.path());
        let o = run(c).await;
        assert_eq!(hooks_of(dir.path()), before);
        let said = report_of(&o);
        assert!(
            said.contains("or it was edited") && said.contains("run: localrunner unmanaged add gh"),
            "{to}: {said}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_hook_that_cannot_be_written_is_named_with_the_command() {
    let dir = TempDir::new("upgrade-hooks-denied");
    old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
    let files = HookFiles::of(Os::current(), dir.path());
    let before = hooks_of(dir.path());
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    let locked = Locked::new(&files.started);
    let o = run(c).await;
    drop(locked);
    assert!(o.result.is_ok(), "{:?}", o.result);
    assert_eq!(hooks_of(dir.path()), before);
    assert_eq!(names_in(files.started.parent().unwrap()).len(), 2);
    let said = report_of(&o);
    assert!(
        said.contains("job hooks not updated")
            && said.contains("run: localrunner unmanaged add gh"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn registrations_that_cannot_be_read_leave_a_hint() {
    let mut c = hubless();
    c.unmanaged = Registrations::Unknown("broker.db: access denied".into());
    let o = run(c).await;
    let said = report_of(&o);
    assert!(
        said.contains("were not checked (broker.db: access denied)")
            && said.contains("localrunner doctor"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn no_hook_is_looked_at_when_nothing_is_replaced() {
    let mut dry = hubless();
    dry.dry_run = true;
    assert!(run(dry).await.unmanaged_asked.is_empty());
    let mut failed = hubless();
    failed.copy_fails = true;
    assert!(run(failed).await.unmanaged_asked.is_empty());
}

fn gh() -> Vec<Registration> {
    vec![Registration {
        name: "gh".into(),
        dir: "/opt/runner".into(),
        ttl_s: 60,
    }]
}

#[tokio::test(start_paused = true)]
async fn the_hub_is_asked_first_and_again_while_the_database_cannot_be_read() {
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let third = || {
        let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move { (n >= 2).then(gh) }
    };
    let denied = || Err("denied".to_string());
    let within = Some(std::time::Duration::from_secs(5));
    let found = first_known(third, denied, within).await;
    assert_eq!(found, Registrations::Known(gh()));
    let found = first_known(|| async { None }, denied, within).await;
    assert_eq!(found, Registrations::Unknown("denied".into()));
    let hangs = || std::future::pending::<Option<Vec<Registration>>>();
    let found = first_known(hangs, || Ok(gh()), within).await;
    assert_eq!(found, Registrations::Known(gh()));
    let found = first_known(|| async { panic!("no hub runs") }, || Ok(gh()), None).await;
    assert_eq!(found, Registrations::Known(gh()));
}

#[test]
fn a_pool_without_the_broker_of_this_machine_tells_no_registrations() {
    assert_eq!(from_pool(&[("vps".to_string(), Vec::new())]), None);
    let here = (lr_hub::LOCAL_BROKER.to_string(), Vec::new());
    assert_eq!(from_pool(&[here]), Some(Vec::new()));
}

#[tokio::test]
async fn registrations_are_read_from_the_database_and_an_unreadable_one_is_an_error() {
    use lr_abstractions::{BrokerStore, UnmanagedRow};
    let dir = TempDir::new("upgrade-hooks-db");
    assert_eq!(from_db(dir.path()), Ok(Vec::new()));
    assert!(!dir.path().join("broker.db").exists());
    let store = lr_store::SqliteBrokerStore::open(&dir.path().join("broker.db")).unwrap();
    let row = UnmanagedRow {
        name: "gh".into(),
        kind: "actions".into(),
        dir: Some("/opt/runner".into()),
        ttl_s: 60,
        registered_at: lr_core::Timestamp(1),
        last_hook_at: None,
        last_hook: None,
        label: None,
    };
    store.put_unmanaged(row).await.unwrap();
    drop(store);
    assert_eq!(from_db(dir.path()), Ok(gh()));
    let bad = TempDir::new("upgrade-hooks-bad-db");
    put(&bad.path().join("broker.db"), "not a database, only a text");
    assert!(from_db(bad.path()).unwrap_err().contains("broker.db"));
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_shell_that_reads_the_old_hook_keeps_reading_it_after_the_rewrite() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("upgrade-hooks-open");
    old_hooks(dir.path(), &installed_binary(), &HookFlags::default());
    let files = HookFiles::of(Os::current(), dir.path());
    let before = text(&files.started);
    let mut open = std::fs::File::open(&files.started).unwrap();
    let mut c = hubless();
    c.unmanaged = registered(dir.path());
    run(c).await;
    assert_ne!(text(&files.started), before);
    let mut read = String::new();
    open.read_to_string(&mut read).unwrap();
    assert_eq!(read, before);
    let mode = std::fs::metadata(&files.started)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111, "{mode:o}");
}

fn whole_node_case() -> Case {
    let mut c = case("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)");
    c.running = running(true, true, &["r1"]);
    c.starts_answer = true;
    c.after_restart = vec![peer("local:r1", "local:alex", Some("0.1.1"), true)];
    c
}

fn proot_warnings(o: &Outcome) -> usize {
    o.said_err
        .iter()
        .filter(|l| l.contains("runs under proot"))
        .count()
}

#[tokio::test(start_paused = true)]
async fn upgrade_under_proot_warns_once_for_all_the_roles_it_starts() {
    let mut c = whole_node_case();
    c.env = vec![("PD_CONTAINER".to_string(), "proot-distro".to_string())];
    let o = run(c).await;
    assert!(o.started.len() >= 3, "{:?}", o.started);
    assert_eq!(proot_warnings(&o), 1, "{:?}", o.said_err);
    let plain = run(whole_node_case()).await;
    assert_eq!(proot_warnings(&plain), 0, "{:?}", plain.said_err);
}

#[tokio::test(start_paused = true)]
async fn a_node_without_a_hub_is_told_to_run_doctor_as_an_administrator() {
    let mut c = hubless();
    c.unmanaged = Registrations::Unknown("broker.db: access denied".into());
    let said = report_of(&run(c).await);
    assert!(
        said.contains("as an administrator") && said.contains("localrunner doctor --elevate"),
        "{said}"
    );
    assert!(!said.contains("while the hub runs"), "{said}");
    let mut c = hub_case();
    c.unmanaged = Registrations::Unknown("broker.db: access denied".into());
    let said = report_of(&run(c).await);
    assert!(said.contains("while the hub runs"), "{said}");
}

fn installed_service_case(owner: Owner) -> Case {
    let mut c = whole_node_case();
    c.broker_service = true;
    c.owner = owner;
    c
}

#[tokio::test(start_paused = true)]
async fn the_broker_service_of_another_installation_is_only_named() {
    use lr_cli::commands::upgrade_cmd::{BROKER_SERVICE_PLAN, FOREIGN_BROKER_SERVICE};
    for (old, new) in [
        ("0.1.0 (protocol 1.0)", "0.1.1 (protocol 1.0)"),
        ("0.1.0 (protocol 1.0)", "0.2.0 (protocol 2.0)"),
        ("0.1.1 (protocol 1.0)", "0.1.1 (protocol 1.0)"),
    ] {
        let mut c = installed_service_case(Owner::Another);
        (c.old, c.new) = (Some(old), new);
        let o = run(c).await;
        assert!(o.result.is_ok(), "{:?}", o.result);
        let named = o
            .said
            .iter()
            .filter(|l| *l == FOREIGN_BROKER_SERVICE)
            .count();
        assert_eq!(named, 1, "{:?}", o.said);
        assert!(
            !o.said.iter().any(|l| l == BROKER_SERVICE_PLAN),
            "{:?}",
            o.said
        );
        assert!(
            !o.events.iter().any(|e| e.contains("service")),
            "{:?}",
            o.events
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_broker_service_of_this_installation_is_offered_an_update() {
    use lr_cli::commands::upgrade_cmd::{BROKER_SERVICE_PLAN, FOREIGN_BROKER_SERVICE};
    for owner in [Owner::This, Owner::Unknown] {
        let o = run(installed_service_case(owner)).await;
        assert!(
            o.said.iter().any(|l| l == BROKER_SERVICE_PLAN),
            "{:?}",
            o.said
        );
        assert!(
            !o.said.iter().any(|l| l == FOREIGN_BROKER_SERVICE),
            "{:?}",
            o.said
        );
        assert!(
            o.events.iter().any(|e| e == "update service"),
            "{:?}",
            o.events
        );
    }
}

#[test]
fn the_real_roles_read_the_environment_of_this_shell() {
    use lr_cli::commands::down_cmd::{IpcRoles, Roles};
    let dir = TempDir::new("ipc-roles-env");
    let layout = with_runner(&dir);
    let roles = IpcRoles {
        layout: &layout,
        principal: lr_net::current_os_principal().unwrap(),
        no_elevate: true,
        elevated_child: false,
        yes: false,
    };
    assert!(std::env::var("PATH").is_ok());
    assert_eq!(roles.env("PATH"), std::env::var("PATH").ok());
    assert_eq!(roles.env("LOCALRUNNER_TEST_UNSET_VARIABLE"), None);
}

fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

#[test]
fn a_service_installed_through_a_link_to_the_state_directory_is_this_installations() {
    use lr_cli::paths::Layout;
    let dir = TempDir::new("owner-link");
    let (real, link, other) = (
        dir.path().join("real"),
        dir.path().join("link"),
        dir.path().join("other"),
    );
    std::fs::create_dir_all(&real).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    link_dir(&real, &link);
    for (installed, upgrading) in [(&link, &real), (&real, &link)] {
        let layout = Layout::new(upgrading.clone(), upgrading.clone());
        let definition = definition_naming(installed.clone());
        assert!(
            !layout.broker_service_is_foreign(true, Some(&definition)),
            "installed through {}, upgraded through {}",
            installed.display(),
            upgrading.display()
        );
        let theirs = definition_naming(other.clone());
        assert!(layout.broker_service_is_foreign(true, Some(&theirs)));
    }
}
