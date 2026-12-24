//! `runner add` and `runner delete`: the local runners of this installation.

use super::confirm::{proceed, Console, Strength};
use crate::os_service::autostart::Entry;
use crate::paths::Layout;
use async_trait::async_trait;
use std::io::Write;

/// What `runner add` and `runner delete` learn from the machine and do to it.
#[async_trait]
pub trait Machine: Send + Sync {
    /// Whether runner `name` is installed as an OS service.
    fn service_installed(&self, name: &str) -> bool;
    /// Whether a login entry of this user starts `entry`.
    fn login_entry(&self, entry: &Entry) -> bool;
    /// Removes the login entry of `entry`.
    fn autostart_off(&self, layout: &Layout, entry: &Entry) -> Result<(), String>;
    /// `None` when runner `name` does not run, otherwise the job it runs, if any.
    async fn running(&self, name: &str) -> Result<Option<Option<String>>, String>;
    /// Stops runner `name` and returns once it no longer answers.
    async fn stop(&self, name: &str) -> Result<(), String>;
}

/// `runner add <name>`.
pub fn add_with(
    _layout: &Layout,
    _name: &str,
    _in_container: bool,
    _machine: &dyn Machine,
    _out: &mut dyn Write,
) -> Result<i32, String> {
    Err("not implemented".into())
}

/// `runner delete <name>`.
pub async fn delete_with(
    _layout: &Layout,
    _name: &str,
    _yes: bool,
    _machine: &dyn Machine,
    _console: &mut Console<'_>,
) -> Result<i32, String> {
    Err("not implemented".into())
}
