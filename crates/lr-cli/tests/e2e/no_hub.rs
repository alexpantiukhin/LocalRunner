use crate::common::{self, TempDir};
use crate::kit::*;
use crate::support::*;
use lr_abstractions::{Frame, Listener, Transport};
use lr_cli::paths::Layout;
use lr_cli::roles::{start_broker, start_runners};
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{
    BrokerToHub, HubToBroker, ProtocolError, ProtocolErrorCode, QueueEvent, Welcome,
    HEARTBEAT_INTERVAL_S, PROTOCOL_VERSION,
};
use serde_json::Value;

async fn cli(layout: &Layout, args: &[&str]) -> (bool, String, String) {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .arg("--state-dir")
        .arg(&layout.root)
        .arg("--config-dir")
        .arg(&layout.config)
        .args(args)
        .output()
        .await
        .expect("the binary runs");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

async fn ok(layout: &Layout, args: &[&str]) -> String {
    let (ok, out, err) = cli(layout, args).await;
    assert!(ok, "{args:?}: {out}{err}");
    out
}

async fn json(layout: &Layout, args: &[&str]) -> Value {
    let out = ok(layout, args).await;
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?}: {e}: {out}"))
}

async fn send(t: &dyn Transport, msg: BrokerToHub) {
    t.send(Frame::json(&msg).unwrap()).await.unwrap();
}

async fn received(t: &dyn Transport) -> HubToBroker {
    let frame = t.recv().await.expect("a frame of the CLI");
    lr_proto::decode(frame.as_bytes()).expect("a hub message")
}

async fn answer_as_an_older_broker(listener: IpcListener) {
    let t = listener.accept().await.expect("a connection");
    assert!(matches!(received(t.as_ref()).await, HubToBroker::Hello(h) if h.slot_only));
    let welcome = Welcome {
        version: PROTOCOL_VERSION,
        zone: None,
        heartbeat_s: HEARTBEAT_INTERVAL_S,
        broker_lost_kill_s: None,
        broker_version: None,
        exclusive_dir: false,
        variant_programs: false,
        speed_formulas: false,
    };
    send(t.as_ref(), BrokerToHub::Welcome(welcome)).await;
    assert!(matches!(received(t.as_ref()).await, HubToBroker::Read(_)));
    let refusal = ProtocolError {
        code: ProtocolErrorCode::Unauthorized,
        message: "a slot-only connection serves only slots and unmanaged runners".into(),
        supported: None,
    };
    send(t.as_ref(), BrokerToHub::Error(refusal)).await;
    let _ = t.recv().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_running_broker_is_reported_as_needing_a_restart() {
    for command in ["runners", "status"] {
        let dir = TempDir::new("e2e-older-broker");
        let layout = layout(&dir, "machine", "");
        std::fs::create_dir_all(&layout.root).unwrap();
        std::fs::write(layout.root.join("broker.db"), "").unwrap();
        layout.prepare_ipc().unwrap();
        let listener = IpcListener::bind(&layout.broker_ipc(), IpcAccess::OwnerOnly)
            .await
            .expect("broker IPC");
        let broker = tokio::spawn(answer_as_an_older_broker(listener));
        let (success, out, err) = cli(&layout, &[command]).await;
        assert!(
            !success && err.contains("restart the broker to apply the upgrade"),
            "{command}: {out}{err}"
        );
        assert!(!err.contains("slot-only"), "{command}: {err}");
        tokio::time::timeout(HANG, broker)
            .await
            .expect("the fake broker ends")
            .expect("the fake broker");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_broker_machine_without_a_hub_lists_its_runners_and_status() {
    let dir = TempDir::new("e2e-no-hub");
    let layout = layout(&dir, "machine", "");
    add_runner(&layout, "r1");
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let mut events = broker.broker_events().expect("broker events");
    let runner = start_runners(&layout, Some("r1"), 1, None, false)
        .await
        .expect("runner starts");
    broker_event(&mut events, "runner online", |e| match e {
        QueueEvent::RunnerOnline { name, .. } if name.ends_with("r1") => Some(()),
        _ => None,
    })
    .await;

    for args in [&["runners"][..], &["runners", "--broker", "local"]] {
        let text = ok(&layout, args).await;
        assert!(text.contains("r1"), "{args:?}: {text}");
    }
    let listed = json(&layout, &["runners", "--json"]).await;
    assert_eq!(listed["brokers"][0]["broker"], "local", "{listed}");
    let r1 = &listed["brokers"][0]["runners"][0];
    assert!(
        r1["name"].as_str().is_some_and(|n| n.ends_with("r1")),
        "{listed}"
    );
    assert_eq!(r1["busy"], false, "{listed}");

    ok(&layout, &["status"]).await;
    let status = json(&layout, &["status", "--json"]).await;
    assert_eq!(status["brokers"][0]["broker"], "local", "{status}");
    assert_eq!(
        status["brokers"][0]["running"],
        serde_json::json!([]),
        "{status}"
    );

    let (success, _, err) = cli(&layout, &["status", "--broker", "elsewhere"]).await;
    assert!(!success && err.contains("the hub is not running"), "{err}");

    runner.stopped().await;
    broker.stopped().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hub_database_left_over_does_not_make_a_node_without_the_hub_role_a_hub_node() {
    let dir = TempDir::new("e2e-hub-left-over");
    let layout = layout(&dir, "machine", "");
    std::fs::create_dir_all(&layout.root).unwrap();
    std::fs::write(layout.root.join("roles"), "broker\nrunner\n").unwrap();
    std::fs::write(layout.root.join("hub.db"), "").unwrap();
    let broker = start_broker(&layout, false).await.expect("broker starts");

    for command in ["runners", "status"] {
        ok(&layout, &[command]).await;
    }

    broker.stopped().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_the_hub_stopped_the_local_broker_is_read_only_when_asked_for() {
    let dir = TempDir::new("e2e-hub-stopped");
    let gate = Gate::new().await;
    let _release = Release::new(&[&gate]);
    let (layout, mut roles) = machine(&dir, "machine", "", &["r1"], &runner_toml()).await;
    let repo = repo(
        &dir,
        &held_profile("held", &gate, 120, "mem_mb = 256\ncpu = 1\n"),
    );
    let identity = common::session(LABEL, None, &repo).expect("identity");
    let (client, job) = submit_as(&layout, identity, "held", None, true).await;
    gate.started("held", "child").await;
    client.close().await;
    roles.take_hub().stopped().await;

    for (args, command) in [
        (&["status"][..], "status"),
        (&["runners"], "runners"),
        (&["runners", "r1"], "runners"),
    ] {
        let (success, out, err) = cli(&layout, args).await;
        assert!(
            !success && err.contains("the hub is not running"),
            "{args:?}: {out}{err}"
        );
        assert!(
            err.contains(&format!("localrunner {command} --broker local"))
                && err.contains("localrunner up"),
            "{args:?}: {err}"
        );
    }
    let text = ok(&layout, &["status", "--broker", "local"]).await;
    assert!(text.contains(&job.0), "{text}");
    let status = json(&layout, &["status", "--broker", "local", "--json"]).await;
    let running = &status["brokers"][0]["running"][0];
    assert_eq!(running["job"], job.0.as_str(), "{status}");
    assert!(
        running["runner"]
            .as_str()
            .is_some_and(|r| r.ends_with("r1")),
        "{status}"
    );
    let listed = json(&layout, &["runners", "--broker", "local", "--json"]).await;
    assert_eq!(listed["brokers"][0]["runners"][0]["busy"], true, "{listed}");
    let card = ok(&layout, &["runners", "r1", "--broker", "local"]).await;
    assert!(card.contains(&job.0), "{card}");

    gate.open();
    roles.stopped().await;
}
