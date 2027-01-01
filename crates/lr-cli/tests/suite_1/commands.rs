use async_trait::async_trait;
use lr_abstractions::fakes::{FakeNetwork, ManualClock};
use lr_abstractions::{Dialer, Frame, Listener, Peer, PeerAccess};
use lr_cli::admin::{serve, AdminApi};
use lr_cli::commands::jobs::{missing_label_text, LabelLookup};
use lr_cli::commands::view::{add_ages, status_json, status_text};
use lr_core::{Endpoint, JobId, JobState, Timestamp};
use lr_proto::{
    AdminReply, AdminRequest, BrokerStatus, CliReply, CliRequest, IpcChannel, IpcOpen,
    IpcOpenReply, JobDetail, JobSummary, PoolLoad, QueueItem, ReadReply, ReadRequest, RunningView,
    StatusView, WireSource, PROTOCOL_VERSION,
};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn localrunner(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(args)
        .env_remove("GITHUB_ACTIONS")
        .env(
            "LOCALRUNNER_STATE_DIR",
            std::env::temp_dir().join("lr-cli-no-state"),
        )
        .output()
        .expect("the binary runs")
}

#[test]
fn submit_without_as_refused() {
    for cmd in ["submit", "run"] {
        let out = localrunner(&[cmd, "unit"]);
        assert!(!out.status.success(), "{cmd} without --as succeeded");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("--as"), "{cmd}: {err}");
    }
}

#[test]
fn inside_github_actions_submit_needs_no_as() {
    let out = Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["submit", "unit"])
        .env(
            "LOCALRUNNER_STATE_DIR",
            std::env::temp_dir().join("lr-cli-no-state"),
        )
        .env("GITHUB_ACTIONS", "true")
        .env("GITHUB_REPOSITORY", "acme/app")
        .env("GITHUB_WORKFLOW", "ci")
        .env("GITHUB_JOB", "test")
        .env("GITHUB_RUN_ID", "42")
        .output()
        .expect("the binary runs");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("--as"), "{err}");
    assert!(
        err.contains("error: the hub is not running; start it: localrunner up"),
        "{err}"
    );
    assert!(!err.contains("pipe") && !err.contains("os error"), "{err}");
}

#[test]
fn status_without_a_hub_says_so_briefly() {
    let out = localrunner(&["status"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    let note = format!(
        "state directory: {} (from LOCALRUNNER_STATE_DIR)",
        std::env::temp_dir().join("lr-cli-no-state").display()
    );
    assert_eq!(
        err.trim(),
        format!("{note}\nerror: the hub is not running; start it: localrunner up")
    );
}

#[test]
fn without_a_hub_a_machine_with_a_broker_names_the_local_read_and_the_start() {
    let dir = std::env::temp_dir().join(format!("lr-cli-broker-no-hub-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("broker.db"), "").unwrap();
    std::fs::write(dir.join("hub.db"), "").unwrap();
    for command in ["status", "runners"] {
        let out = Command::new(env!("CARGO_BIN_EXE_localrunner"))
            .arg("--state-dir")
            .arg(&dir)
            .arg(command)
            .env_remove("GITHUB_ACTIONS")
            .output()
            .expect("the binary runs");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{command}: {err}");
        let expected = format!(
            "error: the hub is not running; read the broker of this machine: localrunner {command} --broker local; or start the hub: localrunner up"
        );
        assert!(err.contains(&expected), "{command}: {err}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_state_directory_note_goes_to_stderr_of_status_doctor_up_and_down_only() {
    let dir = std::env::temp_dir().join("lr-cli-no-state");
    for cmd in ["status", "doctor"] {
        let out = localrunner(&[cmd]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.starts_with(&format!(
                "state directory: {} (from LOCALRUNNER_STATE_DIR)\n",
                dir.display()
            )),
            "{cmd}: {err}"
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains("(from LOCALRUNNER_STATE_DIR)"));
    }
    let out = localrunner(&["jobs", "--as", "dev"]);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("state directory:"));
    let out = Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["status", "--state-dir"])
        .arg(&dir)
        .env_remove("GITHUB_ACTIONS")
        .env_remove("LOCALRUNNER_STATE_DIR")
        .output()
        .expect("the binary runs");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.starts_with(&format!(
            "state directory: {} (from --state-dir)\n",
            dir.display()
        )),
        "{err}"
    );
}

#[test]
fn the_state_directory_note_names_where_the_directory_came_from() {
    let layout = lr_cli::paths::Layout::new("/tmp/s".into(), "/tmp/s".into());
    let path = std::path::Path::new("/tmp/s");
    let env = std::ffi::OsStr::new("/tmp/s");
    assert_eq!(
        layout.state_dir_note(Some(path), Some(env)).unwrap(),
        format!(
            "state directory: {} (from --state-dir)",
            layout.root.display()
        )
    );
    assert_eq!(
        layout.state_dir_note(None, Some(env)).unwrap(),
        format!(
            "state directory: {} (from LOCALRUNNER_STATE_DIR)",
            layout.root.display()
        )
    );
    assert_eq!(layout.state_dir_note(None, None), None);
    assert_eq!(
        layout.state_dir_note(None, Some(std::ffi::OsStr::new(""))),
        None
    );
}

#[test]
fn version_prints_binary_and_protocol_version() {
    let out = localrunner(&["--version"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");
    assert!(
        text.contains(&format!(
            "protocol {}.{}",
            PROTOCOL_VERSION.major, PROTOCOL_VERSION.minor
        )),
        "{text}"
    );
}

fn summary(job: &str, state: JobState) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        job: JobId(job.into()),
        client_label: "dev".into(),
        state,
        platform: None,
        runner: Some("local:r1".into()),
        queued_at: Timestamp(1),
        started_at: None,
        finished_at: None,
        exit_code: None,
        reason: None,
        project: Some("owner/repo".into()),
        label: Some("agent-1".into()),
        profile: Some("unit".into()),
        source: Some(WireSource::Session),
        note: None,
        cwd: None,
        timeout_s: None,
        github_run_url: None,
        peak_mem_mb: None,
        peak_disk_mb: None,
        cpu_held: None,
        labels: Vec::new(),
        cancelled_by: None,
    }
}

#[test]
fn status_json_has_project_source_label() {
    let view = StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: vec![RunningView {
            summary: summary("j1", JobState::Running),
            steps: Vec::new(),
            last_lines: Vec::new(),
            last_output_ago_ms: None,
            requested: None,
            needs: None,
        }],
        queue: vec![QueueItem {
            summary: summary("j2", JobState::Queued),
            position: 1,
            wait_reason: Some("runner busy".into()),
            wait_code: None,
            priority: None,
            requested: None,
            detail: None,
            needs: None,
        }],
        recent: Vec::new(),
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 1024,
            used_cpu: 0,
            total_cpu: 1,
        },
        next: None,
        queue_total: None,
    };
    let json = status_json(&[("local".to_string(), view)]);
    let brokers = json["brokers"].as_array().expect("brokers array");
    assert_eq!(brokers[0]["broker"], "local");
    for (list, job) in [("running", "j1"), ("queue", "j2")] {
        let item = &brokers[0][list][0];
        assert_eq!(item["job"], job, "{list}: {item}");
        assert_eq!(item["project"], "owner/repo", "{list}: {item}");
        assert_eq!(item["source"], "session", "{list}: {item}");
        assert_eq!(item["label"], "agent-1", "{list}: {item}");
    }
    assert_eq!(brokers[0]["queue"][0]["wait_reason"], "runner busy");
    assert_eq!(brokers[0]["running"][0]["finished"], false);
    assert_eq!(brokers[0]["queue"][0]["finished"], false);
}

#[test]
fn status_json_marks_a_finished_order_with_finished_true() {
    let view = StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: Vec::new(),
        queue: Vec::new(),
        recent: vec![summary("j3", JobState::Passed)],
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 1024,
            used_cpu: 0,
            total_cpu: 1,
        },
        next: None,
        queue_total: None,
    };
    let json = status_json(&[("local".to_string(), view)]);
    assert_eq!(json["brokers"][0]["recent"][0]["finished"], true);
}

#[test]
fn a_monitor_that_reads_state_and_finished_sees_no_clock_in_them() {
    let view = || StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: vec![RunningView {
            summary: summary("j1", JobState::Running),
            steps: Vec::new(),
            last_lines: Vec::new(),
            last_output_ago_ms: None,
            requested: None,
            needs: None,
        }],
        queue: Vec::new(),
        recent: Vec::new(),
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 1024,
            used_cpu: 0,
            total_cpu: 1,
        },
        next: None,
        queue_total: None,
    };
    let at = |ms: u64| {
        let mut json = status_json(&[("local".to_string(), view())]);
        add_ages(&mut json, Timestamp(ms));
        json["brokers"][0]["running"][0].clone()
    };
    let (early, late) = (at(10_000), at(70_000));
    assert_ne!(
        early["age_s"], late["age_s"],
        "the age is the only clock here"
    );
    for key in ["state", "finished", "job", "profile"] {
        assert_eq!(early[key], late[key], "{key} must not change with time");
    }
    assert_eq!(early["state"], "running");
    assert_eq!(early["finished"], false);
}

fn queue_of(items: Vec<(&str, Option<i64>, &[&str])>) -> Vec<(String, StatusView)> {
    let queue = items
        .into_iter()
        .enumerate()
        .map(|(i, (job, priority, labels))| {
            let mut s = summary(job, JobState::Queued);
            s.labels = labels.iter().map(|l| l.to_string()).collect();
            QueueItem {
                summary: s,
                position: i as u32 + 1,
                wait_reason: None,
                wait_code: None,
                priority,
                requested: None,
                detail: None,
                needs: None,
            }
        })
        .collect();
    let view = StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: Vec::new(),
        queue,
        recent: Vec::new(),
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 1024,
            used_cpu: 0,
            total_cpu: 1,
        },
        next: None,
        queue_total: None,
    };
    vec![("local".to_string(), view)]
}

#[test]
fn status_shows_the_priority_of_each_queued_order_when_the_broker_sends_it() {
    let views = queue_of(vec![("hi", Some(50), &["release"]), ("lo", Some(0), &[])]);
    let text = status_text(&views, Timestamp(10_000));
    let line_of = |job: &str| {
        text.lines()
            .find(|l| l.contains(&format!("  {job}  ")))
            .unwrap_or_else(|| panic!("{job}: {text}"))
            .to_string()
    };
    assert!(line_of("hi").ends_with("#1  priority 50"), "{text}");
    assert!(line_of("lo").ends_with("#2  priority 0"), "{text}");
    let json = status_json(&views);
    let queue = &json["brokers"][0]["queue"];
    assert_eq!(queue[0]["priority"], 50);
    assert_eq!(queue[1]["priority"], 0);
    assert_eq!(
        queue[0]["label"], "agent-1",
        "the JSON key of the client label stays"
    );
    assert_eq!(queue[0]["labels"], serde_json::json!(["release"]));
}

#[test]
fn an_older_broker_sends_no_priority_and_status_prints_none() {
    let views = queue_of(vec![("old", None, &[])]);
    let text = status_text(&views, Timestamp(10_000));
    assert!(!text.contains("priority"), "{text}");
    let json = status_json(&views);
    assert!(json["brokers"][0]["queue"][0]["priority"].is_null());
    let wire = serde_json::json!({
        "summary": serde_json::to_value(summary("w", JobState::Queued)).unwrap(),
        "position": 1,
        "wait_reason": null,
    });
    let item: QueueItem = serde_json::from_value(wire).expect("a queue item without the new field");
    assert_eq!(item.priority, None);
}

#[test]
fn status_shows_note_directory_and_age_of_each_job() {
    let mut queued = summary("j2", JobState::Queued);
    queued.queued_at = Timestamp(10_000);
    queued.note = Some("fix flaky test".into());
    queued.cwd = Some("/work/repo".into());
    queued.labels = vec!["release".into(), "work".into()];
    let view = StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: Vec::new(),
        queue: vec![QueueItem {
            summary: queued,
            position: 1,
            wait_reason: None,
            wait_code: None,
            priority: None,
            requested: None,
            detail: None,
            needs: None,
        }],
        recent: Vec::new(),
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 1024,
            used_cpu: 0,
            total_cpu: 1,
        },
        next: None,
        queue_total: None,
    };
    let views = [("local".to_string(), view)];
    let now = Timestamp(195_000);
    let text = status_text(&views, now);
    assert!(
        text.contains("j2   Queued  owner/repo  session  agent-1  local:r1  3m05s  #1"),
        "{text}"
    );
    assert!(
        text.contains("dir /work/repo  note: fix flaky test  labels: release, work"),
        "{text}"
    );
    let mut json = status_json(&views);
    add_ages(&mut json, now);
    let item = &json["brokers"][0]["queue"][0];
    assert_eq!(item["age_s"], 185);
    assert_eq!(item["note"], "fix flaky test");
    assert_eq!(item["cwd"], "/work/repo");
    assert_eq!(item["labels"], serde_json::json!(["release", "work"]));
    let bare = serde_json::to_value(summary("j3", JobState::Queued)).unwrap();
    assert!(
        bare.get("note").is_none() && bare.get("cwd").is_none() && bare.get("labels").is_none(),
        "{bare}"
    );
    let old: JobSummary = serde_json::from_value({
        let mut v = bare.clone();
        v.as_object_mut().unwrap().remove("source");
        v
    })
    .unwrap();
    assert_eq!(old.note, None);
}

#[derive(Default)]
struct Recorder(Mutex<Vec<AdminRequest>>);

#[async_trait]
impl AdminApi for Recorder {
    async fn handle(&self, _peer: &Peer, req: AdminRequest) -> AdminReply {
        self.0.lock().unwrap().push(req);
        AdminReply::Ok {
            warnings: Vec::new(),
        }
    }
}

async fn admin_call(net: &FakeNetwork, peer: Peer) -> Option<AdminReply> {
    let t = net.dialer(peer).dial("admin", None).await.expect("dial");
    let hello = IpcOpen::Hello {
        version: PROTOCOL_VERSION,
        channel: IpcChannel::Admin,
    };
    t.send(Frame::json(&hello).unwrap()).await.unwrap();
    let opened: IpcOpenReply = tokio::time::timeout(Duration::from_secs(5), t.recv())
        .await
        .expect("answer in time")
        .ok()?
        .parse()
        .unwrap();
    if !matches!(opened, IpcOpenReply::Ready { .. }) {
        return None;
    }
    t.send(Frame::json(&AdminRequest::PolicyReload).unwrap())
        .await
        .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(5), t.recv())
        .await
        .expect("answer in time")
        .ok()?;
    Some(reply.parse().unwrap())
}

#[tokio::test]
async fn admin_command_over_network_not_accepted() {
    let clock = Arc::new(ManualClock::new(Timestamp(1)));
    let net = FakeNetwork::new(clock.clone());
    let server_peer = Peer {
        endpoint: Endpoint::Ipc {
            os_user: "owner".into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let listener = Arc::new(net.listen("admin", server_peer));
    let api = Arc::new(Recorder::default());
    tokio::spawn(serve(listener, api.clone(), clock));

    let remote = Peer {
        endpoint: Endpoint::Addr("10.0.0.9".parse().unwrap()),
        key: Some("pk".into()),
        access: PeerAccess::Member,
    };
    assert_eq!(admin_call(&net, remote).await, None);
    assert!(
        api.0.lock().unwrap().is_empty(),
        "a network peer reached the admin API"
    );

    let local = Peer {
        endpoint: Endpoint::Ipc {
            os_user: "owner".into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    assert_eq!(
        admin_call(&net, local).await,
        Some(AdminReply::Ok {
            warnings: Vec::new()
        })
    );
    assert_eq!(*api.0.lock().unwrap(), vec![AdminRequest::PolicyReload]);
}

#[test]
fn mem_flag_takes_megabytes_or_a_unit_suffix() {
    use lr_cli::commands::parse_mem_mb;
    for (text, mb) in [
        ("6144", 6144),
        ("6g", 6144),
        ("6G", 6144),
        ("512m", 512),
        ("512M", 512),
        ("1g", 1024),
    ] {
        assert_eq!(parse_mem_mb(text), Ok(mb), "{text}");
    }
    for bad in [
        "",
        "0",
        "0g",
        "g",
        "6x",
        "-1",
        "1.5g",
        "6 g",
        "99999999999999999999g",
    ] {
        let err = parse_mem_mb(bad).expect_err(bad);
        assert!(err.contains("6g") && err.contains("512m"), "{bad}: {err}");
    }
}

#[test]
fn submit_and_run_accept_mem_and_cpu() {
    use clap::Parser;
    use lr_cli::commands::{Cli, Command};
    for cmd in ["submit", "run"] {
        let cli = Cli::try_parse_from([
            "localrunner",
            cmd,
            "unit",
            "--as",
            "a",
            "--mem",
            "6g",
            "--cpu",
            "4",
        ])
        .unwrap();
        let order = match cli.command {
            Command::Submit { order, .. } | Command::Run { order } => order,
            other => panic!("{other:?}"),
        };
        assert_eq!((order.mem, order.cpu), (Some(6144), Some(4)));
        let plain = Cli::try_parse_from(["localrunner", cmd, "unit", "--as", "a"]).unwrap();
        let order = match plain.command {
            Command::Submit { order, .. } | Command::Run { order } => order,
            other => panic!("{other:?}"),
        };
        assert_eq!((order.mem, order.cpu), (None, None));
    }
    for args in [["--mem", "6x"], ["--cpu", "0"], ["--cpu", "two"]] {
        let err =
            Cli::try_parse_from(["localrunner", "run", "unit", "--as", "a", args[0], args[1]])
                .unwrap_err()
                .to_string();
        assert!(err.contains(args[0]), "{err}");
    }
}

#[test]
fn submit_warnings_go_to_the_error_stream_one_per_line() {
    let mut err = Vec::new();
    let warnings = vec![
        "warning: uncommitted changes are ignored: the runner checks out the pushed commit abc1234"
            .to_string(),
    ];
    lr_cli::commands::jobs::print_warnings(&warnings, &mut err);
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!("{}\n", warnings[0])
    );
}

fn write_handle(dir: &std::path::Path, job: &str, label: &str, at: u64) {
    let runner = dir.join("temp").join("runner");
    std::fs::create_dir_all(&runner).unwrap();
    let body = serde_json::json!({
        "job": job, "label": label, "profile": "unit", "submitted_at": at, "detached": false
    });
    std::fs::write(runner.join(format!("{job}.json")), body.to_string()).unwrap();
}

#[test]
fn jobs_label_comes_from_the_last_handle_in_the_directory() {
    use lr_cli::commands::jobs::label_from_last_handle;
    let d = crate::common::TempDir::new("jobs");
    write_handle(d.path(), "j-1", "agent-a", 100);
    write_handle(d.path(), "j-3", "agent-c", 300);
    write_handle(d.path(), "j-2", "agent-b", 200);
    std::fs::write(d.path().join("temp/runner/j-3.log"), "log").unwrap();
    std::fs::write(d.path().join("temp/runner/queue.json"), "{not a handle").unwrap();
    assert_eq!(label_from_last_handle(d.path()).unwrap(), "agent-c");
}

#[test]
fn jobs_without_as_and_without_a_handle_names_the_flag() {
    use lr_cli::commands::jobs::label_from_last_handle;
    let d = crate::common::TempDir::new("jobs");
    let e = label_from_last_handle(d.path()).unwrap_err();
    assert!(e.contains("--as") && e.contains("temp"), "{e}");
}

#[test]
fn jobs_mine_without_as_is_not_a_usage_error() {
    let d = crate::common::TempDir::new("jobs");
    let out = Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["jobs", "--mine"])
        .current_dir(d.path())
        .env(
            "LOCALRUNNER_STATE_DIR",
            std::env::temp_dir().join("lr-cli-no-state"),
        )
        .output()
        .expect("the binary runs");
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no handle"), "{err}");
}

#[test]
fn jobs_label_ignores_oversized_and_non_regular_handles() {
    use lr_cli::commands::jobs::label_from_last_handle;
    let d = crate::common::TempDir::new("jobs");
    write_handle(d.path(), "j-1", "agent-a", 100);
    let big = serde_json::json!({
        "job": "j-9", "label": "huge", "profile": "unit", "submitted_at": 900,
        "detached": false, "pad": "x".repeat(70 * 1024)
    });
    std::fs::write(d.path().join("temp/runner/j-9.json"), big.to_string()).unwrap();
    std::fs::create_dir(d.path().join("temp/runner/j-8.json")).unwrap();
    #[cfg(unix)]
    {
        let target = d.path().join("elsewhere.json");
        let body = serde_json::json!({"label": "linked", "submitted_at": 800});
        std::fs::write(&target, body.to_string()).unwrap();
        std::os::unix::fs::symlink(&target, d.path().join("temp/runner/j-7.json")).unwrap();
    }
    assert_eq!(label_from_last_handle(d.path()).unwrap(), "agent-a");
}

#[test]
fn down_without_flags_drains() {
    use clap::Parser;
    use lr_cli::commands::down_cmd::down_mode;
    use lr_cli::commands::{Cli, Command};
    use lr_proto::DownMode;
    let mode = |args: &[&str]| {
        let mut argv = vec!["localrunner", "down"];
        argv.extend_from_slice(args);
        match Cli::try_parse_from(argv).unwrap().command {
            Command::Down { cancel, .. } => down_mode(cancel),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(mode(&[]), DownMode::Drain);
    assert_eq!(mode(&["r1"]), DownMode::Drain);
    assert_eq!(mode(&["--drain"]), DownMode::Drain);
    assert_eq!(mode(&["--cancel"]), DownMode::Cancel);
    assert!(Cli::try_parse_from(["localrunner", "down", "--drain", "--cancel"]).is_err());
}

#[test]
fn jobs_mine_prints_project_source_and_label_together() {
    use lr_cli::commands::jobs::mine_line;
    assert_eq!(
        mine_line(&summary("j1", JobState::Running)),
        "j1\tRunning\tunit\tlocal:r1\towner/repo\tsession\tagent-1\t-\t-"
    );
    let mut bare = summary("j2", JobState::Queued);
    (bare.project, bare.source, bare.label) = (None, None, None);
    assert_eq!(
        mine_line(&bare),
        "j2\tQueued\tunit\tlocal:r1\t-\t-\t-\t-\t-"
    );
    let mut ran = summary("j3", JobState::Passed);
    ran.started_at = Some(Timestamp(2000));
    ran.finished_at = Some(Timestamp(9000));
    ran.runner = Some("vps:vps-1b74".into());
    let line = mine_line(&ran);
    let cells: Vec<&str> = line.split('\t').collect();
    assert_eq!(cells[3], "vps:vps-1b74");
    assert_eq!(
        cells[7],
        lr_cli::commands::timefmt::format_time(Timestamp(2000))
    );
    assert_eq!(
        cells[8],
        lr_cli::commands::timefmt::format_time(Timestamp(9000))
    );
}

#[test]
fn wait_takes_several_jobs_or_a_label_and_log_takes_a_label() {
    use clap::Parser;
    use lr_cli::commands::Cli;
    for args in [
        &["wait", "j1", "j2"][..],
        &["wait", "--as", "agent-1"][..],
        &["wait", "j1", "--as", "agent-1"][..],
        &["log", "j1", "--as", "agent-1"][..],
    ] {
        let mut argv = vec!["localrunner"];
        argv.extend(args);
        assert!(Cli::try_parse_from(&argv).is_ok(), "{args:?}");
    }
    assert!(Cli::try_parse_from(["localrunner", "wait"]).is_err());
}

#[test]
fn wait_follows_the_given_ids_the_active_jobs_of_a_label_or_its_last_job() {
    use lr_cli::commands::jobs::wait_targets;
    let mut running = summary("j2", JobState::Running);
    running.profile = Some("gate".into());
    let done = summary("j1", JobState::Passed);
    let ids = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let job = |s: &str| JobId(s.into());
    assert_eq!(
        wait_targets(&ids(&["j9", "j8"]), None, &[], &[]).unwrap(),
        vec![(job("j9"), None), (job("j8"), None)]
    );
    assert_eq!(
        wait_targets(
            &[],
            Some("a"),
            &[running.clone()],
            &[done.clone(), running.clone()]
        )
        .unwrap(),
        vec![(job("j2"), Some("gate".into()))]
    );
    assert_eq!(
        wait_targets(&[], Some("a"), &[], std::slice::from_ref(&done)).unwrap(),
        vec![(job("j1"), Some("unit".into()))]
    );
    assert_eq!(
        wait_targets(&[], Some("a"), &[], &[]).unwrap_err(),
        "no jobs of label a"
    );
    assert_eq!(
        wait_targets(&ids(&["j1"]), Some("a"), &[], &[done]).unwrap(),
        vec![(job("j1"), Some("unit".into()))]
    );
    assert_eq!(
        wait_targets(&ids(&["j7"]), Some("a"), &[], &[]).unwrap_err(),
        "job j7 is not a job of label a known to the hub"
    );
}

#[test]
fn wait_keeps_the_last_lines_and_hints_how_to_read_the_rest() {
    use lr_cli::commands::jobs::Tail;
    let job = JobId("j1".into());
    let mut tail = Tail::new(3);
    tail.push("one\ntw");
    tail.push("o\r\nthree\nfour\nfi");
    tail.push("ve");
    let (body, hint) = tail.finish(&job);
    assert_eq!(
        body,
        "... 2 earlier lines left out ...\nthree\nfour\nfive\n"
    );
    let hint = hint.expect("lines were left out");
    assert!(hint.contains("last 3 lines"), "{hint}");
    assert!(hint.contains("localrunner wait j1 --full"), "{hint}");
    assert!(hint.contains("localrunner log j1 --tail 200"), "{hint}");

    let mut short = Tail::new(3);
    short.push("a\nb\n");
    assert_eq!(short.finish(&job), ("a\nb\n".to_string(), None));
}

#[test]
fn wait_takes_full_for_one_job_and_it_changes_nothing_for_several() {
    use clap::Parser;
    use lr_cli::commands::Cli;
    for args in [
        &["wait", "j1", "--full"][..],
        &["wait", "--as", "agent-1", "--full"][..],
        &["wait", "j1", "--full", "--json"][..],
    ] {
        let mut line = vec!["localrunner"];
        line.extend_from_slice(args);
        assert!(Cli::try_parse_from(line).is_ok(), "{args:?}");
    }
}

#[test]
fn a_wait_line_names_the_job_the_profile_and_the_state() {
    use lr_cli::commands::jobs::{wait_line, Ended};
    let ended = |state| Ended::Exit {
        state,
        exit_code: Some(0),
        reason: None,
        cpu_held: None,
    };
    let job = JobId("j1".into());
    assert_eq!(
        wait_line(&job, Some("unit"), &ended(JobState::Passed)),
        "j1 unit Passed"
    );
    assert_eq!(
        wait_line(&job, None, &ended(JobState::Failed)),
        "j1 - Failed"
    );
    assert_eq!(wait_line(&job, None, &Ended::Rejected), "j1 - Rejected");
}

#[test]
fn a_wait_names_the_time_at_the_cpu_quota_only_when_there_is_one() {
    use lr_cli::commands::jobs::{cpu_note, ended_json, ended_of, Ended};
    let mut s = summary("j1", JobState::Passed);
    s.exit_code = Some(0);
    let quiet = ended_of(&s).unwrap();
    assert_eq!(cpu_note(&s.job, &quiet), None);
    assert!(ended_json(&s.job, &quiet).get("cpu_held").is_none());
    s.cpu_held = Some(lr_core::CpuHeld {
        held_ms: 4_600,
        run_ms: 12_000,
        cores: 6.0,
    });
    let held = ended_of(&s).unwrap();
    assert_eq!(
        cpu_note(&s.job, &held).as_deref(),
        Some("job j1: at the CPU quota (6 cores) for 4.6 s of 12 s; raise cpu in the profile or lower the parallelism")
    );
    assert_eq!(
        ended_json(&s.job, &held)["cpu_held"],
        serde_json::json!({"held_ms": 4600, "run_ms": 12000, "cores": 6.0})
    );
    assert_eq!(cpu_note(&s.job, &Ended::TimedOut), None);
}

#[test]
fn a_failed_wait_is_one_line_with_code_5_and_does_not_end_the_others() {
    use lr_cli::commands::jobs::{wait_result, Ended};
    let job = JobId("j1".into());
    let (line, code) = wait_result(&job, Some("unit"), Err("not found".into()), false);
    assert_eq!((line.as_str(), code), ("j1 unit Error: not found", 5));
    let (json, code) = wait_result(&job, None, Err("not found".into()), true);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        (v["job"].as_str(), v["error"].as_str(), code),
        (Some("j1"), Some("not found"), 5)
    );
    let ok = Ended::Exit {
        state: JobState::Passed,
        exit_code: Some(0),
        reason: None,
        cpu_held: None,
    };
    assert_eq!(
        wait_result(&job, Some("unit"), Ok(ok), false),
        ("j1 unit Passed".to_string(), 0)
    );
}

#[test]
fn the_end_notice_of_a_followed_job_is_silent_inside_a_wait_over_several_jobs() {
    use lr_cli::commands::jobs::exit_notice;
    let job = JobId("j1".into());
    assert_eq!(
        exit_notice(&job, JobState::Passed, None, true).as_deref(),
        Some("job j1: Passed")
    );
    assert_eq!(exit_notice(&job, JobState::Passed, None, false), None);
}

#[cfg(unix)]
#[test]
fn prepare_ipc_failure_names_the_directory() {
    let dir = crate::common::TempDir::new("ipc-dir");
    let root = dir.path().join("state");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("ipc"), b"").unwrap();
    let layout = lr_cli::paths::Layout::new(root.clone(), dir.path().join("config"));
    let e = layout.prepare_ipc().unwrap_err().to_string();
    assert!(e.contains(&root.join("ipc").display().to_string()), "{e}");
}

fn detail_with_label(label: Option<&str>) -> JobDetail {
    let mut s = summary("j1", JobState::Running);
    s.label = label.map(String::from);
    JobDetail {
        runner_os: None,
        summary: s,
        note: None,
        cwd: None,
        os_user: None,
        source: None,
        github_run_url: None,
        steps: Vec::new(),
        secrets: Vec::new(),
        cancelled_by: None,
        wait_reason: None,
        cancel_text: None,
        needs: None,
    }
}

#[test]
fn cancel_parses_without_as_so_the_message_can_name_the_label() {
    use clap::Parser;
    let cli = lr_cli::commands::Cli::try_parse_from(["localrunner", "cancel", "j1"]).unwrap();
    assert!(matches!(
        cli.command,
        lr_cli::commands::Command::Cancel { label: None, .. }
    ));
}

#[test]
fn cancel_without_as_names_the_label_of_a_known_job() {
    let d = detail_with_label(Some("agent-1"));
    assert_eq!(
        missing_label_text(Some("j1"), LabelLookup::Known(Some(&d))),
        "cancel: --as <LABEL> is required; the label of j1 is agent-1: run `localrunner cancel j1 --as agent-1`, or add --force to cancel it without --as"
    );
}

#[test]
fn cancel_without_as_says_unknown_for_an_unknown_job() {
    let text = missing_label_text(Some("j9"), LabelLookup::Unknown);
    assert!(text.starts_with("cancel: --as <LABEL> is required; job j9 is not known"));
    assert!(text.contains("label is unknown"), "{text}");
}

#[test]
fn cancel_without_as_does_not_name_a_label_the_status_hides() {
    let d = detail_with_label(None);
    let text = missing_label_text(Some("j1"), LabelLookup::Known(Some(&d)));
    assert!(text.contains("not shown to you"), "{text}");
    assert!(!text.contains("agent-1"));
    assert_eq!(
        missing_label_text(Some("j1"), LabelLookup::Unasked),
        "cancel: --as <LABEL> is required"
    );
    assert_eq!(
        missing_label_text(None, LabelLookup::Unasked),
        "cancel: --as <LABEL> is required"
    );
}

fn status_with_output_age(ago: Option<u64>) -> Vec<(String, StatusView)> {
    let view = StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: vec![RunningView {
            summary: summary("j1", JobState::Running),
            steps: Vec::new(),
            last_lines: Vec::new(),
            last_output_ago_ms: ago,
            requested: None,
            needs: None,
        }],
        queue: Vec::new(),
        recent: Vec::new(),
        pool: PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 1024,
            used_cpu: 0,
            total_cpu: 1,
        },
        next: None,
        queue_total: None,
    };
    vec![("local".to_string(), view)]
}

#[test]
fn status_says_how_long_ago_a_running_job_last_wrote_to_its_log() {
    let text = status_text(&status_with_output_age(Some(7_000)), Timestamp(10_000));
    assert!(text.contains("  last output 7.0s ago"), "{text}");
    let text = status_text(&status_with_output_age(Some(125_000)), Timestamp(10_000));
    assert!(text.contains("  last output 2m05s ago"), "{text}");
    let text = status_text(&status_with_output_age(None), Timestamp(10_000));
    assert!(!text.contains("last output"), "{text}");
}

#[test]
fn status_json_has_the_output_age_of_a_running_job_when_the_broker_gave_one() {
    let json = status_json(&status_with_output_age(Some(7_000)));
    assert_eq!(
        json["brokers"][0]["running"][0]["last_output_ago_ms"],
        7_000
    );
    let json = status_json(&status_with_output_age(None));
    assert!(json["brokers"][0]["running"][0]["last_output_ago_ms"].is_null());
}

#[test]
fn a_status_from_an_older_broker_has_no_output_age() {
    let mut running = serde_json::to_value(&status_with_output_age(None)[0].1.running[0]).unwrap();
    assert!(running.get("last_output_ago_ms").is_none(), "{running}");
    running
        .as_object_mut()
        .unwrap()
        .remove("last_output_ago_ms");
    let back: RunningView = serde_json::from_value(running).unwrap();
    assert_eq!(back.last_output_ago_ms, None);
}

#[test]
fn a_finished_record_of_the_history_gives_the_end_and_the_place_of_a_forgotten_order() {
    use lr_cli::commands::jobs::{ended_json_at, ended_of, Ended};
    use lr_cli::commands::wait_events::Place;
    let mut s = summary("j9", JobState::Passed);
    s.exit_code = Some(0);
    s.platform = Some("linux".into());
    let ended = ended_of(&s).unwrap();
    assert!(matches!(
        ended,
        Ended::Exit {
            state: JobState::Passed,
            ..
        }
    ));
    let mut place = Place::default();
    place.fill("vps", &s);
    assert_eq!(place.runner.as_deref(), Some("vps:r1"));
    assert_eq!(place.broker.as_deref(), Some("vps"));
    let json = ended_json_at(&s.job, &ended, &place);
    assert_eq!(json["runner"], "vps:r1");
    assert_eq!(json["broker"], "vps");
    assert_eq!(json["platform"], "linux");
    assert!(json["runner_os"].is_null());
    place.runner_os = Some("Ubuntu 24.04".into());
    assert_eq!(
        ended_json_at(&s.job, &ended, &place)["runner_os"],
        "Ubuntu 24.04"
    );
    place.runner_os = None;
    assert!(ended_of(&summary("j10", JobState::Running)).is_none());
    let mut given_back = summary("j11", JobState::Failed);
    given_back.reason = Some(lr_proto::ReasonCode::Moved);
    assert!(
        ended_of(&given_back).is_none(),
        "the order goes on elsewhere"
    );
    place.runner = Some("local:kept".into());
    place.fill("local", &s);
    assert_eq!(
        place.runner.as_deref(),
        Some("local:r1"),
        "the record of the broker that ran the order wins"
    );
}

#[derive(Clone)]
struct WaitHub {
    held_failed: &'static str,
    lost: &'static str,
    records: Vec<(&'static str, &'static str, JobState, bool)>,
    failed_seen: Arc<tokio::sync::Notify>,
}

impl WaitHub {
    async fn answer(self, t: Box<dyn lr_abstractions::Transport>) {
        let Ok(_hello) = t.recv().await else { return };
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        t.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = t.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let reply = match req {
                CliRequest::Events => continue,
                CliRequest::Brokers => CliReply::Brokers {
                    brokers: ["local", "vps"]
                        .map(|name| BrokerStatus {
                            name: name.into(),
                            zone: None,
                            available: true,
                            outbox: 0,
                            since: None,
                            version: None,
                        })
                        .to_vec(),
                },
                CliRequest::Wait { job } if job.0 == self.held_failed => CliReply::Exit {
                    job,
                    state: JobState::Failed,
                    exit_code: Some(3),
                    reason: None,
                    cpu_held: None,
                },
                CliRequest::Wait { job } => {
                    if job.0 == self.lost {
                        self.failed_seen.notified().await;
                    }
                    CliReply::Error(lr_proto::ProtocolError {
                        code: lr_proto::ProtocolErrorCode::Unavailable,
                        message: match job.0 == self.lost {
                            true => "gone".into(),
                            false => format!("job {job} is not known to this hub"),
                        },
                        supported: None,
                    })
                }
                CliRequest::Read(r) => {
                    let broker = r.broker.unwrap_or_default();
                    let reply = self.read(&broker, &r.request);
                    CliReply::Read { broker, reply }
                }
                other => panic!("unexpected {other:?}"),
            };
            if t.send(Frame::json(&reply).unwrap()).await.is_err() {
                return;
            }
        }
    }

    fn read(&self, broker: &str, request: &ReadRequest) -> ReadReply {
        let missing = ReadReply::NotFound {
            what: "nothing".into(),
        };
        let ReadRequest::HistoryShow { job, .. } = request else {
            return missing;
        };
        if job.0 == self.held_failed {
            self.failed_seen.notify_one();
        }
        let Some((_, _, state, moved)) = self
            .records
            .iter()
            .find(|(b, j, _, _)| *b == broker && *j == job.0)
        else {
            return missing;
        };
        let mut summary = summary(&job.0, *state);
        summary.platform = Some("linux".into());
        summary.runner = Some(format!("on-{broker}"));
        summary.reason = moved.then_some(lr_proto::ReasonCode::Moved);
        ReadReply::Job(Box::new(JobDetail {
            runner_os: Some("linux".into()),
            summary,
            note: None,
            cwd: None,
            os_user: None,
            source: None,
            github_run_url: None,
            steps: Vec::new(),
            secrets: Vec::new(),
            cancelled_by: None,
            wait_reason: None,
            cancel_text: None,
            needs: None,
        }))
    }
}

async fn served(
    hub: WaitHub,
) -> (
    crate::common::TempDir,
    lr_cli::paths::Layout,
    tokio::task::JoinHandle<()>,
) {
    let dir = crate::common::TempDir::new("wait-hub");
    let state = dir.path().join("state");
    let config = dir.path().join("config");
    let layout = lr_cli::paths::Layout::resolve(Some(state.clone()), Some(config.clone())).unwrap();
    layout.prepare_own_ipc().unwrap();
    let principal = lr_net::current_os_principal().unwrap();
    let listener =
        lr_net::IpcListener::bind(&layout.hub_ipc(&principal), lr_net::IpcAccess::OwnerOnly)
            .await
            .expect("hub IPC");
    let serve = tokio::spawn(async move {
        while let Ok(t) = listener.accept().await {
            tokio::spawn(hub.clone().answer(t));
        }
    });
    (dir, layout, serve)
}

async fn waited(hub: WaitHub, jobs: &[&str]) -> i32 {
    use clap::Parser;
    use lr_cli::commands::Cli;
    let (_dir, layout, serve) = served(hub).await;
    let mut args = vec![
        "localrunner",
        "--state-dir",
        layout.root.to_str().unwrap(),
        "--config-dir",
        layout.config.to_str().unwrap(),
        "wait",
        "--json",
    ];
    args.extend_from_slice(jobs);
    let code = lr_cli::commands::run(Cli::try_parse_from(args).unwrap()).await;
    serve.abort();
    code
}

fn wait_hub(records: Vec<(&'static str, &'static str, JobState, bool)>) -> WaitHub {
    WaitHub {
        held_failed: "j-failed",
        lost: "j-gone",
        records,
        failed_seen: Arc::new(tokio::sync::Notify::new()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_over_several_jobs_ends_with_the_code_of_the_failed_wait() {
    let code = waited(wait_hub(Vec::new()), &["j-failed", "j-gone"]).await;
    assert_eq!(code, 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forgotten_order_is_not_over_at_the_record_that_was_moved() {
    let moved = ("local", "j1", JobState::Failed, true);
    assert_eq!(waited(wait_hub(vec![moved]), &["j1"]).await, 5);
    let running = ("vps", "j1", JobState::Running, false);
    assert_eq!(waited(wait_hub(vec![moved, running]), &["j1"]).await, 5);
    let passed = ("vps", "j1", JobState::Passed, false);
    assert_eq!(waited(wait_hub(vec![moved, passed]), &["j1"]).await, 0);
}

async fn placed_by(
    records: Vec<(&'static str, &'static str, JobState, bool)>,
    events: lr_cli::commands::wait_events::Place,
) -> serde_json::Value {
    use lr_cli::commands::jobs::{ended_json_at, placed, Ended};
    let (_dir, layout, serve) = served(wait_hub(records)).await;
    let job = JobId("j1".into());
    let ended = Ended::Exit {
        state: JobState::Passed,
        exit_code: Some(0),
        reason: None,
        cpu_held: None,
    };
    let place = placed(&layout, &job, &ended, events).await;
    serve.abort();
    ended_json_at(&job, &ended, &place)
}

fn told_by_events(moved: bool) -> lr_cli::commands::wait_events::Place {
    lr_cli::commands::wait_events::Place {
        runner: Some("local:first".into()),
        moved,
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_json_of_a_moved_order_names_broker_os_and_platform() {
    let records = vec![
        ("local", "j1", JobState::Failed, true),
        ("vps", "j1", JobState::Passed, false),
    ];
    let line = placed_by(records, told_by_events(true)).await;
    assert_eq!(line["broker"], "vps", "{line}");
    assert_eq!(line["runner"], "vps:on-vps", "{line}");
    assert_eq!(line["platform"], "linux", "{line}");
    assert_eq!(line["runner_os"], "linux", "{line}");
    assert_eq!(line["moved"], true, "{line}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_json_followed_live_has_the_record_fields() {
    let records = vec![("vps", "j1", JobState::Passed, false)];
    let line = placed_by(records, told_by_events(false)).await;
    assert_eq!(line["broker"], "vps", "{line}");
    assert_eq!(line["runner"], "vps:on-vps", "{line}");
    assert_eq!(line["platform"], "linux", "{line}");
    assert_eq!(line["runner_os"], "linux", "{line}");
    assert_eq!(line["moved"], false, "{line}");
}
