//! Arguments of the grouped commands (spec 11.1).

use crate::profiles_view::{RowFilter, Span};
use clap::error::{ContextKind, ContextValue};
use clap::{Args, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Parses `--mem`: megabytes (`6144`) or a number with `m` or `g` (`512m`, `6g`, `g` = 1024 MB).
pub fn parse_mem_mb(text: &str) -> Result<u64, String> {
    let bad = || format!("`{text}` is not a memory size: give MB (6144) or a unit (6g, 512m)");
    let (digits, factor) = match text.as_bytes().last() {
        Some(b'g' | b'G') => (&text[..text.len() - 1], 1024),
        Some(b'm' | b'M') => (&text[..text.len() - 1], 1),
        _ => (text, 1),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let mb = digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(bad)?;
    if mb == 0 {
        return Err(bad());
    }
    Ok(mb)
}

/// Parses `--arg`: `name=value`, split at the first `=`; the name must not be empty.
/// A `--zones` value: zone names separated by commas, such as `local,shared`.
pub fn parse_zones(text: &str) -> Result<std::collections::BTreeSet<lr_core::Zone>, String> {
    lr_core::Zone::parse_list(text)
}

/// A `--max-zone` value: one zone name.
pub fn parse_zone(text: &str) -> Result<lr_core::Zone, String> {
    text.trim().parse()
}

pub fn parse_arg(text: &str) -> Result<(String, String), String> {
    match text.split_once('=') {
        Some((name, value)) if !name.is_empty() => Ok((name.to_string(), value.to_string())),
        _ => Err(format!("`{text}` is not NAME=VALUE")),
    }
}

/// `policy ...`.
#[derive(Subcommand, Debug)]
pub enum PolicyAction {
    /// Check `policy.toml` without applying it.
    Check {
        /// The file; `policy.toml` of the configuration directory when omitted.
        file: Option<PathBuf>,
    },
    /// Check and apply `policy.toml` (local channel only).
    Reload,
    /// Allow a secret for a client label in `[[secrets.allow]]`, then reload the broker.
    AllowSecret {
        /// The secret name.
        name: String,
        /// The client label (the label of its `[[local_user]]` or client key).
        #[arg(long, allow_hyphen_values = true)]
        label: String,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Take a secret from a client label in `[[secrets.allow]]`.
    RemoveSecret {
        /// The secret name.
        name: String,
        /// The client label.
        #[arg(long, allow_hyphen_values = true)]
        label: String,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Allow a service for a client label in `[[services.allow]]`.
    AllowService {
        /// The service name.
        name: String,
        /// The client label.
        #[arg(long, allow_hyphen_values = true)]
        label: String,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Take a service from a client label in `[[services.allow]]`.
    RemoveService {
        /// The service name.
        name: String,
        /// The client label.
        #[arg(long, allow_hyphen_values = true)]
        label: String,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Allow an OS user on the local channel with a `[[local_user]]` entry.
    AddLocalUser {
        /// The OS account name.
        #[arg(value_name = "OS_USER")]
        name: String,
        /// The client label of that user; empty when omitted.
        #[arg(long, allow_hyphen_values = true)]
        label: Option<String>,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Remove the `[[local_user]]` entry of an OS user.
    RemoveLocalUser {
        /// The OS account name.
        #[arg(value_name = "OS_USER")]
        name: String,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Add a `[[shared]]` block: client labels and runner names that reach one shared disk.
    AddShared {
        /// The members (at least two different names).
        #[arg(required = true, value_name = "MEMBER")]
        members: Vec<String>,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Remove the `[[shared]]` block with exactly these members, in any order.
    RemoveShared {
        /// The members.
        #[arg(required = true, value_name = "MEMBER")]
        members: Vec<String>,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Let a runner of another machine work with this broker (`[[remote_runner]]`): a broker
    /// refuses such runners by default, and that machine should have a broker of its own. Also for
    /// a runner of this machine whose address the broker does not recognise.
    AllowRemoteRunner {
        /// The runner name.
        #[arg(value_name = "RUNNER")]
        name: String,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Take back `allow-remote-runner`: the runner is refused at its next connection, its
    /// registration stays.
    RemoveRemoteRunner {
        /// The runner name.
        #[arg(value_name = "RUNNER")]
        name: String,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Append a `[[brokers.rule]]` to `hub-policy.toml` and reload the hub: what the orders
    /// matching `--when` choose differently from `[brokers]`; the first matching rule wins. A
    /// rule sets `--order`, `--stages` or both; its stages replace the whole list of `[brokers]`.
    /// The defaults are set with `config set hub brokers.order` and `add-broker-stage`.
    AddBrokerRule {
        /// Name of the rule.
        name: String,
        /// The condition as a TOML inline table, such as `{ project = "x" }`; it names no
        /// attribute a broker supplies.
        #[arg(long)]
        when: String,
        /// Broker names, the most preferred first.
        #[arg(long, value_delimiter = ',', value_name = "BROKER")]
        order: Vec<String>,
        /// The stages as a TOML list, such as `[{ by = 'load', metric = 'jobs' }]`; `[]`: only
        /// the order.
        #[arg(long, value_name = "TOML")]
        stages: Option<String>,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Add a `[[brokers.stage]]` to `hub-policy.toml` and reload the hub. The stages compare the
    /// brokers that can take an order one after another: brokers equal on a stage go to the next
    /// one, after the last one `brokers.order` decides. A broker that can start the order now
    /// always goes before one where it would wait. While the file has no stages the list starts
    /// as the default one (zones local, lan, remote), which an added zone stage replaces.
    AddBrokerStage {
        #[command(flatten)]
        fields: StageArgs,
        /// Its place in the list, from 1; last when omitted.
        #[arg(long, value_name = "N")]
        at: Option<usize>,
        #[command(flatten)]
        rule: RuleArgs,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Set the given keys of a stage and keep the others; with `--by` the whole stage is
    /// replaced by the given keys.
    ChangeBrokerStage {
        /// The place of the stage, from 1.
        number: usize,
        #[command(flatten)]
        fields: StageArgs,
        #[command(flatten)]
        rule: RuleArgs,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Move a stage to another place in the list.
    MoveBrokerStage {
        /// The place of the stage, from 1.
        from: usize,
        /// Its new place.
        to: usize,
        #[command(flatten)]
        rule: RuleArgs,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Remove a stage. Without stages only `brokers.order` decides; `config unset hub
    /// brokers.stage` returns to the default.
    RemoveBrokerStage {
        /// The place of the stage, from 1.
        number: usize,
        #[command(flatten)]
        rule: RuleArgs,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Replace whole lists of stages in one change. It also takes away the removed keys
    /// `strategy`, `balance_metric`, `balance_window` and `broker_zone_order` at the same places,
    /// so it moves an old file to the stages: the error about the removed keys prints the command.
    SetBrokerStages {
        /// The stages of `[brokers]` as a TOML list, such as
        /// `[{ by = 'zone', order = ['remote+lan', 'local'] }]`; `[]`: only the order.
        #[arg(value_name = "TOML", required_unless_present_any = ["rules", "numbered"])]
        stages: Option<String>,
        /// The stages of the `[[brokers.rule]]` of this name; repeatable.
        #[arg(long = "rule", num_args = 2, value_names = ["NAME", "TOML"])]
        rules: Vec<String>,
        /// The stages of the `[[brokers.rule]]` at this place in the file, from 1; repeatable.
        #[arg(long = "rule-number", num_args = 2, value_names = ["N", "TOML"])]
        numbered: Vec<String>,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Remove the `[[brokers.rule]]` of this name from `hub-policy.toml`.
    RemoveBrokerRule {
        /// Name of the rule.
        name: String,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Append a `[[routing.rule]]` to `policy.toml`: the runner order of the orders matching
    /// `--when`; the first matching rule wins. The default order is set with
    /// `config set broker routing.runner_order`.
    AddRunnerRule {
        /// Name of the rule.
        name: String,
        /// The condition as a TOML inline table, such as `{ project = "x" }`.
        #[arg(long)]
        when: String,
        /// Runner names as `runners` prints them, the most preferred first.
        #[arg(long, required = true, value_delimiter = ',', value_name = "RUNNER")]
        runners: Vec<String>,
        #[command(flatten)]
        flags: RecordFlags,
    },
    /// Remove the `[[routing.rule]]` of this name from `policy.toml`.
    RemoveRunnerRule {
        /// Name of the rule.
        name: String,
        #[command(flatten)]
        flags: RecordFlags,
    },
}

/// The rule whose stages a command changes; none: the stages of `[brokers]`.
#[derive(Args, Debug, Clone)]
pub struct RuleArgs {
    /// Work on the stages of the `[[brokers.rule]]` of this name; without stages of its own it
    /// starts with a copy of the list of `[brokers]`.
    #[arg(long, value_name = "NAME", conflicts_with = "rule_number")]
    pub rule: Option<String>,
    /// The same for the `[[brokers.rule]]` at this place in the file, from 1.
    #[arg(long, value_name = "N")]
    pub rule_number: Option<usize>,
}

impl From<RuleArgs> for Option<crate::config_edit::RuleRef> {
    fn from(a: RuleArgs) -> Self {
        use crate::config_edit::RuleRef;
        let number = a.rule_number.map(RuleRef::Number);
        a.rule.map(RuleRef::Name).or(number)
    }
}

/// The keys of one stage. A key that does not apply to `--by` is refused.
#[derive(Args, Debug, Clone)]
#[group(id = "stage", required = true, multiple = true)]
pub struct StageArgs {
    /// What the stage compares: `zone`, `resources` or `load`.
    #[arg(long)]
    pub by: Option<String>,
    /// zone: the zones, the most preferred first; `remote+lan,local` puts two on one step.
    #[arg(long, value_delimiter = ',', value_name = "ZONE")]
    pub order: Vec<String>,
    /// resources: `smallest` or `largest` leftover after the order.
    #[arg(long)]
    pub prefer: Option<String>,
    /// resources: `memory` (MB), `cpu` (cores), `fill` (percent) or `runners` (how many suit).
    #[arg(long)]
    pub measure: Option<String>,
    /// load, the lowest first: `jobs` in work now, or `busy` time, `runs` or `fill` over the window.
    #[arg(long)]
    pub metric: Option<String>,
    /// load: the period the metric covers, such as 30m, 6h or 7d (24h when omitted).
    #[arg(long)]
    pub window: Option<String>,
    /// Values in one bucket of this size are equal: a number in the unit of the figure, a period
    /// such as 10m for `busy`.
    #[arg(long)]
    pub step: Option<String>,
}

impl From<StageArgs> for crate::config_edit::StageFields {
    fn from(a: StageArgs) -> Self {
        crate::config_edit::StageFields {
            by: a.by,
            order: a.order,
            prefer: a.prefer,
            measure: a.measure,
            metric: a.metric,
            window: a.window,
            step: a.step,
        }
    }
}

/// The flags of every `policy` command that changes a record.
#[derive(Args, Debug, Clone, Copy)]
pub struct RecordFlags {
    /// Show the change and write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Restart the broker when the list applies only at its next start (connections drop).
    #[arg(long)]
    pub restart: bool,
}

/// Parses the target of `config`: `broker`, `hub`, `runner:<name>`, `runner-template` or `logging`.
pub fn parse_target(text: &str) -> Result<crate::config_edit::Target, String> {
    text.parse()
}

/// `config ...`.
#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// Set one key in the file the role reads, show the diff, write it with a backup and reload
    /// the role.
    Set {
        /// `broker`, `hub`, `runner:<name>`, `runner-template` or `logging`.
        #[arg(value_parser = parse_target)]
        target: crate::config_edit::Target,
        /// The dotted key, such as `queue.strategy`.
        key: String,
        /// The value as TOML (`5`, `true`, `["a", "b"]`); other text is a string.
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// Store the value as a string.
        #[arg(long)]
        string: bool,
        /// Show the change and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Restart the role when the key applies only at its next start (connections drop).
        #[arg(long)]
        restart: bool,
    },
    /// Remove one key from the file the role reads; the role uses its default.
    Unset {
        /// `broker`, `hub`, `runner:<name>`, `runner-template` or `logging`.
        #[arg(value_parser = parse_target)]
        target: crate::config_edit::Target,
        /// The dotted key.
        key: String,
        /// Show the change and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Restart the role when the key applies only at its next start (connections drop).
        #[arg(long)]
        restart: bool,
    },
    /// Print the value of one key.
    Get {
        /// `broker`, `hub`, `runner:<name>`, `runner-template` or `logging`.
        #[arg(value_parser = parse_target)]
        target: crate::config_edit::Target,
        /// The dotted key.
        key: String,
    },
    /// Print the path and the text of the file the role reads.
    Show {
        /// `broker`, `hub`, `runner:<name>`, `runner-template` or `logging`.
        #[arg(value_parser = parse_target)]
        target: crate::config_edit::Target,
    },
}

/// `secret ...`.
#[derive(Subcommand, Debug)]
pub enum SecretAction {
    /// Store a secret of a runner: the value is read from standard input or a file (never from
    /// the command line) into a private file, and `secret.NAME.from` points at it.
    Set {
        /// The runner whose `runner.toml` gets the secret.
        runner: String,
        /// The secret name (letters, digits, `-` and `_`).
        name: String,
        /// Read the value from this file instead of standard input.
        #[arg(long)]
        value_file: Option<PathBuf>,
        /// Show the change and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Restart the runner when the change applies only at its next start.
        #[arg(long)]
        restart: bool,
    },
    /// List the secrets that a runner reports (all runners without a name, of every broker) with
    /// their source kind and whether they give a value now; values are never printed. A runner
    /// that does not answer is shown as not responding.
    List {
        /// The runner; every runner the hub sees when omitted.
        runner: Option<String>,
        /// Show only the runners of this broker; an unknown broker is an error. The broker is
        /// printed in the row when runners of several brokers share a name.
        #[arg(long)]
        broker: Option<String>,
    },
    /// Remove a secret from a runner and delete the value file `secret set` made for it.
    Remove {
        /// The runner.
        runner: String,
        /// The secret name.
        name: String,
        /// Show the change and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Restart the runner when the change applies only at its next start.
        #[arg(long)]
        restart: bool,
    },
}

/// `logging ...`.
#[derive(Subcommand, Debug)]
pub enum LoggingAction {
    /// Reread `logging.toml` in every running role (broker, hub, runners).
    Reload,
}

/// `hub ...`.
#[derive(Subcommand, Debug)]
pub enum HubAction {
    /// Run the hub in the foreground.
    Run {
        /// Started by the OS at logon: hide or create the console.
        #[arg(long, hide = true)]
        background: bool,
    },
    /// Join a broker as a client with a one-time code.
    Join {
        /// `host:port` printed by `broker add`.
        address: String,
        /// The one-time code; better `--code-file`, `LOCALRUNNER_JOIN_CODE` or standard input,
        /// since other local users see the command line.
        code: Option<String>,
        /// File with the code; `-` reads it from standard input.
        #[arg(long)]
        code_file: Option<PathBuf>,
        /// Name of the broker in this hub's list and `hub-policy.toml` (default: the address).
        #[arg(long)]
        name: Option<String>,
    },
}

/// `broker ...`.
#[derive(Subcommand, Debug)]
pub enum BrokerAction {
    /// Run the broker in the foreground.
    Run {
        /// Started by the OS at logon: hide or create the console.
        #[arg(long, hide = true)]
        background: bool,
        /// Run under the OS service manager (`broker install-service` sets it).
        #[arg(long, hide = true)]
        service: bool,
    },
    /// Install the broker as an OS service under its own unprivileged account (administrator).
    InstallService {
        /// Print what would be done and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Install and enable the service but do not start it now; `broker start-service`
        /// starts it.
        #[arg(long)]
        no_start: bool,
    },
    /// Start the installed broker service (administrator).
    StartService {
        /// Print what would be done and change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Replace the broker service's own copy of the binary with this one and restart the
    /// service (administrator).
    UpdateService {
        /// Print what would be done and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Refuse to touch the service after this time (`upgrade` sets it for its elevated
        /// step).
        #[arg(
            long,
            hide = true,
            require_equals = true,
            requires = "window",
            value_name = "UNIX_MS"
        )]
        not_after: Option<u64>,
        /// The directory in which `upgrade` and its elevated step agree whether the update has
        /// begun.
        #[arg(
            long,
            hide = true,
            require_equals = true,
            requires = "not_after",
            value_name = "DIR"
        )]
        window: Option<PathBuf>,
    },
    /// Print a join code.
    Add {
        /// Client name.
        #[arg(long)]
        name: Option<String>,
        /// Client label.
        #[arg(long)]
        label: Option<String>,
        /// A code for N runners.
        #[arg(long)]
        runners: Option<u32>,
        /// Address to print.
        #[arg(long)]
        address: Option<String>,
        /// Write the code to this new file instead of printing it: the joining user reads it
        /// with `runner join --code-file`.
        #[arg(long)]
        code_file: Option<PathBuf>,
    },
}

/// `runner ...`.
#[derive(Subcommand, Debug)]
pub enum RunnerAction {
    /// How fast one core of each runner is compared with this machine, for the formulas of hub
    /// values: measure it, set it by hand or remove the value set by hand.
    #[command(group(clap::ArgGroup::new("speed").required(true).args(["value", "clear", "measure"])))]
    Speed {
        /// The runner, as `broker:runner`.
        #[arg(required_unless_present = "measure", conflicts_with = "measure")]
        runner: Option<String>,
        /// The speed, from 0.01 to 100: 0.5 is half as fast as a core of this machine. It
        /// replaces the measured one.
        value: Option<f64>,
        /// Remove the value set by hand, so the measured one is used.
        #[arg(long)]
        clear: bool,
        /// Queue a measurement of every runner of every broker and of this machine, ahead of the
        /// waiting orders, and return without waiting for it.
        #[arg(long)]
        measure: bool,
    },
    /// Run runners in the foreground.
    Run {
        /// Runner name.
        #[arg(long)]
        name: Option<String>,
        /// Number of runners `name-1` … `name-N`.
        #[arg(long, default_value_t = 1)]
        count: u32,
        /// `runner.toml` to use.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Started by the OS at logon: hide or create the console.
        #[arg(long, hide = true)]
        background: bool,
        /// Run under the OS service manager (`autostart on runner <name> --service` sets it).
        #[arg(long, hide = true, requires = "name")]
        service: bool,
        /// The OS user the installation belongs to, when the service account is another one.
        #[arg(long, hide = true, requires = "service")]
        owner: Option<String>,
        /// Directory where the jobs of this runner work (`workspace/`, `cache/`, `tmp/`,
        /// `services/`); the key, the database and the logs stay in the state directory. Use it
        /// when the jobs' account cannot reach the state directory's parents. Needs one runner.
        #[arg(long)]
        job_root: Option<PathBuf>,
    },
    /// Join a broker's pool with a one-time code: one key, directory and record per runner.
    Join {
        /// `host:port` printed by `broker add`.
        address: String,
        /// The one-time code; better `--code-file`, `LOCALRUNNER_JOIN_CODE` or standard input,
        /// since other local users see the command line.
        code: Option<String>,
        /// File with the code; `-` reads it from standard input.
        #[arg(long)]
        code_file: Option<PathBuf>,
        /// Runner name.
        #[arg(long)]
        name: Option<String>,
        /// Number of runners `name-1` … `name-N`.
        #[arg(long, default_value_t = 1)]
        count: u32,
        /// `runner.toml` template to use.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Platforms, replacing those of `runner.toml`.
        #[arg(long, value_delimiter = ',')]
        platforms: Vec<String>,
        /// Tags, replacing those of `runner.toml`.
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
    },
    /// Show the `runner.toml` a runner reads (the file it was started with, its own copy or the
    /// template), or with `--diff` how it differs from the template.
    Config {
        /// Runner name.
        name: String,
        /// Compare the own copy with the template.
        #[arg(long)]
        diff: bool,
    },
    /// The outbox of a runner: what it still has to deliver to the broker.
    Outbox {
        /// What to do with it.
        #[command(subcommand)]
        action: OutboxAction,
    },
    /// The named caches of a runner.
    Cache {
        /// What to do with them.
        #[command(subcommand)]
        action: CacheAction,
    },
    /// Start the OS services of runners again (administrator rights); `upgrade` runs it.
    #[command(hide = true)]
    RestartService {
        /// Runner names.
        #[arg(required = true)]
        names: Vec<String>,
    },
    /// Add a local runner that `up`, `down` and `autostart` know; on an installation without
    /// a runner the default one is added too.
    Add {
        /// Runner name.
        name: String,
    },
    /// Stop a local runner and delete it: its autostart and its directory (asks for
    /// confirmation). `runner remove` revokes its key on the broker.
    Delete {
        /// Runner name.
        name: String,
        /// Confirm without asking.
        #[arg(long)]
        yes: bool,
    },
    /// Runners of the pool (on the broker).
    List,
    /// Remove a runner and revoke its key (on the broker; asks for confirmation).
    Remove {
        /// Runner name.
        name: String,
        /// Confirm without asking.
        #[arg(long)]
        yes: bool,
    },
}

/// `runner cache ...`.
#[derive(Subcommand, Debug)]
pub enum CacheAction {
    /// Remove the named caches that no running job uses, to free the disk of a runner; without
    /// `--older-than` all of them.
    Clean {
        /// Runner name; default: the only runner of this installation.
        name: Option<String>,
        /// Only the caches unused for more than this many days.
        #[arg(long, value_name = "DAYS")]
        older_than: Option<u64>,
        /// Show what would be removed, remove nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

/// `runner outbox ...`.
#[derive(Subcommand, Debug)]
pub enum OutboxAction {
    /// Close the pending outbox entries of a job the broker has cancelled or lost; refused
    /// while the runner still runs the job.
    Drop {
        /// Runner name; default: the only runner of this installation.
        #[arg(long)]
        runner: Option<String>,
        /// The job whose entries are closed.
        job: String,
    },
}

fn parse_whole(text: &str) -> Result<u64, String> {
    text.parse()
        .map_err(|_| format!("`{text}` is not a number"))
}

fn parse_size_span(text: &str) -> Result<Span, String> {
    Span::parse(text, parse_mem_mb)
}

fn parse_span(text: &str) -> Result<Span, String> {
    Span::parse(text, parse_whole)
}

/// The filters of `profile list`: the columns of its table. They work together.
#[derive(Args, Debug, Clone, Default)]
pub struct ProfileFilter {
    /// Only the profiles with this text in the name.
    #[arg(long, value_name = "TEXT")]
    profile: Option<String>,
    /// Only the profiles with this memory: a size (`4096`, `4g`), a range (`1g..4g`, `1g..`,
    /// `..4g`) or `-` for the ones that set none.
    #[arg(long, value_name = "SIZES", value_parser = parse_size_span, allow_hyphen_values = true)]
    mem: Option<Span>,
    /// Only the profiles with this number of cores: `2`, `2..4`, `2..`, `..4` or `-`.
    #[arg(long, value_name = "CORES", value_parser = parse_span, allow_hyphen_values = true)]
    cpu: Option<Span>,
    /// Only the profiles with this timeout in seconds: `600`, `60..600`, `60..`, `..600` or `-`.
    #[arg(long, value_name = "SECONDS", value_parser = parse_span, allow_hyphen_values = true)]
    timeout: Option<Span>,
    /// Only the profiles with this disk space, as `--mem`.
    #[arg(long, value_name = "SIZES", value_parser = parse_size_span, allow_hyphen_values = true)]
    disk: Option<Span>,
    /// Only the profiles that may run in this zone.
    #[arg(long, value_name = "ZONE", value_parser = parse_zone)]
    zone: Option<lr_core::Zone>,
    /// Only the profiles with this text in a tag.
    #[arg(long, value_name = "TEXT")]
    tag: Option<String>,
}

impl ProfileFilter {
    /// The filter of the rows.
    pub fn rows(self) -> RowFilter {
        RowFilter {
            name: self.profile,
            mem_mb: self.mem,
            cpu: self.cpu,
            timeout_s: self.timeout,
            disk_mb: self.disk,
            zone: self.zone,
            tag: self.tag,
        }
    }
}

/// `profile ...`.
#[derive(Subcommand, Debug)]
pub enum ProfileAction {
    /// Check the profiles file of this project: print a summary of each profile, warn about
    /// ignored top-level sections, judge each profile against every runner of every broker the
    /// hub knows (fits or does not fit, and why; no order is created), then check the secrets:
    /// whether the policy lets the client request them, whether a runner of this machine has a
    /// source for each, and the variable each one becomes in the job. Without a running hub only
    /// the variants are checked, against the runners of this installation. A profile that leaves
    /// `--timeout`, `--mem` or `--cpu` to the run is judged only when they are given.
    Check {
        /// Profile name; without one, every profile.
        profile: Option<String>,
        /// The client label the policy compares with: the `label` of the `[[local_user]]`
        /// entry, not the `--as` of a run. Default: the entry of this OS user.
        #[arg(long)]
        label: Option<String>,
        /// The profiles file to check. Default: `.localrunner/profiles.toml`.
        #[arg(long)]
        file: Option<PathBuf>,
        /// One of the platforms the profile lists (an unlisted value is refused), as
        /// `submit --platform` takes it; for a profile that lists none, the platform label of a
        /// runner.
        #[arg(long)]
        platform: Option<String>,
        /// A profile argument, `name=value`, as `submit --arg` takes it; repeat the flag for
        /// several values. Without a profile name each profile gets the arguments it declares;
        /// an argument no profile declares is an error.
        #[arg(long = "arg", value_name = "NAME=VALUE", value_parser = parse_arg)]
        args: Vec<(String, String)>,
        /// Zones a runner may be in, as `submit --zones` takes them: local, shared, lan, remote.
        #[arg(long, value_name = "ZONES", value_parser = parse_zones, conflicts_with = "max_zone")]
        zones: Option<std::collections::BTreeSet<lr_core::Zone>>,
        /// Shorthand for `--zones` from local up to this zone.
        #[arg(long = "max-zone", value_name = "ZONE", value_parser = parse_zone)]
        max_zone: Option<lr_core::Zone>,
        /// The timeout of the run in seconds, as `submit --timeout` takes it: it sets the timeout
        /// of a profile that has none and only lowers one that has it.
        #[arg(long)]
        timeout: Option<u64>,
        /// Memory for the run instead of the profile value, as `submit --mem` takes it: MB
        /// (`6144`) or with a unit (`6g`, `512m`).
        #[arg(long, value_name = "SIZE", value_parser = parse_mem_mb)]
        mem: Option<u64>,
        /// CPU cores for the run instead of the profile value, as `submit --cpu` takes them.
        #[arg(long, value_name = "CORES", value_parser = clap::value_parser!(u32).range(1..))]
        cpu: Option<u32>,
        /// Print one JSON document instead of text.
        #[arg(long)]
        json: bool,
        /// Print the full report of every profile: its summary with the expanded commands, the
        /// verdict of every runner and the whole secrets report; without it only one profile
        /// named on the command line gets it, and a file of many profiles takes a line each.
        #[arg(long)]
        verbose: bool,
        /// Exit with 1 on a warning too, not only on an error: a secret that no runner provides,
        /// a variant without a runner, a run that does not fit its limits.
        #[arg(long)]
        strict: bool,
        /// The project whose hub values apply: its name (`owner/repo`), its folder, or the folder name of a project without `origin`. Default:
        /// the project of the current directory.
        #[arg(long)]
        project: Option<String>,
        /// Check the profiles as the repository has them, without the values of the hub.
        #[arg(long)]
        repo_only: bool,
    },
    /// The profiles of the project as a table, with the values the hub sets over them.
    List {
        /// The project whose hub values apply: its name (`owner/repo`), its folder, or the folder name of a project without `origin`.
        #[arg(long)]
        project: Option<String>,
        /// Show the repository values only.
        #[arg(long)]
        repo_only: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        filter: ProfileFilter,
    },
    /// Set values of one profile on this hub, over the repository file; at least one value.
    Set {
        /// The profile.
        profile: String,
        /// Memory: MB (`6144`) or with a unit (`6g`, `512m`).
        #[arg(long, value_name = "SIZE", value_parser = parse_mem_mb)]
        mem: Option<u64>,
        /// CPU cores: a number, or a formula of `speed` such as `2 / speed`.
        #[arg(long, value_name = "CORES", allow_hyphen_values = true)]
        cpu: Option<String>,
        /// Job timeout in seconds: a number, or a formula of `speed` such as
        /// `200 + 400 / speed`; `speed` is 1 for a core as fast as one of this machine.
        #[arg(long, value_name = "SECONDS", allow_hyphen_values = true)]
        timeout: Option<String>,
        /// Disk: MB or with a unit.
        #[arg(long, value_name = "SIZE", value_parser = parse_mem_mb)]
        disk: Option<u64>,
        /// The project: its name (`owner/repo`), its folder, or the folder name of a project without `origin`. Default: the current one.
        #[arg(long)]
        project: Option<String>,
    },
    /// Return values of one profile to the repository ones.
    Unset {
        /// The profile.
        profile: String,
        /// The values to drop: timeout_s, mem_mb, cpu, disk_mb; without one, all of them.
        #[arg(value_parser = ["timeout_s", "mem_mb", "cpu", "disk_mb"])]
        keys: Vec<String>,
        /// The project: its name (`owner/repo`), its folder, or the folder name of a project without `origin`. Default: the current one.
        #[arg(long)]
        project: Option<String>,
    },
    /// Remove a project from the list of the hub (the Profiles tab of the dashboard) after a
    /// confirmation that names it, together with the values the hub sets for it. The files of
    /// the project are not touched; it is listed again when the hub is next called from it.
    Forget {
        /// The project: its name (`owner/repo`), its folder, or the folder name of a project without `origin`.
        #[arg(long)]
        project: String,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
    /// Show what one profile takes: its arguments with whether each is required, its default,
    /// what it accepts (`one_of` or `pattern`) and whether it may repeat. A script reads this
    /// before `submit --arg`; `--json` has the same as a list of objects.
    Show {
        /// The profile.
        profile: String,
        /// The profiles file. Default: `.localrunner/profiles.toml`.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
        /// Print the resources of the profile with the source of each: `repo` or `hub`.
        #[arg(long)]
        origin: bool,
        /// The project whose hub values apply: its name (`owner/repo`), its folder, or the folder name of a project without `origin`.
        #[arg(long)]
        project: Option<String>,
        /// Without the values of the hub.
        #[arg(long)]
        repo_only: bool,
    },
}

/// `client ...`.
#[derive(Subcommand, Debug)]
pub enum ClientAction {
    /// Clients of the broker.
    List,
    /// Remove a client and revoke its key (asks for confirmation).
    Remove {
        /// Client name.
        name: String,
        /// Confirm without asking.
        #[arg(long)]
        yes: bool,
    },
}

/// `slot ...`: the job hooks of an unmanaged runner.
#[derive(Subcommand, Debug)]
pub enum SlotAction {
    /// Wait until the broker grants the slot of unmanaged runner NAME: the whole pool, held until
    /// `slot release` or the TTL of the registration. Exits 0 when the slot is granted and also
    /// when the broker cannot be reached or denies it (the job then starts at once, the reason is
    /// in the log); exits 1 only when `--max-wait` runs out.
    Acquire {
        /// Name the runner is registered with (`unmanaged add`).
        name: String,
        /// Give up after this long (`90s`, `15m`, `2h`) and exit 1; without it the hook waits as
        /// long as the job lets it (the hooks `unmanaged add` writes always carry one).
        #[arg(long, value_name = "TIME", value_parser = super::upgrade_cmd::parse_duration)]
        max_wait: Option<std::time::Duration>,
        /// The file the reason of a failure is appended to.
        #[arg(long, value_name = "FILE")]
        log: PathBuf,
    },
    /// Give the slot of unmanaged runner NAME back, or stop waiting for it; always exits 0, a
    /// failure is written to the log.
    Release {
        /// Name the runner is registered with.
        name: String,
        /// The file the reason of a failure is appended to.
        #[arg(long, value_name = "FILE")]
        log: PathBuf,
    },
}

/// The kind of an unmanaged runner.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnmanagedKindArg {
    /// A GitHub Actions self-hosted runner.
    Actions,
}

/// `unmanaged ...`: runners the broker does not start.
#[derive(Subcommand, Debug)]
pub enum UnmanagedAction {
    /// Register a GitHub Actions runner NAME and write its job hooks and the two `.env` lines
    /// under `--dir`. The runner is not restarted: restart it so it reads `.env`.
    Add {
        /// Name of the runner; the hooks call `slot acquire` and `slot release` with it.
        name: String,
        /// Kind of the runner.
        #[arg(long, value_enum, default_value = "actions")]
        kind: UnmanagedKindArg,
        /// The directory of the Actions runner (where its `.env` lives); required for `actions`.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// How long a held slot lives without `slot release`: `90s`, `15m` or `2h`.
        #[arg(long, value_name = "TIME", default_value = "6h", value_parser = super::upgrade_cmd::parse_duration)]
        ttl: std::time::Duration,
        /// Write `--max-wait` into the `job-started` hook: it gives up after this long (`90s`,
        /// `15m`, `2h`) and fails the job; default 1h. The wait counts against the
        /// `timeout-minutes` of the job: set that with a margin above it.
        #[arg(long, value_name = "TIME", value_parser = super::upgrade_cmd::parse_duration)]
        max_wait: Option<std::time::Duration>,
        /// Client label the slots of this runner are planned with, so a `[[rule]]` with `when = { client_label = "LABEL" }` can give them a priority apart from the orders of the OS user that runs the hooks; without it the slots carry the label of that user.
        #[arg(long, value_name = "LABEL")]
        label: Option<String>,
        /// Let the helper freeze the idle runner while another one holds the slot of the pool, so it takes no job it could not start: the default for a new registration; undoes `--no-freeze`.
        #[arg(long, conflicts_with = "no_freeze")]
        freeze: bool,
        /// Never freeze this runner: it may take a job from GitHub while the pool is held, and the job then waits in its hook. Kept by a later `add` until `--freeze`.
        #[arg(long)]
        no_freeze: bool,
    },
    /// The helper of this OS user that freezes idle unmanaged runners while another one holds the
    /// slot of the pool. `unmanaged add` and `upgrade` set it up, `unmanaged remove` of the last
    /// runner removes it.
    Helper {
        /// What to do.
        #[command(subcommand)]
        action: HelperAction,
    },
    /// Set or clear the client label the slots of runner NAME are planned with. Without LABEL the
    /// label is cleared and the slots carry the label of the OS user that runs the hooks again.
    Label {
        /// Name the runner was registered with.
        name: String,
        /// The new client label.
        label: Option<String>,
    },
    /// Print the registrations in the `broker.db` of the state directory as JSON, read without
    /// changing it; `upgrade` runs it as the account of the broker service.
    #[command(hide = true)]
    Registrations,
    /// Unregister runner NAME, give its slot back and delete the hook files and `.env` lines
    /// `unmanaged add` wrote.
    Remove {
        /// Name the runner was registered with.
        name: String,
    },
}

/// `unmanaged helper ...`.
#[derive(Subcommand, Debug)]
pub enum HelperAction {
    /// Set the helper up: start it now and with every login of this OS user. Run it as the OS user
    /// the runners run under. A runner left frozen by an earlier helper runs again.
    On {
        /// macOS, as root (`sudo`): run the helper of the OS user NAME as a system LaunchDaemon, for a user without a GUI session.
        #[arg(long, value_name = "NAME")]
        user: Option<String>,
    },
    /// Stop the helper, let every frozen runner run and remove its autostart entry. The next
    /// `unmanaged add` or `upgrade` sets it up again; to leave one runner alone for good register it
    /// with `--no-freeze`.
    Off {
        /// macOS, as root (`sudo`): remove the LaunchDaemon that runs the helper of the OS user NAME.
        #[arg(long, value_name = "NAME")]
        user: Option<String>,
    },
    /// Run the helper in this process; its autostart entry starts it.
    #[command(hide = true)]
    Run {
        /// Started by the OS at login.
        #[arg(long, hide = true)]
        background: bool,
    },
}

/// A role for `init`, `install` and `autostart`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleArg {
    /// The hub.
    Hub,
    /// The broker.
    Broker,
    /// Runners.
    Runner,
    /// All three.
    All,
}

/// `on` or `off`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// Enable.
    On,
    /// Disable.
    Off,
    /// Show what starts with the OS and how; changes nothing.
    Status,
}

/// `upgrade [--dir] [--yes] [--allow-elevated] [--dry-run]`.
#[derive(clap::Args, Debug, Clone)]
pub struct UpgradeArgs {
    /// Directory the binary was installed to (default: the one the runner OS services of this
    /// state directory start, else the user's program directory).
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Confirm without asking; with running jobs it waits for them.
    #[arg(long)]
    pub yes: bool,
    /// With running jobs: cancel them instead of waiting for them to finish.
    #[arg(long)]
    pub cancel: bool,
    /// Allow upgrading as root or administrator.
    #[arg(long)]
    pub allow_elevated: bool,
    /// Print what would be done and change nothing; the release is still downloaded and
    /// verified, which can take minutes.
    #[arg(long)]
    pub dry_run: bool,
    /// With running jobs: stop waiting for them after this long (`90s`, `15m`, `2h`); nothing is
    /// replaced then.
    #[arg(long, value_parser = crate::commands::upgrade_cmd::parse_duration)]
    pub wait_timeout: Option<std::time::Duration>,
    /// The release to install, `X.Y.Z` (default: the latest release that is not a pre-release);
    /// only when run from the installed binary.
    #[arg(long = "version", value_name = "X.Y.Z")]
    pub version: Option<String>,
    /// Install from local files: the archive (or a folder holding it) with `SHA256SUMS` and
    /// `SHA256SUMS.sig` next to it; nothing is downloaded.
    #[arg(long, value_name = "ARCHIVE")]
    pub offline: Option<PathBuf>,
    /// A compose file of Docker runners (repeatable): its `localrunner` image tag is set to the
    /// new version and the services with no running job are recreated.
    #[arg(long, value_name = "FILE")]
    pub compose: Vec<PathBuf>,
    /// Which outdated plugin copies to update without asking: `all`, `none`, or a list of
    /// `user`, `project`, `claude`, `codex`. Without it the copies of other repositories are
    /// left alone and the rest is asked about once.
    #[arg(long, value_name = "WHICH", value_parser = crate::commands::plugin_update::Selection::parse)]
    pub plugins: Option<crate::commands::plugin_update::Selection>,
    /// The global `--no-elevate`, set by the command so that the downloaded binary it starts
    /// keeps it; not a flag of `upgrade`.
    #[arg(skip)]
    pub no_elevate: bool,
}

/// The line that follows clap's refusal of an unknown flag: the flag may belong to a release newer
/// than the installed `version`, whose instructions (a skill, a README) name it.
pub fn newer_release_hint(version: &str) -> String {
    format!(
        "this is localrunner {version}; a newer release may have the flag: `localrunner upgrade`"
    )
}

/// What the binary says about a flag its command does not have: the flags that look like it (or,
/// with none, all the long flags of the command), the usage of the command, then
/// [`newer_release_hint`]. `None` when the unexpected argument of `error` is not a flag.
pub fn unknown_flag_report(
    mut cli: clap::Command,
    args: &[String],
    error: &clap::Error,
    version: &str,
) -> Option<String> {
    let Some(ContextValue::String(flag)) = error.get(ContextKind::InvalidArg) else {
        return None;
    };
    if !flag.starts_with('-') {
        return None;
    }
    cli.build();
    let command = addressed_command(&cli, args, flag);
    let longs: Vec<&str> = command
        .get_arguments()
        .filter(|a| !a.is_hide_set())
        .filter_map(|a| a.get_long())
        .filter(|long| !["help", "version"].contains(long))
        .collect();
    let typed = flag.trim_start_matches('-');
    let mut near: Vec<(usize, &str)> = longs
        .iter()
        .filter_map(|long| Some((likeness(typed, long)?, *long)))
        .collect();
    near.sort();
    let dashed = |names: &mut dyn Iterator<Item = &str>| {
        names
            .map(|n| format!("--{n}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut report = format!("error: unexpected argument '{flag}' found\n\n");
    if !near.is_empty() {
        let list = dashed(&mut near.iter().take(SIMILAR_FLAGS).map(|(_, n)| *n));
        report.push_str(&format!("  similar flags: {list}\n\n"));
    } else if !longs.is_empty() {
        let name = command.get_bin_name().unwrap_or(command.get_name());
        let list = dashed(&mut longs.iter().copied());
        report.push_str(&format!("  flags of `{name}`: {list}\n\n"));
    }
    let usage = command.clone().render_usage();
    report.push_str(&format!("{usage}\n\n  {}", newer_release_hint(version)));
    Some(report)
}

const SIMILAR_FLAGS: usize = 3;

fn addressed_command<'a>(
    cli: &'a clap::Command,
    args: &[String],
    unknown: &str,
) -> &'a clap::Command {
    let mut command = cli;
    let mut words = args.iter().skip(1);
    while let Some(word) = words.next() {
        if word == "--" || is_unknown_flag(word, unknown) {
            break;
        }
        if let Some(long) = word.strip_prefix("--") {
            let value_follows = command.get_arguments().any(|a| {
                a.get_long() == Some(long)
                    && a.get_action().takes_values()
                    && !a.is_require_equals_set()
            });
            if value_follows {
                words.next();
            }
        } else if let Some(sub) = command.find_subcommand(word) {
            command = sub;
        }
    }
    command
}

fn is_unknown_flag(word: &str, unknown: &str) -> bool {
    if word.split('=').next() == Some(unknown) {
        return true;
    }
    match (word.strip_prefix('-'), unknown.strip_prefix('-')) {
        (Some(cluster), Some(short)) => {
            !cluster.starts_with('-') && short.len() == 1 && cluster.contains(short)
        }
        _ => false,
    }
}

fn likeness(typed: &str, long: &str) -> Option<usize> {
    let distance = edit_distance(typed, long);
    let close = distance <= (typed.chars().count() / 3).max(1);
    let part = typed.len().min(long.len()) >= 3 && (long.contains(typed) || typed.contains(long));
    (close || part).then_some(distance)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut rows = vec![vec![0; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let replaced = rows[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
            let mut best = replaced.min(rows[i - 1][j] + 1).min(rows[i][j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = best;
        }
    }
    rows[a.len()][b.len()]
}

/// The commands whose submitter label is given with `--as`, never `--label`.
const AS_COMMANDS: [&str; 7] = ["submit", "run", "wait", "jobs", "cancel", "status", "log"];

/// The sentence for a command line that gives the label of the submitter as `--label`: it is
/// `--as <label>` on these commands; `None` for any other command line.
pub fn label_flag_hint(args: &[String]) -> Option<String> {
    let command = args.iter().skip(1).find(|a| !a.starts_with('-'))?;
    if !AS_COMMANDS.contains(&command.as_str()) {
        return None;
    }
    args.iter()
        .any(|a| a == "--label" || a.starts_with("--label="))
        .then(|| {
            format!("there is no --label on `{command}`: the label is given with `--as <label>`")
        })
}
