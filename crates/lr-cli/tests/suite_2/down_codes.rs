use crate::common::fake_roles::{with_runner, FakeRoles, HeldJob};
use crate::common::TempDir;
use lr_cli::commands::down_cmd::{
    down, down_roles, down_with, exit_limit, reached_services, runners_still_answering,
    service_state, stop_targets, wait_for_exit, wait_for_hub_orders, ServiceState, Target,
};
use lr_cli::commands::up_cmd::{service_broker, startable};
use lr_cli::init::NodeRole;
use lr_cli::os_service::{
    state::{restart_command, status_command},
    Os,
};
use lr_cli::paths::Layout;
use lr_proto::DownMode;
use std::future::pending;
use std::sync::atomic::Ordering;
use std::time::Duration;

fn layout(dir: &TempDir) -> Layout {
    let root = dir.path().join("state");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    Layout::new(root, config)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn down_of_a_named_role_that_does_not_run_exits_with_1_and_a_full_down_with_0() {
    let dir = TempDir::new("down-codes");
    let layout = layout(&dir);
    if layout.broker_is_service() {
        eprintln!("SKIPPED: the broker service of this machine answers for the default layout");
        return;
    }
    assert_eq!(down(&layout, vec!["hub".into()], false).await, Ok(1));
    assert_eq!(down(&layout, vec!["broker".into()], true).await, Ok(1));
    let unknown = down(&layout, vec!["r9".into()], false).await.unwrap_err();
    assert_eq!(unknown, "no runner with this name: r9; available: none");
    assert_eq!(down(&layout, Vec::new(), false).await, Ok(0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn down_all_is_a_full_down_as_it_is_for_up() {
    let dir = TempDir::new("down-all");
    let layout = layout(&dir);
    if layout.broker_is_service() {
        eprintln!("SKIPPED: the broker service of this machine answers for the default layout");
        return;
    }
    assert_eq!(down(&layout, vec!["all".into()], false).await, Ok(0));
}

#[test]
fn up_leaves_a_stopped_broker_service_to_the_service_manager_with_exit_code_1() {
    assert!(startable(vec![NodeRole::Broker], true).is_empty());
    assert_eq!(service_broker(true), Ok("broker: running as an OS service"));
    let stopped = service_broker(false).unwrap_err();
    assert!(stopped.contains("not running"), "{stopped}");
    assert!(stopped.contains("OS service manager"), "{stopped}");
}

#[tokio::test(start_paused = true)]
async fn down_names_a_runner_that_runs_as_an_os_service_instead_of_calling_it_stopped() {
    let dir = TempDir::new("down-service-runner");
    let layout = with_runner(&dir);
    let mut roles = FakeRoles::new(false, 0);
    roles.service_runners = [("r1".to_string(), Some(true))].into();
    roles.service_unreachable = true;
    let code = down_with(&layout, vec!["r1".into()], false, &roles, pending::<()>()).await;
    assert_eq!(
        code,
        Ok(1),
        "the runner keeps running: down did not stop it"
    );
    let err = roles.said_err().join("\n");
    assert!(
        err.contains("runner r1 runs as the OS service") && err.contains("down does not reach it"),
        "{err}"
    );
    assert!(!err.contains("not running"), "{err}");
    let mut all = FakeRoles::new(false, 0);
    all.service_runners = [("r1".to_string(), Some(true))].into();
    all.service_unreachable = true;
    assert_eq!(
        down_with(&layout, Vec::new(), false, &all, pending::<()>()).await,
        Ok(1),
        "a full down that leaves a runner running says so in its exit code"
    );
}

#[tokio::test(start_paused = true)]
async fn down_of_the_word_runner_stops_every_runner_and_an_unknown_name_lists_the_available_ones() {
    let dir = TempDir::new("down-word-runner");
    let layout = with_runner(&dir);
    let roles = FakeRoles::new(true, 0);
    let code = down_with(
        &layout,
        vec!["runner".into()],
        false,
        &roles,
        pending::<()>(),
    )
    .await;
    assert_eq!(code, Ok(0));
    let told: Vec<String> = roles
        .told
        .lock()
        .unwrap()
        .iter()
        .map(|(n, _)| n.clone())
        .collect();
    assert_eq!(told, vec!["r1".to_string()]);
    let err = down_with(&layout, vec!["r2".into()], false, &roles, pending::<()>())
        .await
        .unwrap_err();
    assert_eq!(err, "no runner with this name: r2; available: r1");
}

fn within_30_to_31_s(start: tokio::time::Instant) {
    let took = start.elapsed();
    assert!(
        took >= Duration::from_secs(30) && took < Duration::from_secs(31),
        "{took:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn down_cancel_with_a_runner_still_running_after_30_s_exits_1_and_leaves_the_broker() {
    let dir = TempDir::new("down-stuck");
    let layout = with_runner(&dir);
    let roles = FakeRoles::new(false, usize::MAX);
    let start = tokio::time::Instant::now();
    let code = down_with(&layout, Vec::new(), true, &roles, pending::<()>()).await;
    assert_eq!(code, Ok(1));
    within_30_to_31_s(start);
    assert_eq!(
        *roles.told.lock().unwrap(),
        vec![("r1".to_string(), DownMode::Cancel)]
    );
    assert_eq!(roles.broker_stops(), 0, "the broker keeps running");
}

#[tokio::test(start_paused = true)]
async fn down_cancel_waits_30_s_for_the_runners_also_before_a_broker_service() {
    let dir = TempDir::new("down-stuck-service");
    let layout = with_runner(&dir);
    let roles = FakeRoles::new(true, usize::MAX);
    let start = tokio::time::Instant::now();
    let code = down_with(&layout, Vec::new(), true, &roles, pending::<()>()).await;
    assert_eq!(code, Ok(1), "a runner that did not exit is a failed down");
    within_30_to_31_s(start);
    assert_eq!(roles.broker_stops(), 0);

    let gone = FakeRoles::new(true, 2);
    let code = down_with(&layout, Vec::new(), true, &gone, pending::<()>()).await;
    assert_eq!(
        code,
        Ok(0),
        "runners gone: the service broker says it stays"
    );
    assert_eq!(gone.broker_stops(), 1);
}

#[tokio::test(start_paused = true)]
async fn down_drain_waits_until_ctrl_c_with_no_time_limit_and_then_exits_1() {
    let dir = TempDir::new("down-drain");
    let layout = with_runner(&dir);
    let roles = FakeRoles::new(false, usize::MAX);
    let start = tokio::time::Instant::now();
    let ctrl_c = tokio::time::sleep(Duration::from_secs(600));
    let code = down_with(&layout, Vec::new(), false, &roles, ctrl_c).await;
    assert_eq!(code, Ok(1));
    assert!(start.elapsed() >= Duration::from_secs(600));
    assert_eq!(
        *roles.told.lock().unwrap(),
        vec![("r1".to_string(), DownMode::Drain)]
    );
    assert_eq!(roles.broker_stops(), 0, "the broker keeps running");

    let finishing = FakeRoles::new(false, 3);
    let code = down_with(&layout, Vec::new(), false, &finishing, pending::<()>()).await;
    assert_eq!(code, Ok(0));
    assert_eq!(
        finishing.broker_stops(),
        1,
        "the broker stops after its runners"
    );
}

#[tokio::test(start_paused = true)]
async fn down_of_a_runner_alone_reports_stopped_and_for_a_slow_one_still_running() {
    let dir = TempDir::new("down-named");
    let layout = with_runner(&dir);
    let gone = FakeRoles::new(false, 2);
    let start = tokio::time::Instant::now();
    let code = down_with(&layout, vec!["r1".into()], false, &gone, pending::<()>()).await;
    assert_eq!(code, Ok(0));
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(gone.broker_stops(), 0);

    let busy = FakeRoles::new(false, usize::MAX);
    let start = tokio::time::Instant::now();
    let code = down_with(&layout, vec!["r1".into()], false, &busy, pending::<()>()).await;
    assert_eq!(
        code,
        Ok(0),
        "a runner finishing its job is not a failed down"
    );
    let took = start.elapsed();
    assert!(
        took >= Duration::from_secs(3) && took < Duration::from_secs(4),
        "{took:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_runner_with_no_job_that_does_not_stop_is_not_told_to_wait_for_a_job() {
    let dir = TempDir::new("down-stuck-idle");
    let layout = with_runner(&dir);
    let idle = FakeRoles::new(false, usize::MAX);
    *idle.jobs.lock().unwrap() = Some(vec!["job-9 on r2 (rust-unit), running 1 s".into()]);
    let code = down_with(&layout, vec!["r1".into()], false, &idle, pending::<()>()).await;
    assert_eq!(code, Ok(0));
    let said = idle.said();
    assert_eq!(
        said,
        vec!["r1: still running with no job: it is delivering its outbox or stopping its services; it leaves on its own within 10 s of the stop, or once its services have stopped (what it could not deliver is sent on its next start)".to_string()]
    );
    assert!(!said[0].contains("stuck") && !said[0].contains("--cancel"));

    let busy = FakeRoles::new(false, usize::MAX);
    *busy.jobs.lock().unwrap() = Some(vec!["job-1 on r1 (rust-unit), running 1 s".into()]);
    down_with(&layout, vec!["r1".into()], false, &busy, pending::<()>())
        .await
        .unwrap();
    assert_eq!(
        busy.said(),
        vec![
            "r1: still draining its job, it stops when the job ends (`localrunner status` shows the job)"
                .to_string()
        ]
    );

    let local = FakeRoles::new(false, usize::MAX);
    *local.jobs.lock().unwrap() = Some(vec!["job-1 on local:r1 (rust-unit), running 1 s".into()]);
    down_with(&layout, vec!["r1".into()], false, &local, pending::<()>())
        .await
        .unwrap();
    assert!(
        local.said()[0].contains("still draining its job"),
        "{:?}",
        local.said()
    );
}

#[tokio::test(start_paused = true)]
async fn down_broker_names_a_running_service_it_cannot_reach() {
    let dir = TempDir::new("down-service");
    let layout = layout(&dir);
    let roles = FakeRoles::unreachable_broker(ServiceState::Answers);
    let code = down_with(
        &layout,
        vec!["broker".into()],
        false,
        &roles,
        pending::<()>(),
    )
    .await;
    assert_eq!(code, Ok(1));
    let said = roles.said_err().join("\n");
    let want = format!(
        "broker: running as an OS service; its admin channel is open only to an administrator, so down cannot stop it from here. Restart it from an elevated shell: {}",
        restart_command(Os::current())
    );
    assert_eq!(said, want);
    assert!(!said.contains("not running"), "{said}");
}

#[tokio::test(start_paused = true)]
async fn a_bare_down_names_the_unreachable_service_and_keeps_code_0() {
    let dir = TempDir::new("down-service-bare");
    let layout = layout(&dir);
    let roles = FakeRoles::unreachable_broker(ServiceState::Answers);
    let code = down_with(&layout, Vec::new(), false, &roles, pending::<()>()).await;
    assert_eq!(code, Ok(0));
    assert!(roles.said().join("\n").contains("admin channel"));
}

#[tokio::test(start_paused = true)]
async fn down_broker_still_says_not_running_when_nothing_answers() {
    let dir = TempDir::new("down-nothing");
    let layout = layout(&dir);
    let roles = FakeRoles::unreachable_broker(ServiceState::NotInstalled);
    let code = down_with(
        &layout,
        vec!["broker".into()],
        false,
        &roles,
        pending::<()>(),
    )
    .await;
    assert_eq!(code, Ok(1));
    assert_eq!(roles.said_err(), vec!["broker: not running".to_string()]);

    let stopped = FakeRoles::unreachable_broker(ServiceState::InstalledNotAnswering);
    let code = down_with(
        &layout,
        vec!["broker".into()],
        false,
        &stopped,
        pending::<()>(),
    )
    .await;
    assert_eq!(code, Ok(1));
    let said = stopped.said_err().join("\n");
    assert!(
        said.contains("installed as an OS service and not running"),
        "{said}"
    );
}

#[tokio::test(start_paused = true)]
async fn up_broker_and_down_broker_agree() {
    let dir = TempDir::new("down-up-agree");
    let layout = layout(&dir);
    let running = FakeRoles::unreachable_broker(ServiceState::Answers);
    down_with(
        &layout,
        vec!["broker".into()],
        false,
        &running,
        pending::<()>(),
    )
    .await
    .unwrap();
    let up = service_broker(true).unwrap();
    assert!(
        running.said_err()[0].starts_with(&format!("{up}; ")),
        "{:?}",
        running.said_err()
    );

    let stopped = FakeRoles::unreachable_broker(ServiceState::InstalledNotAnswering);
    down_with(
        &layout,
        vec!["broker".into()],
        false,
        &stopped,
        pending::<()>(),
    )
    .await
    .unwrap();
    let up = service_broker(false).unwrap_err();
    let up_head = up.split(';').next().unwrap();
    assert!(
        stopped.said_err()[0].starts_with(up_head),
        "{:?}",
        stopped.said_err()
    );
}

#[tokio::test(start_paused = true)]
async fn an_installed_service_whose_state_cannot_be_read_is_not_called_stopped() {
    let dir = TempDir::new("down-unknown");
    let layout = layout(&dir);
    let roles = FakeRoles::unreachable_broker(ServiceState::InstalledStateUnknown);
    let code = down_with(
        &layout,
        vec!["broker".into()],
        false,
        &roles,
        pending::<()>(),
    )
    .await;
    assert_eq!(code, Ok(1));
    let want = format!(
        "broker: installed as an OS service; down cannot tell whether it runs (the service manager did not answer an unprivileged query) and its admin channel is open only to an administrator. Check it from an elevated shell: {}",
        status_command(Os::current())
    );
    assert_eq!(roles.said_err(), vec![want]);

    let bare = FakeRoles::unreachable_broker(ServiceState::InstalledStateUnknown);
    let code = down_with(&layout, Vec::new(), false, &bare, pending::<()>()).await;
    assert_eq!(code, Ok(0));
    assert!(!bare.said().join("\n").contains("not running"));
}

#[test]
fn an_unreadable_service_manager_is_told_apart_from_a_stopped_service() {
    assert_eq!(service_state(true, None, true), ServiceState::Answers);
    assert_eq!(
        service_state(false, Some(true), true),
        ServiceState::Answers
    );
    assert_eq!(
        service_state(false, Some(false), true),
        ServiceState::InstalledNotAnswering
    );
    assert_eq!(
        service_state(false, None, true),
        ServiceState::InstalledStateUnknown
    );
    assert_eq!(
        service_state(false, None, false),
        ServiceState::NotInstalled
    );
    assert_eq!(
        service_state(false, Some(false), false),
        ServiceState::NotInstalled
    );
}

#[tokio::test(start_paused = true)]
async fn down_accepts_the_runner_name_as_runners_prints_it_and_explains_other_prefixes() {
    let dir = TempDir::new("down-local-prefix");
    let layout = with_runner(&dir);
    let roles = FakeRoles::new(true, 0);
    let code = down_with(
        &layout,
        vec!["local:r1".into()],
        false,
        &roles,
        pending::<()>(),
    )
    .await;
    assert_eq!(code, Ok(0));
    let told: Vec<String> = roles
        .told
        .lock()
        .unwrap()
        .iter()
        .map(|(n, _)| n.clone())
        .collect();
    assert_eq!(told, vec!["r1".to_string()]);
    let err = down_with(
        &layout,
        vec!["lab:r1".into()],
        false,
        &roles,
        pending::<()>(),
    )
    .await
    .unwrap_err();
    assert!(
        err.starts_with("no runner with this name: lab:r1; available: r1;")
            && err.contains("`local:<name>`"),
        "{err}"
    );
}

#[tokio::test(start_paused = true)]
async fn down_wait_returns_when_the_runners_have_exited_and_names_those_that_did_not() {
    let dir = TempDir::new("down-wait");
    let layout = with_runner(&dir);
    let gone = FakeRoles::new(true, 3);
    let left = runners_still_answering(&gone, &["r1".to_string()], Duration::from_secs(60)).await;
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(
        wait_for_exit(&layout, Vec::new(), &[], 0, Duration::from_secs(60), &gone).await,
        0
    );
    let stuck = FakeRoles::new(true, usize::MAX);
    let start = tokio::time::Instant::now();
    let code = wait_for_exit(
        &layout,
        vec!["local:r1".into()],
        &[],
        0,
        Duration::from_secs(5),
        &stuck,
    )
    .await;
    assert_eq!(code, 1);
    assert!(start.elapsed() >= Duration::from_secs(5));
    assert!(
        stuck
            .said_err()
            .iter()
            .any(|l| l == "did not exit within 5 s: r1"),
        "{:?}",
        stuck.said_err()
    );
}

#[tokio::test(start_paused = true)]
async fn down_drain_wait_holds_the_hub_while_it_has_orders() {
    let idle = FakeRoles::new(true, 0);
    *idle.jobs.lock().unwrap() = Some(Vec::new());
    assert_eq!(wait_for_hub_orders(&idle, Duration::from_secs(60)).await, 0);
    let busy = FakeRoles::new(true, 0);
    *busy.jobs.lock().unwrap() = Some(vec!["j1 on r1 (5s)".to_string()]);
    let start = tokio::time::Instant::now();
    assert_eq!(wait_for_hub_orders(&busy, Duration::from_secs(5)).await, 1);
    assert!(start.elapsed() >= Duration::from_secs(5));
    let unknown = FakeRoles::new(true, 0);
    assert_eq!(
        wait_for_hub_orders(&unknown, Duration::from_secs(5)).await,
        0
    );
}

#[tokio::test(start_paused = true)]
async fn a_wait_of_down_repeats_its_line_every_five_seconds_without_a_terminal() {
    let roles = FakeRoles::new(false, 3);
    *roles.jobs.lock().unwrap() = Some(Vec::new());
    let runner = "r1".to_string();
    wait_for_hub_orders(&roles, Duration::ZERO).await;
    runners_still_answering(&roles, std::slice::from_ref(&runner), Duration::ZERO).await;
    let targets = vec![Target::Runner(runner), Target::Broker];
    stop_targets(targets, true, false, None, &roles, pending())
        .await
        .unwrap();
    let waits: Vec<_> = std::mem::take(&mut *roles.steps.lock().unwrap())
        .into_iter()
        .filter(|t| t.name().starts_with("waiting for"))
        .collect();
    let names: Vec<&str> = waits.iter().map(|t| t.name()).collect();
    for name in [
        "waiting for the hub to finish its orders",
        "waiting for r1 to exit",
        "waiting for r1 to finish",
    ] {
        assert!(names.contains(&name), "{name}: {names:?}");
    }
    for mut wait in waits {
        let seconds: Vec<u64> = (0..=12)
            .filter(|s| wait.at(Duration::from_secs(*s), false).is_some())
            .collect();
        assert_eq!(seconds, [1, 6, 11], "{}", wait.name());
    }
}

#[tokio::test(start_paused = true)]
async fn down_wait_without_a_timeout_waits_as_long_as_the_runner_drains() {
    let dir = TempDir::new("down-wait-unlimited");
    let layout = with_runner(&dir);
    let draining = FakeRoles::new(true, 3000);
    let start = tokio::time::Instant::now();
    let code = wait_for_exit(&layout, Vec::new(), &[], 0, exit_limit(None), &draining).await;
    assert_eq!(code, 0);
    assert!(start.elapsed() > Duration::from_secs(60));
    assert_eq!(
        exit_limit(Some(Duration::from_secs(90))),
        Duration::from_secs(90)
    );
    let busy = FakeRoles::new(true, 0);
    *busy.jobs.lock().unwrap() = Some(vec!["j1 on r1 (5s)".to_string()]);
    let jobs = std::sync::Arc::new(busy);
    let ends = jobs.clone();
    let end = async move {
        tokio::time::sleep(Duration::from_secs(300)).await;
        *ends.jobs.lock().unwrap() = Some(Vec::new());
    };
    let (left, ()) = tokio::join!(wait_for_hub_orders(&*jobs, exit_limit(None)), end);
    assert_eq!(left, 0);
}

#[tokio::test(start_paused = true)]
async fn down_wait_names_the_order_that_holds_the_runner_when_the_limit_passes() {
    let dir = TempDir::new("down-wait-holder");
    let layout = with_runner(&dir);
    let stuck = FakeRoles::new(true, usize::MAX);
    *stuck.jobs.lock().unwrap() = Some(vec!["j1 on r1 (5s)".to_string()]);
    let code = wait_for_exit(&layout, Vec::new(), &[], 0, Duration::from_secs(5), &stuck).await;
    assert_eq!(code, 1);
    let said = stuck.said_err();
    assert!(
        said.iter().any(|l| l == "r1 still holds j1 on r1 (5s)"),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|l| l.contains("--wait-timeout") && l.contains("--cancel")),
        "{said:?}"
    );
}

fn service_roles(answers_left: usize) -> FakeRoles {
    let mut roles = FakeRoles::new(false, answers_left);
    roles.service_runners = [("r1".to_string(), Some(true))].into();
    roles
}

fn held_service_job(restarts: bool) -> std::sync::Arc<HeldJob> {
    std::sync::Arc::new(HeldJob {
        restarts,
        channel_lost: !restarts,
        ..HeldJob::default()
    })
}

#[tokio::test(start_paused = true)]
async fn down_drains_a_service_runner_named_or_not_and_says_that_it_stays_stopped() {
    let dir = TempDir::new("down-drains-service");
    let layout = with_runner(&dir);
    for names in [vec!["r1".to_string()], Vec::new()] {
        let roles = service_roles(0);
        let code = down_with(&layout, names, false, &roles, pending::<()>()).await;
        assert_eq!(code, Ok(0));
        assert_eq!(
            *roles.told.lock().unwrap(),
            vec![("r1".to_string(), DownMode::Drain)]
        );
        let said = roles.said().join("\n");
        assert!(
            said.contains("takes no new job and stops when its job ends"),
            "{said}"
        );
    }
    assert!(down_roles(&layout, "user".into()).services);
}

#[tokio::test(start_paused = true)]
async fn down_wait_of_a_service_runner_ends_when_the_service_manager_says_it_stopped() {
    let dir = TempDir::new("down-wait-service");
    let layout = with_runner(&dir);
    let mut roles = service_roles(0);
    let job = held_service_job(false);
    let services = reached_services(&layout, Vec::new(), &roles).await;
    assert_eq!(services.len(), 1);
    roles.held_job = Some(job.clone());
    roles
        .told
        .lock()
        .unwrap()
        .push(("r1".into(), DownMode::Drain));
    let within = Duration::from_secs(5);
    let code = wait_for_exit(&layout, Vec::new(), &services, 0, within, &roles).await;
    assert_eq!(code, 1, "the channel is gone and the service still runs");
    assert!(
        roles
            .said_err()
            .iter()
            .any(|l| l == "did not exit within 5 s: r1"),
        "{:?}",
        roles.said_err()
    );
    let ends = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        job.ended.store(true, Ordering::SeqCst);
    };
    let start = tokio::time::Instant::now();
    let (code, ()) = tokio::join!(
        wait_for_exit(&layout, Vec::new(), &services, 0, exit_limit(None), &roles),
        ends
    );
    assert_eq!(code, 0);
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[tokio::test(start_paused = true)]
async fn a_runner_whose_channel_does_not_answer_is_not_waited_for_through_the_service_manager() {
    let dir = TempDir::new("down-wait-unreachable");
    let layout = with_runner(&dir);
    let mut roles = service_roles(0);
    roles.closed_channels = [("r1".to_string(), "no answer".to_string())].into();
    assert!(reached_services(&layout, Vec::new(), &roles)
        .await
        .is_empty());
}

#[tokio::test(start_paused = true)]
async fn down_warns_of_a_unit_with_restart_always_and_does_not_wait_for_the_restarted_service() {
    let dir = TempDir::new("down-restart-always");
    let layout = with_runner(&dir);
    for names in [vec!["r1".to_string()], Vec::new()] {
        let mut roles = service_roles(0);
        roles.restart_always = ["r1".to_string()].into();
        let job = held_service_job(true);
        roles.held_job = Some(job.clone());
        let ends = async {
            job.probed.0.acquire().await.unwrap().forget();
            job.ended.store(true, Ordering::SeqCst);
        };
        let run = async {
            tokio::join!(
                async {
                    let services = reached_services(&layout, names.clone(), &roles).await;
                    let code = down_with(&layout, names.clone(), false, &roles, pending::<()>())
                        .await
                        .unwrap();
                    wait_for_exit(
                        &layout,
                        names.clone(),
                        &services,
                        code,
                        exit_limit(None),
                        &roles,
                    )
                    .await
                },
                ends
            )
        };
        let (code, ()) = tokio::time::timeout(Duration::from_secs(60), run)
            .await
            .expect("down must not wait for the service that was started again");
        assert_eq!(code, 1);
        let said = roles.said_err().join("\n");
        assert!(said.contains("Restart=always"), "{said}");
        assert!(said.contains("started it again after the drain"), "{said}");
    }
}
