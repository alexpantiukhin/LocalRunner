use crate::common::TempDir;
use lr_abstractions::HubStore;
use lr_cli::commands::join_cmd::{
    hub_join, mounted_config, runner_join, settings_text, RunnerJoin,
};
use lr_cli::ipc_client::IpcClient;
use lr_cli::paths::Layout;
use lr_cli::roles::start_broker;
use lr_proto::{AdminReply, AdminRequest};

fn broker_layout(dir: &TempDir) -> Layout {
    let root = dir.path().join("broker");
    let config = dir.path().join("broker-config");
    std::fs::create_dir_all(&config).unwrap();
    let user = lr_net::current_os_user().unwrap();
    let policy =
        format!("[listen]\naddress = \"127.0.0.1:0\"\n\n[[local_user]]\nname = {user:?}\n");
    std::fs::write(config.join("policy.toml"), policy).unwrap();
    Layout::new(root, config)
}

async fn admin(layout: &Layout, req: AdminRequest) -> AdminReply {
    let client = IpcClient::connect_broker_admin(&layout.admin_ipc())
        .await
        .expect("admin channel");
    let reply = client.call(&req).await.expect("admin reply");
    client.close().await;
    reply
}

async fn code(layout: &Layout, name: Option<&str>, runners: Option<u32>) -> (String, String) {
    let req = AdminRequest::BrokerAdd {
        name: name.map(str::to_string),
        label: None,
        runners,
        address: None,
    };
    match admin(layout, req).await {
        AdminReply::JoinCode { address, code, .. } => (address, code),
        other => panic!("broker add answered {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hub_and_runners_join_with_codes_and_keep_the_pinned_broker() {
    let dir = TempDir::new("join");
    let layout = broker_layout(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");

    let (address, hub_code) = code(&layout, Some("ci-hub"), None).await;
    let hub = Layout::new(dir.path().join("hub"), dir.path().join("hub"));
    assert_eq!(
        hub_join(&hub, &address, &hub_code, Some("main".into())).await,
        Ok(0)
    );
    let store = lr_store::SqliteHubStore::open(&hub.root.join("hub.db")).unwrap();
    let links = store.brokers().await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].name, "main");
    assert_eq!(links[0].address, address);
    assert!(!links[0].fingerprint.is_empty());
    assert_eq!(
        names_of(admin(&layout, AdminRequest::ClientList).await),
        vec!["ci-hub".to_string()]
    );
    match admin(&layout, AdminRequest::ClientList).await {
        AdminReply::Names { labels, .. } => {
            assert_eq!(labels.len(), 1, "a label for each client key")
        }
        other => panic!("{other:?}"),
    }
    assert!(
        hub_join(&hub, &address, &hub_code, None).await.is_err(),
        "a code served twice"
    );

    let (address, runner_code) = code(&layout, None, Some(2)).await;
    let node = Layout::new(dir.path().join("node"), dir.path().join("node"));
    let join = RunnerJoin {
        address: address.clone(),
        code: runner_code,
        name: Some("box".into()),
        count: 2,
        config: None,
        platforms: vec!["linux-x64".into()],
        tags: vec!["gpu".into()],
    };
    assert_eq!(runner_join(&node, join.clone()).await, Ok(0));
    for name in ["box-1", "box-2"] {
        let dir = node.runner_dir(name);
        let broker_file = std::fs::read_to_string(dir.join("broker.toml")).unwrap();
        assert!(broker_file.contains(&address), "{broker_file}");
        assert!(broker_file.contains("fingerprint"), "{broker_file}");
        let own = std::fs::read_to_string(dir.join("runner.toml")).unwrap();
        assert!(own.contains("linux-x64") && own.contains("gpu"), "{own}");
        let parsed: toml::Value = toml::from_str(&own).unwrap();
        assert_eq!(
            parsed["env"]["path"].as_str(),
            std::env::var("PATH").ok().as_deref(),
            "runner join writes [env] path from the shell PATH"
        );
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .ok();
        assert_eq!(
            parsed["job_env"]["HOME"].as_str(),
            home.as_deref(),
            "runner join writes [job_env] HOME from the home directory of the process"
        );
        assert!(parsed["job_env"].get("TEMP").is_none());
    }
    assert_eq!(
        names_of(admin(&layout, AdminRequest::RunnerList).await),
        vec!["box-1".to_string(), "box-2".to_string()]
    );
    let again = runner_join(&node, join).await;
    assert!(again.unwrap_err().contains("already"));
    broker.stop();
}

#[test]
fn a_container_reads_the_mounted_runner_toml_and_keeps_no_copy() {
    let dir = TempDir::new("join-mounted");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("etc"));
    std::fs::create_dir_all(dir.path().join("etc")).unwrap();
    assert_eq!(mounted_config(&layout, None, true), None, "no file mounted");
    let file = layout.config_file("runner.toml");
    std::fs::write(&file, "mem_mb = 64\n").unwrap();
    assert_eq!(
        mounted_config(&layout, None, false),
        None,
        "not in a container"
    );
    assert_eq!(mounted_config(&layout, None, true), Some(file.clone()));
    assert_eq!(
        mounted_config(&layout, Some(&file), true),
        Some(file.clone())
    );
    let other = dir.path().join("other.toml");
    std::fs::write(&other, "").unwrap();
    assert_eq!(mounted_config(&layout, Some(&other), true), None);

    let own = dir.path().join("own.toml");
    assert_eq!(
        settings_text(&own, "mem_mb = 64\n", true).unwrap(),
        "mem_mb = 64\n"
    );
    assert!(!own.exists(), "no copy is written next to a mounted file");
    assert_eq!(
        settings_text(&own, "mem_mb = 64\n", false).unwrap(),
        "mem_mb = 64\n"
    );
    assert!(
        own.exists(),
        "the template is copied without a mounted file"
    );
    std::fs::write(&own, "mem_mb = 8\n").unwrap();
    assert_eq!(
        settings_text(&own, "mem_mb = 64\n", false).unwrap(),
        "mem_mb = 8\n"
    );
}

fn names_of(reply: AdminReply) -> Vec<String> {
    match reply {
        AdminReply::Names { names, .. } => names,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_runner_of_another_machine_does_not_join_and_its_code_stays_unused() {
    use lr_abstractions::fakes::{FakeNetwork, ManualClock, MemoryBrokerStore};
    use lr_abstractions::{
        BrokerStore, Clock, Dialer, Frame, Listener, MachineKind, Peer, PeerAccess,
    };
    use lr_broker::own_address::{Interface, RunnerGate};
    use lr_cli::join::JoinDesk;
    use lr_core::{Endpoint, Timestamp};
    use lr_net::{BrokerIdentity, ClientKey, CodeRequest, Registry};
    use lr_proto::{
        decode, BrokerToHub, BrokerToRunner, HubToBroker, Join, ProtocolErrorCode, Role,
        RunnerToBroker, PROTOCOL_VERSION,
    };
    use std::sync::Arc;

    let dir = TempDir::new("join-desk");
    std::fs::create_dir_all(dir.path()).unwrap();
    let clock = Arc::new(ManualClock::new(Timestamp(1_700_000_000_000)));
    let store = Arc::new(MemoryBrokerStore::new());
    let identity = BrokerIdentity::load_or_create(dir.path()).unwrap();
    let registry = Arc::new(Registry::new(
        store.clone(),
        clock.clone(),
        "broker-machine",
        identity.fingerprint(),
    ));
    let gate = Arc::new(RunnerGate::new(
        || {
            vec![Interface {
                name: "eth0".into(),
                ip: "192.168.1.35".parse().unwrap(),
                prefix: 24,
            }]
        },
        false,
    ));
    let desk = JoinDesk::new(
        registry.clone(),
        store.clone(),
        clock.clone(),
        "broker-machine".into(),
        gate.clone(),
    );
    let peer = |addr: &str, key: &str, access| Peer {
        endpoint: Endpoint::Addr(addr.parse().unwrap()),
        key: Some(key.into()),
        access,
    };
    let net = FakeNetwork::new(clock.clone());
    let listener = net.listen("b", peer("192.168.1.35", "fp", PeerAccess::PinnedBroker));
    let join = |role, code: String, key: String, name: &str| Join {
        version: PROTOCOL_VERSION,
        role,
        code,
        public_key: key,
        name: name.into(),
        machine_id: format!("machine-{name}"),
        capabilities: None,
    };
    let issue = |kind| {
        let registry = registry.clone();
        let now = clock.now();
        async move {
            let request = CodeRequest {
                kind,
                name: None,
                label: None,
                uses: 1,
                ttl_min: 60,
            };
            registry.issue(request, now).await.unwrap().reveal()
        }
    };
    let code = issue(MachineKind::Runner).await;
    let key = ClientKey::generate().unwrap().public_key();
    let attempt = || async {
        let from = peer("10.0.0.7", &key, PeerAccess::Joining);
        let t = net.dialer(from).dial("b", None).await.unwrap();
        let sent = RunnerToBroker::Join(join(Role::Runner, code.clone(), key.clone(), "mac1"));
        t.send(Frame::json(&sent).unwrap()).await.unwrap();
        desk.serve(listener.accept().await.unwrap()).await;
        decode::<BrokerToRunner>(t.recv().await.unwrap().as_bytes()).unwrap()
    };
    match attempt().await {
        BrokerToRunner::Error(e) => {
            assert_eq!(e.code, ProtocolErrorCode::OtherMachine);
            assert!(e.message.contains("Install a broker"), "{}", e.message);
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(registry.machines().await.unwrap().is_empty());
    assert_eq!(store.join_codes().await.unwrap()[0].uses_left, 1);

    let allowed = lr_broker::policy::load("[[remote_runner]]\nname = \"mac1\"\n").unwrap();
    gate.apply(&allowed);
    let joined = attempt().await;
    assert!(matches!(joined, BrokerToRunner::Joined(_)), "{joined:?}");

    let hub_key = ClientKey::generate().unwrap().public_key();
    let hub_code = issue(MachineKind::Hub).await;
    let t = net
        .dialer(peer("10.0.0.7", &hub_key, PeerAccess::Joining))
        .dial("b", None)
        .await
        .unwrap();
    let sent = HubToBroker::Join(join(Role::Hub, hub_code, hub_key.clone(), "laptop"));
    t.send(Frame::json(&sent).unwrap()).await.unwrap();
    desk.serve(listener.accept().await.unwrap()).await;
    let answer = decode::<BrokerToHub>(t.recv().await.unwrap().as_bytes()).unwrap();
    assert!(matches!(answer, BrokerToHub::Joined(_)), "{answer:?}");
}
