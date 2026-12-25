//! `init [--role hub|broker|runner|all]` (spec 10.2, 11.1): the state directory and commented
//! configuration templates of the chosen roles; existing files are never overwritten. The roles
//! are remembered in `roles` of the state directory (`autostart on` without a role, `up`).

pub use crate::state_dir::{close_to_owner, ensure_state_dir};

use crate::paths::Layout;
use std::path::PathBuf;

/// File of the state directory listing the roles `init` created, one per line.
pub const ROLES_FILE: &str = "roles";

/// A role of this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NodeRole {
    /// The hub.
    Hub,
    /// The broker.
    Broker,
    /// Runners.
    Runner,
}

impl NodeRole {
    /// Its name in commands and in [`ROLES_FILE`].
    pub fn name(self) -> &'static str {
        match self {
            NodeRole::Hub => "hub",
            NodeRole::Broker => "broker",
            NodeRole::Runner => "runner",
        }
    }

    /// All roles.
    pub const ALL: [NodeRole; 3] = [NodeRole::Hub, NodeRole::Broker, NodeRole::Runner];

    fn parse(text: &str) -> Option<NodeRole> {
        NodeRole::ALL.into_iter().find(|r| r.name() == text.trim())
    }
}

/// `policy.toml` of a broker installed by `user`.
pub fn policy_template(user: &str) -> String {
    format!(
        "# Broker policy (spec 3.5). `localrunner policy check` validates this file and\n\
         # `localrunner policy reload` applies it, [listen] included.\n\
         \n\
         # The broker listens on the network only on explicit addresses, and only while a join\n\
         # code is open or a machine has joined. Wildcard addresses are refused.\n\
         # [listen]\n\
         # address = \"192.168.1.10:7443\"\n\
         \n\
         # Networks that make the zone `lan`; addresses outside them are `remote`.\n\
         # [networks]\n\
         # home = [\"192.168.1.0/24\", \"127.0.0.1/32\"]\n\
         \n\
         # Names (client labels and runner names) that can reach one shared disk: the zone\n\
         # between them is `shared`.\n\
         # [[shared]]\n\
         # members = [\"main-laptop\", \"docker-1\"]\n\
         \n\
         # [join]\n\
         # code_ttl_min = 60\n\
         \n\
         # OS users allowed on the local IPC of this broker, each with an optional label.\n\
         [[local_user]]\n\
         name = {}\n",
        toml::Value::String(user.to_string())
    )
}

/// `hub-policy.toml` of a hub.
pub const HUB_POLICY_TEMPLATE: &str =
    "# Hub policy (spec 3.1): which known broker gets an order.\n\
\n\
# [brokers]\n\
# order = [\"office\"]          # names from `hub join --name`, in order of preference\n\
\n\
# How the brokers that can take an order are compared, one stage after another; brokers equal\n\
# on a stage go to the next one, then `order` decides. Without stages: the zone, nearest first.\n\
# [[brokers.stage]]\n\
# by = \"zone\"                 # zone | resources | load\n\
# order = [\"remote+lan\", \"local\"]\n\
# [[brokers.stage]]\n\
# by = \"resources\"            # what the order leaves free\n\
# prefer = \"smallest\"         # smallest | largest\n\
# measure = \"memory\"          # memory | cpu | fill | runners\n\
# [[brokers.stage]]\n\
# by = \"load\"\n\
# metric = \"busy\"             # jobs | busy | runs | fill\n\
# window = \"24h\"              # over how long: 30m, 6h, 7d\n\
\n\
# [outbox]\n\
# ttl_hours = 24\n";

/// `runner.toml` template of the runners of this installation. `[env] path` is set to `path`
/// (the `PATH` of the shell that runs `init`): jobs get `PATH` only from it and the runner does
/// not start without it (spec 13.4). Without `path` the entry stays a comment to fill in.
/// `home` is written as `HOME` under `[job_env]`, so the value jobs see is in the file and does
/// not depend on who starts the runner process later.
pub fn runner_template(path: Option<&str>, home: Option<&str>) -> String {
    runner_template_for(path, home, cfg!(windows))
}

/// The names a Windows runner takes from its own process for every job, so that `cargo` finds
/// MSVC through the queue out of the box (`[job_env] inherit`).
pub const WINDOWS_INHERIT: [&str; 9] = [
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramData",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "SystemDrive",
    "USERNAME",
    "USERDOMAIN",
];

/// [`runner_template`] for a given OS: on Windows `[job_env]` carries the `inherit` preset.
pub fn runner_template_for(path: Option<&str>, home: Option<&str>, windows: bool) -> String {
    let quoted = |v: &str| toml::Value::String(v.to_string());
    let inherit = || {
        format!(
            "inherit = [{}]\n",
            WINDOWS_INHERIT
                .iter()
                .map(|n| quoted(n).to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let section = match path {
        Some(p) => {
            let mut out = format!(
                "[env]                            # PATH of every job (spec 13.4)\npath = {}\n",
                quoted(p)
            );
            if home.is_some() || windows {
                out.push_str("\n[job_env]                        # variables of every job (spec 13.4)\n");
                if let Some(h) = home {
                    out.push_str(&format!("HOME = {}\n", quoted(h)));
                }
                if windows {
                    out.push_str("# names copied from the runner process at the start of each job\n");
                    out.push_str(&inherit());
                }
            }
            out
        }
        None => "# [env]                          # required: PATH of every job (spec 13.4)\n\
                 # path = \"/usr/local/bin:/usr/bin:/bin\"\n\
                 \n\
                 # [job_env]                      # optional: variables of every job\n\
                 # HOME = \"/home/ci\"             # default: the home of the runner's OS user\n\
                 # inherit = [\"ProgramFiles(x86)\"]  # names copied from the runner process at the start of each job\n"
            .to_string(),
    };
    format!(
        "# Runner settings (spec 3.10). `runner join` and `config set runner:<name>` copy this\n\
         # template into `runner/<name>/runner.toml`, and that copy wins; a runner without a\n\
         # copy reads this file (`config set runner-template` changes it).\n\
         \n\
         # name = \"linux-heavy\"          # default: --name, else the host name\n\
         # platforms = [\"linux\"]\n\
         # tags = []\n\
         # mem_mb = 16384                 # default: all memory of the host\n\
         # cpu = 8                        # default: all cores of the host\n\
         # allow_elevated = false         # running as root or administrator needs true\n\
         # allow_same_user_as_broker = false  # true: run under the broker's OS user although\n\
         #                                    # it admits other clients (spec 3.12)\n\
         \n\
         # [programs]                     # looked up in [env] path\n\
         # git = {{}}\n\
         \n\
         [limits]                       # required: the longest job this runner takes\n\
         max_job_timeout_s = 3600\n\
         \n\
         {section}"
    )
}

/// `runner_template` filled from this process: its `PATH` and its home directory (`HOME`, else
/// `USERPROFILE`).
pub fn runner_template_here() -> String {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok();
    runner_template(std::env::var("PATH").ok().as_deref(), home.as_deref())
}

/// `logging.toml` of every role.
pub const LOGGING_TEMPLATE: &str =
    "# Diagnostics of the roles (spec 12). Without sinks: a JSON file with rotation\n\
# under logs/. `localrunner logging reload` rereads it.\n\
\n\
# [logging]\n\
# level = \"info\"\n\
\n\
# [[sink]]\n\
# kind = \"file\"\n\
# path = \"logs/daemon.log\"\n";

/// What `init` did with one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    /// The file.
    pub path: PathBuf,
    /// `false` when it existed and was left as it is.
    pub written: bool,
}

/// The roles `init` created on this installation, in role order.
pub fn roles(layout: &Layout) -> Vec<NodeRole> {
    let text = std::fs::read_to_string(layout.root.join(ROLES_FILE)).unwrap_or_default();
    let mut out: Vec<NodeRole> = text.lines().filter_map(NodeRole::parse).collect();
    out.sort();
    out.dedup();
    out
}

/// Adds `role` to the recorded roles of `layout`; nothing is written when the state directory
/// does not exist or the role is recorded already. The file keeps the owner of the state
/// directory, also when an administrator writes it.
pub fn record_role(layout: &Layout, role: NodeRole) -> Result<(), String> {
    use std::io::Write;
    let mut all = roles(layout);
    if !layout.root.is_dir() || all.contains(&role) {
        return Ok(());
    }
    all.push(role);
    all.sort();
    let text: String = all.iter().map(|r| format!("{}\n", r.name())).collect();
    let path = layout.root.join(ROLES_FILE);
    let new = layout.root.join(format!("{ROLES_FILE}.new"));
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let _ = std::fs::remove_file(&new);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&new)
        .map_err(failed)?;
    file.write_all(text.as_bytes()).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dir = std::fs::metadata(&layout.root).map_err(failed)?;
        std::os::unix::fs::fchown(&file, Some(dir.uid()), Some(dir.gid())).map_err(failed)?;
    }
    drop(file);
    std::fs::rename(&new, &path).map_err(failed)
}

fn write_new(path: PathBuf, contents: &str) -> Result<Created, String> {
    if path.exists() {
        return Ok(Created {
            path,
            written: false,
        });
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(&path, contents).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Created {
        path,
        written: true,
    })
}

/// Creates the state directory (closed to its owner), `machine-id` and the templates of
/// `roles` for OS user `user`.
pub fn init(layout: &Layout, roles: &[NodeRole], user: &str) -> Result<Vec<Created>, String> {
    crate::init::ensure_state_dir(&layout.root)?;
    crate::host::machine_id(&layout.root)?;
    crate::state_dir::print_warnings();
    let mut out = vec![write_new(
        layout.config_file("logging.toml"),
        LOGGING_TEMPLATE,
    )?];
    for role in roles {
        out.push(match role {
            NodeRole::Broker => {
                write_new(layout.config_file("policy.toml"), &policy_template(user))?
            }
            NodeRole::Hub => write_new(layout.config_file("hub-policy.toml"), HUB_POLICY_TEMPLATE)?,
            NodeRole::Runner => {
                write_new(layout.config_file("runner.toml"), &runner_template_here())?
            }
        });
    }
    let mut all = self::roles(layout);
    all.extend_from_slice(roles);
    all.sort();
    all.dedup();
    let text: String = all.iter().map(|r| format!("{}\n", r.name())).collect();
    let path = layout.root.join(ROLES_FILE);
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(out)
}
