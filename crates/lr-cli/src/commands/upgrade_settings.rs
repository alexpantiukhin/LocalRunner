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
/// was shown stays as it is and is an error.
pub fn rewrite(change: &Change) -> Result<PathBuf, String> {
    let path = change.path.display();
    let now = std::fs::read_to_string(&change.path).map_err(|e| format!("{path}: {e}"))?;
    if now != change.before {
        return Err(format!(
            "{path} was changed after the upgrade showed what it writes there, so it was left alone; run `upgrade` again"
        ));
    }
    write(change, &lr_exec::SystemClock)
}

/// Puts the file `backup` keeps back in place of what [`rewrite`] wrote.
pub fn restore(change: &Change, backup: &Path) -> Result<(), String> {
    let path = change.path.display();
    let fail = |why: String| {
        format!(
            "{path} was not put back ({why}): the old version needs the file kept as {}",
            backup.display()
        )
    };
    let now = std::fs::read_to_string(&change.path).map_err(|e| fail(e.to_string()))?;
    if now != change.after {
        return Err(fail("it was changed meanwhile".into()));
    }
    std::fs::rename(backup, &change.path).map_err(|e| fail(e.to_string()))
}
