//! Where a node keeps its state and configuration (spec 10.3) and the local IPC addresses of
//! its roles (spec 10, table "IPC").

use std::path::{Path, PathBuf};

/// Environment variable naming the state directory.
pub const STATE_DIR_ENV: &str = "LOCALRUNNER_STATE_DIR";
/// Environment variable naming the configuration directory (spec 10.4).
pub const CONFIG_DIR_ENV: &str = "LOCALRUNNER_CONFIG_DIR";

const PIPE_PREFIX: &str = r"\\.\pipe\al-localrunner";

/// The state and configuration directories of one installation and the IPC addresses derived
/// from them. Roles of the default installation use the fixed IPC names of the spec; any other
/// state directory gets names with a hash of its path, so two installations never meet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// State directory: `machine-id`, databases, keys, `logs/`, `runner/<name>/`.
    pub root: PathBuf,
    /// Configuration directory: `policy.toml`, `hub-policy.toml`, `logging.toml`,
    /// `runner.toml` templates; the state directory unless given.
    pub config: PathBuf,
    /// Where the jobs of a runner started with `runner run --job-root` work; `None`: inside the
    /// runner's own state directory.
    pub job_root: Option<PathBuf>,
    suffix: String,
    ipc_dir: PathBuf,
    own_ipc_dir: PathBuf,
    service_ipc: PathBuf,
    owner: Option<Owner>,
}

/// The OS user an installation belongs to when this process runs as root for that user (`sudo`):
/// the home directory and the id of the process are root's then, not those of the installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The login name.
    pub user: String,
    /// The uid, which names the control channels of the user's hub and runners.
    pub principal: String,
    /// The home directory.
    pub home: PathBuf,
}

/// The owner of an installation whose state directory belongs to `dir_uid`, for a process of
/// `process_uid`: only root works for somebody else. `account` gives the login name and the home
/// directory of a uid; `None` when the process works for itself or the account is unknown.
pub fn owner_of(
    process_uid: u32,
    dir_uid: u32,
    account: impl FnOnce(u32) -> Option<(String, PathBuf)>,
) -> Option<Owner> {
    if process_uid != 0 || dir_uid == 0 {
        return None;
    }
    let (user, home) = account(dir_uid)?;
    Some(Owner {
        user,
        principal: dir_uid.to_string(),
        home,
    })
}

/// The owner of the state directory `root` when this process runs as root for that user;
/// `None` for any other process, for the broker service's directory and on Windows.
#[cfg(unix)]
pub fn installation_owner(root: &Path) -> Option<Owner> {
    use std::os::unix::fs::MetadataExt;
    let process = unsafe { libc::geteuid() };
    if process != 0 || root == service_root() {
        return None;
    }
    let dir = std::fs::metadata(root).ok()?.uid();
    owner_of(process, dir, lr_net::account_of_uid)
}

/// The owner of the state directory `root` when this process runs as root for that user;
/// `None` on Windows.
#[cfg(not(unix))]
pub fn installation_owner(_root: &Path) -> Option<Owner> {
    None
}

pub(crate) const UNIX_DEFAULT: &str = ".local/share/al-localrunner";

fn fnv64(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The default state directory of the current OS user (spec 10.3).
pub fn default_root() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Al.LocalRunner"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(UNIX_DEFAULT))
    }
}

fn default_root_of(owner: Option<&Owner>) -> Option<PathBuf> {
    match owner {
        Some(owner) => Some(owner.home.join(UNIX_DEFAULT)),
        None => default_root(),
    }
}

/// The state directory of the broker service (spec 10.3).
pub fn service_root() -> PathBuf {
    if cfg!(windows) {
        let data = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
        PathBuf::from(data).join("Al.LocalRunner")
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/Al.LocalRunner")
    } else {
        PathBuf::from("/var/lib/al-localrunner")
    }
}

/// The parent of the job roots of Windows runner services: `%ProgramData%\Al.LocalRunner.Jobs`, a
/// sibling of [`service_root`], which the broker service closes to every other account.
pub fn jobs_parent() -> PathBuf {
    let data = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
    PathBuf::from(data).join("Al.LocalRunner.Jobs")
}

/// Where the broker service keeps its Unix sockets (spec 10, table "IPC"): `/run/al-localrunner`
/// on Linux (created by systemd for the service), `ipc/` of the service state directory on
/// macOS; unused on Windows, whose pipe names are global.
pub fn service_ipc_dir() -> PathBuf {
    if cfg!(target_os = "linux") {
        PathBuf::from("/run/al-localrunner")
    } else {
        service_root().join("ipc")
    }
}

/// `preferred` when it can be created and written to by this user, else `fallback`. The check is
/// the same for every process of the user, so a runner and the commands that talk to it agree on
/// the socket directory: an image whose `/run/al-localrunner` belongs to another uid still works.
pub fn writable_or(preferred: PathBuf, fallback: PathBuf) -> PathBuf {
    let probe = preferred.join(format!(".probe-{}", std::process::id()));
    let usable = std::fs::create_dir_all(&preferred)
        .and_then(|()| std::fs::write(&probe, b""))
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    if usable {
        preferred
    } else {
        fallback
    }
}

impl Layout {
    /// A layout over explicit directories. The default directory of the user and the service
    /// directory use the fixed IPC names, so a hub finds the broker service by them.
    pub fn new(root: PathBuf, config: PathBuf) -> Layout {
        Layout::owned_by(root, config, None)
    }

    /// This installation as its user `owner` sees it, for a process that runs as root for that
    /// user (see [`installation_owner`]); `None`: as the user of this process sees it.
    pub fn of_owner(&self, owner: Option<Owner>) -> Layout {
        Layout {
            job_root: self.job_root.clone(),
            ..Layout::owned_by(self.root.clone(), self.config.clone(), owner)
        }
    }

    /// [`Layout::new`] for the installation of `owner`; `None`: of the user of this process.
    pub fn owned_by(root: PathBuf, config: PathBuf, owner: Option<Owner>) -> Layout {
        let service = root == service_root();
        let suffix = if service || Some(&root) == default_root_of(owner.as_ref()).as_ref() {
            String::new()
        } else {
            format!("-{:016x}", fnv64(&root.to_string_lossy()))
        };
        let ipc_dir = if service {
            service_ipc_dir()
        } else {
            root.join("ipc")
        };
        let own_ipc_dir = if service && !cfg!(windows) {
            writable_or(ipc_dir.clone(), root.join("ipc"))
        } else {
            ipc_dir.clone()
        };
        Layout {
            root,
            config,
            job_root: None,
            suffix,
            ipc_dir,
            own_ipc_dir,
            service_ipc: service_ipc_dir(),
            owner,
        }
    }

    /// This layout as the default directory of a user whose broker service listens in `dir`.
    pub fn with_service_ipc_dir(mut self, dir: PathBuf) -> Layout {
        self.suffix = String::new();
        self.service_ipc = dir;
        self
    }

    /// The user this installation belongs to, when this process runs as root for that user.
    pub fn owner(&self) -> Option<&Owner> {
        self.owner.as_ref()
    }

    /// The state directory a command without flags uses when the user of this installation runs
    /// it.
    pub fn default_root(&self) -> Option<PathBuf> {
        default_root_of(self.owner.as_ref())
    }

    /// The layout of the broker service.
    pub fn service() -> Layout {
        Layout::new(service_root(), service_root())
    }

    /// Whether this is the broker service's layout.
    pub fn is_service(&self) -> bool {
        self.root == service_root()
    }

    /// Whether the broker this layout reaches is the OS service: the OS has the definition of
    /// the broker service and this layout uses the service's IPC names (the service's own
    /// layout or the default layout of a user). The service's directory alone, as in a
    /// container, is not a service.
    pub fn broker_is_service(&self) -> bool {
        self.broker_is_service_with(
            self.suffix.is_empty()
                && crate::os_service::service_installed(crate::os_service::Os::current()),
        )
    }

    /// [`Layout::broker_is_service`] with the answer to "is the service installed" given by the
    /// caller; it only counts for the layouts that use the fixed IPC names.
    pub fn broker_is_service_with(&self, service_installed: bool) -> bool {
        self.suffix.is_empty() && service_installed
    }

    /// Whether the broker service this layout reaches (`service`) belongs to another
    /// installation, as its `definition` tells. A link to the state directory is the same
    /// installation as the directory.
    pub fn broker_service_is_foreign(&self, service: bool, definition: Option<&str>) -> bool {
        let os = crate::os_service::Os::current();
        let state = std::path::absolute(&self.root).unwrap_or_else(|_| self.root.clone());
        let linked = || {
            definition
                .and_then(|d| crate::os_service::plans::definition_owner(os, d))
                .and_then(|owner| std::fs::canonicalize(owner).ok())
                .is_some_and(|owner| std::fs::canonicalize(&state).is_ok_and(|s| s == owner))
        };
        service && crate::os_service::plans::owned_by_another(os, definition, &state) && !linked()
    }

    /// The layout from flags, then [`STATE_DIR_ENV`] and [`CONFIG_DIR_ENV`], then the default.
    pub fn resolve(state: Option<PathBuf>, config: Option<PathBuf>) -> Result<Layout, String> {
        let env = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let root = state
            .or_else(|| env(STATE_DIR_ENV))
            .or_else(default_root)
            .ok_or("no state directory: set --state-dir or LOCALRUNNER_STATE_DIR")?;
        let config = config
            .or_else(|| env(CONFIG_DIR_ENV))
            .unwrap_or_else(|| root.clone());
        Ok(Layout::new(root, config))
    }

    /// The line that says where the state directory came from when it was not the default:
    /// `state directory: <path> (from --state-dir)` or `(from LOCALRUNNER_STATE_DIR)`; `None`
    /// when neither was given.
    pub fn state_dir_note(
        &self,
        flag: Option<&Path>,
        env: Option<&std::ffi::OsStr>,
    ) -> Option<String> {
        let from = match (flag, env.filter(|v| !v.is_empty())) {
            (Some(_), _) => "--state-dir",
            (None, Some(_)) => STATE_DIR_ENV,
            (None, None) => return None,
        };
        Some(format!(
            "state directory: {} (from {from})",
            self.root.display()
        ))
    }

    /// A configuration file of the installation.
    pub fn config_file(&self, name: &str) -> PathBuf {
        self.config.join(name)
    }

    /// State directory of runner `name`.
    pub fn runner_dir(&self, name: &str) -> PathBuf {
        self.root.join("runner").join(name)
    }

    /// Names of the runners created on this installation, sorted.
    pub fn runner_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join("runner"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        names
    }

    fn ipc(&self, name: &str) -> String {
        self.ipc_in(&self.ipc_dir, name)
    }

    fn ipc_in(&self, dir: &Path, name: &str) -> String {
        if cfg!(windows) {
            format!("{PIPE_PREFIX}-{name}{}", self.suffix)
        } else {
            dir.join(format!("{name}.sock"))
                .to_string_lossy()
                .into_owned()
        }
    }

    fn broker_side(&self, name: &str) -> String {
        if !cfg!(windows) && self.suffix.is_empty() && !self.is_service() {
            let service = self.service_ipc.join(format!("{name}.sock"));
            if service.exists() {
                return service.to_string_lossy().into_owned();
            }
        }
        self.ipc(name)
    }

    /// The CLI channel of the hub of OS principal `principal` (SID on Windows).
    pub fn hub_ipc(&self, principal: &str) -> String {
        self.ipc_in(&self.own_ipc_dir, &format!("hub-{principal}"))
    }

    /// The local channel of the dashboard of OS principal `principal`.
    pub fn dashboard_ipc(&self, principal: &str) -> String {
        self.ipc_in(&self.own_ipc_dir, &format!("dashboard-{principal}"))
    }

    /// The name of the broker's IPC that does not depend on what runs: what a participant that
    /// joined no broker holds, and [`Layout::broker_ipc`] resolves before each dial.
    pub fn default_broker_address(&self) -> String {
        self.ipc("broker")
    }

    /// The broker's IPC for hubs and runners of this machine; for the default layout of a
    /// user on Unix, the broker service's socket when the service runs.
    pub fn broker_ipc(&self) -> String {
        self.broker_side("broker")
    }

    /// The broker's administrative channel (spec 3.9): local IPC, broker owner and
    /// administrators only.
    pub fn admin_ipc(&self) -> String {
        self.broker_side("broker-admin")
    }

    /// The control channel of runner `name` of OS principal `principal`.
    pub fn runner_ipc(&self, principal: &str, name: &str) -> String {
        self.ipc_in(&self.own_ipc_dir, &format!("runner-{principal}-{name}"))
    }

    /// Creates the directory of the broker's Unix sockets, if this OS uses them.
    pub fn prepare_ipc(&self) -> std::io::Result<()> {
        prepare_dir(&self.ipc_dir)
    }

    /// Creates the directory of the sockets of the hub and the runners of this user: the
    /// broker's one, or `ipc/` of the state directory when the broker's is not writable by this
    /// user (a container that runs as another uid than the image).
    pub fn prepare_own_ipc(&self) -> std::io::Result<()> {
        prepare_dir(&self.own_ipc_dir)
    }
}

fn prepare_dir(dir: &Path) -> std::io::Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| {
        let hint = if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!(
                "; the directory must exist and be writable by the user running localrunner (for the official image: `mkdir -p {0} && chown <user> {0}` in the Dockerfile)",
                dir.display()
            )
        } else {
            String::new()
        };
        std::io::Error::new(
            e.kind(),
            format!("cannot create {}: {e}{hint}", dir.display()),
        )
    })
}
