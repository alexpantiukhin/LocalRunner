//! Which `runner.toml` a runner reads: the file it was last started with
//! (`runner run --config <file>`), else the one a start without it finds. A starting runner
//! records the first one in its state directory, so that the commands that show or change its
//! settings use it, also after the runner has stopped.

use crate::build::runner_config_path;
use crate::paths::Layout;
use std::path::{Path, PathBuf};

const RECORD: &str = "config-path";

fn record_path(layout: &Layout, name: &str) -> PathBuf {
    layout.runner_dir(name).join(RECORD)
}

/// Records that runner `name` started with `config` (as an absolute path); a start without
/// one removes the record of an earlier start.
pub fn record_start(layout: &Layout, name: &str, config: Option<&Path>) -> Result<(), String> {
    let record = record_path(layout, name);
    let fail = |e: std::io::Error| format!("{}: {e}", record.display());
    let Some(config) = config else {
        return match std::fs::remove_file(&record) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(fail(e)),
            _ => Ok(()),
        };
    };
    let config = std::path::absolute(config).map_err(|e| format!("{}: {e}", config.display()))?;
    let new = record.with_extension("new");
    std::fs::write(&new, config.to_string_lossy().as_bytes()).map_err(fail)?;
    std::fs::rename(&new, &record).map_err(fail)
}

/// The file given with `--config` at the last start of runner `name`; `None` when it started
/// without one or never started. The file itself is not looked at.
pub fn started_with(layout: &Layout, name: &str) -> Result<Option<PathBuf>, String> {
    let record = record_path(layout, name);
    match std::fs::read_to_string(&record) {
        Ok(path) => Ok(Some(PathBuf::from(path))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "cannot tell which runner.toml runner {name} reads: {}: {e}",
            record.display()
        )),
    }
}

/// The file runner `name` reads: the one of [`started_with`], else that of
/// [`runner_config_path`]. A recorded file that cannot be read is an error that names it:
/// another file would not be the runner's.
pub fn in_use(layout: &Layout, name: &str) -> Result<Option<PathBuf>, String> {
    let Some(path) = started_with(layout, name)? else {
        return Ok(runner_config_path(layout, name, None));
    };
    match std::fs::File::open(&path) {
        Ok(_) => Ok(Some(path)),
        Err(e) => Err(unreadable(name, &path, &e)),
    }
}

fn unreadable(name: &str, started: &Path, e: &std::io::Error) -> String {
    format!(
        "runner {name} was started with --config {}, which cannot be read: {e}",
        started.display()
    )
}

/// The text of the file of [`in_use`]; empty when the runner has no file. A file that does not
/// read is an error that names it.
pub fn text_in_use(layout: &Layout, name: &str) -> Result<String, String> {
    let Some(path) = in_use(layout, name)? else {
        return Ok(String::new());
    };
    std::fs::read_to_string(&path).map_err(|e| match started_with(layout, name) {
        Ok(Some(started)) => unreadable(name, &started, &e),
        _ => format!("runner {name}: cannot read {}: {e}", path.display()),
    })
}

/// Whether two paths name the same file, links followed when both exist.
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// What `path`, the file runner `name` reads, is to it: the file of its start, its own copy,
/// the mounted file of a container or the template.
pub fn describe(layout: &Layout, name: &str, path: &Path) -> &'static str {
    let template = same_file(path, &layout.config_file("runner.toml"));
    let started = matches!(started_with(layout, name), Ok(Some(p)) if p == path);
    if started && template {
        "the file it was started with (--config); it is also the template, which every runner without an own copy reads"
    } else if started {
        "the file it was started with (--config); its own copy and the template are not read"
    } else if !template {
        "its own copy; edits of the template do not reach it"
    } else if crate::host::in_container() {
        "the mounted file of this container; it is read directly, a copy of the runner is ignored"
    } else {
        "the template; every runner without an own copy reads it"
    }
}
