//! The assembly (spec 13.1): the only place that creates the implementations of `lr-net`,
//! `lr-store`, `lr-exec` and `lr-obs` and hands them to the roles.

use crate::broker_admin::{ipc_access, listen_addresses, BrokerAdmin, TlsListening};
use crate::fs_files::StdFiles;
use crate::host;
use crate::host_load;
use crate::net::{LocalBrokerDialer, MergedListener, NetAdmission, RoutingDialer};
use crate::paths::Layout;
use crate::runner_config::{check_runner_name, elevation_allowed, RunnerConfig};
use crate::secrets::ConfigSecrets;
use lr_abstractions::{Clock, Dialer, Files, Listener, Role};
use lr_broker::policy::{ActivePolicy, HostResources};
use lr_broker::{Broker, BrokerDeps, BrokerHandle};
use lr_exec::{ExecRunner, OsProcessInspector, SystemClock};
use lr_hub::{parse_hub_policy, Hub, HubDeps};
use lr_net::{
    current_os_principal, current_os_user, BrokerIdentity, ClientKey, IpcAccess, IpcDialer,
    IpcListener, Registry, TlsDialer,
};
use lr_obs::logger::Resource;
use lr_obs::{Logger, LoggingConfig, Metrics, ObsEnv, RedactingSecrets};
use lr_runner::{BrokerAddress, RunnerAgent, RunnerDeps};
use lr_store::{SqliteBrokerStore, SqliteHubStore, SqliteRunnerStore};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

/// Key file of a hub or runner that joined a broker over the network.
pub const KEY_FILE: &str = "participant.key";
/// Address and pinned fingerprint of the broker a runner joined (`address`, `fingerprint`).
pub const BROKER_FILE: &str = "broker.toml";
/// Directory of the state root where the runners of the installation record the disk their
/// running jobs reserved (`<runner>.mb`).
pub const DISK_LEDGER: &str = "disk-reservations";

fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The real clock.
pub fn clock() -> Arc<dyn Clock> {
    Arc::new(SystemClock)
}

/// The logger of a role from `logging.toml` of the installation; its files live under
/// `state_dir`. Workers are started.
pub fn logger(
    layout: &Layout,
    state_dir: &Path,
    role: Role,
    clock: Arc<dyn Clock>,
    foreground: bool,
) -> Result<Arc<Logger>, String> {
    let machine_id = host::machine_id(&layout.root)?;
    let text = read_optional(&layout.config_file("logging.toml"))?;
    let config = LoggingConfig::load(text.as_deref()).map_err(|e| e.to_string())?;
    let now = clock.now();
    let metrics = Arc::new(Metrics::new(now, config.client_label));
    let env = ObsEnv::system(
        state_dir.to_path_buf(),
        clock,
        metrics,
        Resource { role, machine_id },
        foreground,
    );
    let logger = Logger::new(&config, env).map_err(|e| e.to_string())?;
    logger.start_workers();
    for warning in crate::state_dir::take_warnings() {
        use lr_abstractions::{Level, LogSink, Record};
        logger.write(&Record::new(now, Level::Warn, role, "state_dir", &warning));
    }
    Ok(Arc::new(logger))
}

/// Rereads `path` (`logging.toml`; a missing file means the defaults) into `logger`; `Err`
/// names why the file was refused, and the running configuration stays.
pub fn reload_logging(path: &Path, logger: &Logger) -> Result<(), String> {
    let text = read_optional(path)?;
    LoggingConfig::load(text.as_deref())
        .and_then(|c| logger.reload(&c))
        .map_err(|e| e.to_string())
}

/// [`reload_logging`] of `logging.toml` of the installation, for a role's local channel.
pub fn logging_reloader(layout: &Layout, logger: &Arc<Logger>) -> lr_hub::ReloadLogging {
    let (path, logger) = (layout.config_file("logging.toml"), logger.clone());
    Arc::new(move || reload_logging(&path, &logger))
}

/// Rereads `hub-policy.toml` of the installation for the hub's `reload`.
pub fn hub_policy_reloader(layout: &Layout) -> lr_hub::ReloadPolicy {
    let path = layout.config_file("hub-policy.toml");
    Arc::new(move || {
        let text = read_optional(&path)?.unwrap_or_default();
        parse_hub_policy(&text).map_err(|e| e.to_string())
    })
}

fn ipc_dialer() -> Result<Arc<dyn Dialer>, String> {
    Ok(Arc::new(IpcDialer::new(
        crate::os_service::broker_servers()?
    )))
}

/// `inner` that looks up the broker of `layout` again before every dial of its default address.
pub fn local_broker_dialer(layout: &Layout, inner: Arc<dyn Dialer>) -> Arc<dyn Dialer> {
    let looked_up = layout.clone();
    Arc::new(LocalBrokerDialer::new(
        inner,
        layout.default_broker_address(),
        move || looked_up.broker_ipc(),
    ))
}

fn socket_warnings(
    logger: &Arc<Logger>,
    clock: &Arc<dyn Clock>,
    role: Role,
) -> Arc<lr_net::SocketWarnings> {
    use lr_abstractions::{Level, LogSink, Record};
    let (logger, clock) = (logger.clone(), clock.clone());
    Arc::new(lr_net::SocketWarnings::new(move |text| {
        logger.write(&Record::new(clock.now(), Level::Warn, role, "net", text));
    }))
}

fn dialer(key: &Path, warnings: Arc<lr_net::SocketWarnings>) -> Result<Arc<dyn Dialer>, String> {
    let tls: Option<Arc<dyn Dialer>> = if key.exists() {
        let key = ClientKey::load(key).map_err(|e| format!("{}: {e}", key.display()))?;
        Some(Arc::new(
            TlsDialer::new(Arc::new(key)).with_warnings(warnings),
        ))
    } else {
        None
    };
    Ok(Arc::new(RoutingDialer {
        ipc: ipc_dialer()?,
        tls,
    }))
}

/// A broker ready to run, with its admin channel.
pub struct BrokerParts {
    /// The role.
    pub broker: Broker,
    /// Administrative access to it.
    pub handle: BrokerHandle,
    /// What the admin channel does.
    pub admin: Arc<BrokerAdmin>,
    /// The admin channel's listener (local IPC, owner only).
    pub admin_ipc: Arc<IpcListener>,
    /// Network listeners.
    pub tls: Arc<TlsListening>,
    /// Diagnostics.
    pub logger: Arc<Logger>,
    /// Resolves once `broker.db` is closed.
    pub released: Released,
}

/// Builds the broker of `layout`: `policy.toml` checked at start (including `[listen]` and
/// `address = "container"`), `broker.db`, the certificate, the machine registry, IPC for hubs
/// and runners, the admin channel, and TLS when a code is open or a machine is registered.
pub async fn broker(layout: &Layout, foreground: bool) -> Result<BrokerParts, String> {
    crate::init::ensure_state_dir(&layout.root)?;
    layout.prepare_ipc().map_err(|e| e.to_string())?;
    let clock = clock();
    let logger = logger(
        layout,
        &layout.root,
        Role::Broker,
        clock.clone(),
        foreground,
    )?;
    let machine_id = host::machine_id(&layout.root)?;
    let policy_path = layout.config_file("policy.toml");
    let text = read_optional(&policy_path)?.unwrap_or_default();
    let host = host::resources();
    let in_container = host::in_container();
    let (policy, warnings) =
        ActivePolicy::start(&text, host, in_container).map_err(|e| e.to_string())?;
    for w in &warnings {
        logger_warn(&logger, &clock, &w.to_string());
    }
    let addresses = listen_addresses(&policy.file().listen.addresses, in_container)?;
    let access = ipc_access(&policy.file().local_users);
    let store = Arc::new(
        SqliteBrokerStore::open(&layout.root.join("broker.db")).map_err(|e| e.to_string())?,
    );
    let released: Released = Box::pin(store.released());
    let identity = BrokerIdentity::load_or_create(&layout.root).map_err(|e| e.to_string())?;
    let registry = Arc::new(Registry::new(
        store.clone(),
        clock.clone(),
        machine_id.clone(),
        identity.fingerprint(),
    ));
    let gate = Arc::new(lr_broker::own_address::RunnerGate::new(
        lr_broker::own_address::interfaces,
        in_container,
    ));
    gate.apply(policy.file());
    let desk = Arc::new(crate::join::JoinDesk::new(
        registry.clone(),
        store.clone(),
        clock.clone(),
        machine_id,
        gate.clone(),
    ));
    let ipc = Arc::new(
        IpcListener::bind(&layout.broker_ipc(), access)
            .await
            .map_err(|e| format!("broker IPC {}: {e}", layout.broker_ipc()))?,
    );
    let admin_ipc = Arc::new(
        IpcListener::bind(&layout.admin_ipc(), IpcAccess::OwnerAndAdmins)
            .await
            .map_err(|e| format!("admin IPC {}: {e}", layout.admin_ipc()))?,
    );
    let merged = Arc::new(MergedListener::default());
    merged.add(ipc.clone() as Arc<dyn Listener>);
    let tls = Arc::new(
        TlsListening::new(identity, registry.clone(), merged.clone(), addresses)
            .with_join_desk(desk)
            .with_warnings(socket_warnings(&logger, &clock, Role::Broker)),
    );
    if registry
        .should_listen(clock.now())
        .await
        .map_err(|e| e.to_string())?
    {
        tls.ensure().await?;
    }
    let owner = current_os_user().map_err(|e| e.to_string())?;
    let broker = Broker::new(BrokerDeps {
        clock: clock.clone(),
        store,
        listener: merged,
        secrets: Arc::new(ConfigSecrets::default()),
        policy,
        meter: logger.metrics(),
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
    })
    .with_local_admission(Arc::new(
        NetAdmission::new(vec![owner]).with_admins(Arc::new(lr_net::is_machine_admin)),
    ))
    .with_log_sink(logger.clone())
    .with_runner_gate(gate)
    .with_policy_path(policy_path.display().to_string())
    .with_service_policy(policy_path.parent() == Some(crate::paths::service_root().as_path()));
    let handle = broker.handle();
    let admin = Arc::new(BrokerAdmin {
        handle: handle.clone(),
        policy_path,
        logging_path: layout.config_file("logging.toml"),
        registry,
        tls: tls.clone(),
        ipc,
        logger: logger.clone(),
        clock,
        host,
        in_container,
        reloads: tokio::sync::Mutex::new(()),
        stop: Arc::new(tokio::sync::Notify::new()),
        service: layout.is_service(),
    });
    Ok(BrokerParts {
        released,
        broker,
        handle,
        admin,
        admin_ipc,
        tls,
        logger,
    })
}

fn logger_warn(logger: &Logger, clock: &Arc<dyn Clock>, message: &str) {
    use lr_abstractions::{Level, LogSink, Record};
    logger.write(&Record::new(
        clock.now(),
        Level::Warn,
        Role::Broker,
        "policy",
        message,
    ));
}

/// Resolves once a role's database is closed, after every holder of its store is gone.
pub type Released = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A hub ready to run.
pub struct HubParts {
    /// The role.
    pub hub: Hub,
    /// Diagnostics.
    pub logger: Arc<Logger>,
    /// Its CLI channel, closed when the role stops.
    pub ipc: Arc<IpcListener>,
    /// Resolves once `hub.db` is closed.
    pub released: Released,
}

/// Whether this machine has a broker of its own for the hub to list as `local`: the broker
/// role written by `init`, the state of a broker that has run here, or the broker service.
pub fn local_broker_configured(layout: &Layout) -> bool {
    crate::init::roles(layout).contains(&crate::init::NodeRole::Broker)
        || layout.root.join("broker.db").exists()
        || layout.broker_is_service()
}

/// Builds the hub of the current OS user: `hub.db`, its CLI IPC, the broker of this machine
/// over IPC when it has one ([`local_broker_configured`]) and joined brokers over TLS, the
/// real git, files and process inspector.
pub async fn hub(layout: &Layout, foreground: bool) -> Result<HubParts, String> {
    crate::init::ensure_state_dir(&layout.root)?;
    layout.prepare_own_ipc().map_err(|e| e.to_string())?;
    let clock = clock();
    let logger = logger(layout, &layout.root, Role::Hub, clock.clone(), foreground)?;
    let text = read_optional(&layout.config_file("hub-policy.toml"))?.unwrap_or_default();
    let policy = parse_hub_policy(&text).map_err(|e| e.to_string())?;
    let store =
        Arc::new(SqliteHubStore::open(&layout.root.join("hub.db")).map_err(|e| e.to_string())?);
    let released: Released = Box::pin(store.released());
    let principal = current_os_principal().map_err(|e| e.to_string())?;
    let address = layout.hub_ipc(&principal);
    let ipc = Arc::new(
        IpcListener::bind(&address, IpcAccess::OwnerOnly)
            .await
            .map_err(|e| format!("hub IPC {address}: {e}"))?,
    );
    let warnings = socket_warnings(&logger, &clock, Role::Hub);
    let hub = Hub::new(HubDeps {
        clock,
        store,
        ipc: ipc.clone(),
        dialer: local_broker_dialer(layout, dialer(&layout.root.join(KEY_FILE), warnings)?),
        local_broker: local_broker_configured(layout).then(|| layout.default_broker_address()),
        inspector: Arc::new(OsProcessInspector),
        files: Arc::new(StdFiles),
        log: logger.clone(),
        meter: logger.metrics(),
        policy,
        name: crate::facts::host_name(),
        log_read_bytes: lr_hub::LOG_READ_BYTES,
        upgrade_live: Some({
            let layout = layout.clone();
            Arc::new(move || crate::upgrade_lock::live_here(&layout).is_some())
        }),
        profiles_dir: layout.root.join("profiles"),
        bench: Arc::new(lr_exec::BuiltinBench::default()),
        speeds_file: layout.root.join(crate::speed_store::FILE),
    })
    .with_logging_reload(logging_reloader(layout, &logger))
    .with_policy_reload(hub_policy_reloader(layout));
    Ok(HubParts {
        hub,
        logger,
        ipc,
        released,
    })
}

/// A runner ready to run, with its control channel.
pub struct RunnerParts {
    /// The agent.
    pub agent: RunnerAgent,
    /// Its local control channel (`down`).
    pub control: Arc<IpcListener>,
    /// Diagnostics.
    pub logger: Arc<Logger>,
    /// Problems found while checking `[programs]`.
    pub problems: Vec<String>,
    /// Rereads `runner.toml` for `reload`.
    pub reload: Arc<crate::runner_reload::RunnerReloader>,
}

/// Where a runner's `runner.toml` is: `explicit`, else the file of the configuration directory
/// when the process runs in a container and the file exists (a mounted file is read directly, so
/// an edit reaches the runner at once), else its own directory, else that file as a template.
pub fn runner_config_path(layout: &Layout, name: &str, explicit: Option<&Path>) -> Option<PathBuf> {
    runner_config_path_in(layout, name, explicit, host::in_container())
}

/// [`runner_config_path`] with the answer to "does the process run in a container" given by the
/// caller.
pub fn runner_config_path_in(
    layout: &Layout,
    name: &str,
    explicit: Option<&Path>,
    in_container: bool,
) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    let mounted = layout.config_file("runner.toml");
    if in_container && mounted.exists() {
        return Some(mounted);
    }
    [
        layout.runner_dir(name).join("runner.toml"),
        layout.config_file("runner.toml"),
    ]
    .into_iter()
    .find(|p| p.exists())
}

#[derive(serde::Deserialize)]
struct BrokerFile {
    address: String,
    fingerprint: Option<String>,
}

pub fn broker_address(dir: &Path, layout: &Layout) -> Result<BrokerAddress, String> {
    match read_optional(&dir.join(BROKER_FILE))? {
        None => Ok(BrokerAddress {
            address: layout.default_broker_address(),
            fingerprint: None,
        }),
        Some(text) => {
            let f: BrokerFile = toml::from_str(&text).map_err(|e| format!("{BROKER_FILE}: {e}"))?;
            Ok(BrokerAddress {
                address: f.address,
                fingerprint: f.fingerprint,
            })
        }
    }
}

/// What a runner start says about the cache limit `max_gb`: that it cannot fit on the volume of
/// the cache folder of `job_root`, links followed ([`crate::doctor::cache_fit_note`]), or that
/// this was not checked because the cache folder or the free space of its volume could not be
/// measured.
pub async fn cache_fit_start_warning(
    files: &dyn Files,
    disk: &dyn lr_abstractions::DiskSpace,
    job_root: &Path,
    max_gb: u64,
) -> Option<String> {
    let cache = job_root.join("cache");
    match files.size(&cache).await {
        Ok(used) => match disk.free_mb(&cache) {
            Some(free) => crate::doctor::cache_fit_note(
                free,
                used / (1024 * 1024),
                max_gb.saturating_mul(1024),
            ),
            None => Some(
                "max_size_gb is not checked: the free space of the volume of the cache folder cannot be measured"
                    .to_string(),
            ),
        },
        Err(e) => Some(format!(
            "max_size_gb is not checked: the cache folder cannot be measured: {e}"
        )),
    }
}

/// The facts the assembly adds to a parsed `runner.toml` (home, temp, free disk, the disk
/// ledger, the process, version and enforcement) and the `[programs]` checks; returns the
/// problems the checks found.
pub fn finish_settings(layout: &Layout, cfg: &mut RunnerConfig) -> Vec<String> {
    cfg.settings.home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok();
    cfg.settings.temp = Some(std::env::temp_dir().to_string_lossy().into_owned());
    let problems = cfg.check_programs();
    cfg.settings.job_root = layout
        .job_root
        .clone()
        .unwrap_or_else(|| cfg.settings.state_dir.clone());
    cfg.settings.disk_mb = host::free_disk_mb(&cfg.settings.job_root).unwrap_or(0);
    cfg.settings.disk_ledger = Some(layout.root.join(DISK_LEDGER));
    let pid = std::process::id();
    cfg.settings.process = Some(lr_abstractions::ProcessRef {
        pid,
        start: lr_exec::process_start(pid),
    });
    cfg.settings.version = Some(env!("CARGO_PKG_VERSION").to_string());
    cfg.settings.environment = Some(host::environment());
    cfg.settings.os = Some(host::os_name());
    cfg.settings.enforcement = Some(
        match lr_exec::enforcement() {
            lr_exec::Enforcement::Os => "os",
            lr_exec::Enforcement::Watcher => "watcher",
        }
        .to_string(),
    );
    problems
}

/// Builds runner `name`: `runner.toml` (resources default to the whole host), the elevation
/// guarantee and the refusal to run next to the broker of the same OS user while it admits
/// other clients without `allow_same_user_as_broker` (spec 3.12), program checks, free disk, `runner.db`, real processes, secrets
/// masked in diagnostics, and its control channel.
pub async fn runner(
    layout: &Layout,
    name: &str,
    config: Option<&Path>,
    foreground: bool,
) -> Result<RunnerParts, String> {
    check_runner_name(name)?;
    let lock = crate::runner_lock::for_start(layout, name)?;
    let dir = layout.runner_dir(name);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if let Some(root) = &layout.job_root {
        std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    }
    layout.prepare_own_ipc().map_err(|e| e.to_string())?;
    let text = match runner_config_path(layout, name, config) {
        Some(p) => read_optional(&p)?.ok_or_else(|| format!("{} does not exist", p.display()))?,
        None => String::new(),
    };
    let host: HostResources = host::resources();
    let mut cfg = RunnerConfig::parse(&text, Some(name), name, dir.clone(), host)
        .map_err(|e| e.to_string())?;
    for w in &cfg.warnings {
        eprintln!("runner {name}: warning: runner.toml: {w}");
    }
    elevation_allowed(host::is_elevated(), cfg.allow_elevated)
        .map_err(|e| format!("runner {name}: {e}"))?;
    if let Some(risk) = crate::doctor::same_user_verdict(layout, cfg.allow_same_user_as_broker)
        .map_err(|e| format!("runner {name}: {e}"))?
    {
        eprintln!("runner {name}: warning: {risk}");
    }
    let problems = finish_settings(layout, &mut cfg);
    if let Some(max_gb) = cfg.settings.cache.max_size_gb {
        let root = &cfg.settings.job_root;
        if let Some(note) =
            cache_fit_start_warning(&StdFiles, &host::HostDiskSpace, root, max_gb).await
        {
            eprintln!("runner {name}: warning: {note}");
        }
    }
    let clock = clock();
    let logger = logger(layout, &dir, Role::Runner, clock.clone(), foreground)?;
    let store = Arc::new(
        SqliteRunnerStore::open(&dir.join("runner.db"))
            .map_err(|e| e.to_string())?
            .keep_alive(lock),
    );
    let config_secrets = ConfigSecrets::new(cfg.secrets.clone());
    for (secret, why) in config_secrets.unavailable() {
        eprintln!("runner {name}: warning: secret {secret}: {why}; an order that needs it fails");
    }
    let secrets = RedactingSecrets::new(config_secrets, logger.redactor());
    let principal = current_os_principal().map_err(|e| e.to_string())?;
    let address = layout.runner_ipc(&principal, name);
    let owner = crate::doctor::installation_owner();
    let (access, unknown_owner) = tokio::task::spawn_blocking(move || {
        crate::runner_channel::control_access(owner.as_deref(), |user| {
            lr_net::account_principal(user).map_err(|e| e.to_string())
        })
    })
    .await
    .map_err(|e| e.to_string())?;
    if let Some(why) = unknown_owner {
        crate::os_service::service_run::service_log_in(&dir, &format!("runner {name}: {why}"));
    }
    let control = Arc::new(
        IpcListener::bind(&address, access)
            .await
            .map_err(|e| format!("runner control IPC {address}: {e}"))?,
    );
    let applied = cfg.clone();
    let broker = broker_address(&dir, layout)?;
    crate::runner_file::record_start(layout, name, config)?;
    let warnings = socket_warnings(&logger, &clock, Role::Runner);
    let agent = RunnerAgent::new(RunnerDeps {
        clock: clock.clone(),
        dialer: local_broker_dialer(layout, dialer(&dir.join(KEY_FILE), warnings)?),
        broker: broker.clone(),
        store,
        process: Arc::new(ExecRunner::new(clock)),
        inspector: Arc::new(OsProcessInspector),
        secrets: Arc::new(secrets),
        files: Arc::new(StdFiles),
        log: logger.clone(),
        meter: logger.metrics(),
        settings: lr_runner::SettingsCell::new(cfg.settings),
        disk: Arc::new(host::HostDiskSpace),
        awake: Arc::new(lr_exec::system_keep_awake()),
        load: Some(Arc::new(host_load::SystemHostLoad::new())),
        bench: Arc::new(lr_exec::BuiltinBench::default()),
        upgrade_live: Some({
            let layout = layout.clone();
            Arc::new(move || crate::upgrade_lock::live_here(&layout).is_some())
        }),
    });
    let reload = Arc::new(crate::runner_reload::RunnerReloader::new(
        layout.clone(),
        name,
        config,
        crate::runner_reload::Started {
            config: applied,
            text,
            broker,
        },
        agent.control(),
        logger.metrics(),
    ));
    Ok(RunnerParts {
        agent,
        control,
        logger,
        problems,
        reload,
    })
}
