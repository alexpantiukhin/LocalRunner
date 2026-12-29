use crate::common::TempDir;
use lr_abstractions::{Frame, Listener, Transport};
use lr_cli::paths::Layout;
use lr_core::Zone;
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, DryRunVerdict, IpcOpenReply, ReadReply,
    ReadRequest, ReasonCode, RejectReason, RunnerFit, RunnerLiveness, PROTOCOL_VERSION,
};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;

const HANG: Duration = Duration::from_secs(60);

const PROFILES: &str = "[profile.unit]\nzones = [\"local\"]\ncommand = \"cargo test\"\ntimeout_s = 60\nmem_mb = 512\ncpu = 1\n";

const WAITING: &str = "waiting for broker home to check the profiles";

fn reply_to(req: &CliRequest, verdict: &DryRunVerdict) -> CliReply {
    match req {
        CliRequest::Brokers => CliReply::Brokers {
            brokers: vec![BrokerStatus {
                name: "home".into(),
                zone: Some(Zone::Lan),
                available: true,
                outbox: 0,
                since: None,
                version: None,
            }],
        },
        CliRequest::Read(CliRead {
            broker: Some(b),
            request: ReadRequest::Fits { .. },
        }) => CliReply::Read {
            broker: b.clone(),
            reply: ReadReply::Fits {
                fits: vec![RunnerFit {
                    runner: "r1".into(),
                    fits: true,
                    reasons: Vec::new(),
                    state: RunnerLiveness::Online,
                    unmanaged: false,
                }],
            },
        },
        CliRequest::Submit(_) => CliReply::DryRun {
            spec: Box::new(crate::dry_run_output::spec()),
            verdict: verdict.clone(),
            runners: Vec::new(),
            warnings: Vec::new(),
        },
        _ => CliReply::Projects {
            projects: Vec::new(),
        },
    }
}

async fn serve(t: Box<dyn Transport>, verdict: DryRunVerdict, mut release: watch::Receiver<bool>) {
    let _open = t.recv().await.expect("the channel is opened");
    let ready = IpcOpenReply::Ready {
        version: PROTOCOL_VERSION,
    };
    t.send(Frame::json(&ready).unwrap()).await.unwrap();
    while let Ok(frame) = t.recv().await {
        let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
        if matches!(req, CliRequest::Read(_)) && release.wait_for(|r| *r).await.is_err() {
            return;
        }
        let reply = Frame::json(&reply_to(&req, &verdict)).unwrap();
        if t.send(reply).await.is_err() {
            return;
        }
    }
}

/// A hub of `layout` that holds back every `Fits` answer until `release` says so.
async fn fake_hub(layout: &Layout, verdict: DryRunVerdict, release: watch::Receiver<bool>) {
    std::fs::create_dir_all(&layout.root).unwrap();
    layout.prepare_ipc().unwrap();
    let principal = lr_net::current_os_principal().unwrap();
    let listener = IpcListener::bind(&layout.hub_ipc(&principal), IpcAccess::OwnerOnly)
        .await
        .expect("hub IPC");
    let listener = Arc::new(listener);
    tokio::spawn(async move {
        while let Ok(t) = listener.accept().await {
            tokio::spawn(serve(t, verdict.clone(), release.clone()));
        }
    });
}

fn installation(dir: &TempDir) -> Layout {
    Layout::new(dir.path().join("state"), dir.path().join("config"))
}

fn localrunner(dir: &TempDir, layout: &Layout, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_localrunner"));
    command
        .arg("--state-dir")
        .arg(&layout.root)
        .arg("--config-dir")
        .arg(&layout.config)
        .args(args)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// Runs `profile list` against a hub that answers only after the command has said a second time
/// that it waits, which is later than the 5 s the dashboard gives the check.
async fn list_with_a_late_broker(name: &str, args: &[&str]) -> (String, String) {
    let dir = TempDir::new(name);
    std::fs::create_dir_all(dir.path().join(".localrunner")).unwrap();
    std::fs::write(dir.path().join(".localrunner/profiles.toml"), PROFILES).unwrap();
    let layout = installation(&dir);
    let (release, held) = watch::channel(false);
    let verdict = DryRunVerdict::Accepted {
        broker: "home".into(),
    };
    fake_hub(&layout, verdict, held).await;
    let mut child = localrunner(&dir, &layout, args)
        .spawn()
        .expect("the binary runs");
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut stderr = String::new();
    let mut named = 0;
    while let Some(line) = lines.next_line().await.unwrap() {
        named += usize::from(line.contains(WAITING));
        if named == 2 {
            let _ = release.send(true);
        }
        stderr.push_str(&line);
        stderr.push('\n');
    }
    let out = child.wait_with_output().await.unwrap();
    assert!(out.status.success(), "{stderr}");
    (String::from_utf8_lossy(&out.stdout).into_owned(), stderr)
}

#[tokio::test]
async fn profile_list_waits_for_a_late_broker_names_it_and_keeps_json_clean() {
    let both = async {
        tokio::join!(
            list_with_a_late_broker("list-text", &["profile", "list"]),
            list_with_a_late_broker("list-json", &["profile", "list", "--json"]),
        )
    };
    let ((text, text_err), (json, json_err)) = tokio::time::timeout(HANG, both)
        .await
        .expect("both commands end");
    assert!(text_err.contains(WAITING), "{text_err}");
    assert!(json_err.contains(WAITING), "{json_err}");
    assert!(text.contains("home/r1"), "{text}");
    let document: serde_json::Value =
        serde_json::from_str(&json).unwrap_or_else(|e| panic!("{e}: {json}"));
    assert_eq!(document["profiles"][0]["fits"]["ok"], true, "{document}");
    assert_eq!(
        document["profiles"][0]["fits"]["runners"][0], "home/r1",
        "{document}"
    );
}

async fn dry_run(verdict: DryRunVerdict) -> (Option<i32>, String) {
    let dir = TempDir::new("dry-run-exit");
    let layout = installation(&dir);
    let (_release, held) = watch::channel(true);
    fake_hub(&layout, verdict, held).await;
    let args = ["submit", "unit", "--as", "test", "--dry-run"];
    let run = localrunner(&dir, &layout, &args).output();
    let out = tokio::time::timeout(HANG, run)
        .await
        .expect("the command ends")
        .expect("the binary runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), text)
}

#[tokio::test]
async fn a_dry_run_that_would_wait_exits_with_zero_and_a_refused_one_with_one() {
    let (code, text) = dry_run(DryRunVerdict::Waits {
        reason: "the brokers did not answer in 3 attempts: home".into(),
    })
    .await;
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("would wait"), "{text}");
    let (code, text) = dry_run(DryRunVerdict::Refused {
        code: ReasonCode::Rejected(RejectReason::NoMatchingRunner),
        detail: "no matching runner".into(),
    })
    .await;
    assert_eq!(code, Some(1), "{text}");
}
