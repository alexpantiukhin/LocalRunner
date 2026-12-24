use crate::paths::{service_root, Layout};
use crate::runner_config::check_runner_name;
use crate::runner_file;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// A configuration file a command edits, named by the role that reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `policy.toml` of the broker.
    Broker,
    /// `hub-policy.toml` of the hub.
    Hub,
    /// `runner.toml` of the runner of this name.
    Runner(String),
    /// The template `runner.toml`, which every runner without an own copy reads.
    RunnerTemplate,
    /// `logging.toml`.
    Logging,
}

impl FromStr for Target {
    type Err = String;

    fn from_str(text: &str) -> Result<Target, String> {
        match text {
            "broker" => Ok(Target::Broker),
            "hub" => Ok(Target::Hub),
            "logging" => Ok(Target::Logging),
            "runner-template" => Ok(Target::RunnerTemplate),
            other => match other.strip_prefix("runner:") {
                Some(name) if !name.is_empty() => Ok(Target::Runner(name.to_string())),
                _ => Err(format!(
                    "unknown target `{text}`: use broker, hub, runner:<name>, runner-template or logging"
                )),
            },
        }
    }
}

/// The file the role really reads: the broker's service file when the broker is the OS
/// service; for a runner the file it was started with, else its own copy when it exists, else
/// the template.
pub fn resolve(layout: &Layout, target: &Target) -> Result<PathBuf, String> {
    resolve_with(
        layout,
        target,
        crate::os_service::service_installed(crate::os_service::Os::current()),
    )
}

/// [`resolve`] with the answer to "does the broker run as the OS service" given by the caller.
pub fn resolve_with(
    layout: &Layout,
    target: &Target,
    service_installed: bool,
) -> Result<PathBuf, String> {
    Ok(match target {
        Target::Broker if layout.broker_is_service_with(service_installed) => {
            service_root().join("policy.toml")
        }
        Target::Broker => layout.config_file("policy.toml"),
        Target::Hub => layout.config_file("hub-policy.toml"),
        Target::Logging => layout.config_file("logging.toml"),
        Target::RunnerTemplate => layout.config_file("runner.toml"),
        Target::Runner(name) => {
            check_runner_name(name)?;
            runner_file::in_use(layout, name)?.unwrap_or_else(|| layout.config_file("runner.toml"))
        }
    })
}

/// The file an edit of a target writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditFile {
    /// The file written.
    pub path: PathBuf,
    /// The template the text comes from when the edit creates the own copy of a runner.
    pub copied_from: Option<PathBuf>,
}

impl EditFile {
    /// The file whose text the edit starts from.
    pub fn source(&self) -> &Path {
        self.copied_from.as_deref().unwrap_or(&self.path)
    }
}

/// The file an edit of `target` writes: the file the role reads, except for a runner that reads
/// the template, whose edit creates its own copy so that no other runner changes. In a container
/// the mounted file is written, since a copy would not be read. A runner this installation does
/// not have is an error, except the name its first runner gets.
pub fn edit_file(layout: &Layout, target: &Target) -> Result<EditFile, String> {
    let direct = |path| EditFile {
        path,
        copied_from: None,
    };
    let Target::Runner(name) = target else {
        return resolve(layout, target).map(direct);
    };
    check_runner_name(name)?;
    check_known(layout, name)?;
    if runner_file::started_with(layout, name)?.is_some() {
        return resolve(layout, target).map(direct);
    }
    let own = layout.runner_dir(name).join("runner.toml");
    Ok(match crate::build::runner_config_path(layout, name, None) {
        Some(read) if read != own && !crate::host::in_container() => EditFile {
            path: own,
            copied_from: Some(read),
        },
        Some(read) => direct(read),
        None => direct(own),
    })
}

fn check_known(layout: &Layout, name: &str) -> Result<(), String> {
    let known = layout.runner_names();
    if known.iter().any(|k| k == name) {
        return Ok(());
    }
    let have = if known.is_empty() {
        let first = crate::roles::runner_base_name(layout, None, None);
        if first == name {
            return Ok(());
        }
        format!("it has no runner yet, and the first one gets the name {first}")
    } else {
        format!("its runners: {}", known.join(", "))
    };
    Err(format!(
        "no runner {name} on this installation ({have}); the template of all runners is the target runner-template"
    ))
}
