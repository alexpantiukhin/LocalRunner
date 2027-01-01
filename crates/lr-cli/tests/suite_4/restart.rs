use crate::common::fake_roles::{with_runner, FakeRoles, HelperStart};
use crate::common::TempDir;
use clap::Parser;
use lr_cli::commands::confirm::Console;
use lr_cli::commands::restart_cmd::{restart_on, runner_names_only};
use lr_cli::commands::rights::Session;
use lr_cli::commands::rights_helper::{serve, CopiesStep, Signals, Work};
use lr_cli::commands::upgrade_copies::Finished;
use lr_cli::commands::upgrade_pool::LinkAnswer;
use lr_cli::commands::{Cli, Command};
use lr_cli::config_edit::{ElevatedOutput, Elevator, NotElevated};
use lr_cli::os_service::runner_service::service_name;
use lr_cli::os_service::state::named_restart_command;
use lr_cli::os_service::Os;
use lr_cli::paths::Layout;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn restart_takes_runners_and_refuses_the_hub_the_broker_and_no_names() {
    assert!(runner_names_only(&names(&["r1", "local:r2", "runner"])).is_ok());
    let none = runner_names_only(&[]).unwrap_err();
    assert!(none.contains("name the runners"), "{none}");
    for role in ["hub", "broker", "all"] {
        let err = runner_names_only(&names(&["r1", role])).unwrap_err();
        assert!(
            err.contains("runners only") && err.contains("down"),
            "{err}"
        );
    }
}

fn installation(dir: &TempDir) -> Layout {
    let layout = with_runner(dir);
    std::fs::create_dir_all(layout.runner_dir("r2")).unwrap();
    layout
}

fn fake(services: &[(&str, Option<bool>)], answers: usize) -> FakeRoles {
    let mut roles = FakeRoles::new(false, answers);
    roles.service_runners = services.iter().map(|(n, s)| (n.to_string(), *s)).collect();
    roles.link = LinkAnswer::Link {
        connected: true,
        version: None,
        unset_secrets: Vec::new(),
    };
    roles
}

fn session(no_elevate: bool) -> Option<Session> {
    Some(Session {
        elevated: false,
        child: false,
        dry_run: false,
        no_elevate,
    })
}

async fn restart(
    roles: &FakeRoles,
    list: &[&str],
    wait: Option<Duration>,
    terminal: bool,
) -> (i32, Vec<Vec<String>>) {
    let dir = TempDir::new("restart");
    let layout = installation(&dir);
    let started = Mutex::new(Vec::new());
    let mut input: &[u8] = b"y\n";
    let mut out = Vec::new();
    let mut console = Console {
        terminal,
        input: &mut input,
        out: &mut out,
    };
    let code = restart_on(&layout, roles, names(list), wait, &mut console, |n| {
        started.lock().unwrap().push(n);
        async { Ok(0) }
    })
    .await
    .unwrap();
    (code, started.into_inner().unwrap())
}

fn events(roles: &FakeRoles) -> Vec<String> {
    roles.events.lock().unwrap().clone()
}

fn command(name: &str) -> String {
    let os = Os::current();
    named_restart_command(os, &service_name(os, name))
}

#[tokio::test(start_paused = true)]
async fn a_service_runner_is_started_through_the_service_manager() {
    let roles = fake(&[("r1", Some(true))], 1);
    let (code, started) = restart(&roles, &["r1"], None, true).await;
    assert_eq!(code, 0, "{:?}", roles.said_err());
    assert_eq!(
        events(&roles),
        [
            "agree rights: runner restart-service",
            "drain r1",
            "start services r1"
        ]
    );
    assert!(started.is_empty(), "{started:?}");
}

#[tokio::test(start_paused = true)]
async fn a_stopped_service_is_started_without_a_drain() {
    let roles = fake(&[("r1", Some(false))], 0);
    let (code, _) = restart(&roles, &["r1"], None, true).await;
    assert_eq!(code, 0, "{:?}", roles.said_err());
    assert!(roles.told.lock().unwrap().is_empty());
    assert_eq!(*roles.service_starts.lock().unwrap(), [names(&["r1"])]);
}

async fn refused(roles: &FakeRoles, terminal: bool) {
    let (code, started) = restart(roles, &["r2", "r1"], None, terminal).await;
    assert_ne!(code, 0);
    assert!(roles.told.lock().unwrap().is_empty());
    assert!(roles.service_starts.lock().unwrap().is_empty());
    assert!(started.is_empty(), "{started:?}");
}

#[tokio::test(start_paused = true)]
async fn without_rights_nothing_is_stopped_and_the_command_is_named() {
    let mut roles = fake(&[("r1", Some(true))], 1);
    roles.session = session(true);
    refused(&roles, true).await;
    let service = service_name(Os::current(), "r1");
    assert_eq!(
        roles.said_err(),
        [format!(
            "runner r1: installed as the OS service {service}; restart needs administrator rights, nothing was stopped; run: {}",
            command("r1")
        )]
    );
}

#[tokio::test(start_paused = true)]
async fn without_a_terminal_nothing_is_stopped() {
    let mut roles = fake(&[("r1", Some(true))], 1);
    roles.session = session(false);
    refused(&roles, false).await;
    assert!(roles.said_err()[0].contains(&command("r1")));
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_service_state_refuses_before_stopping() {
    let roles = fake(&[("r1", None)], 1);
    refused(&roles, true).await;
    let service = service_name(Os::current(), "r1");
    assert_eq!(
        roles.said_err(),
        [format!(
            "runner r1: the state of the OS service {service} cannot be read, nothing was stopped; run: {}",
            command("r1")
        )]
    );
}

#[tokio::test(start_paused = true)]
async fn a_service_whose_job_cannot_be_asked_refuses_before_stopping() {
    let mut roles = fake(&[("r1", Some(true))], 1);
    roles.closed_channels.insert("r1".into(), "closed".into());
    refused(&roles, true).await;
    assert!(roles.said_err()[0].contains("cannot be read"));
}

#[tokio::test(start_paused = true)]
async fn a_mixed_list_restarts_both_kinds() {
    let roles = fake(&[("r1", Some(true))], 2);
    let (code, started) = restart(&roles, &["runner"], None, true).await;
    assert_eq!(code, 0, "{:?}", roles.said_err());
    assert_eq!(roles.told.lock().unwrap().len(), 2);
    assert_eq!(*roles.service_starts.lock().unwrap(), [names(&["r1"])]);
    assert_eq!(started, [names(&["r2"])]);
}

#[tokio::test(start_paused = true)]
async fn a_service_that_does_not_start_does_not_skip_the_others() {
    let mut roles = fake(&[("r1", Some(true))], 2);
    roles.service_rights = false;
    let (code, started) = restart(&roles, &["r1", "r2"], None, true).await;
    assert_eq!(code, 1);
    assert_eq!(started, [names(&["r2"])]);
}

#[tokio::test(start_paused = true)]
async fn a_started_service_that_does_not_report_is_named() {
    let mut roles = fake(&[("r1", Some(true))], 1);
    roles.link = LinkAnswer::Silent;
    let (code, _) = restart(&roles, &["r1"], None, true).await;
    assert_eq!(code, 1);
    let service = service_name(Os::current(), "r1");
    assert_eq!(
        roles.said_err(),
        [format!(
            "runner r1: OS service {service} started but the runner has not reported to the broker; see: localrunner status"
        )]
    );
}

#[tokio::test(start_paused = true)]
async fn a_runner_that_did_not_stop_is_not_started_again() {
    let roles = fake(&[], usize::MAX);
    let (code, started) = restart(&roles, &["r1"], Some(Duration::from_secs(5)), true).await;
    assert_eq!(code, 1);
    assert!(started.is_empty(), "{started:?}");
}

fn service_starts(roles: &FakeRoles) -> Vec<Vec<String>> {
    roles.service_starts.lock().unwrap().clone()
}

#[tokio::test(start_paused = true)]
async fn a_plain_runner_that_refused_does_not_keep_a_service_stopped() {
    let mut roles = fake(&[("r1", Some(true))], 0);
    roles.refuses.insert("r2".into());
    let (code, started) = restart(&roles, &["r1", "r2"], None, true).await;
    assert_eq!(code, 1);
    assert_eq!(service_starts(&roles), [names(&["r1"])]);
    assert!(started.is_empty(), "{started:?}");
}

#[tokio::test(start_paused = true)]
async fn a_service_that_refused_does_not_keep_a_plain_runner_stopped() {
    let mut roles = fake(&[("r1", Some(true))], 0);
    roles.refuses.insert("r1".into());
    let (code, started) = restart(&roles, &["r1", "r2"], None, true).await;
    assert_eq!(code, 1);
    assert!(service_starts(&roles).is_empty());
    assert_eq!(started, [names(&["r2"])]);
}

#[tokio::test(start_paused = true)]
async fn a_runner_that_did_not_exit_does_not_keep_a_service_stopped() {
    let mut roles = fake(&[("r1", Some(true))], 0);
    roles.stays.insert("r2".into());
    let wait = Some(Duration::from_secs(5));
    let (code, started) = restart(&roles, &["r1", "r2"], wait, true).await;
    assert_eq!(code, 1);
    assert_eq!(service_starts(&roles), [names(&["r1"])]);
    assert!(started.is_empty(), "{started:?}");
}

#[tokio::test(start_paused = true)]
async fn a_service_that_did_not_exit_does_not_keep_a_plain_runner_stopped() {
    let mut roles = fake(&[("r1", Some(true))], 0);
    roles.stays.insert("r1".into());
    let wait = Some(Duration::from_secs(5));
    let (code, started) = restart(&roles, &["r1", "r2"], wait, true).await;
    assert_eq!(code, 1);
    assert!(service_starts(&roles).is_empty());
    assert_eq!(started, [names(&["r2"])]);
}

struct Recorder {
    started: Arc<Mutex<Vec<Vec<String>>>>,
}

#[async_trait::async_trait]
impl Work for Recorder {
    fn unchanged(&self) -> Result<(), String> {
        Ok(())
    }

    async fn broker(&self) -> Result<(), String> {
        Ok(())
    }

    async fn runners(&self, names: &[String]) -> Result<(), String> {
        self.started.lock().unwrap().push(names.to_vec());
        Ok(())
    }

    async fn copies(&self, step: &CopiesStep) -> Finished {
        Finished::untouched(step.found.registrations.clone())
    }
}

#[derive(Default)]
struct Granting {
    started: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Elevator for Granting {
    fn run_elevated(&self, _exe: &Path, args: &[String]) -> Result<i32, String> {
        panic!("no step asks for the rights itself: {args:?}")
    }

    fn run_elevated_to(
        &self,
        _exe: &Path,
        args: &[String],
        mut output: ElevatedOutput,
    ) -> Result<i32, NotElevated> {
        let line = std::iter::once("localrunner".to_string()).chain(args.iter().cloned());
        let Command::UpgradeHelper(args) = Cli::try_parse_from(line).unwrap().command else {
            panic!("not the helper");
        };
        let work = Recorder {
            started: self.started.clone(),
        };
        Ok(tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(serve(
                &args.steps().unwrap(),
                &Signals::at(args.signals),
                &|| true,
                &work,
                &lr_exec::SystemClock,
                &mut *output.out,
            )))
    }
}

#[tokio::test(start_paused = true)]
async fn a_partial_drain_starts_the_stopped_services_with_the_rights_already_agreed() {
    let dir = TempDir::new("restart-partial");
    let elevator = Arc::new(Granting::default());
    let mut roles = fake(&[("r1", Some(true)), ("r2", Some(true))], 0);
    roles.stays.insert("r2".into());
    let root = dir.path().to_path_buf();
    let exe = root.join("localrunner");
    std::fs::write(&exe, "binary").unwrap();
    roles.helper = Some(HelperStart {
        elevator: elevator.clone(),
        root,
        exe,
    });
    let wait = Some(Duration::from_secs(5));
    let (code, _) = restart(&roles, &["r1", "r2"], wait, true).await;
    assert_eq!(code, 1);
    assert_eq!(*elevator.started.lock().unwrap(), [names(&["r1"])]);
    assert!(service_starts(&roles).is_empty(), "no second prompt");
}
