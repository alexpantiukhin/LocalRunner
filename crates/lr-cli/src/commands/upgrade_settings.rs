//! The settings files the roles of an installation read, as `upgrade` checks them with the rules
//! of the new version before it stops anything, and the rewrite of a hub policy with removed
//! keys.

use super::down_cmd::Roles;
use crate::config_edit::{plan, replace_removed_keys, write, Change, Target};
use crate::paths::{service_root, Layout};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Whose settings a broker of the installation reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerSettings {
    /// The installation has no broker of its own.
    None,
    /// The files of the installation.
    Installation,
    /// The files of the broker service.
    Service,
}

/// The roles whose settings are checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedRoles {
    /// The hub.
    pub hub: bool,
    /// The broker.
    pub broker: BrokerSettings,
    /// The runners by name.
    pub runners: BTreeSet<String>,
}

/// What the new version says of the settings files.
#[derive(Debug, Default)]
pub struct Settings {
    /// A line per file that keeps a role from starting: the role, the full path and the reason.
    pub refusals: Vec<String>,
    /// The files of the broker service this user cannot read, in one line.
    pub unchecked: Option<String>,
    /// The hub policy with the stages in place of the removed keys, not written yet.
    pub rewrite: Option<Change>,
}

fn broker_policy(text: &str) -> Result<(), String> {
    let policy = lr_broker::policy::load(text);
    policy.map(|_| ()).map_err(|e| e.to_string())
}

fn logging(text: &str) -> Result<(), String> {
    let config = lr_obs::LoggingConfig::parse(text);
    config.map(|_| ()).map_err(|e| e.to_string())
}

fn hub_policy(text: &str) -> Result<(), String> {
    let policy = lr_hub::parse_hub_policy(text);
    policy.map(|_| ()).map_err(|e| e.to_string())
}

fn refused(path: &Path, check: impl FnOnce(&str) -> Result<(), String>) -> Option<String> {
    let why = match std::fs::read_to_string(path) {
        Ok(text) => check(&text).err()?,
        Err(e) if e.kind() == ErrorKind::NotFound => return None,
        Err(e) => e.to_string(),
    };
    Some(format!("{}: {why}", path.display()))
}

impl Settings {
    fn refuse(&mut self, role: &str, new: &str, why: String) {
        self.refusals
            .push(format!("{role}: version {new} will not start it: {why}"));
    }

    fn check_hub(&mut self, layout: &Layout, new: &str) {
        let Some(why) = refused(&layout.config_file("hub-policy.toml"), hub_policy) else {
            return;
        };
        match plan(layout, &Target::Hub, replace_removed_keys) {
            Ok(change) if !change.is_noop() => self.rewrite = Some(change),
            Ok(_) => self.refuse("hub", new, why),
            Err(rest) => {
                let path = layout.config_file("hub-policy.toml");
                self.refuse("hub", new, format!("{}: {rest}", path.display()));
            }
        }
    }

    fn check_service(&mut self, roles: &dyn Roles, new: &str) {
        let mut unread = Vec::new();
        for (name, check) in [
            ("policy.toml", broker_policy as fn(&str) -> _),
            ("logging.toml", logging),
        ] {
            let path = service_root().join(name).display().to_string();
            let why = match roles.broker_service_file(name) {
                Ok(text) => check(&text).err(),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                    unread.push(path.clone());
                    None
                }
                Err(e) => Some(e.to_string()),
            };
            if let Some(why) = why {
                self.refuse("broker service", new, format!("{path}: {why}"));
            }
        }
        if !unread.is_empty() {
            self.unchecked = Some(format!(
                "not checked: {} of the broker service (this user cannot read it)",
                unread.join(", ")
            ));
        }
    }
}

/// Reads the settings files of `checked` with the rules of this binary, version `new`. A missing
/// file means the defaults. Nothing is written.
pub fn config_refusals(
    layout: &Layout,
    roles: &dyn Roles,
    checked: &CheckedRoles,
    new: &str,
) -> Settings {
    let mut out = Settings::default();
    if checked.hub {
        out.check_hub(layout, new);
    }
    match checked.broker {
        BrokerSettings::None => {}
        BrokerSettings::Installation => {
            if let Some(why) = refused(&layout.config_file("policy.toml"), broker_policy) {
                out.refuse("broker", new, why);
            }
        }
        BrokerSettings::Service => out.check_service(roles, new),
    }
    if let Some(why) = refused(&layout.config_file("logging.toml"), logging) {
        out.refusals.push(format!(
            "logging: version {new} will not start a role with it: {why}"
        ));
    }
    for name in &checked.runners {
        if let Some(why) = super::upgrade_pool::config_refusal(layout, name) {
            out.refuse(&format!("runner {name}"), new, why);
        }
    }
    out
}

/// Writes `change` and returns the path of the backup. A file that is no longer the one the user
/// was shown stays as it is: `None` when the new hub accepts it, else an error.
pub fn rewrite(change: &Change) -> Result<Option<PathBuf>, String> {
    let path = change.path.display();
    let now = std::fs::read_to_string(&change.path).map_err(|e| format!("{path}: {e}"))?;
    if now != change.before {
        if hub_policy(&now).is_ok() {
            return Ok(None);
        }
        return Err(format!(
            "{path} was changed after `upgrade` showed what it writes there, so it was left alone"
        ));
    }
    write(change, &lr_exec::SystemClock).map(Some)
}

/// What to do about `change` that was not written for the reason `why`, after the binary was
/// replaced: the file, where a backup is, and the command that writes the stages of the file as it
/// is now; a file that cannot be read or parsed gets no ready command.
pub fn not_rewritten(change: &Change, why: &str) -> String {
    let path = change.path.display();
    let now = std::fs::read_to_string(&change.path).ok();
    let found = now.and_then(|text| lr_hub::removed_key_stages(&text).ok().flatten());
    let fix = match found {
        Some(found) => format!(
            "The new hub does not start with the removed keys. Write the stages, then start the hub with `localrunner up hub`:\n  {}",
            found.command
        ),
        None => "Look at the file and correct it (`localrunner policy set-broker-stages` writes stages), then start the hub with `localrunner up hub`".into(),
    };
    format!(
        "hub policy: {path} was not rewritten: {why}\nA backup, when one was made, is {path}.bak-<time>. {fix}"
    )
}

/// The files of the broker service alone, for an update of nothing but that service.
pub fn service_refusals(roles: &dyn Roles, new: &str) -> Settings {
    let mut out = Settings::default();
    out.check_service(roles, new);
    out
}
