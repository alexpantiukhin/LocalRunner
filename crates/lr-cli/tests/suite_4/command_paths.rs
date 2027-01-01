use crate::common::hub_events::HANG;
use crate::common::TempDir;
use lr_abstractions::{Frame, Listener, Transport};
use lr_cli::commands::profile_cmd::{awaiting_text, list_to};
use lr_cli::commands::slow::{Steps, Ticker, Ticks};
use lr_cli::paths::Layout;
use lr_cli::profiles_view::RowFilter;
use lr_core::Zone;
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, DryRunVerdict, IpcOpenReply, ReadReply,
    ReadRequest, ReasonCode, RejectReason, RunnerFit, RunnerLiveness, PROTOCOL_VERSION,
};
use std::io::Write;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::watch;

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
                    speed_milli: None,
                    timeout_s: None,
                    cpu: None,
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

/// A clock that stands still until the thread of the steps looks once; the look comes a second
/// after the step began.
struct OneLook(AtomicUsize);

impl Ticks for OneLook {
    fn now(&self) -> Duration {
        Duration::from_secs(self.0.load(Ordering::SeqCst) as u64)
    }

    fn wait(&self) -> bool {
        self.0.fetch_add(1, Ordering::SeqCst) == 0
    }
}

/// Keeps what the steps print and lets the hub answer once they have named the awaited broker.
struct Named {
    shown: Arc<Mutex<String>>,
    release: watch::Sender<bool>,
}

impl Write for Named {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut shown = self.shown.lock().unwrap();
        shown.push_str(&String::from_utf8_lossy(buf));
        if shown.contains(WAITING) {
            let _ = self.release.send(true);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn project(name: &str) -> (TempDir, Layout) {
    let dir = TempDir::new(name);
    std::fs::create_dir_all(dir.path().join(".localrunner")).unwrap();
    std::fs::write(dir.path().join(".localrunner/profiles.toml"), PROFILES).unwrap();
    let layout = installation(&dir);
    (dir, layout)
}

fn accepted() -> DryRunVerdict {
    DryRunVerdict::Accepted {
        broker: "home".into(),
    }
}

/// `profile list` against a hub that answers only after the command has named the broker it
/// waits for: what it prints, and the lines of its steps.
async fn list_with_a_late_broker(name: &str, json: bool) -> (String, String) {
    let (dir, layout) = project(name);
    let (release, held) = watch::channel(false);
    fake_hub(&layout, accepted(), held).await;
    let shown = Arc::new(Mutex::new(String::new()));
    let named = Named {
        shown: shown.clone(),
        release,
    };
    let steps = Steps::new(
        false,
        Box::new(named),
        Box::new(OneLook(AtomicUsize::new(0))),
    );
    let folder = dir.path().display().to_string();
    let mut out = Vec::new();
    let every = RowFilter::default();
    let awaiting = |broker: &str| steps.step(Ticker::new(awaiting_text(broker)));
    let done = list_to(
        &layout,
        Some(&folder),
        false,
        json,
        &every,
        &awaiting,
        &mut out,
    );
    let code = tokio::time::timeout(HANG, done)
        .await
        .expect("the command ends");
    assert_eq!(code, Ok(0));
    let shown = shown.lock().unwrap().clone();
    (String::from_utf8(out).unwrap(), shown)
}

fn assert_judged(json: &str) {
    let document: serde_json::Value =
        serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}: {json}"));
    let fits = &document["profiles"][0]["fits"];
    assert_eq!(fits["ok"], true, "{document}");
    assert_eq!(fits["runners"][0], "home/r1", "{document}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn profile_list_waits_for_a_late_broker_names_it_and_keeps_json_clean() {
    let (text, shown) = list_with_a_late_broker("list-text", false).await;
    assert!(shown.contains(WAITING), "{shown}");
    assert!(text.contains("home/r1"), "{text}");
    let (json, shown) = list_with_a_late_broker("list-json", true).await;
    assert!(shown.contains(WAITING), "{shown}");
    assert_judged(&json);
}

#[tokio::test]
async fn the_binary_prints_the_list_as_one_json_document() {
    let (dir, layout) = project("list-binary");
    let (_release, held) = watch::channel(true);
    fake_hub(&layout, accepted(), held).await;
    let run = localrunner(&dir, &layout, &["profile", "list", "--json"]).output();
    let out = tokio::time::timeout(HANG, run)
        .await
        .expect("the command ends")
        .expect("the binary runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_judged(&String::from_utf8_lossy(&out.stdout));
}

const TABLE: &str = r#"
[profile.unit]
zones = ["local", "shared", "lan"]
steps = [{ name = "ref", command = "git fetch", timeout_s = 5 }, { name = "test", command = "cargo test {ref}", timeout_s = 55 }]
mem_mb = 4096
cpu = 2
tags = ["cargo"]

[profile.unit.args.ref]
default = "main"

[profile.unit.variant.win]
when = { zone = ["lan"], platforms = ["windows"], tags = ["cargo"] }
steps = [{ name = "ref", command = "fetch.cmd", timeout_s = 5 }, { name = "test", command = "test.cmd", timeout_s = 55 }]

[profile.docs]
zones = ["local"]
command = "python docs.py"
timeout_s = 600
mem_mb = 512
cpu = 1
disk_mb = 2048
tags = ["python"]

[profile.bare]
zones = ["remote"]
command = "true"

[profile.broken]
command = "true"
"#;

fn table(name: &str) -> (TempDir, Layout) {
    let (dir, layout) = project(name);
    std::fs::write(dir.path().join(".localrunner/profiles.toml"), TABLE).unwrap();
    (dir, layout)
}

async fn printed(dir: &TempDir, layout: &Layout, args: &[&str]) -> (bool, String) {
    let run = localrunner(dir, layout, args).output();
    let out = tokio::time::timeout(HANG, run)
        .await
        .expect("the command ends")
        .expect("the binary runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    match out.status.success() {
        true => (true, stdout.into_owned()),
        false => (false, format!("{stdout}{stderr}")),
    }
}

#[tokio::test]
async fn profile_list_narrows_by_the_columns_of_the_table() {
    let (dir, layout) = table("list-filters");
    for (filter, want) in [
        (vec!["--profile", "O"], vec!["broken", "docs"]),
        (vec!["--mem", "4g"], vec!["unit"]),
        (vec!["--mem", "512..1g"], vec!["docs"]),
        (vec!["--mem", "-"], vec!["bare"]),
        (vec!["--cpu", "2.."], vec!["unit"]),
        (vec!["--timeout", "..60"], vec!["unit"]),
        (vec!["--disk", "2g"], vec!["docs"]),
        (vec!["--zone", "local"], vec!["docs", "unit"]),
        (vec!["--tag", "PY"], vec!["docs"]),
        (vec!["--zone", "local", "--cpu", "..1"], vec!["docs"]),
        (vec!["--zone", "remote", "--tag", "cargo"], vec![]),
    ] {
        let args = [&["profile", "list", "--json"], filter.as_slice()].concat();
        let (ok, text) = printed(&dir, &layout, &args).await;
        assert!(ok, "{filter:?}: {text}");
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        let names: Vec<&str> = json["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, want, "{filter:?}");
    }
    let none = ["profile", "list", "--tag", "nothing"];
    let (ok, text) = printed(&dir, &layout, &none).await;
    assert!(
        ok && text.contains("no profile matches the filters"),
        "{text}"
    );
    for wrong in ["much", "..", "4..x", "8..4"] {
        let args = ["profile", "list", "--mem", wrong];
        let (ok, text) = printed(&dir, &layout, &args).await;
        assert!(!ok && text.contains("A..B"), "{wrong}: {text}");
    }
}

#[tokio::test]
async fn profile_show_lists_the_commands_of_every_block() {
    let (dir, layout) = table("show-commands");
    let (ok, text) = printed(&dir, &layout, &["profile", "show", "unit"]).await;
    assert!(ok, "{text}");
    let line = |start: &str| {
        text.lines()
            .find(|l| l.starts_with(start))
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_else(|| panic!("no {start}: {text}"))
    };
    assert_eq!(line("VARIANT"), "VARIANT ZONES PLATFORMS CONDITIONS STEPS");
    assert_eq!(line("common"), "common local, shared any - ref, test");
    assert_eq!(
        line("variant win "),
        "variant win lan windows tags cargo ref, test"
    );
    assert!(text.contains("\n  test: cargo test {ref}\n"), "{text}");
    assert!(
        text.contains("\nvariant win:\n  ref: fetch.cmd\n  test: test.cmd"),
        "{text}"
    );

    for args in [
        vec!["profile", "show", "unit", "--json"],
        vec!["profile", "show", "unit", "--json", "--origin"],
    ] {
        let (ok, text) = printed(&dir, &layout, &args).await;
        assert!(ok, "{text}");
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        let commands = json["commands"].as_array().unwrap_or_else(|| {
            panic!("no commands: {json}");
        });
        assert_eq!(commands.len(), 2, "{json}");
        assert_eq!(commands[1]["variant"], "variant win");
        assert_eq!(commands[1]["zones"], serde_json::json!(["lan"]));
        assert_eq!(commands[1]["platforms"], serde_json::json!(["windows"]));
        assert_eq!(commands[1]["steps"][1]["command"], "test.cmd");
    }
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
