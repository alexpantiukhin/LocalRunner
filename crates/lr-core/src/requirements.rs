use crate::error::ProfileError;
use crate::matching::Capabilities;
use crate::model::Zone;
use crate::profile::{resolve_for_platform, Profile, Program, VariantWhen};
use crate::scaling::Scaling;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Opaque reference to the machine of the client, assigned by the broker from
/// the local IPC peer; a runner holding an equal reference is "the same machine".
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MachineRef(pub String);

/// One variant of the profile as the choice of a runner sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariantPrograms {
    /// Which runners take the variant.
    pub when: VariantWhen,
    /// The programs those runners must have instead of the ones of the profile; `None` keeps
    /// the ones of the profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub programs: Option<Vec<Program>>,
}

/// What a job needs from a runner (spec 4), derived from a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WireRequirements")]
pub struct Requirements {
    /// The single platform of the job, if the profile names one.
    pub platform: Option<String>,
    /// Job timeout in seconds.
    pub timeout_s: u64,
    /// Memory in MB: the maximum over steps.
    pub mem_mb: u64,
    /// CPU count: the maximum over steps.
    pub cpu: u32,
    /// Disk in MB.
    pub disk_mb: u64,
    /// Programs that must exist on the runner.
    pub programs: Vec<Program>,
    /// Tags held for the run: the union over profile and steps.
    pub tags: BTreeSet<String>,
    /// Tags nobody else may hold meanwhile.
    pub exclusive: BTreeSet<String>,
    /// Services the runner must offer.
    pub services: Vec<String>,
    /// Secret names requested by the job or any step.
    pub secrets: BTreeSet<String>,
    /// Environment variable names a runner must provide; absent from senders of an earlier minor
    /// version.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub env: BTreeSet<String>,
    /// Named caches.
    pub cache: Vec<String>,
    /// Zones a runner may be in relative to the client; `None` allows every zone. The profile
    /// and the order's `--zones` already narrowed it to the zones the profile has steps for.
    pub zones: Option<BTreeSet<Zone>>,
    /// Command names the runner must declare: the broker fills them from the steps of a client
    /// limited to named commands (`[commands] mode = "named"`, spec 3.5) and empties them for any
    /// other client; absent from senders of an earlier minor version.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub commands: BTreeSet<String>,
    /// For a zone whose steps come only from profile variants: the filters of those variants. A
    /// runner in such a zone must fit one of them; absent from senders that know no variants.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variant_gate: BTreeMap<Zone, Vec<VariantWhen>>,
    /// Every variant of the profile in the order they are tried, when at least one of them has
    /// its own programs; empty otherwise and absent from senders of an earlier minor version.
    /// [`Requirements::programs_for`] reads it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variant_programs: Vec<VariantPrograms>,
    /// Opaque key of the client's directory for an order that must not share it: in the zones
    /// that work in that directory, orders of one machine with an equal key run one at a time.
    /// The sender fills it; absent from senders of an earlier minor version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive_dir: Option<String>,
    /// The keys the hub layer set over the profile, for display only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hub_values: Vec<String>,
    /// Formulas of the hub layer that depend on the speed of the runner; `timeout_s` and `cpu`
    /// hold the values of speed 1 until [`Requirements::for_runner`]. Absent from senders of an
    /// earlier minor version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaling: Option<Box<Scaling>>,
}

/// [`Requirements`] as it is read: a record written before zones were a collection carries the
/// farthest allowed zone as `max_zone`, which becomes the zones from the nearest up to it.
#[derive(Deserialize)]
struct WireRequirements {
    platform: Option<String>,
    timeout_s: u64,
    mem_mb: u64,
    cpu: u32,
    disk_mb: u64,
    programs: Vec<Program>,
    tags: BTreeSet<String>,
    exclusive: BTreeSet<String>,
    services: Vec<String>,
    secrets: BTreeSet<String>,
    #[serde(default)]
    env: BTreeSet<String>,
    cache: Vec<String>,
    #[serde(default)]
    zones: Option<BTreeSet<Zone>>,
    #[serde(default)]
    max_zone: Option<Zone>,
    #[serde(default)]
    commands: BTreeSet<String>,
    #[serde(default)]
    variant_gate: BTreeMap<Zone, Vec<VariantWhen>>,
    #[serde(default)]
    variant_programs: Vec<VariantPrograms>,
    #[serde(default)]
    exclusive_dir: Option<String>,
    #[serde(default)]
    hub_values: Vec<String>,
    #[serde(default)]
    scaling: Option<Box<Scaling>>,
}

impl From<WireRequirements> for Requirements {
    fn from(w: WireRequirements) -> Requirements {
        Requirements {
            platform: w.platform,
            timeout_s: w.timeout_s,
            mem_mb: w.mem_mb,
            cpu: w.cpu,
            disk_mb: w.disk_mb,
            programs: w.programs,
            tags: w.tags,
            exclusive: w.exclusive,
            services: w.services,
            secrets: w.secrets,
            env: w.env,
            cache: w.cache,
            zones: w.zones.or_else(|| w.max_zone.map(Zone::up_to)),
            commands: w.commands,
            variant_gate: w.variant_gate,
            variant_programs: w.variant_programs,
            exclusive_dir: w.exclusive_dir,
            hub_values: w.hub_values,
            scaling: w.scaling,
        }
    }
}

fn unique(programs: &[Program]) -> Vec<Program> {
    let mut out: Vec<Program> = Vec::new();
    for program in programs {
        if !out.iter().any(|x| x.name == program.name) {
            out.push(program.clone());
        }
    }
    out
}

impl Requirements {
    /// The programs the runner named `runner` in `zone` with `caps` must have: the ones of the
    /// first variant it matches when that variant has its own, else the ones of the profile.
    pub fn programs_for(&self, zone: Zone, caps: &Capabilities, runner: &str) -> &[Program] {
        self.variant_programs
            .iter()
            .find(|v| {
                v.when.matches(
                    zone,
                    &caps.platforms,
                    &caps.tags,
                    &caps.programs,
                    &caps.program_versions,
                    runner,
                )
            })
            .and_then(|v| v.programs.as_deref())
            .unwrap_or(&self.programs)
    }

    /// Whether the order may run only in the `local` zone: with the client, over the local IPC
    /// of its OS user.
    pub fn local_only(&self) -> bool {
        self.zones
            .as_ref()
            .is_some_and(|z| z.len() == 1 && z.contains(&Zone::Local))
    }

    /// Derives the requirements of a job from `profile`; with a `platform` the profile is
    /// resolved for it first.
    pub fn from_profile(
        profile: &Profile,
        platform: Option<&str>,
    ) -> Result<Requirements, ProfileError> {
        let p = match platform {
            Some(name) => resolve_for_platform(profile, name)?,
            None => profile.clone(),
        };
        let zone_steps = p.zone_steps_effective();
        let mut zones: BTreeSet<Zone> = zone_steps.keys().copied().collect();
        if let Some(allowed) = &p.zones {
            zones.retain(|z| allowed.contains(z));
        }
        if zones.is_empty() {
            return Err(ProfileError::Invalid {
                profile: profile.name.clone(),
                field: "zones".into(),
                reason: "no zone is both allowed and has steps".into(),
            });
        }
        let zones = Some(zones);
        let mut mem_mb = 0;
        let mut cpu = 0;
        let mut tags: BTreeSet<String> = p.tags.iter().cloned().collect();
        let mut secrets: BTreeSet<String> = p.secrets.iter().cloned().collect();
        let mut env: BTreeSet<String> = p.requires_env.iter().cloned().collect();
        let allowed = |z: &Zone| zones.as_ref().is_none_or(|list| list.contains(z));
        for step in zone_steps
            .iter()
            .filter(|(z, _)| allowed(z))
            .flat_map(|(_, steps)| steps)
        {
            mem_mb = mem_mb.max(step.mem_mb.or(p.mem_mb).unwrap_or(0));
            cpu = cpu.max(step.cpu.or(p.cpu).unwrap_or(0));
            tags.extend(step.tags.iter().flatten().cloned());
            secrets.extend(step.secrets.iter().cloned());
            env.extend(step.requires_env.iter().cloned());
        }
        let own_programs = p.variants.iter().any(|v| v.programs.is_some());
        let variant_programs = p
            .variants
            .iter()
            .filter(|_| own_programs)
            .map(|v| VariantPrograms {
                when: v.when.clone(),
                programs: v.programs.as_deref().map(unique),
            })
            .collect();
        let mut variant_gate = BTreeMap::new();
        for zone in zones.iter().flatten() {
            let covered = p.zone_steps.contains_key(zone)
                || (p.common && matches!(zone, Zone::Local | Zone::Shared));
            if covered {
                continue;
            }
            let filters: Vec<VariantWhen> = p
                .variants
                .iter()
                .filter(|v| v.when.zones.contains(zone))
                .map(|v| v.when.clone())
                .collect();
            if !filters.is_empty() {
                variant_gate.insert(*zone, filters);
            }
        }
        Ok(Requirements {
            platform: platform.map(str::to_string),
            timeout_s: p.job_timeout_s(),
            mem_mb,
            cpu,
            disk_mb: p.disk_mb.unwrap_or(0),
            programs: unique(&p.programs),
            tags,
            exclusive: p.exclusive.iter().cloned().collect(),
            services: p.services.clone(),
            secrets,
            env,
            cache: p.cache.clone(),
            zones,
            commands: BTreeSet::new(),
            variant_gate,
            variant_programs,
            exclusive_dir: None,
            hub_values: Vec::new(),
            scaling: None,
        })
    }
}

/// Name of the environment variable that tells a job the path of cache `name`.
pub fn cache_env_var(name: &str) -> String {
    let upper: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("LOCALRUNNER_CACHE_{upper}")
}
