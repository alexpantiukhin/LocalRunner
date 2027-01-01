use lr_abstractions::Dialer as _;
use lr_cli::build::broker_address;
#[cfg(unix)]
use lr_cli::build::local_broker_dialer;
use lr_cli::commands::setup::default_bin_dir;
use lr_cli::commands::up_cmd::startable;
use lr_cli::init::NodeRole;
use lr_cli::net::LocalBrokerDialer;
use lr_cli::paths::{
    default_root, service_ipc_dir, service_root, writable_or, Layout, CONFIG_DIR_ENV, STATE_DIR_ENV,
};
use std::path::PathBuf;
#[cfg(unix)]
use {
    lr_abstractions::fakes::{
        FakeDiskSpace, FakeKeepAwake, FakeNetwork, FakeProcessRunner, ManualClock, MemoryFiles,
        MemoryLogSink, MemoryMeter, MemoryRunnerStore, MemorySecrets,
    },
    lr_abstractions::{Peer, PeerAccess},
    lr_cli::runner_config::RunnerConfig,
    lr_cli::runner_reload::{RunnerReloader, Started},
    lr_runner::{RunnerAgent, RunnerDeps, RunnerSettings},
};

fn os_table(base: &std::path::Path) {
    if cfg!(windows) {
        std::env::set_var("LOCALAPPDATA", base.join("local"));
        std::env::set_var("ProgramData", base.join("data"));
        assert_eq!(
            default_root(),
            Some(base.join("local").join("Al.LocalRunner"))
        );
        assert_eq!(
            default_bin_dir().unwrap(),
            base.join("local").join("Programs").join("Al.LocalRunner")
        );
        assert_eq!(service_root(), base.join("data").join("Al.LocalRunner"));
    } else {
        std::env::set_var("HOME", base);
        assert_eq!(
            default_root(),
            Some(base.join(".local/share/al-localrunner"))
        );
        assert_eq!(default_bin_dir().unwrap(), base.join(".local").join("bin"));
        if cfg!(target_os = "macos") {
            let service = PathBuf::from("/Library/Application Support/Al.LocalRunner");
            assert_eq!(service_root(), service);
            assert_eq!(service_ipc_dir(), service.join("ipc"));
        } else {
            assert_eq!(service_root(), PathBuf::from("/var/lib/al-localrunner"));
            assert_eq!(service_ipc_dir(), PathBuf::from("/run/al-localrunner"));
        }
    }
}

fn resolve_order(base: &std::path::Path) {
    let flag = base.join("flag");
    let env_state = base.join("env-state");
    let env_config = base.join("env-config");
    std::env::remove_var(STATE_DIR_ENV);
    std::env::remove_var(CONFIG_DIR_ENV);
    let default = Layout::resolve(None, None).unwrap();
    assert_eq!(Some(default.root.clone()), default_root());
    assert_eq!(
        default.config, default.root,
        "config defaults to the state directory"
    );
    std::env::set_var(STATE_DIR_ENV, &env_state);
    std::env::set_var(CONFIG_DIR_ENV, &env_config);
    let env = Layout::resolve(None, None).unwrap();
    assert_eq!(
        (env.root, env.config),
        (env_state.clone(), env_config.clone())
    );
    let flags = Layout::resolve(Some(flag.clone()), Some(flag.join("cfg"))).unwrap();
    assert_eq!((flags.root, flags.config), (flag.clone(), flag.join("cfg")));
    let state_flag = Layout::resolve(Some(flag.clone()), None).unwrap();
    assert_eq!(
        (state_flag.root, state_flag.config),
        (flag.clone(), env_config.clone()),
        "--state-dir does not hide LOCALRUNNER_CONFIG_DIR"
    );
    std::env::set_var(STATE_DIR_ENV, "");
    std::env::set_var(CONFIG_DIR_ENV, "");
    let empty = Layout::resolve(None, None).unwrap();
    assert_eq!(
        Some(empty.root),
        default_root(),
        "an empty variable is unset"
    );
    std::env::remove_var(STATE_DIR_ENV);
    std::env::remove_var(CONFIG_DIR_ENV);
}

fn ipc_names(base: &std::path::Path) {
    let default = Layout::new(default_root().unwrap(), base.to_path_buf());
    let other = Layout::new(base.join("other"), base.join("other"));
    if cfg!(windows) {
        let sid = "S-1-5-21-1-2-3-1001";
        assert_eq!(
            default.hub_ipc(sid),
            format!(r"\\.\pipe\al-localrunner-hub-{sid}")
        );
        assert_eq!(
            default.runner_ipc(sid, "r1"),
            format!(r"\\.\pipe\al-localrunner-runner-{sid}-r1")
        );
        assert_ne!(default.hub_ipc(sid), default.hub_ipc("S-1-5-21-1-2-3-1002"));
        assert!(
            other
                .hub_ipc(sid)
                .starts_with(&format!(r"\\.\pipe\al-localrunner-hub-{sid}-")),
            "{}",
            other.hub_ipc(sid)
        );
        assert_ne!(other.hub_ipc(sid), default.hub_ipc(sid));
        assert_eq!(default.broker_ipc(), r"\\.\pipe\al-localrunner-broker");
        assert_eq!(default.admin_ipc(), r"\\.\pipe\al-localrunner-broker-admin");
    } else {
        let root = base.join("other");
        assert_eq!(
            PathBuf::from(other.hub_ipc("1000")),
            root.join("ipc").join("hub-1000.sock")
        );
        assert_eq!(
            PathBuf::from(other.runner_ipc("1000", "r1")),
            root.join("ipc").join("runner-1000-r1.sock")
        );
        let service = Layout::service();
        assert_eq!(
            PathBuf::from(service.broker_ipc()),
            service_ipc_dir().join("broker.sock")
        );
    }
}

#[test]
fn default_and_service_roots_follow_the_os_table_and_flags_beat_the_environment() {
    let base = std::env::temp_dir().join(format!("lr-paths-{}", std::process::id()));
    os_table(&base);
    resolve_order(&base);
    ipc_names(&base);
    service_broker_needs_a_definition();
}

#[test]
fn the_socket_directory_falls_back_when_the_preferred_one_is_not_writable() {
    let base = std::env::temp_dir().join(format!("lr-ipc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let file = base.join("not-a-dir");
    std::fs::write(&file, b"").unwrap();
    let fallback = base.join("ipc");
    assert_eq!(
        writable_or(file.join("run"), fallback.clone()),
        fallback,
        "a directory below a regular file cannot be created"
    );
    let good = base.join("run");
    assert_eq!(writable_or(good.clone(), fallback), good);
    assert!(good.is_dir());
    let _ = std::fs::remove_dir_all(&base);
}

fn service_broker_needs_a_definition() {
    let layout = Layout::service();
    assert!(!layout.broker_is_service_with(false));
    assert!(layout.broker_is_service_with(true));
    assert_eq!(
        startable(vec![NodeRole::Broker], layout.broker_is_service_with(false)),
        vec![NodeRole::Broker]
    );
}

struct Recording(std::sync::Mutex<Vec<String>>);

#[async_trait::async_trait]
impl lr_abstractions::Dialer for Recording {
    async fn dial(
        &self,
        address: &str,
        _fingerprint: Option<&str>,
    ) -> Result<Box<dyn lr_abstractions::Transport>, lr_abstractions::TransportError> {
        self.0.lock().unwrap().push(address.to_string());
        Err(lr_abstractions::TransportError::Unreachable("down".into()))
    }
}

#[tokio::test]
async fn the_local_broker_is_looked_up_again_before_every_dial_and_no_other_address_is() {
    let inner = std::sync::Arc::new(Recording(Default::default()));
    let now = std::sync::Arc::new(std::sync::Mutex::new("own".to_string()));
    let looked_up = now.clone();
    let dialer = LocalBrokerDialer::new(inner.clone(), "own".into(), move || {
        looked_up.lock().unwrap().clone()
    });
    let _ = dialer.dial("own", None).await;
    *now.lock().unwrap() = "service".into();
    let failed = dialer.dial("own", None).await.err().unwrap().to_string();
    let _ = dialer.dial("host:7", Some("ab")).await;
    let _ = dialer.dial("elsewhere", None).await;
    assert_eq!(
        *inner.0.lock().unwrap(),
        ["own", "service", "host:7", "elsewhere"]
    );
    assert!(failed.contains("service: down"), "{failed}");
}

#[test]
fn without_broker_toml_the_broker_address_is_the_same_name_whatever_runs() {
    let dir = std::env::temp_dir().join(format!("lr-noaddr-{}", std::process::id()));
    let layout = Layout::new(dir.clone(), dir.clone()).with_service_ipc_dir(dir.join("svc"));
    let address = broker_address(&dir, &layout).unwrap();
    assert_eq!(address.address, layout.default_broker_address());
    assert_eq!(address.fingerprint, None);
}

#[cfg(unix)]
#[tokio::test]
async fn a_broker_service_that_appears_after_the_start_is_dialed_without_a_restart() {
    use lr_net::{IpcAccess, IpcDialer, IpcListener, ServerIdentity};
    let dir = std::env::temp_dir().join(format!("lr-late-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let service = dir.join("svc");
    std::fs::create_dir_all(&service).unwrap();
    let layout = Layout::new(dir.clone(), dir.clone()).with_service_ipc_dir(service.clone());
    let before = broker_address(&dir, &layout).unwrap();
    let ipc = IpcDialer::new(ServerIdentity::current_user().unwrap());
    let dialer = local_broker_dialer(&layout, std::sync::Arc::new(ipc));
    assert!(dialer.dial(&before.address, None).await.is_err());
    let socket = service.join("broker.sock");
    let _listener = IpcListener::bind(&socket.to_string_lossy(), IpcAccess::OwnerOnly)
        .await
        .unwrap();
    assert!(dialer.dial(&before.address, None).await.is_ok());
    assert_eq!(broker_address(&dir, &layout).unwrap(), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
fn late_service_layout(name: &str) -> (PathBuf, PathBuf, Layout) {
    let dir = std::env::temp_dir().join(format!("lr-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let service = dir.join("svc");
    std::fs::create_dir_all(&service).unwrap();
    let layout = Layout::new(dir.clone(), dir.clone()).with_service_ipc_dir(service.clone());
    (dir, service.join("broker.sock"), layout)
}

#[cfg(unix)]
fn runner_agent(
    layout: &Layout,
    clock: &ManualClock,
    dialer: std::sync::Arc<dyn lr_abstractions::Dialer>,
    log: std::sync::Arc<MemoryLogSink>,
) -> RunnerAgent {
    let shared: std::sync::Arc<dyn lr_abstractions::Clock> = std::sync::Arc::new(clock.clone());
    let process = std::sync::Arc::new(FakeProcessRunner::new(shared.clone()));
    let dir = layout.runner_dir("r1");
    RunnerAgent::new(RunnerDeps {
        clock: shared,
        dialer: local_broker_dialer(layout, dialer),
        broker: broker_address(&dir, layout).unwrap(),
        store: std::sync::Arc::new(MemoryRunnerStore::new()),
        inspector: std::sync::Arc::new(process.processes()),
        process,
        secrets: std::sync::Arc::new(MemorySecrets::new()),
        files: std::sync::Arc::new(MemoryFiles::new()),
        log,
        meter: std::sync::Arc::new(MemoryMeter::new()),
        settings: lr_runner::SettingsCell::new(RunnerSettings::new("r1", dir)),
        disk: std::sync::Arc::new(FakeDiskSpace::new()),
        awake: std::sync::Arc::new(FakeKeepAwake::new()),
        load: None,
        bench: std::sync::Arc::new(lr_abstractions::fakes::FixedBench::new(1000)),
        upgrade_live: None,
    })
}

#[cfg(unix)]
async fn yield_often() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_runner_retries_and_reaches_a_broker_service_that_appears_later() {
    let (dir, socket, layout) = late_service_layout("retry");
    let clock = ManualClock::new(lr_core::Timestamp(1_700_000_000_000));
    let net = FakeNetwork::new(std::sync::Arc::new(clock.clone()));
    let peer = |key: Option<&str>| Peer {
        endpoint: lr_core::Endpoint::Addr("10.0.0.1".parse().unwrap()),
        key: key.map(String::from),
        access: PeerAccess::Member,
    };
    let listener = net.listen(&socket.to_string_lossy(), peer(None));
    let log = std::sync::Arc::new(MemoryLogSink::new());
    let dialer = std::sync::Arc::new(net.dialer(peer(Some("runner-key"))));
    let agent = tokio::spawn(runner_agent(&layout, &clock, dialer, log.clone()).run());
    yield_often().await;
    assert!(log
        .records()
        .iter()
        .any(|r| r.message == "broker unreachable"));
    assert_eq!(listener.pending(), 0);
    std::fs::write(&socket, "").unwrap();
    for _ in 0..3 {
        clock.advance(std::time::Duration::from_secs(30));
        yield_often().await;
    }
    assert_eq!(listener.pending(), 1);
    agent.abort();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn reload_asks_for_no_restart_when_the_broker_service_appears() {
    let (dir, socket, layout) = late_service_layout("reload");
    let clock = ManualClock::new(lr_core::Timestamp(1_700_000_000_000));
    let net = FakeNetwork::new(std::sync::Arc::new(clock.clone()));
    let dialer = std::sync::Arc::new(net.dialer(Peer {
        endpoint: lr_core::Endpoint::Addr("10.0.0.2".parse().unwrap()),
        key: None,
        access: PeerAccess::Member,
    }));
    let runner_dir = layout.runner_dir("r1");
    let text = "[env]\npath = \"/usr/bin:/bin\"\n\n[limits]\nmax_job_timeout_s = 3600\n";
    std::fs::create_dir_all(&runner_dir).unwrap();
    std::fs::write(runner_dir.join("runner.toml"), text).unwrap();
    let agent = runner_agent(
        &layout,
        &clock,
        dialer,
        std::sync::Arc::new(MemoryLogSink::new()),
    );
    let config = RunnerConfig::parse(
        text,
        Some("r1"),
        "r1",
        runner_dir.clone(),
        lr_broker::policy::HostResources {
            mem_mb: 4096,
            cpu: 4,
        },
    )
    .unwrap();
    let reloader = RunnerReloader::new(
        layout.clone(),
        "r1",
        None,
        Started {
            config,
            text: text.to_string(),
            broker: broker_address(&runner_dir, &layout).unwrap(),
        },
        agent.control(),
        std::sync::Arc::new(MemoryMeter::new()),
    );
    std::fs::write(&socket, "").unwrap();
    let restart = reloader.reload().unwrap();
    assert!(
        !restart.iter().any(|r| r == "broker address"),
        "{restart:?}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
