use crate::handles::checked_dir;
use lr_abstractions::{Files, Frame, BENCH_VERSION, MAX_FRAME_BYTES};
use lr_core::{
    apply_layer, bind_args, bound_values, dropped_zones_warning, listed_platforms,
    parse_profile_file, pick_layer, project_key, resolve_for_platform, validate_label,
    BrokenProfile, Identity, JobId, Profile, ProfileFile, Requirements, ResourceLayer, Scaling,
    StepSpec, Timestamp, Zone,
};
use lr_proto::{
    DiskRetry, HubToBroker, Order, OrderSpec, ResourceOverride, SubmitRequest, WireCode,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    Invalid(String),
}

fn invalid(text: impl Into<String>) -> Refusal {
    Refusal::Invalid(text.into())
}

pub(crate) struct Built {
    pub(crate) spec: OrderSpec,
    pub(crate) project: String,
    pub(crate) root: PathBuf,
    pub(crate) warnings: Vec<String>,
}

fn pick(file: ProfileFile, wanted: Option<&str>, origin: &str) -> Result<Profile, Refusal> {
    let broken = |b: &BrokenProfile| invalid(format!("{origin}: {}", b.error));
    if let Some(name) = wanted {
        if let Some(b) = file.broken.iter().find(|b| b.name == name) {
            return Err(broken(b));
        }
        return file
            .profiles
            .into_iter()
            .find(|p| p.name == name)
            .ok_or_else(|| invalid(format!("profile `{name}` is not in {origin}")));
    }
    let mut names: Vec<String> = file.profiles.iter().map(|p| p.name.clone()).collect();
    names.extend(file.broken.iter().map(|b| b.name.clone()));
    names.sort();
    match (file.profiles.into_iter().next(), file.broken.first()) {
        (Some(only), None) if names.len() == 1 => Ok(only),
        (None, Some(b)) if names.len() == 1 => Err(broken(b)),
        _ => Err(invalid(format!(
            "{origin} has {} profiles; name one: {}",
            names.len(),
            names.join(", ")
        ))),
    }
}

fn parse(bytes: &[u8], origin: &str) -> Result<ProfileFile, Refusal> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid(format!("{origin} is not UTF-8")))?;
    parse_profile_file(text).map_err(|e| invalid(format!("{origin}: {e}")))
}

fn platform_of(profile: &Profile, flag: Option<&str>) -> Result<Option<String>, Refusal> {
    if let Some(p) = flag {
        return Ok(Some(p.to_string()));
    }
    let mut listed: Vec<&String> = profile
        .platforms
        .iter()
        .chain(profile.platform_overrides.keys())
        .collect();
    listed.sort();
    listed.dedup();
    match listed.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some((*one).clone())),
        many => Err(invalid(format!(
            "profile `{}` lists several platforms ({}); choose one with --platform",
            profile.name,
            many.iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// The values `--timeout`, `--mem` and `--cpu` of a run, as `submit` takes them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunResources {
    /// `--timeout`, in seconds.
    pub timeout_s: Option<u64>,
    /// `--mem`, in MB.
    pub mem_mb: Option<u64>,
    /// `--cpu`, in cores.
    pub cpu: Option<u32>,
}

impl RunResources {
    fn of(req: &SubmitRequest) -> RunResources {
        RunResources {
            timeout_s: req.timeout_s,
            mem_mb: req.mem_mb,
            cpu: req.cpu,
        }
    }
}

/// Why `order_needs` derived no requirements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotDerived {
    /// `submit` would refuse the order with this text.
    Refused(String),
    /// The profile leaves these values to the run and the run did not bring them: the flags,
    /// such as `--timeout`, that `submit` would ask for.
    LeftToRun(Vec<&'static str>),
}

fn missing_flags(profile: &Profile, run: RunResources) -> Vec<&'static str> {
    let u = profile.undeclared();
    let mut missing = Vec::new();
    if u.timeout && run.timeout_s.is_none() {
        missing.push("--timeout");
    }
    if u.mem && run.mem_mb.is_none() {
        missing.push("--mem");
    }
    if u.cpu && run.cpu.is_none() {
        missing.push("--cpu");
    }
    missing
}

fn require_flags(profile: &Profile, run: RunResources) -> Result<(), Refusal> {
    let missing: Vec<&str> = missing_flags(profile, run)
        .into_iter()
        .map(|flag| match flag {
            "--timeout" => "--timeout <seconds>",
            "--mem" => "--mem <size>",
            _ => "--cpu <cores>",
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let hint = match &profile.full {
        Some(full) => format!("; the upper bound is profile `{full}`"),
        None => String::new(),
    };
    Err(invalid(format!(
        "profile `{}` does not declare what this run needs: pass {}{hint}",
        profile.name,
        missing.join(", ")
    )))
}

fn run_timeout(profile_timeout: u64, flag: Option<u64>) -> Result<Option<u64>, Refusal> {
    let Some(t) = flag else {
        return Ok(None);
    };
    if profile_timeout == 0 {
        if t == 0 {
            return Err(invalid("--timeout must be at least 1 second"));
        }
        return Ok(Some(t));
    }
    if t == 0 || t > profile_timeout {
        return Err(invalid(format!(
            "--timeout {t} must be between 1 and the profile timeout {profile_timeout} s: it only lowers"
        )));
    }
    Ok(Some(t))
}

fn lower_timeout(
    spec: &mut OrderSpec,
    profile_timeout: u64,
    flag: Option<u64>,
) -> Result<(), Refusal> {
    let Some(t) = run_timeout(profile_timeout, flag)? else {
        return Ok(());
    };
    spec.requirements.timeout_s = t;
    let steps = spec
        .steps
        .iter_mut()
        .chain(spec.zone_steps.values_mut().flatten())
        .chain(spec.variants.iter_mut().flat_map(|v| v.steps.iter_mut()));
    if profile_timeout == 0 {
        for step in steps.filter(|s| s.timeout_s == 0) {
            step.timeout_s = t;
        }
    } else {
        for step in steps {
            step.timeout_s = step.timeout_s.min(t);
        }
    }
    Ok(())
}

fn apply_resources(requirements: &mut Requirements, run: RunResources) -> Result<(), Refusal> {
    if run.mem_mb == Some(0) {
        return Err(invalid("--mem must be at least 1 MB"));
    }
    if run.cpu == Some(0) {
        return Err(invalid("--cpu must be at least 1 core"));
    }
    if let Some(mem) = run.mem_mb {
        requirements.mem_mb = mem;
    }
    if let Some(cpu) = run.cpu {
        requirements.cpu = cpu;
    }
    Ok(())
}

fn override_resources(spec: &mut OrderSpec, run: RunResources) -> Result<(), Refusal> {
    apply_resources(&mut spec.requirements, run)?;
    spec.overrides = ResourceOverride {
        mem_mb: run.mem_mb,
        cpu: run.cpu,
    };
    Ok(())
}

fn directory_key(root: &Path) -> String {
    let path: PathBuf = root.components().collect();
    let text = path.display().to_string();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Unbound {
    Refuse,
    LeaveOut,
}

struct Shaped {
    profile: Profile,
    requirements: Requirements,
    resolved: Profile,
    zone_steps: BTreeMap<Zone, Vec<StepSpec>>,
    variants: Vec<lr_proto::OrderVariant>,
}

fn shape(
    mut profile: Profile,
    platform: Option<&str>,
    zones: Option<&BTreeSet<Zone>>,
    args: &[(String, String)],
    unbound: Unbound,
) -> Result<Shaped, Refusal> {
    let platform = platform_of(&profile, platform)?;
    if let Some(asked) = zones {
        let names =
            |z: &BTreeSet<Zone>| z.iter().map(|z| z.as_str()).collect::<Vec<_>>().join(", ");
        let mut allowed: BTreeSet<Zone> = profile.zone_steps_effective().keys().copied().collect();
        if let Some(own) = &profile.zones {
            allowed.retain(|z| own.contains(z));
        }
        let had = names(&allowed);
        allowed.retain(|z| asked.contains(z));
        if allowed.is_empty() {
            return Err(invalid(format!(
                "--zones {} names no zone that profile `{}` has steps for; it has: {had}",
                names(asked),
                profile.name
            )));
        }
        profile.zones = Some(allowed);
    }
    let requirements = Requirements::from_profile(&profile, platform.as_deref())
        .map_err(|e| invalid(e.to_string()))?;
    let mut resolved = match &platform {
        Some(p) => resolve_for_platform(&profile, p).map_err(|e| invalid(e.to_string()))?,
        None => profile.clone(),
    };
    let mut zone_steps = resolved.zone_steps_effective();
    if unbound == Unbound::LeaveOut {
        bound_values(&profile.args, args).map_err(|e| invalid(e.to_string()))?;
    }
    let bind = |steps: &mut [StepSpec]| match unbound {
        Unbound::Refuse => bind_args(steps, &profile.args, args),
        Unbound::LeaveOut => {
            for step in steps {
                if bind_args(std::slice::from_mut(step), &profile.args, args).is_err() {
                    step.command.clear();
                }
            }
            Ok(())
        }
    };
    bind(&mut resolved.steps).map_err(|e| invalid(e.to_string()))?;
    if let Some(allowed) = &requirements.zones {
        zone_steps.retain(|z, _| allowed.contains(z));
    }
    let restricted = zones.is_some();
    for (zone, steps) in &mut zone_steps {
        bind(steps).map_err(|e| {
            let hint = if restricted {
                String::new()
            } else {
                format!(
                    "; the zone {zone} of the profile needs it: pass it, or limit the order to zones that do not (`--zones`)"
                )
            };
            invalid(format!("{e}{hint}"))
        })?;
    }
    let mut variants: Vec<lr_proto::OrderVariant> = resolved
        .variants
        .iter()
        .map(|v| lr_proto::OrderVariant {
            name: v.name.clone(),
            when: v.when.clone(),
            programs: v.programs.clone(),
            steps: v.steps.clone(),
        })
        .collect();
    for v in &mut variants {
        bind(&mut v.steps).map_err(|e| invalid(e.to_string()))?;
    }
    Ok(Shaped {
        profile,
        requirements,
        resolved,
        zone_steps,
        variants,
    })
}

/// What an order of `profile` needs from a runner, derived as `submit` derives it: for
/// `platform` (or the only platform the profile lists), within `zones` when given, with `args`
/// bound into the steps and the `--timeout`, `--mem` and `--cpu` of `run` applied.
/// `commands` holds the command of every step, which the broker keeps only for a client
/// limited to named commands. A profile that leaves a value to the run and gets none from
/// `run` gives [`NotDerived::LeftToRun`], as `submit` refuses it.
pub fn order_needs(
    profile: Profile,
    platform: Option<&str>,
    zones: Option<&BTreeSet<Zone>>,
    args: &[(String, String)],
    run: RunResources,
) -> Result<Requirements, NotDerived> {
    needs_of(profile, platform, zones, args, run, Unbound::Refuse)
}

/// [`order_needs`] for a check before any run: a required argument without a value does not
/// stop it, and the commands that need one are left out of `commands`. A given value is still
/// validated and an unknown argument is still refused.
pub fn checked_needs(
    profile: Profile,
    platform: Option<&str>,
    zones: Option<&BTreeSet<Zone>>,
    args: &[(String, String)],
    run: RunResources,
) -> Result<Requirements, NotDerived> {
    needs_of(profile, platform, zones, args, run, Unbound::LeaveOut)
}

fn needs_of(
    profile: Profile,
    platform: Option<&str>,
    zones: Option<&BTreeSet<Zone>>,
    args: &[(String, String)],
    run: RunResources,
    unbound: Unbound,
) -> Result<Requirements, NotDerived> {
    let refused = |Refusal::Invalid(text)| NotDerived::Refused(text);
    let Shaped {
        mut requirements,
        resolved,
        zone_steps,
        variants,
        ..
    } = shape(profile, platform, zones, args, unbound).map_err(refused)?;
    let left = missing_flags(&resolved, run);
    if !left.is_empty() {
        return Err(NotDerived::LeftToRun(left));
    }
    if let Some(t) = run_timeout(resolved.job_timeout_s(), run.timeout_s).map_err(refused)? {
        requirements.timeout_s = t;
    }
    apply_resources(&mut requirements, run).map_err(refused)?;
    requirements.commands = resolved
        .steps
        .iter()
        .chain(zone_steps.values().flatten())
        .chain(variants.iter().flat_map(|v| &v.steps))
        .map(|s| s.command.clone())
        .filter(|c| !c.is_empty())
        .collect();
    Ok(requirements)
}

/// What an order of a profile needs as far as the profile alone tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileNeeds {
    /// The requirements for each platform the profile lists, or the one entry of a profile that
    /// lists none. `commands` holds the commands that need no argument of the submitter.
    pub platforms: Vec<Requirements>,
    /// The flags, such as `--mem`, whose value every run brings; the requirements have 0 for it.
    pub left_to_run: Vec<&'static str>,
}

/// What an order of `profile` needs from a runner whatever its arguments are. An error says why
/// no order of it can be made.
pub fn profile_needs(profile: &Profile) -> Result<ProfileNeeds, String> {
    let listed = listed_platforms(profile);
    let platforms: Vec<Option<&str>> = match listed.is_empty() {
        true => vec![None],
        false => listed.iter().map(|p| Some(p.as_str())).collect(),
    };
    let mut needs = ProfileNeeds {
        platforms: Vec::new(),
        left_to_run: Vec::new(),
    };
    for platform in platforms {
        let mut requirements =
            Requirements::from_profile(profile, platform).map_err(|e| e.to_string())?;
        let resolved = match platform {
            Some(p) => resolve_for_platform(profile, p).map_err(|e| e.to_string())?,
            None => profile.clone(),
        };
        let bound = |step: &StepSpec| {
            let mut step = [step.clone()];
            bind_args(&mut step, &profile.args, &[]).ok()?;
            let [step] = step;
            Some(step.command)
        };
        let mut zone_steps = resolved.zone_steps_effective();
        if let Some(allowed) = &requirements.zones {
            zone_steps.retain(|z, _| allowed.contains(z));
        }
        requirements.commands = zone_steps
            .values()
            .flatten()
            .chain(resolved.variants.iter().flat_map(|v| &v.steps))
            .filter_map(bound)
            .collect();
        for flag in missing_flags(&resolved, RunResources::default()) {
            if !needs.left_to_run.contains(&flag) {
                needs.left_to_run.push(flag);
            }
        }
        needs.platforms.push(requirements);
    }
    Ok(needs)
}

/// The layer files of `dir` as (path, text); a missing folder has none.
pub async fn read_layers(files: &dyn Files, dir: &Path) -> Result<Vec<(String, String)>, String> {
    let names = files.list_files(dir).await.map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for name in names.into_iter().filter(|n| n.ends_with(".toml")) {
        let path = dir.join(name);
        let shown = path.display().to_string();
        let bytes = files.read(&path).await.map_err(|e| e.to_string())?;
        let Some(bytes) = bytes else { continue };
        let text = String::from_utf8(bytes).map_err(|_| format!("{shown} is not UTF-8"))?;
        out.push((shown, text));
    }
    Ok(out)
}

/// Puts the hub layer of the project over `profile`; names the keys set.
async fn layered(
    profile: &mut Profile,
    identity: &Identity,
    root: &Path,
    files: &dyn Files,
    layers: &Path,
) -> Result<(Vec<String>, ResourceLayer), Refusal> {
    let found = read_layers(files, layers).await.map_err(invalid)?;
    let key = project_key(identity, root);
    let picked = pick_layer(&found, &key).map_err(|e| invalid(e.to_string()))?;
    let Some(values) = picked.and_then(|(_, f)| f.profiles.get(&profile.name).cloned()) else {
        return Ok(Default::default());
    };
    let keys = apply_layer(profile, &values)
        .into_iter()
        .map(str::to_string)
        .collect();
    Ok((keys, values))
}

pub(crate) async fn build(
    req: &SubmitRequest,
    files: &dyn Files,
    layers: &Path,
    hub_score: u64,
    now: Timestamp,
) -> Result<Built, Refusal> {
    let id = &req.identity;
    validate_label(&id.label).map_err(|e| invalid(e.to_string()))?;
    checked_dir(&id.cwd).map_err(invalid)?;
    let root: PathBuf = match &id.worktree_root {
        Some(r) => {
            checked_dir(r).map_err(invalid)?;
            r.clone()
        }
        None => id.cwd.clone(),
    };
    let path = root.join(".localrunner").join("profiles.toml");
    let origin = path.display().to_string();
    let bytes = files
        .read(&path)
        .await
        .map_err(|e| invalid(e.to_string()))?
        .ok_or_else(|| {
            invalid(format!(
                "{origin} does not exist: profiles are read from the repository root, or from the current directory outside a repository"
            ))
        })?;
    let mut tree_profile = pick(parse(&bytes, &origin)?, req.profile.as_deref(), &origin)?;
    let (mut hub_values, mut layer) = match req.repo_only {
        true => Default::default(),
        false => layered(&mut tree_profile, id, &root, files, layers).await?,
    };
    let warnings = dropped_zones_warning(&tree_profile)
        .map(|w| format!("warning: {w}"))
        .into_iter()
        .collect();
    let code = WireCode::WorkTree {
        cwd: id.cwd.display().to_string(),
    };
    let Shaped {
        profile,
        mut requirements,
        resolved,
        zone_steps,
        variants,
    } = shape(
        tree_profile,
        req.platform.as_deref(),
        req.zones.as_ref(),
        &req.args,
        Unbound::Refuse,
    )?;
    requirements.exclusive_dir = profile.exclusive_dir.then(|| directory_key(&root));
    let run = RunResources::of(req);
    require_flags(&resolved, run)?;
    hub_values.retain(|key| match key.as_str() {
        "timeout_s" => run.timeout_s.is_none(),
        "mem_mb" => run.mem_mb.is_none(),
        "cpu" => run.cpu.is_none(),
        _ => true,
    });
    requirements.hub_values = hub_values;
    let bound_args =
        lr_core::bound_values(&profile.args, &req.args).map_err(|e| invalid(e.to_string()))?;
    let job_timeout_s = resolved.job_timeout_s();
    let mut spec = OrderSpec {
        profile: profile.name.clone(),
        requirements,
        steps: resolved.steps,
        zone_steps,
        variants,
        enqueued_at: now,
        identity: id.clone(),
        code,
        wanted_priority: None,
        overrides: ResourceOverride::default(),
        args: req.args.clone(),
        bound_args,
        labels: profile.labels.clone(),
        zones_default: req.zones.is_none(),
        disk_retry: Some(DiskRetry {
            after_start: profile.retry_on_disk,
            ..DiskRetry::default()
        }),
        runner_stages: Vec::new(),
    };
    lower_timeout(&mut spec, job_timeout_s, run.timeout_s)?;
    override_resources(&mut spec, run)?;
    if run.timeout_s.is_some() {
        layer.timeout_s = None;
    }
    if run.cpu.is_some() {
        layer.cpu = None;
    }
    spec.requirements.scaling = Scaling::of(&layer, &spec.requirements).map(|mut scaling| {
        scaling.hub_score = hub_score;
        scaling.bench = BENCH_VERSION;
        scaling
    });
    let probe = order_payload(&JobId("probe".into()), &spec);
    if Frame::json(&probe).map_or(true, |f| f.len() > MAX_FRAME_BYTES / 2) {
        return Err(invalid("the order is too large for one protocol frame"));
    }
    Ok(Built {
        project: project_key(id, &root),
        root,
        spec,
        warnings,
    })
}

pub(crate) fn order_payload(job: &JobId, spec: &OrderSpec) -> HubToBroker {
    HubToBroker::Order(Order {
        job: job.clone(),
        seq: 0,
        spec: Box::new(spec.clone()),
    })
}

#[derive(Default)]
pub(crate) struct JobIds {
    last_ms: u64,
    counter: u32,
}

impl JobIds {
    pub(crate) fn above(floor: u64) -> JobIds {
        JobIds {
            last_ms: if floor == 0 {
                0
            } else {
                floor.saturating_add(1)
            },
            counter: 0,
        }
    }

    pub(crate) fn last_ms(&self) -> u64 {
        self.last_ms
    }

    pub(crate) fn time_of(job: &JobId) -> Option<u64> {
        let (ms, _) = job.0.strip_prefix('j')?.split_once('-')?;
        u64::from_str_radix(ms, 16).ok()
    }

    pub(crate) fn next(&mut self, now: Timestamp) -> JobId {
        if now.0 > self.last_ms {
            self.last_ms = now.0;
            self.counter = 0;
        } else {
            self.counter = self.counter.wrapping_add(1);
            if self.counter == 0 {
                self.last_ms = self.last_ms.saturating_add(1);
            }
        }
        JobId(format!("j{:x}-{:x}", self.last_ms, self.counter))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "[profile.good]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"a\"\n[profile.new]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"b\"\nbrand_new_key = 1\n";

    fn parsed() -> ProfileFile {
        parse(FILE.as_bytes(), "profiles.toml").unwrap()
    }

    #[test]
    fn the_good_profile_of_a_file_with_a_broken_one_is_picked() {
        let p = pick(parsed(), Some("good"), "profiles.toml").unwrap();
        assert_eq!(p.name, "good");
    }

    #[test]
    fn the_broken_profile_is_refused_with_its_error() {
        let Refusal::Invalid(text) = pick(parsed(), Some("new"), "profiles.toml").unwrap_err();
        assert!(text.starts_with("profiles.toml: "), "{text}");
        assert!(text.contains("brand_new_key"), "{text}");
    }

    #[test]
    fn without_a_name_both_kinds_are_counted_and_listed() {
        let Refusal::Invalid(text) = pick(parsed(), None, "profiles.toml").unwrap_err();
        assert!(
            text.contains("has 2 profiles; name one: good, new"),
            "{text}"
        );
    }
}
