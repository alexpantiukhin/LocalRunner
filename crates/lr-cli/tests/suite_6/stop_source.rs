use crate::common::{log_lines_with, TempDir};
use lr_abstractions::fakes::FakeProcessInspector;
use lr_abstractions::{Frame, Listener, ProcessRef};
use lr_cli::commands::down_cmd::{IpcRoles, Roles};
use lr_cli::os_service::service_run::{serve, ServiceEnd};
use lr_cli::paths::Layout;
use lr_cli::roles::{start_broker, start_hub};
use lr_cli::run_mark::{self, Marked, RunMark};
use lr_cli::stop_events::{source, StopCause};
use lr_core::Timestamp;
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{
    stopped_by, ControlReply, DownMode, IpcOpenReply, RunnerControl, StopSource, PROTOCOL_VERSION,
};
use std::sync::Arc;
use std::time::Duration;

const HANG: Duration = Duration::from_secs(20);

fn layout(dir: &TempDir) -> Layout {
    let root = dir.path().join("state");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let user = lr_net::current_os_user().unwrap();
    let policy = format!("[listen]\naddress = []\n\n[[local_user]]\nname = {user:?}\n");
    std::fs::write(config.join("policy.toml"), policy).unwrap();
    Layout::new(root, config)
}

fn roles<'a>(layout: &'a Layout, command: &'static str) -> IpcRoles<'a> {
    IpcRoles {
        layout,
        principal: lr_net::current_os_principal().unwrap(),
        no_elevate: true,
        elevated_child: false,
        services: false,
        command,
    }
}

fn who(command: &str) -> String {
    let s = source(command);
    format!(
        "stopped by localrunner {command} (user {}, pid {}, directory {})",
        s.user, s.pid, s.dir
    )
}

/// `line` as the JSON log file holds it.
fn logged(line: &str) -> String {
    let text = serde_json::to_string(line).unwrap();
    text[1..text.len() - 1].to_string()
}

#[test]
fn every_stop_has_its_line() {
    let causes = [
        (StopCause::SigTerm, "stopped by signal SIGTERM"),
        (StopCause::SigInt, "stopped by signal SIGINT"),
        (StopCause::CtrlC, "stopped by Ctrl+C"),
        (StopCause::ConsoleClosed, "stopped: the console was closed"),
        (StopCause::Logoff, "stopped: the user logs off"),
        (
            StopCause::WindowsShutdown,
            "stopped: Windows is shutting down",
        ),
        (StopCause::ServiceManager, "stopped by the service manager"),
    ];
    for (cause, line) in causes {
        assert_eq!(cause.line(), line);
    }
    let from = StopSource {
        command: "restart".into(),
        user: "ci".into(),
        pid: 7,
        dir: "/x".into(),
    };
    assert_eq!(
        stopped_by(Some(&from), None),
        "stopped by localrunner restart (user ci, pid 7, directory /x)"
    );
    assert_eq!(
        stopped_by(None, Some("upgrade")),
        "stopped by localrunner upgrade of an older version"
    );
    assert_eq!(
        stopped_by(None, None),
        "stopped by a localrunner command of an older version"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_and_a_broker_log_the_command_that_stops_them() {
    let dir = TempDir::new("stop-command");
    let layout = layout(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let hub = start_hub(&layout, false).await.expect("hub starts");
    let asking = async {
        assert_eq!(roles(&layout, "upgrade").stop_hub().await, Ok(true));
        hub.wait().await;
    };
    tokio::time::timeout(HANG, asking).await.expect("hub stops");
    let restarting = roles(&layout, "restart");
    let asking = async { tokio::join!(restarting.stop_broker(), broker.wait()).0 };
    tokio::time::timeout(HANG, asking)
        .await
        .expect("broker stops")
        .expect("the broker is told to stop");
    assert!(!Marked::Hub.path(&layout).exists());
    assert!(!Marked::Broker.path(&layout).exists());
    assert_eq!(log_lines_with(&layout.root, &logged(&who("upgrade"))), 1);
    assert_eq!(log_lines_with(&layout.root, &logged(&who("restart"))), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runner_is_told_the_command_that_stops_it() {
    let dir = TempDir::new("stop-runner");
    let layout = layout(&dir);
    layout.prepare_ipc().unwrap();
    let principal = lr_net::current_os_principal().unwrap();
    let listener = IpcListener::bind(&layout.runner_ipc(&principal, "r1"), IpcAccess::OwnerOnly)
        .await
        .expect("control channel");
    let listener: Arc<dyn Listener> = Arc::new(listener);
    let served = async {
        let t = listener.accept().await.unwrap();
        t.recv().await.unwrap();
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        t.send(Frame::json(&ready).unwrap()).await.unwrap();
        let asked = t.recv().await.unwrap();
        t.send(Frame::json(&ControlReply::Ok).unwrap())
            .await
            .unwrap();
        serde_json::from_slice::<RunnerControl>(asked.as_bytes()).unwrap()
    };
    let stopping = roles(&layout, "runner delete");
    let both = async { tokio::join!(served, stopping.stop_runner("r1", DownMode::Drain, None)) };
    let (asked, told) = tokio::time::timeout(HANG, both).await.expect("answered");
    assert_eq!(told, Ok(true));
    assert_eq!(
        asked,
        RunnerControl::Down {
            mode: DownMode::Drain,
            reason: None,
            source: Some(source("runner delete")),
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_writes_why_it_stops() {
    for cause in [StopCause::ServiceManager, StopCause::WindowsShutdown] {
        let dir = TempDir::new("stop-service");
        let layout = layout(&dir);
        let end = serve(&layout, || {}, async move { cause }).await;
        assert_eq!(end, ServiceEnd::Stopped);
        assert_eq!(log_lines_with(&layout.root, cause.line()), 1, "{cause:?}");
        assert!(!Marked::Broker.path(&layout).exists());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_orderly_stop_removes_the_mark() {
    let dir = TempDir::new("stop-mark");
    let layout = layout(&dir);
    let hub = start_hub(&layout, false).await.expect("hub starts");
    assert!(Marked::Hub.path(&layout).exists());
    hub.stopped().await;
    assert!(!Marked::Hub.path(&layout).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_role_that_ends_without_being_asked_keeps_its_mark() {
    let dir = TempDir::new("stop-own-end");
    let layout = layout(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let hub = start_hub(&layout, false).await.expect("hub starts");
    hub.close_listeners();
    tokio::time::timeout(HANG, hub.wait())
        .await
        .expect("hub ends");
    broker.close_listeners();
    tokio::time::timeout(HANG, broker.wait())
        .await
        .expect("broker ends");
    assert!(Marked::Hub.path(&layout).exists());
    assert!(Marked::Broker.path(&layout).exists());
}

fn dead_mark() -> RunMark {
    RunMark {
        pid: i32::MAX as u32 - 7,
        start: 1,
        boot: lr_exec::boot_id(),
        since: Timestamp(0),
    }
}

#[test]
fn only_a_mark_without_a_live_process_is_reported() {
    let dir = TempDir::new("stop-dead");
    let layout = layout(&dir);
    let runner = Marked::Runner("r1".into());
    let processes = FakeProcessInspector::new();
    let told = |boot: &str| run_mark::unexpected(&layout, &runner, &processes, Some(boot));
    assert_eq!(told("b1"), None);
    let mark = RunMark {
        pid: 11,
        start: 5,
        boot: Some("b1".into()),
        since: Timestamp(0),
    };
    run_mark::write(&layout, &runner, &mark).unwrap();
    processes.add(ProcessRef {
        pid: 11,
        start: Some(5),
    });
    assert_eq!(told("b1"), None);
    let restarted = told("b2").expect("another boot");
    assert!(
        restarted.ends_with("; the machine was restarted since"),
        "{restarted}"
    );
    processes.remove(11);
    let line = told("b1").expect("no process");
    assert_eq!(
        line,
        format!(
            "runner r1: the previous run ended unexpectedly (pid 11, started {}); see {}",
            lr_cli::commands::timefmt::format_time(Timestamp(0)),
            layout.runner_dir("r1").join("logs").display()
        )
    );
    run_mark::remove(&runner.path(&layout), 12);
    assert!(told("b1").is_some());
    run_mark::remove(&runner.path(&layout), 11);
    assert_eq!(told("b1"), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_start_logs_the_unexpected_end() {
    let dir = TempDir::new("stop-next");
    let layout = layout(&dir);
    std::fs::create_dir_all(&layout.root).unwrap();
    run_mark::write(&layout, &Marked::Hub, &dead_mark()).unwrap();
    let hub = start_hub(&layout, false).await.expect("hub starts");
    hub.stopped().await;
    let line = "hub: the previous run ended unexpectedly";
    assert_eq!(log_lines_with(&layout.root, line), 1);
}

#[test]
fn status_reports_it_without_a_hub() {
    let dir = TempDir::new("stop-status");
    let layout = layout(&dir);
    std::fs::create_dir_all(&layout.root).unwrap();
    run_mark::write(&layout, &Marked::Hub, &dead_mark()).unwrap();
    for json in [false, true] {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_localrunner"));
        command
            .arg("--state-dir")
            .arg(&layout.root)
            .arg("--config-dir")
            .arg(&layout.config)
            .arg("status");
        if json {
            command.arg("--json");
        }
        let out = command.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("hub: the previous run ended unexpectedly"),
            "{text}"
        );
        assert_eq!(text.contains("unexpected_end"), json, "{text}");
    }
}
