//! The mark of a running role: written once it runs and removed by every orderly stop, so a
//! mark whose process is gone means that the previous run ended without one.

use crate::commands::timefmt::format_time;
use crate::paths::Layout;
use lr_abstractions::{Liveness, ProcessInspector};
use lr_core::Timestamp;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A role that keeps a mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marked {
    /// The hub of this OS user.
    Hub,
    /// The broker.
    Broker,
    /// A runner by name.
    Runner(String),
}

impl Marked {
    fn name(&self) -> String {
        match self {
            Marked::Hub => "hub".into(),
            Marked::Broker => "broker".into(),
            Marked::Runner(name) => format!("runner {name}"),
        }
    }

    /// The directory the role writes to, which holds its mark and its logs.
    fn dir(&self, layout: &Layout) -> PathBuf {
        match self {
            Marked::Runner(name) => layout.runner_dir(name),
            _ => layout.root.clone(),
        }
    }

    /// Where the mark of this role lives.
    pub fn path(&self, layout: &Layout) -> PathBuf {
        self.dir(layout).join(match self {
            Marked::Hub => "hub.running",
            Marked::Broker => "broker.running",
            Marked::Runner(_) => "running",
        })
    }
}

/// What a running role records about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunMark {
    /// Pid of the role's process.
    pub pid: u32,
    /// Start fingerprint of that process (`lr_exec::process_start`).
    pub start: u64,
    /// The boot the process ran in.
    pub boot: Option<String>,
    /// When the role started.
    pub since: Timestamp,
}

impl RunMark {
    /// The mark of this process for a role started at `since`.
    pub fn of_this_process(since: Timestamp) -> RunMark {
        let pid = std::process::id();
        RunMark {
            pid,
            start: lr_exec::process_start(pid).unwrap_or(0),
            boot: lr_exec::boot_id(),
            since,
        }
    }
}

/// Writes the mark of `role`; `Err` names why it could not.
pub fn write(layout: &Layout, role: &Marked, mark: &RunMark) -> Result<PathBuf, String> {
    let path = role.path(layout);
    let dir = role.dir(layout);
    let text = serde_json::to_string(mark).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("running.tmp");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Removes the mark at `path` when it is the one of process `pid`.
pub fn remove(path: &Path, pid: u32) {
    if read(path).is_some_and(|mark| mark.pid == pid) {
        let _ = std::fs::remove_file(path);
    }
}

fn read(path: &Path) -> Option<RunMark> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// What to say when the previous run of `role` ended without an orderly stop; `None` for no
/// mark, an unreadable one and one whose process may still run.
pub fn unexpected(
    layout: &Layout,
    role: &Marked,
    inspector: &dyn ProcessInspector,
    boot: Option<&str>,
) -> Option<String> {
    let mark = read(&role.path(layout))?;
    let restarted = matches!((&mark.boot, boot), (Some(then), Some(now)) if then != now);
    if !restarted && inspector.liveness(mark.pid, mark.start) != Liveness::Dead {
        return None;
    }
    let after = match restarted {
        true => "; the machine was restarted since",
        false => "",
    };
    Some(format!(
        "{}: the previous run ended unexpectedly (pid {}, started {}); see {}{after}",
        role.name(),
        mark.pid,
        format_time(mark.since),
        role.dir(layout).join("logs").display()
    ))
}

/// [`unexpected`] for the hub, the broker and every runner of `layout`, on this machine.
pub fn unexpected_here(layout: &Layout) -> Vec<String> {
    let boot = lr_exec::boot_id();
    let runners = layout.runner_names().into_iter().map(Marked::Runner);
    [Marked::Hub, Marked::Broker]
        .into_iter()
        .chain(runners)
        .filter_map(|role| {
            unexpected(
                layout,
                &role,
                &lr_exec::OsProcessInspector,
                boot.as_deref(),
            )
        })
        .collect()
}
