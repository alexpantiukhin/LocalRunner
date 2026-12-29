//! Wire protocol 3.9: messages per channel, frames of at most 4 MiB, version negotiation and
//! reason codes. Depends on `lr-core` only; the role crates convert messages to their rows.

mod api;
mod auth;
mod caps;
mod card_rows;
mod common;
mod dashboard;
mod ending;
mod frame;
mod history_select;
mod hub;
mod ipc;
mod job;
mod load_report;
mod load_view;
mod reason;
mod runner;
mod seq;
mod stats_view;
mod version;

pub use api::*;
pub use auth::{AuthFromBroker, AuthToBroker};
pub use caps::{
    reports_names, serves_own_machine_only, RunnerEnvironment, WireCapabilities, WireLoad,
    WireSecret, WireServiceStatus,
};
pub use card_rows::{CardRow, CardTone};
pub use common::*;
pub use dashboard::*;
pub use ending::ending_words;
pub use frame::{
    decode, decode_for_peer, encode, encode_frame, parse_prefix, read_frame, receive, write_frame,
    DecodeError, FrameError, Message, PeerKind, Received, ADMIN_TYPES, FRAME_LIMIT, PREFIX_LEN,
};
pub use history_select::{is_moved, is_rejected, shown_runner, HistorySelect, SearchedRun};
pub use hub::*;
pub use ipc::*;
pub use job::*;
pub use load_report::*;
pub use load_view::*;
pub use reason::{ReasonCode, RejectReason};
pub use runner::{BrokerToRunner, DrainReason, RunnerToBroker};
pub use seq::{classify_seq, DedupKey, Direction, SeqCheck, SeqStream, Sequenced};
pub use stats_view::*;
pub use version::{
    negotiate, negotiate_between, Version, VersionRefused, HEARTBEAT_INTERVAL_S,
    MISSED_HEARTBEATS_OFFLINE, PROTOCOL_VERSION, STALE_AFTER_MISSED,
};
