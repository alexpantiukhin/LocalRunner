use crate::error::ProfileError;
use crate::model::{StepState, Zone};
use crate::profile_args::ArgSpec;
use crate::program::meets;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const SINGLE_STEP_NAME: &str = "run";

/// A program a job needs on the runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    /// Program name, looked up in the runner's `PATH`.
    pub name: String,
    /// Optional command that must exit with code 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
}

/// One step of a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSpec {
    /// Step name.
    pub name: String,
    /// Command line, not interpreted by the core.
    pub command: String,
    /// Mandatory step timeout in seconds.
    pub timeout_s: u64,
    /// Overrides the profile memory for this step.
    pub mem_mb: Option<u64>,
    /// Overrides the profile CPU count for this step.
    pub cpu: Option<u32>,
    /// Tags added to the profile tags for this step.
    pub tags: Option<Vec<String>>,
    /// Secrets requested by this step only.
    pub secrets: Vec<String>,
    /// Keep going after this step fails; the job result stays failed.
    pub continue_on_failure: bool,
    /// Names of the environment variables this step needs the runner to provide, added to those
    /// of the profile; names only, never values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_env: Vec<String>,
}

impl StepSpec {
    /// The timeout the step is killed by: the earlier of its own timeout and the
    /// time left of the job timeout.
    pub fn effective_timeout_s(&self, job_remaining_s: u64) -> u64 {
        self.timeout_s.min(job_remaining_s)
    }
}

/// `[profile.X.platform.P]` override.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlatformOverride {
    /// Replaces the command of the profile (one step).
    pub command: Option<String>,
    /// Replaces the steps of the profile.
    pub steps: Option<Vec<StepSpec>>,
    /// Replaces the job timeout.
    pub timeout_s: Option<u64>,
    /// Replaces the memory requirement.
    pub mem_mb: Option<u64>,
    /// Replaces the CPU requirement.
    pub cpu: Option<u32>,
    /// Replaces the disk requirement.
    pub disk_mb: Option<u64>,
}

fn yes() -> bool {
    true
}

/// The steps of one zone of a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneSteps {
    /// Ordered steps of the zone.
    pub steps: Vec<StepSpec>,
    /// Whether they came from a single `command`.
    pub from_command: bool,
}

/// The filter of a profile variant: a runner matches when, for every key that is given, it has
/// one of the values; a key left out matches every runner.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VariantWhen {
    /// Zones of the runner relative to the client.
    #[serde(default)]
    pub zones: Vec<Zone>,
    /// Platform labels of the runner (`linux`, `windows`, `macos`, ...); `os` on the wire,
    /// the name releases up to 0.42.0 know.
    #[serde(default, rename = "os")]
    pub platforms: Vec<String>,
    /// Tags the runner declares.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Programs the runner declares, each a name with an optional version constraint.
    #[serde(default)]
    pub programs: Vec<String>,
    /// Names of the runner.
    #[serde(default)]
    pub runners: Vec<String>,
}

impl VariantWhen {
    /// Whether a runner in `zone` with these platforms, tags and programs fits the filter; the
    /// runner name is not looked at.
    pub fn fits(
        &self,
        zone: Zone,
        platforms: &BTreeSet<String>,
        tags: &BTreeSet<String>,
        programs: &BTreeSet<String>,
        versions: &BTreeMap<String, Vec<String>>,
    ) -> bool {
        let any = |wanted: &[String], have: &BTreeSet<String>| {
            wanted.is_empty() || wanted.iter().any(|w| have.contains(w))
        };
        (self.zones.is_empty() || self.zones.contains(&zone))
            && any(&self.platforms, platforms)
            && any(&self.tags, tags)
            && (self.programs.is_empty()
                || self.programs.iter().any(|w| meets(w, programs, versions)))
    }

    /// Whether every runner this filter matches is matched by `other` too; a key left out
    /// matches everything.
    pub fn is_within(&self, other: &VariantWhen) -> bool {
        fn within<T: PartialEq>(mine: &[T], theirs: &[T]) -> bool {
            theirs.is_empty() || (!mine.is_empty() && mine.iter().all(|m| theirs.contains(m)))
        }
        within(&self.zones, &other.zones)
            && within(&self.platforms, &other.platforms)
            && within(&self.tags, &other.tags)
            && within(&self.programs, &other.programs)
            && within(&self.runners, &other.runners)
    }

    /// Whether a runner can exist that both filters match (for each key both give, they share
    /// a value).
    pub fn overlaps(&self, other: &VariantWhen) -> bool {
        fn meet<T: PartialEq>(a: &[T], b: &[T]) -> bool {
            a.is_empty() || b.is_empty() || a.iter().any(|x| b.contains(x))
        }
        meet(&self.zones, &other.zones)
            && meet(&self.platforms, &other.platforms)
            && meet(&self.tags, &other.tags)
            && meet(&self.programs, &other.programs)
            && meet(&self.runners, &other.runners)
    }

    /// Whether a runner with these properties matches the filter.
    pub fn matches(
        &self,
        zone: Zone,
        platforms: &BTreeSet<String>,
        tags: &BTreeSet<String>,
        programs: &BTreeSet<String>,
        versions: &BTreeMap<String, Vec<String>>,
        runner: &str,
    ) -> bool {
        let any = |wanted: &[String], have: &BTreeSet<String>| {
            wanted.is_empty() || wanted.iter().any(|w| have.contains(w))
        };
        (self.zones.is_empty() || self.zones.contains(&zone))
            && any(&self.platforms, platforms)
            && any(&self.tags, tags)
            && (self.programs.is_empty()
                || self.programs.iter().any(|w| meets(w, programs, versions)))
            && (self.runners.is_empty() || self.runners.iter().any(|r| r == runner))
    }
}

/// `[profile.X.variant.NAME]`: the steps of the runners its filter matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileVariant {
    /// The name of the variant.
    pub name: String,
    /// Which runners take these steps.
    pub when: VariantWhen,
    /// The programs these runners must have instead of the ones of the profile; `None` keeps
    /// the ones of the profile.
    #[serde(default)]
    pub programs: Option<Vec<Program>>,
    /// Ordered steps.
    pub steps: Vec<StepSpec>,
    /// Whether they came from a single `command`.
    pub from_command: bool,
}

/// A validated profile: the requirements and steps of a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// Profile name.
    pub name: String,
    /// Platforms the profile can run on; empty means any.
    pub platforms: Vec<String>,
    /// Job timeout in seconds; `None` when the profile leaves it to the run (`--timeout`).
    #[serde(default)]
    pub timeout_s: Option<u64>,
    /// The profile of the full run whose values bound this one (`full = "<profile>"`).
    #[serde(default)]
    pub full: Option<String>,
    /// Whether the job may be retried on another runner after a disk failure that happened
    /// after a step had started.
    #[serde(default)]
    pub retry_on_disk: bool,
    /// Memory in MB.
    pub mem_mb: Option<u64>,
    /// CPU count.
    pub cpu: Option<u32>,
    /// Disk in MB.
    pub disk_mb: Option<u64>,
    /// Programs needed on the runner.
    pub programs: Vec<Program>,
    /// Free-form labels the policy can match; not requirements, sorted and unique.
    pub labels: Vec<String>,
    /// Resources held for the run.
    pub tags: Vec<String>,
    /// Tags nobody else may hold meanwhile.
    pub exclusive: Vec<String>,
    /// Whether orders of the profile sent from one directory run one at a time while they work
    /// in that directory.
    #[serde(default)]
    pub exclusive_dir: bool,
    /// Named caches kept between runs.
    pub cache: Vec<String>,
    /// Runner services needed.
    pub services: Vec<String>,
    /// Secret names needed by the whole job.
    pub secrets: Vec<String>,
    /// Names of the environment variables the job needs the runner to provide (`[job_env]` or
    /// `inherit`); names only, never values.
    #[serde(default)]
    pub requires_env: Vec<String>,
    /// Zones the profile may run in; `None` allows every zone. They are narrowed
    /// to the zones that have steps; the legacy `zone` key gives the zones up to it.
    pub zones: Option<BTreeSet<Zone>>,
    /// Whether `zones` was written as a list (`zones = [...]`, own or of a `[needs.X]` set), not
    /// as the `zone` shorthand.
    #[serde(default)]
    pub zones_listed: bool,
    /// Ordered steps; a single `command` is one step. When the profile has no common block
    /// of its own (`common` is false) these are the steps of its lowest zone variant, kept
    /// for the step rows every job has.
    pub steps: Vec<StepSpec>,
    /// Whether `steps` came from a single `command`.
    pub from_command: bool,
    /// Whether the profile has its own `command` or `steps`, which serve the zones `local`
    /// and `shared` that have no variant of their own.
    #[serde(default = "yes")]
    pub common: bool,
    /// `[profile.X.zone.<zone>]`: the steps of a zone, replacing the common ones there.
    #[serde(default)]
    pub zone_steps: BTreeMap<Zone, ZoneSteps>,
    /// `[profile.X.variant.NAME]`: steps chosen by a filter over the runner; the first match
    /// in name order wins.
    #[serde(default)]
    pub variants: Vec<ProfileVariant>,
    /// Per-platform overrides.
    pub platform_overrides: BTreeMap<String, PlatformOverride>,
    /// Named arguments the submitter fills into the commands, in the order the file has them.
    #[serde(default)]
    pub args: Vec<ArgSpec>,
}

/// What a profile leaves to the run: each one needs its flag (`--timeout`, `--mem`, `--cpu`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Undeclared {
    /// No job timeout and a step without one.
    pub timeout: bool,
    /// No memory in the profile and a step without it.
    pub mem: bool,
    /// No CPU count in the profile and a step without it.
    pub cpu: bool,
}

impl Undeclared {
    /// Whether the run has to bring nothing.
    pub fn is_empty(&self) -> bool {
        !(self.timeout || self.mem || self.cpu)
    }
}

impl Profile {
    fn effective_steps(&self) -> Vec<StepSpec> {
        let zones: Vec<Vec<StepSpec>> = self
            .zone_steps_effective()
            .into_iter()
            .filter(|(z, _)| self.zones.as_ref().is_none_or(|l| l.contains(z)))
            .map(|(_, s)| s)
            .collect();
        if zones.is_empty() {
            vec![self.steps.clone()]
        } else {
            zones
        }
        .into_iter()
        .flatten()
        .collect()
    }

    /// The job timeout: the declared one, else the sum of the step timeouts when every step has
    /// its own; 0 when the run has to bring it.
    pub fn job_timeout_s(&self) -> u64 {
        if let Some(t) = self.timeout_s {
            return t;
        }
        self.steps
            .iter()
            .try_fold(0u64, |sum, s| {
                (s.timeout_s > 0).then(|| sum.saturating_add(s.timeout_s))
            })
            .unwrap_or(0)
    }

    /// What the run has to bring because neither the profile nor its steps declare it.
    pub fn undeclared(&self) -> Undeclared {
        let steps = self.effective_steps();
        Undeclared {
            timeout: self.job_timeout_s() == 0,
            mem: self.mem_mb.is_none() && steps.iter().any(|s| s.mem_mb.is_none()),
            cpu: self.cpu.is_none() && steps.iter().any(|s| s.cpu.is_none()),
        }
    }

    /// The steps each zone runs: its own variant, else the common block for `local` and
    /// `shared`. A zone missing from the map cannot run the profile: `lan` and `remote` get
    /// code only from a variant of their own.
    pub fn zone_steps_effective(&self) -> BTreeMap<Zone, Vec<StepSpec>> {
        let mut out = BTreeMap::new();
        for zone in Zone::ALL {
            if let Some(v) = self.zone_steps.get(&zone) {
                out.insert(zone, v.steps.clone());
            } else if self.common && matches!(zone, Zone::Local | Zone::Shared) {
                out.insert(zone, self.steps.clone());
            }
        }
        for v in &self.variants {
            for zone in &v.when.zones {
                out.entry(*zone).or_insert_with(|| v.steps.clone());
            }
        }
        out
    }

    /// How the commands of the profile (the common steps, the zone variants and the filtered
    /// variants) use the argument `name`.
    pub fn arg_use(&self, name: &str) -> crate::profile_bind::ArgUse {
        let commands: Vec<&str> = self
            .steps
            .iter()
            .chain(self.zone_steps.values().flat_map(|z| z.steps.iter()))
            .chain(self.variants.iter().flat_map(|v| v.steps.iter()))
            .map(|s| s.command.as_str())
            .collect();
        crate::profile_bind::arg_use(&commands, &self.args, name)
    }

    /// Whether a zone variant has other step names than the common steps.
    pub(crate) fn steps_names_differ_from_variants(&self) -> bool {
        let names = |s: &[StepSpec]| s.iter().map(|x| x.name.clone()).collect::<Vec<_>>();
        let own = names(&self.steps);
        self.zone_steps.values().any(|v| names(&v.steps) != own)
    }

    /// Indexes of the steps skipped when step `failed` fails; empty when the
    /// failed step has `continue_on_failure`.
    pub fn skipped_after_failure(&self, failed: usize) -> Vec<usize> {
        match self.steps.get(failed) {
            Some(step) if !step.continue_on_failure => ((failed + 1)..self.steps.len()).collect(),
            _ => Vec::new(),
        }
    }

    /// Step states right after step `failed` fails.
    pub fn states_after_failure(&self, failed: usize) -> Vec<StepState> {
        let skipped = self.skipped_after_failure(failed);
        (0..self.steps.len())
            .map(|i| {
                if i < failed {
                    StepState::Passed
                } else if i == failed {
                    StepState::Failed
                } else if skipped.contains(&i) {
                    StepState::Skipped
                } else {
                    StepState::Queued
                }
            })
            .collect()
    }
}

/// The zones an order of `p` can run in: the ones with steps, within `zones` when given.
pub fn effective_zones(p: &Profile) -> BTreeSet<Zone> {
    p.zone_steps_effective()
        .into_keys()
        .filter(|z| p.zones.as_ref().is_none_or(|l| l.contains(z)))
        .collect()
}

/// The zones an explicit `zones` list names that have no steps, nearest first; empty for the
/// `zone` shorthand, which means every zone up to the named one.
pub fn dropped_zones(p: &Profile) -> Vec<Zone> {
    let steps = p.zone_steps_effective();
    p.zones
        .iter()
        .filter(|_| p.zones_listed)
        .flatten()
        .copied()
        .filter(|z| !steps.contains_key(z))
        .collect()
}

/// What `profile check` and `submit` say about [`dropped_zones`]; `None` when there are none.
pub fn dropped_zones_warning(p: &Profile) -> Option<String> {
    let names = |zones: &mut dyn Iterator<Item = Zone>| {
        zones.map(Zone::as_str).collect::<Vec<_>>().join(", ")
    };
    let dropped = dropped_zones(p);
    let first = dropped.first()?;
    let effective = effective_zones(p);
    let runs = if effective.is_empty() {
        "no zone".to_string()
    } else {
        names(&mut effective.into_iter())
    };
    Some(format!(
        "profile {}: `zones` lists {} without steps for them, so it runs only in {runs}: add [profile.{}.zone.{first}] or a variant with `when = {{ zone = [...] }}`, or remove them from `zones`",
        p.name,
        names(&mut dropped.iter().copied()),
        p.name,
        first = first.as_str()
    ))
}

/// The platforms a profile lists: its `platforms` and the keys of its `[platform.P]` overrides,
/// sorted and without repeats.
pub fn listed_platforms(p: &Profile) -> Vec<String> {
    let mut all: Vec<String> = p
        .platforms
        .iter()
        .cloned()
        .chain(p.platform_overrides.keys().cloned())
        .collect();
    all.sort();
    all.dedup();
    all
}

/// Applies the `[profile.X.platform.P]` override for `platform`; fails when the
/// profile lists platforms and `platform` is not among them.
pub fn resolve_for_platform(p: &Profile, platform: &str) -> Result<Profile, ProfileError> {
    let listed = !p.platforms.is_empty() || !p.platform_overrides.is_empty();
    let known =
        p.platforms.iter().any(|x| x == platform) || p.platform_overrides.contains_key(platform);
    if listed && !known {
        return Err(ProfileError::UnsupportedPlatform {
            profile: p.name.clone(),
            platform: platform.to_string(),
            listed: listed_platforms(p).join(", "),
        });
    }
    let mut out = p.clone();
    out.platforms = vec![platform.to_string()];
    out.platform_overrides.clear();
    let Some(over) = p.platform_overrides.get(platform) else {
        return Ok(out);
    };
    let timeout_before = out.timeout_s;
    if let Some(t) = over.timeout_s {
        out.timeout_s = Some(t);
    }
    if over.mem_mb.is_some() {
        out.mem_mb = over.mem_mb;
    }
    if over.cpu.is_some() {
        out.cpu = over.cpu;
    }
    if over.disk_mb.is_some() {
        out.disk_mb = over.disk_mb;
    }
    if let Some(command) = &over.command {
        out.steps = vec![single_step(command.clone(), out.timeout_s.unwrap_or(0))];
        out.from_command = true;
    } else if let Some(steps) = &over.steps {
        out.steps = steps.clone();
        out.from_command = false;
    } else if out.from_command {
        out.steps[0].timeout_s = out.timeout_s.unwrap_or(0);
    }
    if out.common && out.steps_names_differ_from_variants() {
        return Err(ProfileError::Invalid {
            profile: p.name.clone(),
            field: format!("platform.{platform}"),
            reason: "the steps of the platform must keep the step names of the zone variants"
                .into(),
        });
    }
    if out.timeout_s != timeout_before {
        let timeout_s = out.timeout_s.unwrap_or(0);
        for v in out.zone_steps.values_mut().filter(|v| v.from_command) {
            v.steps[0].timeout_s = timeout_s;
        }
    }
    Ok(out)
}

pub(crate) fn single_step(command: String, timeout_s: u64) -> StepSpec {
    StepSpec {
        name: SINGLE_STEP_NAME.to_string(),
        command,
        timeout_s,
        mem_mb: None,
        cpu: None,
        tags: None,
        secrets: Vec::new(),
        continue_on_failure: false,
        requires_env: Vec::new(),
    }
}
