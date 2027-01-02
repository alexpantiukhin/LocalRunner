//! Hub role (spec 3.1, 13.3): the client side of one OS user. It takes CLI commands over
//! local IPC, turns profiles into orders, keeps them in the outbox until a broker accepts
//! them, chooses brokers by `hub-policy.toml`, copies job logs into the submitter's
//! directory and cancels the orders of dead submitters. It executes no job.

mod bus;
mod cli;
mod client;
mod decide;
mod deps;
mod duplicate;
mod elsewhere;
mod engine;
mod handles;
mod inbound;
mod ipc_server;
mod ledger;
mod limits;
mod logs;
pub use logs::not_found_hint;
mod metrics;
mod moves;
mod not_moved;
mod orders;
pub use orders::{
    checked_needs, order_needs, profile_needs, read_layers, NotDerived, ProfileNeeds, RunResources,
};
mod outbox;
pub mod policy;
mod rank;
pub mod reaper;
mod relay;
pub mod removed;
pub mod select;
mod speeds;
pub mod stage;
mod track;
mod turns;

pub use client::LOG_READ_BYTES;
pub use deps::{HubDeps, UpgradeLive};
pub use engine::{Hub, ReloadLogging, ReloadPolicy, LOCAL_BROKER};
pub use policy::{
    parse_hub_policy, removed_key_stages, BrokersPolicy, HubPolicy, HubPolicyError, HubRule,
    OnExpire, OutboxPolicy, Preference, ZoneQuery,
};
pub use rank::{BrokerCandidate, BrokerRanker, PolicyRanker};
pub use removed::{Replacement, REMOVED_BROKER_KEYS};
pub use speeds::{of_this_machine, parse_speeds, speed_milli, Measurement, Speeds, Unit};
pub use stage::{LoadMetric, LoadStage, Stage};
