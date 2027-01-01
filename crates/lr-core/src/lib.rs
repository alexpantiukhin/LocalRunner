//! Generic core model: jobs, profiles, requirements and runner capabilities.

pub mod admission;
mod command_rows;
mod condition;
mod condition_toml;
mod cpu_held;
pub mod dist;
pub mod error;
mod formula;
mod hub_layer;
pub mod identity;
mod key_order;
pub mod matching;
pub mod model;
pub mod policy;
pub mod predict;
pub mod profile;
mod profile_args;
mod profile_bind;
mod profile_parse;
pub mod program;
pub mod queue;
pub mod ranking;
pub mod requirements;
pub mod routing;
mod scaling;
pub mod scheduler;
pub mod source_github;
pub mod stage;
pub mod strategy;
mod time;
pub mod zone;

pub use admission::{
    same_host, Admission, ForeignLoadMode, LoadResource, MachineLoad, DEFAULT_MEM_HEADROOM_MB,
};
pub use command_rows::{command_rows, CommandRow};
pub use condition::{glob_match, Condition, NumAttr, NumTest, StrAttr, StrTest, Term};
pub use condition_toml::RawWhen;
pub use cpu_held::CpuHeld;
pub use dist::{Dist, Summary};
pub use error::ProfileError;
pub use formula::{Formula, FormulaError};
pub use hub_layer::{
    apply_layer, parse_layer_file, pick_layer, project_key, recorded_project, same_project, Amount,
    LayerError, LayerFile, ResourceLayer, SeenProject,
};
pub use identity::{
    identity_from_session, may_cancel, normalize_origin, project_name, validate_label,
    validate_note, GithubInfo, Identity, IdentityError, SenderFacts, Source,
};
pub use matching::{satisfies, Accept, Capabilities, Mismatch, MismatchReason, ServiceStatus};
pub use model::{JobId, JobState, StepState, Timestamp, Zone, MAX_FRAME_BYTES};
pub use policy::{
    GroupBy, Policy, PriorityOrigin, PriorityRule, Quota, Reserve, Rule, RulePolicy, RunnerRule,
    Strategy,
};
pub use predict::{earliest_start, pick_next, Plan, QueueState};
pub use profile::{
    dropped_zones, dropped_zones_warning, effective_zones, listed_platforms, resolve_for_platform,
    PlatformOverride, Profile, ProfileVariant, Program, StepSpec, VariantWhen, ZoneSteps,
};
pub use profile_args::{declared_list, ArgSpec};
pub use profile_bind::{arg_use, bind_args, bound_values, preview_args, ArgUse};
pub use profile_parse::{
    declared_arg_names, field_since, ignored_sections, parse_profile_file, parse_profiles,
    BrokenProfile, ProfileFile,
};
pub use program::{choose, Constraint, ProgramReq, Version};
pub use queue::{
    Assignment, ClientView, Declared, GroupUsage, Order, QueueEntry, Reservation, RunnerView,
    RunningJob, ServeLog, SLOT_PREFIX,
};
pub use ranking::Ranked;
pub use requirements::{cache_env_var, MachineRef, Requirements, VariantPrograms};
pub use routing::{check_runners, sort_by_preference, sort_by_stages, suitable, suitable_for};
pub use scaling::{speed_milli_of, speed_text, RanWith, Scaling, SPEED_ONE};
pub use scheduler::{Free, PoolLimits, Reject, Scheduler, Wait};
pub use source_github::identity_from_github;
pub use stage::{bucket_key, Leftover, Measure, Prefer, ResourceStage, RunnerStage, ZoneRanking};
pub use strategy::dispatch_order;
pub use time::{civil, rfc3339, Civil};
pub use zone::{network_of, zone_between, zone_of, Endpoint, NamedNetworks, Site};
