use crate::policy::HubPolicy;
use lr_abstractions::{
    Clock, CoreBench, Dialer, Files, HubStore, Listener, LogSink, Meter, ProcessInspector,
};
use std::sync::Arc;

/// Tells whether an `upgrade` of this installation runs now; the assembly passes a check of
/// `upgrade.lock`.
pub type UpgradeLive = Arc<dyn Fn() -> bool + Send + Sync>;

/// What the hub is built from; only `lr-cli` knows the implementations behind them.
pub struct HubDeps {
    /// Time source.
    pub clock: Arc<dyn Clock>,
    /// `hub.db` and the log copies.
    pub store: Arc<dyn HubStore>,
    /// Local IPC of the CLI.
    pub ipc: Arc<dyn Listener>,
    /// Connections to brokers: TLS to the joined ones, local IPC to the local one.
    pub dialer: Arc<dyn Dialer>,
    /// IPC address of the broker of this machine, listed as [`crate::LOCAL_BROKER`].
    pub local_broker: Option<String>,
    /// Liveness of submitter processes (reaper).
    pub inspector: Arc<dyn ProcessInspector>,
    /// Profile files of work trees and job handles.
    pub files: Arc<dyn Files>,
    /// Diagnostic events.
    pub log: Arc<dyn LogSink>,
    /// Metrics of spec 12.2.
    pub meter: Arc<dyn Meter>,
    /// Folder of the hub layer files, unless the policy names another one.
    pub profiles_dir: std::path::PathBuf,
    /// `hub-policy.toml`.
    pub policy: HubPolicy,
    /// Name of this hub in `hello`.
    pub name: String,
    /// Bytes of one log read held for a slow reader ([`crate::LOG_READ_BYTES`]).
    pub log_read_bytes: usize,
    /// Whether an upgrade runs, asked once when the hub starts: under one, every restored
    /// order becomes detached, because the restart ended the commands that waited on it.
    /// `None`: the orders stay tied to their senders.
    pub upgrade_live: Option<UpgradeLive>,
    /// Measures one core of this machine, once, before the hub serves: the speed 1 of every
    /// runner.
    pub bench: Arc<dyn CoreBench>,
    /// The file of the speeds set by hand, `broker:runner` = factor; it may be missing.
    pub speeds_file: std::path::PathBuf,
}
