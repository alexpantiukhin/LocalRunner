use lr_core::{Accept, Capabilities, MachineLoad, MachineRef, ServiceStatus, Zone};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// State of a declared service on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireServiceStatus {
    /// Declared and usable.
    Available,
    /// Restart limit exhausted.
    Unavailable,
    /// A status of a newer minor version, treated as unavailable.
    #[serde(other)]
    Unknown,
}

/// A secret a runner declares in `[secret.NAME]`, without its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireSecret {
    /// Where the value comes from: `env`, `file` or `keychain`.
    pub source: String,
    /// Whether the source gives a value now: the variable is set in the runner process, the file
    /// exists. A `keychain` source is never set: this build does not read it.
    pub set: bool,
    /// When the runner read this state, ms since the epoch: the state is computed when
    /// `runner.toml` is read, not on every heartbeat. Absent from runners that do not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<u64>,
}

/// Real load of the machine of a runner, sent with each heartbeat (issue 35, item 4). It covers
/// the whole machine, jobs of localrunner included; the broker takes its own reservations out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireLoad {
    /// Memory the OS can give to a new process, MB.
    pub free_mem_mb: u64,
    /// Share of CPU time busy since the previous sample, 0 to 100.
    pub cpu_busy_percent: u8,
    /// Logical cores of the machine.
    pub cpu_cores: u32,
    /// Free disk on the volume of the job root, MB; absent from runners of an earlier minor
    /// version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_disk_mb: Option<u64>,
}

impl From<WireLoad> for MachineLoad {
    fn from(l: WireLoad) -> Self {
        MachineLoad {
            free_mem_mb: l.free_mem_mb,
            cpu_busy_percent: l.cpu_busy_percent.min(100),
            cpu_cores: l.cpu_cores,
            free_disk_mb: l.free_disk_mb,
        }
    }
}

/// Where a runner runs, as it reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerEnvironment {
    /// Directly on the machine.
    Host,
    /// Inside a container (Docker, Podman).
    Container,
    /// An environment of a newer minor version.
    #[serde(other)]
    Unknown,
}

/// What a runner offers, as it travels. The zone is not part of it: the broker computes it per
/// client and never trusts the runner's word.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireCapabilities {
    /// Platform labels.
    pub platforms: BTreeSet<String>,
    /// Memory capacity in MB.
    pub mem_mb: u64,
    /// CPU capacity.
    pub cpu: u32,
    /// Free disk in MB.
    pub disk_mb: u64,
    /// Programs found and checked.
    pub programs: BTreeSet<String>,
    /// Versions of the programs that declare one, in the order of the runner; absent from
    /// runners of an earlier minor version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub program_versions: BTreeMap<String, Vec<String>>,
    /// Declared tags.
    pub tags: BTreeSet<String>,
    /// `max_job_timeout_s`, `None` for no ceiling.
    pub max_job_timeout_s: Option<u64>,
    /// Declared services.
    pub services: BTreeMap<String, WireServiceStatus>,
    /// Machine reference of the runner.
    pub machine: Option<MachineRef>,
    /// `[accept] min_mem_mb`.
    pub accept_min_mem_mb: Option<u64>,
    /// `[accept] min_free_disk_mb`; absent from runners of an earlier minor version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept_min_free_disk_mb: Option<u64>,
    /// Cache size limit in MB, for the runners page.
    pub cache_max_mb: Option<u64>,
    /// Cache fill in MB.
    pub cache_used_mb: Option<u64>,
    /// Free space in MB on the volume of the cache folder, links followed; absent from runners
    /// of an earlier minor version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_free_mb: Option<u64>,
    /// `memory_mb` of each declared service, so the broker reserves it before the service
    /// starts (spec 3.11); absent from runners of an earlier minor version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service_mem_mb: BTreeMap<String, u64>,
    /// Command names of `runner.toml` `[commands]`, for clients limited to named commands
    /// (spec 3.5); absent from runners of an earlier minor version.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub commands: BTreeSet<String>,
    /// How the runner keeps jobs within their declared resources: `os` (Job Object or cgroup
    /// limits) or `watcher` (user-space sampling); absent from runners of an earlier minor
    /// version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforcement: Option<String>,
    /// The `localrunner` version of the runner; absent from runners of an earlier minor
    /// version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether the runner understands the `limit` enforcement mode and can hold memory through
    /// the OS (`enforcement` is `os`); absent (false) from runners of an earlier minor version
    /// and from runners whose enforcement is `watcher` or not determined, to which the broker
    /// sends `warn` instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enforce_limit: bool,
    /// Programs of `[programs]` that the runner did not find or whose check failed: they are
    /// not in `programs`, and the runner still serves; absent from runners of an earlier minor
    /// version.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub programs_missing: BTreeSet<String>,
    /// Where the runner runs: on the host or in a container; absent from runners of an earlier
    /// minor version, which read as on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<RunnerEnvironment>,
    /// The operating system the runner runs on, by name (the release name on Linux); absent
    /// from runners of an earlier minor version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// Secrets of `[secret.*]` by name, with their source and whether it gives a value; never
    /// a value. Absent from runners of an earlier minor version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, WireSecret>,
    /// Names of the variables of `[job_env]` and of its `inherit` list, never a value; absent
    /// from runners of an earlier minor version.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub job_env: BTreeSet<String>,
    /// Speed of one core as the built-in benchmark of the runner measured it; absent from
    /// runners of an earlier minor version and from unmanaged ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_score: Option<u64>,
    /// Version of the benchmark that gave `core_score`; scores of different versions are not
    /// compared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bench: Option<u16>,
}

impl From<&Capabilities> for WireCapabilities {
    fn from(c: &Capabilities) -> Self {
        WireCapabilities {
            core_score: c.core_score,
            bench: c.bench,
            platforms: c.platforms.clone(),
            mem_mb: c.mem_mb,
            cpu: c.cpu,
            disk_mb: c.disk_mb,
            programs: c.programs.clone(),
            program_versions: c.program_versions.clone(),
            tags: c.tags.clone(),
            max_job_timeout_s: c.max_job_timeout_s,
            services: c
                .services
                .iter()
                .map(|(n, s)| {
                    let s = match s {
                        ServiceStatus::Available => WireServiceStatus::Available,
                        ServiceStatus::Unavailable => WireServiceStatus::Unavailable,
                    };
                    (n.clone(), s)
                })
                .collect(),
            machine: c.machine.clone(),
            accept_min_mem_mb: c.accept.min_mem_mb,
            accept_min_free_disk_mb: c.accept.min_free_disk_mb,
            cache_max_mb: None,
            cache_used_mb: None,
            cache_free_mb: None,
            service_mem_mb: BTreeMap::new(),
            commands: c.commands.clone(),
            enforcement: None,
            version: None,
            enforce_limit: false,
            programs_missing: BTreeSet::new(),
            environment: None,
            os: None,
            secrets: BTreeMap::new(),
            job_env: BTreeSet::new(),
        }
    }
}

impl WireCapabilities {
    /// The scheduling view; `zone` is the one the broker computed for this client.
    pub fn into_capabilities(self, zone: Zone) -> Capabilities {
        let names_known = self.version.as_deref().is_some_and(reports_names);
        Capabilities {
            core_score: self.core_score,
            bench: self.bench,
            platforms: self.platforms,
            mem_mb: self.mem_mb,
            cpu: self.cpu,
            disk_mb: self.disk_mb,
            programs: self.programs,
            program_versions: self.program_versions,
            tags: self.tags,
            max_job_timeout_s: self.max_job_timeout_s,
            services: self
                .services
                .into_iter()
                .map(|(n, s)| {
                    let s = match s {
                        WireServiceStatus::Available => ServiceStatus::Available,
                        WireServiceStatus::Unavailable | WireServiceStatus::Unknown => {
                            ServiceStatus::Unavailable
                        }
                    };
                    (n, s)
                })
                .collect(),
            zone,
            machine: self.machine,
            accept: Accept {
                min_mem_mb: self.accept_min_mem_mb,
                min_free_disk_mb: self.accept_min_free_disk_mb,
            },
            commands: self.commands,
            secrets: names_known.then(|| self.secrets.keys().cloned().collect()),
            job_env: names_known.then(|| self.job_env.clone()),
        }
    }
}

/// Whether a runner of `version` reports the names of its secrets and job variables: runners
/// from 0.18.0 do. An older runner, or one that gives no version, reports none, which is not the
/// same as declaring none.
pub fn reports_names(version: &str) -> bool {
    at_least(version, (0, 18))
}

/// Whether a broker of `version` refuses the runners of other machines: brokers from 0.41.0 do.
pub fn serves_own_machine_only(version: &str) -> bool {
    at_least(version, (0, 41))
}

fn at_least(version: &str, wanted: (u32, u32)) -> bool {
    let digits: String = version
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let mut parts = digits.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    (major, minor) >= wanted
}
