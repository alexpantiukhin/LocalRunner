use crate::error::ProfileError;
use crate::key_order::KeyOrder;
use crate::model::Zone;
use crate::profile::{
    single_step, PlatformOverride, Profile, ProfileVariant, Program, StepSpec, VariantWhen,
    ZoneSteps,
};
use crate::profile_args::{build_args, RawArg};
use crate::program::ProgramReq;
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

#[derive(Deserialize)]
struct RawFile {
    #[serde(default)]
    profile: BTreeMap<String, toml::Value>,
    #[serde(default)]
    needs: BTreeMap<String, toml::Value>,
    #[serde(default)]
    defaults: RawDefaults,
    #[serde(default)]
    snippet: BTreeMap<String, String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawDefaults {
    prelude: Option<String>,
}

/// Replaces every `command` string under `value` with what `rewrite` makes of its field path and text.
fn rewrite_commands(
    value: &mut toml::Value,
    at: &str,
    rewrite: &impl Fn(&str, &str) -> Result<String, ProfileError>,
) -> Result<(), ProfileError> {
    match value {
        toml::Value::Table(t) => {
            for (key, v) in t.iter_mut() {
                let field = match at {
                    "" => key.clone(),
                    _ => format!("{at}.{key}"),
                };
                match (key.as_str(), &mut *v) {
                    ("command", toml::Value::String(c)) => *c = rewrite(&field, c)?,
                    _ => rewrite_commands(v, &field, rewrite)?,
                }
            }
        }
        toml::Value::Array(a) => {
            for (i, v) in a.iter_mut().enumerate() {
                rewrite_commands(v, &format!("{at}[{i}]"), rewrite)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A reference to a snippet; anything else after `{@`, a PowerShell `{@(1)}` for one, is left alone.
static SNIPPET_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{@([A-Za-z0-9_-]+)\}").expect("a valid pattern"));

fn check_snippets(snippets: &BTreeMap<String, String>) -> Result<(), ProfileError> {
    for (name, text) in snippets {
        if let Some(inner) = SNIPPET_REF.find(text) {
            return Err(ProfileError::Syntax(format!(
                "snippet `{name}` refers to `{}`: a snippet cannot use a snippet",
                inner.as_str()
            )));
        }
    }
    Ok(())
}

fn expand_snippets(
    profile: &str,
    field: &str,
    command: &str,
    snippets: &BTreeMap<String, String>,
) -> Result<String, ProfileError> {
    let bad = |reason: String| ProfileError::invalid(profile, field, reason);
    let mut out = String::new();
    let mut done = 0;
    for found in SNIPPET_REF.captures_iter(command) {
        let (reference, [name]) = found.extract();
        let text = snippets.get(name).ok_or_else(|| {
            bad(format!(
                "unknown snippet `{name}`: add `{name} = \"...\"` to [snippet]"
            ))
        })?;
        let start = found.get_match().start();
        out.push_str(&command[done..start]);
        out.push_str(text);
        done = start + reference.len();
    }
    out.push_str(&command[done..]);
    Ok(out)
}

#[derive(Deserialize, Clone)]
#[serde(untagged)]
enum RawProgram {
    Name(String),
    Full { name: String, check: Option<String> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    name: String,
    command: String,
    timeout_s: Option<u64>,
    mem_mb: Option<u64>,
    cpu: Option<u32>,
    tags: Option<Vec<String>>,
    #[serde(default)]
    secrets: Vec<String>,
    #[serde(default)]
    continue_on_failure: bool,
    #[serde(default)]
    requires_env: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVariant {
    command: Option<String>,
    steps: Option<Vec<RawStep>>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawWhen {
    zone: Option<Vec<String>>,
    platforms: Option<Vec<String>>,
    tags: Option<Vec<String>>,
    programs: Option<Vec<String>>,
    runner: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfileVariant {
    when: Option<RawWhen>,
    programs: Option<Vec<RawProgram>>,
    command: Option<String>,
    steps: Option<Vec<RawStep>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawZone {
    Max(String),
    Variants(BTreeMap<String, RawVariant>),
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawOverride {
    command: Option<String>,
    steps: Option<Vec<RawStep>>,
    timeout_s: Option<u64>,
    mem_mb: Option<u64>,
    cpu: Option<u32>,
    disk_mb: Option<u64>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
struct RawNeeds {
    timeout_s: Option<u64>,
    mem_mb: Option<u64>,
    cpu: Option<u32>,
    disk_mb: Option<u64>,
    programs: Option<Vec<RawProgram>>,
    tags: Option<Vec<String>>,
    exclusive: Option<Vec<String>>,
    exclusive_dir: Option<bool>,
    cache: Option<Vec<String>>,
    services: Option<Vec<String>>,
    secrets: Option<Vec<String>>,
    requires_env: Option<Vec<String>>,
    zone: Option<String>,
    zones: Option<Vec<String>>,
    platforms: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    needs: Option<String>,
    labels: Option<Vec<String>>,
    command: Option<String>,
    steps: Option<Vec<RawStep>>,
    timeout_s: Option<u64>,
    full: Option<String>,
    #[serde(default)]
    retry_on_disk: bool,
    mem_mb: Option<u64>,
    cpu: Option<u32>,
    disk_mb: Option<u64>,
    programs: Option<Vec<RawProgram>>,
    tags: Option<Vec<String>>,
    exclusive: Option<Vec<String>>,
    exclusive_dir: Option<bool>,
    cache: Option<Vec<String>>,
    services: Option<Vec<String>>,
    secrets: Option<Vec<String>>,
    requires_env: Option<Vec<String>>,
    zone: Option<RawZone>,
    zones: Option<Vec<String>>,
    platforms: Option<Vec<String>>,
    #[serde(default)]
    platform: BTreeMap<String, RawOverride>,
    #[serde(default)]
    variant: BTreeMap<String, RawProfileVariant>,
    #[serde(default)]
    args: BTreeMap<String, RawArg>,
}

impl RawNeeds {
    fn over(self, base: &RawNeeds) -> RawNeeds {
        let base = base.clone();
        RawNeeds {
            timeout_s: self.timeout_s.or(base.timeout_s),
            mem_mb: self.mem_mb.or(base.mem_mb),
            cpu: self.cpu.or(base.cpu),
            disk_mb: self.disk_mb.or(base.disk_mb),
            programs: self.programs.or(base.programs),
            tags: self.tags.or(base.tags),
            exclusive: self.exclusive.or(base.exclusive),
            exclusive_dir: self.exclusive_dir.or(base.exclusive_dir),
            cache: self.cache.or(base.cache),
            services: self.services.or(base.services),
            secrets: self.secrets.or(base.secrets),
            requires_env: self.requires_env.or(base.requires_env),
            zone: self.zone.or(base.zone),
            zones: self.zones.or(base.zones),
            platforms: self.platforms.or(base.platforms),
        }
    }
}

/// The top-level keys of a profiles file other than `profile`, `needs`, `defaults` and `snippet`, sorted; the parser ignores them.
pub fn ignored_sections(text: &str) -> Result<Vec<String>, ProfileError> {
    let table: toml::Table =
        toml::from_str(text).map_err(|e| ProfileError::Syntax(e.to_string()))?;
    let mut keys: Vec<String> = table
        .keys()
        .filter(|k| !matches!(k.as_str(), "profile" | "needs" | "defaults" | "snippet"))
        .cloned()
        .collect();
    keys.sort();
    Ok(keys)
}

/// The argument names any `[profile.X.args.name]` of the file declares, also in a profile that
/// cannot be used.
pub fn declared_arg_names(text: &str) -> Result<BTreeSet<String>, ProfileError> {
    let file: RawFile = toml::from_str(text).map_err(|e| ProfileError::Syntax(e.to_string()))?;
    Ok(file
        .profile
        .values()
        .filter_map(|p| p.get("args").and_then(toml::Value::as_table))
        .flat_map(|args| args.keys().cloned())
        .collect())
}

/// A profile of the file that cannot be used, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenProfile {
    /// Profile name.
    pub name: String,
    /// What is wrong with it.
    pub error: ProfileError,
}

/// The profiles of a file that can be used and the ones that cannot.
#[derive(Debug, Clone, Default)]
pub struct ProfileFile {
    /// Valid profiles ordered by name.
    pub profiles: Vec<Profile>,
    /// Profiles with an error, ordered by name.
    pub broken: Vec<BrokenProfile>,
    /// Errors of `[needs.<name>]` sets; a profile that uses a broken set is in `broken` too.
    pub broken_needs: Vec<ProfileError>,
}

/// Parses `.localrunner/profiles.toml` into validated profiles ordered by name; the first
/// broken profile fails the whole file.
pub fn parse_profiles(text: &str) -> Result<Vec<Profile>, ProfileError> {
    let file = parse_profile_file(text)?;
    if let Some(e) = file.broken_needs.into_iter().next() {
        return Err(e);
    }
    match file.broken.into_iter().next() {
        Some(b) => Err(b.error),
        None => Ok(file.profiles),
    }
}

/// Parses every profile of the file on its own: an error in one profile (an unknown key of a
/// newer release, a typo) leaves the others usable. Only an error of the file as a whole
/// (invalid TOML, an unknown snippet, a snippet that uses a snippet) fails the call.
pub fn parse_profile_file(text: &str) -> Result<ProfileFile, ProfileError> {
    let file: RawFile = toml::from_str(text).map_err(|e| ProfileError::Syntax(e.to_string()))?;
    let order: KeyOrder = toml::from_str(text).map_err(|e| ProfileError::Syntax(e.to_string()))?;
    check_snippets(&file.snippet)?;
    let mut sets: BTreeMap<String, Result<RawNeeds, ProfileError>> = BTreeMap::new();
    for (name, value) in file.needs {
        let raw: Result<RawNeeds, ProfileError> = value.try_into().map_err(|e: toml::de::Error| {
            ProfileError::invalid(&format!("needs.{name}"), &error_key(&e), e.to_string())
        });
        sets.insert(name, raw);
    }
    let mut profiles = Vec::new();
    let mut broken = Vec::new();
    let prelude = file.defaults.prelude.filter(|p| !p.trim().is_empty());
    for (name, mut value) in file.profile {
        if let Some(p) = &prelude {
            rewrite_commands(&mut value, "", &|_, c| Ok(format!("{p}\n{c}")))?;
        }
        rewrite_commands(&mut value, "", &|field, c| {
            expand_snippets(&name, field, c, &file.snippet)
        })?;
        match build_one(&name, value, &sets) {
            Ok(mut p) => {
                let declared = order.at(&["profile", &name, "args"]);
                p.args
                    .sort_by_key(|a| declared.iter().position(|d| *d == a.name));
                profiles.push(p);
            }
            Err(error) => broken.push(BrokenProfile { name, error }),
        }
    }
    for (name, error) in check_full(&profiles, &broken) {
        profiles.retain(|p| p.name != name);
        broken.push(BrokenProfile { name, error });
    }
    broken.sort_by(|a, b| a.name.cmp(&b.name));
    let broken_needs = sets.into_values().filter_map(Result::err).collect();
    Ok(ProfileFile {
        profiles,
        broken,
        broken_needs,
    })
}

fn build_one(
    name: &str,
    value: toml::Value,
    sets: &BTreeMap<String, Result<RawNeeds, ProfileError>>,
) -> Result<Profile, ProfileError> {
    check_zone_variant_keys(name, &value)?;
    check_variant_keys(name, &value)?;
    let raw: RawProfile = value
        .try_into()
        .map_err(|e: toml::de::Error| ProfileError::invalid(name, "", with_version_hint(&e)))?;
    build(name.to_string(), raw, sets)
}

/// `full = "<profile>"` names another profile that declares the job timeout, the memory and
/// the CPU, and is not a narrow one itself. Returns the profiles whose link is wrong.
fn check_full(profiles: &[Profile], broken: &[BrokenProfile]) -> Vec<(String, ProfileError)> {
    profiles
        .iter()
        .filter_map(|p| {
            check_full_of(p, profiles, broken)
                .err()
                .map(|e| (p.name.clone(), e))
        })
        .collect()
}

fn check_full_of(
    p: &Profile,
    profiles: &[Profile],
    broken: &[BrokenProfile],
) -> Result<(), ProfileError> {
    let Some(full) = &p.full else {
        return Ok(());
    };
    let bad = |reason: String| Err(ProfileError::invalid(&p.name, "full", reason));
    if full == &p.name {
        return bad("a profile cannot be its own full run".into());
    }
    if broken.iter().any(|b| &b.name == full) {
        return bad(format!("profile `{full}` has an error of its own"));
    }
    let Some(target) = profiles.iter().find(|x| &x.name == full) else {
        return bad(format!("unknown profile `{full}`"));
    };
    if target.full.is_some() {
        return bad(format!(
            "`{full}` is itself linked by `full`: name the profile of the full run"
        ));
    }
    let u = target.undeclared();
    if !u.is_empty() {
        let mut lacks = Vec::new();
        for (missing, key) in [(u.timeout, "timeout_s"), (u.mem, "mem_mb"), (u.cpu, "cpu")] {
            if missing {
                lacks.push(key);
            }
        }
        return bad(format!(
            "`{full}` must declare {} to bound this profile",
            lacks.join(", ")
        ));
    }
    Ok(())
}

/// A zone variant takes only `command` or `steps`: names the other key instead of the
/// internal "did not match any variant" of the untagged `zone` value.
fn check_zone_variant_keys(name: &str, profile: &toml::Value) -> Result<(), ProfileError> {
    let Some(zones) = profile.get("zone").and_then(toml::Value::as_table) else {
        return Ok(());
    };
    for (zone, variant) in zones {
        let Some(table) = variant.as_table() else {
            continue;
        };
        if let Some(key) = table
            .keys()
            .find(|k| !matches!(k.as_str(), "command" | "steps"))
        {
            return Err(ProfileError::invalid(
                name,
                &format!("zone.{zone}"),
                format!(
                    "unknown key `{key}` (a zone variant takes only `command` or `steps`; the rest comes from the profile)"
                ),
            ));
        }
    }
    Ok(())
}

/// A variant takes `when`, `programs`, `command` or `steps`, and `when` takes `zone`, `platforms`, `tags`,
/// `programs` and `runner`: names the other key.
fn check_variant_keys(name: &str, profile: &toml::Value) -> Result<(), ProfileError> {
    let Some(variants) = profile.get("variant").and_then(toml::Value::as_table) else {
        return Ok(());
    };
    for (variant, def) in variants {
        let Some(table) = def.as_table() else {
            continue;
        };
        let field = format!("variant.{variant}");
        if let Some(key) = table
            .keys()
            .find(|k| !matches!(k.as_str(), "when" | "programs" | "command" | "steps"))
        {
            return Err(ProfileError::invalid(
                name,
                &field,
                format!("unknown key `{key}` (a variant takes `when`, `programs`, `command` or `steps`)"),
            ));
        }
        let Some(when) = table.get("when").and_then(toml::Value::as_table) else {
            continue;
        };
        if when.contains_key("os") {
            return Err(ProfileError::invalid(
                name,
                &format!("{field}.when"),
                "`os` is not a key of `when`: use `platforms`",
            ));
        }
        if let Some(key) = when.keys().find(|k| {
            !matches!(
                k.as_str(),
                "zone" | "platforms" | "tags" | "programs" | "runner"
            )
        }) {
            return Err(ProfileError::invalid(
                name,
                &format!("{field}.when"),
                format!(
                    "unknown key `{key}` (`when` takes `zone`, `platforms`, `tags`, `programs` and `runner`, each a list)"
                ),
            ));
        }
    }
    Ok(())
}

fn build_profile_variants(
    profile: &str,
    timeout_s: u64,
    raw: BTreeMap<String, RawProfileVariant>,
) -> Result<Vec<ProfileVariant>, ProfileError> {
    let mut out = Vec::new();
    for (key, v) in raw {
        let field = format!("variant.{key}");
        let w = v.when.unwrap_or_default();
        let zones = w
            .zone
            .unwrap_or_default()
            .iter()
            .map(|z| z.parse::<Zone>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|r| ProfileError::invalid(profile, &format!("{field}.when.zone"), r))?;
        let when = VariantWhen {
            zones,
            platforms: w.platforms.unwrap_or_default(),
            tags: w.tags.unwrap_or_default(),
            programs: program_names(
                profile,
                &format!("{field}.when.programs"),
                w.programs.unwrap_or_default(),
            )?,
            runners: w.runner.unwrap_or_default(),
        };
        let programs = v
            .programs
            .map(|list| build_programs(profile, &format!("{field}.programs"), list))
            .transpose()?;
        let (steps, from_command) = match (v.command, v.steps) {
            (Some(_), Some(_)) => {
                return Err(ProfileError::invalid(
                    profile,
                    &format!("{field}.command"),
                    "`command` and `steps` are mutually exclusive",
                ))
            }
            (None, None) => {
                return Err(ProfileError::invalid(
                    profile,
                    &field,
                    "either `command` or `steps` is required",
                ))
            }
            (Some(c), None) => (
                vec![single_step(
                    non_empty(profile, &format!("{field}.command"), c)?,
                    timeout_s,
                )],
                true,
            ),
            (None, Some(s)) => (build_steps(profile, &format!("{field}.steps"), s)?, false),
        };
        out.push(ProfileVariant {
            name: key,
            when,
            programs,
            steps,
            from_command,
        });
    }
    Ok(out)
}

fn build(
    name: String,
    raw: RawProfile,
    sets: &BTreeMap<String, Result<RawNeeds, ProfileError>>,
) -> Result<Profile, ProfileError> {
    let (max_zone, variants) = match raw.zone {
        Some(RawZone::Max(z)) => (Some(z), BTreeMap::new()),
        Some(RawZone::Variants(v)) => (None, v),
        None => (None, BTreeMap::new()),
    };
    let own = RawNeeds {
        timeout_s: raw.timeout_s,
        mem_mb: raw.mem_mb,
        cpu: raw.cpu,
        disk_mb: raw.disk_mb,
        programs: raw.programs,
        tags: raw.tags,
        exclusive: raw.exclusive,
        exclusive_dir: raw.exclusive_dir,
        cache: raw.cache,
        services: raw.services,
        secrets: raw.secrets,
        requires_env: raw.requires_env,
        zone: max_zone,
        zones: raw.zones,
        platforms: raw.platforms,
    };
    let needs = match &raw.needs {
        Some(set) => {
            let base = sets
                .get(set)
                .ok_or_else(|| {
                    ProfileError::invalid(&name, "needs", format!("unknown needs set `{set}`"))
                })?
                .as_ref()
                .map_err(Clone::clone)?;
            own.over(base)
        }
        None => own,
    };
    let declared_timeout = positive(&name, "timeout_s", needs.timeout_s)?;
    let timeout_s = declared_timeout.unwrap_or(0);
    let zone_steps = build_variants(&name, timeout_s, variants)?;
    let profile_variants = build_profile_variants(&name, timeout_s, raw.variant)?;
    let common = raw.command.is_some() || raw.steps.is_some();
    let (steps, from_command) = match (raw.command, raw.steps) {
        (Some(_), Some(_)) => {
            return Err(ProfileError::invalid(
                &name,
                "command",
                "`command` and `steps` are mutually exclusive",
            ))
        }
        (None, None) => match zone_steps
            .values()
            .next()
            .map(|f| (f.steps.clone(), f.from_command))
            .or_else(|| {
                profile_variants
                    .first()
                    .map(|f| (f.steps.clone(), f.from_command))
            }) {
            Some(first) => first,
            None => {
                return Err(ProfileError::invalid(
                    &name,
                    "command",
                    "either `command` or `steps` is required",
                ))
            }
        },
        (Some(c), None) => (
            vec![single_step(non_empty(&name, "command", c)?, timeout_s)],
            true,
        ),
        (None, Some(s)) => (build_steps(&name, "steps", s)?, false),
    };
    check_variant_names(&name, common.then_some(&steps), &zone_steps)?;
    let reference: Vec<String> = steps.iter().map(|s| s.name.clone()).collect();
    for v in &profile_variants {
        if v.steps.iter().map(|s| s.name.clone()).collect::<Vec<_>>() != reference {
            return Err(ProfileError::invalid(
                &name,
                &format!("variant.{}", v.name),
                steps_mismatch(
                    &format!("variant.{}", v.name),
                    "the common steps",
                    &v.steps,
                    &steps,
                ),
            ));
        }
    }
    let zones_listed = needs.zones.is_some();
    let zones = match (needs.zone, needs.zones) {
        (Some(_), Some(_)) => {
            return Err(ProfileError::invalid(
                &name,
                "zones",
                "`zone` and `zones` are mutually exclusive",
            ))
        }
        (Some(z), None) => Some(Zone::up_to(
            z.parse::<Zone>()
                .map_err(|r| ProfileError::invalid(&name, "zone", r))?,
        )),
        (None, Some(list)) => Some(
            list.iter()
                .map(|z| z.parse::<Zone>())
                .collect::<Result<_, _>>()
                .map_err(|r| ProfileError::invalid(&name, "zones", r))?,
        ),
        (None, None) if common => {
            return Err(ProfileError::invalid(
                &name,
                "zones",
                "a profile with `command` or `steps` must name its zones, for example zones = [\"local\", \"shared\"] (every zone: [\"local\", \"shared\", \"lan\", \"remote\"])",
            ))
        }
        (None, None) => None,
    };
    let mut overrides = BTreeMap::new();
    for (platform, o) in raw.platform {
        let field = format!("platform.{platform}");
        overrides.insert(platform, build_override(&name, &field, o)?);
    }
    let args = build_args(&name, raw.args)?;
    let labels = build_labels(&name, raw.labels)?;
    Ok(Profile {
        labels,
        platforms: needs.platforms.unwrap_or_default(),
        timeout_s: declared_timeout,
        full: raw.full,
        retry_on_disk: raw.retry_on_disk,
        mem_mb: needs.mem_mb,
        cpu: needs.cpu,
        disk_mb: needs.disk_mb,
        programs: build_programs(&name, "programs", needs.programs.unwrap_or_default())?,
        tags: needs.tags.unwrap_or_default(),
        exclusive: needs.exclusive.unwrap_or_default(),
        exclusive_dir: needs.exclusive_dir.unwrap_or_default(),
        cache: needs.cache.unwrap_or_default(),
        services: needs.services.unwrap_or_default(),
        secrets: needs.secrets.unwrap_or_default(),
        requires_env: needs.requires_env.unwrap_or_default(),
        zones,
        zones_listed,
        steps,
        from_command,
        common,
        zone_steps,
        variants: profile_variants,
        platform_overrides: overrides,
        args,
        name,
    })
}

fn build_variants(
    profile: &str,
    timeout_s: u64,
    raw: BTreeMap<String, RawVariant>,
) -> Result<BTreeMap<Zone, ZoneSteps>, ProfileError> {
    let mut out = BTreeMap::new();
    for (key, v) in raw {
        let field = format!("zone.{key}");
        let zone = key
            .parse::<Zone>()
            .map_err(|r| ProfileError::invalid(profile, &field, r))?;
        let (steps, from_command) = match (v.command, v.steps) {
            (Some(_), Some(_)) => {
                return Err(ProfileError::invalid(
                    profile,
                    &format!("{field}.command"),
                    "`command` and `steps` are mutually exclusive",
                ))
            }
            (None, None) => {
                return Err(ProfileError::invalid(
                    profile,
                    &field,
                    "either `command` or `steps` is required",
                ))
            }
            (Some(c), None) => (
                vec![single_step(
                    non_empty(profile, &format!("{field}.command"), c)?,
                    timeout_s,
                )],
                true,
            ),
            (None, Some(s)) => (build_steps(profile, &format!("{field}.steps"), s)?, false),
        };
        out.insert(
            zone,
            ZoneSteps {
                steps,
                from_command,
            },
        );
    }
    Ok(out)
}

fn check_variant_names(
    profile: &str,
    common: Option<&Vec<StepSpec>>,
    variants: &BTreeMap<Zone, ZoneSteps>,
) -> Result<(), ProfileError> {
    let mut reference: Option<(&str, &Vec<StepSpec>)> = common.map(|c| ("the common steps", c));
    for (zone, v) in variants {
        match reference {
            Some((who, r)) if !same_names(r, &v.steps) => {
                return Err(ProfileError::invalid(
                    profile,
                    &format!("zone.{zone}"),
                    steps_mismatch(&format!("zone.{zone}"), who, &v.steps, r),
                ))
            }
            Some(_) => {}
            None => reference = Some(("the steps of the first zone variant", &v.steps)),
        }
    }
    Ok(())
}

fn same_names(a: &[StepSpec], b: &[StepSpec]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.name == y.name)
}

/// The message of a variant whose step names differ from the reference steps: both lists are
/// named, and a profile with only `command` is told that its one step is called `run`.
fn steps_mismatch(variant: &str, who: &str, found: &[StepSpec], expected: &[StepSpec]) -> String {
    let list = |s: &[StepSpec]| {
        format!(
            "[{}]",
            s.iter()
                .map(|x| x.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "{variant} has steps {}; {who} are {}; the steps of every variant must have the same names, in the same order (a single `command` is one step named `run`)",
        list(found),
        list(expected)
    )
}

fn program_names(
    profile: &str,
    field: &str,
    names: Vec<String>,
) -> Result<Vec<String>, ProfileError> {
    for name in &names {
        ProgramReq::parse(name).map_err(|r| ProfileError::invalid(profile, field, r))?;
    }
    Ok(names)
}

fn build_programs(
    profile: &str,
    field: &str,
    raw: Vec<RawProgram>,
) -> Result<Vec<Program>, ProfileError> {
    let programs: Vec<Program> = raw.into_iter().map(program).collect();
    program_names(
        profile,
        field,
        programs.iter().map(|p| p.name.clone()).collect(),
    )?;
    Ok(programs)
}

fn program(raw: RawProgram) -> Program {
    match raw {
        RawProgram::Name(name) => Program { name, check: None },
        RawProgram::Full { name, check } => Program { name, check },
    }
}

fn positive(profile: &str, field: &str, v: Option<u64>) -> Result<Option<u64>, ProfileError> {
    match v {
        Some(0) => Err(ProfileError::invalid(
            profile,
            field,
            "must be greater than zero",
        )),
        other => Ok(other),
    }
}

fn build_labels(profile: &str, v: Option<Vec<String>>) -> Result<Vec<String>, ProfileError> {
    let mut out = std::collections::BTreeSet::new();
    for label in v.unwrap_or_default() {
        out.insert(non_empty(profile, "labels", label.trim().to_string())?);
    }
    Ok(out.into_iter().collect())
}

fn non_empty(profile: &str, field: &str, v: String) -> Result<String, ProfileError> {
    if v.trim().is_empty() {
        Err(ProfileError::invalid(profile, field, "must not be empty"))
    } else {
        Ok(v)
    }
}

fn build_override(
    profile: &str,
    field: &str,
    o: RawOverride,
) -> Result<PlatformOverride, ProfileError> {
    if o.command.is_some() && o.steps.is_some() {
        return Err(ProfileError::invalid(
            profile,
            &format!("{field}.command"),
            "`command` and `steps` are mutually exclusive",
        ));
    }
    Ok(PlatformOverride {
        command: o
            .command
            .map(|c| non_empty(profile, &format!("{field}.command"), c))
            .transpose()?,
        steps: o
            .steps
            .map(|s| build_steps(profile, &format!("{field}.steps"), s))
            .transpose()?,
        timeout_s: positive(profile, &format!("{field}.timeout_s"), o.timeout_s)?,
        mem_mb: o.mem_mb,
        cpu: o.cpu,
        disk_mb: o.disk_mb,
    })
}

fn build_steps(
    profile: &str,
    field: &str,
    raw: Vec<RawStep>,
) -> Result<Vec<StepSpec>, ProfileError> {
    if raw.is_empty() {
        return Err(ProfileError::invalid(
            profile,
            field,
            "must contain at least one step",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for (i, s) in raw.iter().enumerate() {
        if !seen.insert(s.name.clone()) {
            return Err(ProfileError::invalid(
                profile,
                &format!("{field}[{i}].name"),
                format!("duplicate step name `{}`", s.name),
            ));
        }
    }
    raw.into_iter()
        .enumerate()
        .map(|(i, s)| {
            let at = format!("{field}[{i}]");
            let timeout_s = positive(profile, &format!("{at}.timeout_s"), s.timeout_s)?
                .ok_or_else(|| {
                    ProfileError::invalid(profile, &format!("{at}.timeout_s"), "required")
                })?;
            Ok(StepSpec {
                name: s.name,
                command: non_empty(profile, &format!("{at}.command"), s.command)?,
                timeout_s,
                mem_mb: s.mem_mb,
                cpu: s.cpu,
                tags: s.tags,
                secrets: s.secrets,
                continue_on_failure: s.continue_on_failure,
                requires_env: s.requires_env,
            })
        })
        .collect()
}

/// The release that introduced a profile field, for the fields added after 0.4.0; an older
/// installation that meets one names the release to upgrade to. Add a line for every new field.
const FIELD_SINCE: &[(&str, &str)] = &[
    ("labels", "0.5.0"),
    ("zones", "0.6.0"),
    ("variant", "0.12.0"),
    ("full", "0.15.0"),
    ("retry_on_disk", "0.34.0"),
    ("exclusive_dir", "0.39.0"),
];

/// The version that introduced `field`, when the table knows it.
pub fn field_since(field: &str) -> Option<&'static str> {
    FIELD_SINCE
        .iter()
        .find(|(f, _)| *f == field)
        .map(|(_, v)| *v)
}

/// The message of a TOML error; for an unknown field it adds which release brought the field, or
/// that a newer release may know it.
pub(crate) fn with_version_hint(e: &toml::de::Error) -> String {
    let text = e.to_string();
    if !e.message().starts_with("unknown field") {
        return text;
    }
    let hint = match field_since(&error_key(e)) {
        Some(v) => format!("the field is known since localrunner {v}: upgrade localrunner"),
        None => "a typo, or a field of a release newer than this one: check the name, or upgrade localrunner"
            .to_string(),
    };
    format!("{text}\n{hint}")
}

fn error_key(e: &toml::de::Error) -> String {
    let msg = e.message();
    msg.split('`')
        .nth(1)
        .map(str::to_string)
        .unwrap_or_default()
}
