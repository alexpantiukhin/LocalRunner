//! `profile check`: the per-profile summary and its rendering.

use lr_core::{preview_args, Profile, StepSpec};
use lr_proto::{RunnerFit, RunnerLiveness};
use serde::Serialize;
use std::collections::BTreeSet;

/// One step of a profile as shown by `profile check`.
#[derive(Debug, Clone, Serialize)]
pub struct StepSummary {
    /// Step name.
    pub name: String,
    /// Command line of the step.
    pub command: String,
    /// Step timeout in seconds.
    pub timeout_s: u64,
}

/// The steps a zone runs when the profile has a variant for it.
#[derive(Debug, Clone, Serialize)]
pub struct ZoneSummary {
    /// The zone name.
    pub zone: String,
    /// The single command of the variant; empty when it has `steps`.
    pub command: Option<String>,
    /// The steps of the variant; empty when it has a single command.
    pub steps: Vec<StepSummary>,
}

/// A variant of a profile selected by a filter over the runner.
#[derive(Debug, Clone, Serialize)]
pub struct VariantSummary {
    /// The name of the variant.
    pub name: String,
    /// The filter as `key a, b; key c`, empty for a variant that matches every runner.
    pub when: String,
    /// The programs its runners must have instead of the ones of the profile; `None` when it
    /// keeps those.
    pub programs: Option<Vec<String>>,
    /// The single command of the variant.
    pub command: Option<String>,
    /// The steps of the variant; empty when it has a single command.
    pub steps: Vec<StepSummary>,
}

/// One argument of a profile: what `profile show` prints and `profile check --json` carries.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ArgSummary {
    /// The name, the `{name}` of the command templates.
    pub name: String,
    /// The submitter must pass it: the profile gives no default and a command uses it outside
    /// an optional segment.
    pub required: bool,
    /// How the commands use it: `always`, `optional_only` (only inside `{? ...}`) or `never`.
    pub used: lr_core::ArgUse,
    /// The value used when none is given.
    pub default: Option<String>,
    /// The regular expression a whole value must match.
    pub pattern: Option<String>,
    /// The allowed values.
    pub one_of: Option<Vec<String>>,
    /// May be given several times.
    pub many: bool,
}

impl ArgSummary {
    /// The summary of one declaration.
    pub fn of(p: &Profile, a: &lr_core::ArgSpec) -> ArgSummary {
        let used = p.arg_use(&a.name);
        ArgSummary {
            name: a.name.clone(),
            required: a.required() && used == lr_core::ArgUse::Always,
            used,
            default: a.default.clone(),
            pattern: a.pattern.clone(),
            one_of: a.one_of.clone(),
            many: a.many,
        }
    }

    /// Where the commands use it: `always`, `optional segments only` or `never`.
    pub fn used_text(&self) -> &'static str {
        match self.used {
            lr_core::ArgUse::Always => "always",
            lr_core::ArgUse::OptionalOnly => "optional segments only",
            lr_core::ArgUse::Never => "never",
        }
    }

    /// What the argument accepts: `one of a|b`, `pattern ...` or `any`.
    pub fn accepts(&self) -> String {
        match (&self.one_of, &self.pattern) {
            (Some(list), _) => format!("one of {}", list.join("|")),
            (None, Some(p)) => format!("pattern {p}"),
            (None, None) => "any".to_string(),
        }
    }
}

/// The lines of `profile show` with the commands: a table of the blocks with the runners each
/// serves, then the steps of every block.
pub fn command_lines(rows: &[lr_core::CommandRow], out: &crate::render::Out) -> Vec<String> {
    let mut table =
        crate::render::Table::new(&["VARIANT", "ZONES", "PLATFORMS", "CONDITIONS", "STEPS"])
            .fixed(0);
    let mut steps = Vec::new();
    let mut last = None;
    for row in rows {
        let zones: Vec<&str> = row.zones.iter().map(|z| z.as_str()).collect();
        let names: Vec<&str> = row.steps.iter().map(|s| s.name.as_str()).collect();
        let or = |text: String, none: &str| match text.is_empty() {
            true => none.to_string(),
            false => text,
        };
        let platforms = match row.platforms_except.is_empty() {
            true => or(row.platforms.join(", "), "any"),
            false => format!("any except {}", row.platforms_except.join(", ")),
        };
        table.row(
            [
                row.variant.clone(),
                or(zones.join(", "), "none"),
                platforms,
                or(row.conditions.join("; "), "-"),
                names.join(", "),
            ]
            .map(crate::render::Cell::plain)
            .to_vec(),
        );
        if last != Some(&row.variant) {
            steps.push(format!("{}:", row.variant));
            for step in &row.steps {
                let command = step.command.replace('\n', "\n    ");
                steps.push(format!("  {}: {command}", step.name));
            }
        }
        last = Some(&row.variant);
    }
    let mut lines = vec!["commands, with the runners that take each block".to_string()];
    lines.extend(table.lines(out));
    lines.extend(steps);
    lines
}

/// The lines of `profile show`: the arguments of `p` as a table, or one sentence when it takes
/// none.
pub fn arg_lines(name: &str, args: &[ArgSummary], out: &crate::render::Out) -> Vec<String> {
    if args.is_empty() {
        return vec![format!(
            "profile {name} takes no arguments: `--arg` is refused for it"
        )];
    }
    let mut table =
        crate::render::Table::new(&["NAME", "REQUIRED", "USED", "DEFAULT", "ACCEPTS", "MANY"]);
    for a in args {
        table.row(vec![
            crate::render::Cell::plain(a.name.clone()),
            crate::render::Cell::plain(if a.required { "yes" } else { "no" }),
            crate::render::Cell::plain(a.used_text()),
            crate::render::Cell::plain(a.default.clone().unwrap_or_else(|| "-".into())),
            crate::render::Cell::plain(a.accepts()),
            crate::render::Cell::plain(if a.many { "yes" } else { "no" }),
        ]);
    }
    let mut lines = vec![format!("profile {name}: arguments (`--arg NAME=VALUE`)")];
    lines.extend(table.lines(out));
    lines
}

/// One profile as shown by `profile check`.
#[derive(Debug, Clone, Serialize)]
pub struct ProfileSummary {
    /// Profile name.
    pub name: String,
    /// Job timeout in seconds; `None` when the run brings it with `--timeout`.
    pub timeout_s: Option<u64>,
    /// The flags a run must bring because the profile does not declare the value.
    pub run_flags: Vec<&'static str>,
    /// The profile of the full run whose values bound this one.
    pub full: Option<String>,
    /// The single command, when the profile has `command` instead of `steps`.
    pub command: Option<String>,
    /// The steps; empty when the profile has a single command.
    pub steps: Vec<StepSummary>,
    /// Memory in MB.
    pub mem_mb: Option<u64>,
    /// CPU count.
    pub cpu: Option<u32>,
    /// Disk in MB.
    pub disk_mb: Option<u64>,
    /// `"with platforms"` when the profile has platforms or platform overrides, else `"no platforms"`.
    pub platform_mode: &'static str,
    /// The platforms and the override keys, sorted.
    pub platforms: Vec<String>,
    /// The zone variants, nearest zone first.
    pub zones: Vec<ZoneSummary>,
    /// The variants selected by a filter, in the order they are tried.
    pub variants: Vec<VariantSummary>,
    /// Tags held for the run.
    pub tags: Vec<String>,
    /// Tags nobody else may hold meanwhile.
    pub exclusive: Vec<String>,
    /// Whether orders from one directory run one at a time.
    pub exclusive_dir: bool,
    /// Programs the runner must declare.
    pub programs: Vec<String>,
    /// Runner services the profile needs.
    pub services: Vec<String>,
    /// Named caches kept between runs; information, not a condition of matching.
    pub cache: Vec<String>,
    /// Zones the profile can run in: the ones with steps, within its `zones` limit.
    pub allowed_zones: Vec<String>,
    /// Names of the arguments.
    pub args: Vec<String>,
    /// The arguments with what each one accepts, for a script that fills them in.
    pub arg_specs: Vec<ArgSummary>,
    /// Labels of the profile, sorted; the policy can match them.
    pub labels: Vec<String>,
    /// The commands the profile expands to with every argument given and with none given;
    /// empty unless a command has an optional segment `{? ...}`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub expansions: Vec<Expansion>,
}

/// The commands of a profile for one set of argument values.
#[derive(Debug, Clone, Serialize)]
pub struct Expansion {
    /// Which values were given: `"all arguments given"` or `"no argument given"`.
    pub case: &'static str,
    /// The expanded steps; empty when the values do not bind.
    pub steps: Vec<StepSummary>,
    /// Why the values do not bind, for example a required argument that is missing.
    pub error: Option<String>,
}

fn expand(p: &Profile, case: &'static str, all_given: bool) -> Expansion {
    let mut steps = p.steps.clone();
    match preview_args(&mut steps, &p.args, all_given) {
        Ok(()) => Expansion {
            case,
            steps: steps.iter().map(step).collect(),
            error: None,
        },
        Err(e) => Expansion {
            case,
            steps: Vec::new(),
            error: Some(e.to_string()),
        },
    }
}

fn expansions(p: &Profile) -> Vec<Expansion> {
    if p.args.is_empty() || !p.steps.iter().any(|s| s.command.contains("{?")) {
        return Vec::new();
    }
    vec![
        expand(p, "all arguments given", true),
        expand(p, "no argument given", false),
    ]
}

/// A variant filter as `key a, b; key c`; empty for a filter that matches every runner.
pub fn when_text(w: &lr_core::VariantWhen) -> String {
    let zones: Vec<String> = w.zones.iter().map(ToString::to_string).collect();
    [
        ("zone", &zones),
        ("platforms", &w.platforms),
        ("tags", &w.tags),
        ("programs", &w.programs),
        ("runner", &w.runners),
    ]
    .iter()
    .filter(|(_, items)| !items.is_empty())
    .map(|(key, items)| format!("{key} {}", items.join(", ")))
    .collect::<Vec<_>>()
    .join("; ")
}

fn step(s: &StepSpec) -> StepSummary {
    StepSummary {
        name: s.name.clone(),
        command: s.command.clone(),
        timeout_s: s.timeout_s,
    }
}

fn run_flags(p: &Profile) -> Vec<&'static str> {
    let u = p.undeclared();
    [(u.timeout, "--timeout"), (u.mem, "--mem"), (u.cpu, "--cpu")]
        .into_iter()
        .filter_map(|(missing, flag)| missing.then_some(flag))
        .collect()
}

/// The longest command line cmd.exe runs, in characters.
pub const CMD_LINE_LIMIT: usize = 8191;

/// Warnings for the steps whose command, expanded with every argument given, is longer than
/// [`CMD_LINE_LIMIT`]: a local run on Windows would fail with `The command line is too long`.
pub fn command_line_warnings(p: &Profile) -> Vec<String> {
    let sets = std::iter::once(("steps".to_string(), p.steps.clone()))
        .chain(
            p.zone_steps
                .iter()
                .map(|(z, v)| (format!("zone {z}"), v.steps.clone())),
        )
        .chain(
            p.variants
                .iter()
                .map(|v| (format!("variant {}", v.name), v.steps.clone())),
        );
    let mut out = Vec::new();
    for (set, mut steps) in sets {
        if !p.args.is_empty() {
            let mut expanded = steps.clone();
            if preview_args(&mut expanded, &p.args, true).is_ok() {
                steps = expanded;
            }
        }
        for s in steps {
            let len = s.command.chars().count();
            if len > CMD_LINE_LIMIT {
                out.push(format!(
                    "profile {}, {set}, step {}: the command is {len} characters long once expanded, more than {CMD_LINE_LIMIT}, the limit of cmd.exe: a local run on Windows fails with `The command line is too long`; move it into a script",
                    p.name, s.name
                ));
            }
        }
    }
    out
}

/// Warnings for profiles that leave values to the run without naming the profile of the full run.
pub fn run_warnings(list: &[ProfileSummary]) -> Vec<String> {
    list.iter()
        .filter(|p| !p.run_flags.is_empty() && p.full.is_none())
        .map(|p| {
            format!(
                "profile {} leaves {} to the run and names no `full` profile: add `full = \"<profile of the full run>\"` so that an agent knows the upper bound",
                p.name,
                p.run_flags.join(", ")
            )
        })
        .collect()
}

/// Warnings for profiles that have `[platform.<OS>]` sections and no `platforms` list: the
/// sections alone limit the profile to their platforms, and an order for another platform is
/// refused or waits with no hint of the cause.
pub fn platform_narrowing_warnings(list: &[Profile]) -> Vec<String> {
    list.iter()
        .filter(|p| p.platforms.is_empty() && !p.platform_overrides.is_empty())
        .map(|p| {
            let served = lr_core::listed_platforms(p).join(", ");
            format!(
                "profile {} has [platform.<OS>] sections and no `platforms`, so it is limited to {served}; orders for other platforms are refused or wait: list the platforms it serves in `platforms`",
                p.name
            )
        })
        .collect()
}

/// Builds the summary of a resolved profile.
pub fn summarize(p: &Profile) -> ProfileSummary {
    let platforms: Vec<String> = p
        .platforms
        .iter()
        .chain(p.platform_overrides.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let command = p
        .from_command
        .then(|| p.steps.first().map(|s| s.command.clone()))
        .flatten();
    ProfileSummary {
        name: p.name.clone(),
        timeout_s: Some(p.job_timeout_s()).filter(|t| *t > 0),
        run_flags: run_flags(p),
        full: p.full.clone(),
        steps: if p.from_command {
            Vec::new()
        } else {
            p.steps.iter().map(step).collect()
        },
        command,
        mem_mb: p.mem_mb,
        cpu: p.cpu,
        disk_mb: p.disk_mb,
        platform_mode: if platforms.is_empty() {
            "no platforms"
        } else {
            "with platforms"
        },
        platforms,
        zones: p
            .zone_steps
            .iter()
            .map(|(zone, v)| ZoneSummary {
                zone: zone.to_string(),
                command: v
                    .from_command
                    .then(|| v.steps.first().map(|s| s.command.clone()))
                    .flatten(),
                steps: if v.from_command {
                    Vec::new()
                } else {
                    v.steps.iter().map(step).collect()
                },
            })
            .collect(),
        variants: p
            .variants
            .iter()
            .map(|v| VariantSummary {
                name: v.name.clone(),
                when: when_text(&v.when),
                programs: v
                    .programs
                    .as_ref()
                    .map(|list| list.iter().map(|x| x.name.clone()).collect()),
                command: v
                    .from_command
                    .then(|| v.steps.first().map(|s| s.command.clone()))
                    .flatten(),
                steps: if v.from_command {
                    Vec::new()
                } else {
                    v.steps.iter().map(step).collect()
                },
            })
            .collect(),
        tags: p.tags.clone(),
        exclusive: p.exclusive.clone(),
        exclusive_dir: p.exclusive_dir,
        programs: p.programs.iter().map(|x| x.name.clone()).collect(),
        services: p.services.clone(),
        cache: p.cache.clone(),
        allowed_zones: lr_core::effective_zones(p)
            .iter()
            .map(ToString::to_string)
            .collect(),
        args: p.args.iter().map(|a| a.name.clone()).collect(),
        arg_specs: p.args.iter().map(|a| ArgSummary::of(p, a)).collect(),
        labels: p.labels.clone(),
        expansions: expansions(p),
    }
}

/// The text lines of the summary, one block per profile, with the commands.
pub fn summary_lines(list: &[ProfileSummary]) -> Vec<String> {
    summary_lines_for(list, true)
}

/// One finding of `profile check`: which profile, which check and what it says.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Problem {
    /// The profile; empty for a finding about the file.
    pub profile: String,
    /// The check that found it: `profile`, `needs`, `platform`, `args`, `secrets`, `variants`,
    /// `run`, `command` or `zones`.
    pub check: &'static str,
    /// `error` stops a run, `warning` does not.
    pub level: &'static str,
    /// What it says.
    pub message: String,
}

/// The totals of a check: profiles, errors and warnings.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Totals {
    /// How many profiles were checked.
    pub profiles: usize,
    /// How many findings are errors.
    pub errors: usize,
    /// How many findings are warnings.
    pub warnings: usize,
}

impl Totals {
    /// Whether the check passes: no errors, and with `strict` no warnings either.
    pub fn passes(&self, strict: bool) -> bool {
        self.errors == 0 && (!strict || self.warnings == 0)
    }
}

/// The totals of `profiles` checked with `problems`.
pub fn totals(profiles: usize, problems: &[Problem]) -> Totals {
    let count = |level: &str| problems.iter().filter(|p| p.level == level).count();
    Totals {
        profiles,
        errors: count("error"),
        warnings: count("warning"),
    }
}

/// The last line of the text output: `30 profiles, 0 errors, 2 warnings`.
pub fn totals_line(t: &Totals) -> String {
    let noun = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    format!(
        "{}, {}, {}",
        noun(t.profiles, "profile", "profiles"),
        noun(t.errors, "error", "errors"),
        noun(t.warnings, "warning", "warnings")
    )
}

/// [`summary_lines`], without the commands (command, steps, zone and variant steps, expansions)
/// unless `commands`: a file of many profiles stays short, one profile or `--verbose` shows them.
pub fn summary_lines_for(list: &[ProfileSummary], commands: bool) -> Vec<String> {
    let mut out = Vec::new();
    for p in list {
        let platforms = if p.platforms.is_empty() {
            String::new()
        } else {
            format!(" ({})", p.platforms.join(", "))
        };
        let timeout = p.timeout_s.map_or("timeout by the run".to_string(), |t| {
            format!("timeout {t} s")
        });
        out.push(format!(
            "profile {}: {}{platforms}, {timeout}",
            p.name, p.platform_mode
        ));
        if !p.run_flags.is_empty() {
            let bound = p
                .full
                .as_ref()
                .map(|f| format!(" (upper bound: profile {f})"))
                .unwrap_or_default();
            out.push(format!(
                "  the run must bring: {}{bound}",
                p.run_flags.join(", ")
            ));
        } else if let Some(f) = &p.full {
            out.push(format!("  full run: profile {f}"));
        }
        if commands {
            if let Some(c) = &p.command {
                out.push(format!("  command: {c}"));
            }
            for s in &p.steps {
                out.push(format!(
                    "  step {}: {} (timeout {} s)",
                    s.name, s.command, s.timeout_s
                ));
            }
            for z in &p.zones {
                if let Some(c) = &z.command {
                    out.push(format!("  zone {}: {c}", z.zone));
                }
                for s in &z.steps {
                    out.push(format!(
                        "  zone {}, step {}: {} (timeout {} s)",
                        z.zone, s.name, s.command, s.timeout_s
                    ));
                }
            }
            for v in &p.variants {
                let filter = if v.when.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", v.when)
                };
                if let Some(c) = &v.command {
                    out.push(format!("  variant {}{filter}: {c}", v.name));
                }
                if let Some(own) = &v.programs {
                    let names = if own.is_empty() {
                        "none".to_string()
                    } else {
                        own.join(", ")
                    };
                    out.push(format!(
                        "  variant {}{filter}, programs instead of the profile's: {names}",
                        v.name
                    ));
                }
                for s in &v.steps {
                    out.push(format!(
                        "  variant {}{filter}, step {}: {} (timeout {} s)",
                        v.name, s.name, s.command, s.timeout_s
                    ));
                }
            }
        }
        let list = |label: &str, v: &[String]| {
            (!v.is_empty()).then(|| format!("{label} {}", v.join(", ")))
        };
        let parts: Vec<String> = [
            p.mem_mb.map(|v| format!("mem {v} MB")),
            p.cpu.map(|v| format!("cpu {v}")),
            p.disk_mb.map(|v| format!("disk {v} MB")),
            list("tags", &p.tags),
            list("exclusive", &p.exclusive),
            p.exclusive_dir
                .then(|| "one order per directory at a time".to_string()),
            list("programs", &p.programs),
            list("services", &p.services),
            list("zones", &p.allowed_zones),
            list("cache (not a condition)", &p.cache),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() {
            out.push("  resources: none declared".into());
        } else {
            out.push(format!("  resources: {}", parts.join(", ")));
        }
        if !p.args.is_empty() {
            out.push(format!("  arguments: {}", p.args.join(", ")));
        }
        if !p.labels.is_empty() {
            out.push(format!("  labels: {}", p.labels.join(", ")));
        }
        if commands {
            for e in &p.expansions {
                if let Some(err) = &e.error {
                    out.push(format!("  expanded, {}: {err}", e.case));
                }
                for s in &e.steps {
                    let name = if p.command.is_some() {
                        String::new()
                    } else {
                        format!(", step {}", s.name)
                    };
                    out.push(format!("  expanded, {}{name}: {}", e.case, s.command));
                }
            }
        }
    }
    out
}

/// Whether `profile check` passes: there is at least one profile and the secrets are fine.
pub fn verdict(profiles: &[Profile], secrets_ok: bool) -> bool {
    !profiles.is_empty() && secrets_ok
}

/// The verdicts one broker gave on a profile.
#[derive(Debug, Clone, Serialize)]
pub struct BrokerFits {
    /// The broker.
    pub broker: String,
    /// The verdict of each of its runners, as the Runners tab of a job card lists them.
    #[serde(serialize_with = "without_slot_marks")]
    pub fits: Vec<RunnerFit>,
}

fn without_slot_marks<S: serde::Serializer>(
    fits: &[RunnerFit],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(fits.iter().map(|f| RunnerFit {
        unmanaged: false,
        ..f.clone()
    }))
}

pub(crate) type OnPlatform = (Option<String>, Vec<String>);

pub(crate) fn on_any_platform(
    verdicts: Vec<(Option<String>, Vec<RunnerFit>)>,
    silent: &[OnPlatform],
) -> Vec<RunnerFit> {
    let mut out: Vec<(RunnerFit, Vec<OnPlatform>)> = Vec::new();
    for (platform, fits) in verdicts {
        for fit in fits {
            let reasons = (platform.clone(), fit.reasons.clone());
            let same = |known: &RunnerFit| {
                (&known.runner, known.speed_milli, known.timeout_s, known.cpu)
                    == (&fit.runner, fit.speed_milli, fit.timeout_s, fit.cpu)
            };
            match out.iter_mut().find(|(known, _)| same(known)) {
                Some((known, all)) => {
                    known.fits |= fit.fits;
                    all.push(reasons);
                }
                None => out.push((fit, vec![reasons])),
            }
        }
    }
    let merged = |(fit, mut all): (RunnerFit, Vec<OnPlatform>)| {
        all.extend_from_slice(silent);
        let everywhere = |r: &String| all.iter().all(|(_, reasons)| reasons.contains(r));
        let mut reasons = Vec::new();
        if !fit.fits {
            let first = all.first().into_iter().flat_map(|(_, reasons)| reasons);
            reasons.extend(first.filter(|r| everywhere(r)).cloned());
            for (platform, own) in &all {
                let on = platform.as_deref().unwrap_or("any platform");
                let only = own.iter().filter(|r| !everywhere(r));
                reasons.extend(only.map(|r| format!("on {on}: {r}")));
            }
        }
        RunnerFit { reasons, ..fit }
    };
    out.into_iter().map(merged).collect()
}

/// What the runners of the hub say about one profile.
#[derive(Debug, Clone, Serialize)]
pub struct ProfileFits {
    /// The profile.
    pub profile: String,
    /// Why no order could be made of the profile with the given options; nothing was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The flags the profile leaves to the run and the check did not get, such as `--timeout`;
    /// the profile was not checked.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left_to_run: Vec<String>,
    /// The brokers that answered; `None` when the profile was not checked.
    pub brokers: Option<Vec<BrokerFits>>,
    /// A line per broker that did not answer.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
    /// The effective zones of the profile, for its compact line; `--json` has them in
    /// `profiles`.
    #[serde(skip)]
    pub zones: Vec<String>,
}

/// `<separator>zones local, shared`; empty when there are none.
pub fn zones_suffix(separator: &str, zones: &[String]) -> String {
    if zones.is_empty() {
        return String::new();
    }
    format!("{separator}zones {}", zones.join(", "))
}

/// `speed 0.50, timeout 1000 s, cpu 4`, for the verdict of an order with formulas.
pub(crate) fn scaled_text(fit: &RunnerFit) -> Option<String> {
    let speed = lr_core::speed_text(fit.speed_milli?);
    let mut parts = vec![format!("speed {speed}")];
    parts.extend(fit.timeout_s.map(|t| format!("timeout {t} s")));
    parts.extend(fit.cpu.map(|c| format!("cpu {c}")));
    Some(parts.join(", "))
}

fn state_word(state: RunnerLiveness) -> &'static str {
    match state {
        RunnerLiveness::Online => "online",
        RunnerLiveness::Stale => "stale",
        RunnerLiveness::Offline => "offline",
    }
}

/// The lines of `profile check` for the runners of the hub: per broker, each runner with its
/// state, `fits` or `does not fit`, and the reasons one per line, as the Runners tab shows them.
pub fn fit_lines(list: &[ProfileFits]) -> Vec<String> {
    let mut out = Vec::new();
    for p in list {
        if let Some(e) = &p.error {
            out.push(format!(
                "profile {} on the runners of the hub: not checked: {e}",
                p.profile
            ));
            continue;
        }
        out.push(format!(
            "profile {} on the runners of the hub, as they are now:",
            p.profile
        ));
        for b in p.brokers.iter().flatten() {
            if managed(&b.fits).next().is_none() {
                out.push(format!("  broker {}: knows no runner", b.broker));
                continue;
            }
            out.push(format!("  broker {}:", b.broker));
            for f in managed(&b.fits) {
                let verdict = if f.fits { "fits" } else { "does not fit" };
                let values = scaled_text(f).map_or_else(String::new, |v| format!(", {v}"));
                out.push(format!(
                    "    {} ({}): {verdict}{values}",
                    f.runner,
                    state_word(f.state)
                ));
                out.extend(f.reasons.iter().map(|r| format!("      {r}")));
            }
        }
        out.extend(p.problems.iter().map(|x| format!("  {x}")));
    }
    out
}

/// The lines of `profile check` without a named profile: one per profile with the runners that
/// fit it, and the reasons of each runner only for a profile that fits none.
pub fn compact_fit_lines(list: &[ProfileFits]) -> Vec<String> {
    let width = list.iter().map(|p| p.profile.len()).max().unwrap_or(0);
    let mut out = Vec::new();
    let mut unanswered: Vec<&String> = Vec::new();
    for p in list {
        for x in &p.problems {
            if !unanswered.contains(&x) {
                unanswered.push(x);
            }
        }
        let name = format!("{:<width$}    ", p.profile);
        let zones = zones_suffix("; ", &p.zones);
        if let Some(e) = &p.error {
            out.push(format!("{name}not checked: {e}{zones}"));
            continue;
        }
        let brokers = p.brokers.as_deref().unwrap_or_default();
        if brokers.is_empty() {
            out.push(format!("{name}not checked: no broker answered{zones}"));
            continue;
        }
        let several = brokers.len() > 1;
        let (mut fitting, mut others) = (Vec::new(), Vec::new());
        for b in brokers {
            for f in managed(&b.fits) {
                let full = format!("{}/{}", b.broker, f.runner);
                if !f.fits {
                    others.push(format!("    {full}: {}", f.reasons.join("; ")));
                    continue;
                }
                let shown = if several { full } else { f.runner.clone() };
                let mut about = Vec::new();
                if f.state != RunnerLiveness::Online {
                    about.push(state_word(f.state).to_string());
                }
                about.extend(scaled_text(f));
                fitting.push(match about.is_empty() {
                    true => shown,
                    false => format!("{shown} ({})", about.join("; ")),
                });
            }
        }
        if !fitting.is_empty() {
            let rest = match others.len() {
                0 => String::new(),
                1 => " (1 does not)".to_string(),
                n => format!(" ({n} do not)"),
            };
            out.push(format!("{name}fits: {}{rest}{zones}", fitting.join(", ")));
            continue;
        }
        out.push(format!("{name}fits NOWHERE{zones}"));
        if others.is_empty() {
            others.push("    the brokers know no runner that takes orders".into());
        }
        out.extend(others);
    }
    out.extend(unanswered.into_iter().cloned());
    out
}

/// The secrets report of `profile check` without a named profile: the findings, each said once
/// for all the profiles it concerns, and whether there was anything to check them against.
pub fn compact_secret_lines(lines: &[String], problems: &[Problem]) -> Vec<String> {
    if !lines.iter().any(|l| l.starts_with("profile ")) {
        return lines.to_vec();
    }
    let mut out: Vec<String> = Vec::new();
    for line in lines.iter().map(|l| l.trim()) {
        let unchecked = line.starts_with("policy: not checked")
            || line.starts_with("runner: no runner of this installation");
        let line = format!("secrets: {line}");
        if unchecked && !out.contains(&line) {
            out.push(line);
        }
    }
    let mut found: Vec<(&Problem, Vec<&str>)> = Vec::new();
    for p in problems.iter().filter(|p| p.check == "secrets") {
        match found
            .iter_mut()
            .find(|(f, _)| f.level == p.level && f.message == p.message)
        {
            Some((_, profiles)) => profiles.push(&p.profile),
            None => found.push((p, vec![&p.profile])),
        }
    }
    if found.is_empty() && out.is_empty() {
        out.push("secrets: no problems found".into());
    }
    out.extend(found.into_iter().map(|(p, profiles)| {
        format!(
            "{}: profile {}: {}",
            p.level,
            profiles.join(", "),
            p.message
        )
    }));
    out
}

fn managed(fits: &[RunnerFit]) -> impl Iterator<Item = &RunnerFit> {
    fits.iter().filter(|f| !f.unmanaged)
}
