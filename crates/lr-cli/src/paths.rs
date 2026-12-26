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
}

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
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/al-localrunner"))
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
        let service = root == service_root();
        let suffix = if service || Some(&root) == default_root().as_ref() {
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
        }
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
            let service = service_ipc_dir().join(format!("{name}.sock"));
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
