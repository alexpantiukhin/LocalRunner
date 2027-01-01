use crate::hooks_config::{
    cleanup_hooks, enforce_mode, headroom_pct, job_env_table, CleanupHook, RawCleanup,
};
use crate::service_config::{services, RawService, ServiceSpec};
use lr_abstractions::Enforce;
use lr_proto::{RunnerEnvironment, WireCapabilities, WireSecret, WireServiceStatus};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

/// Seconds after which a runner kills its jobs when the broker is unreachable, when neither the
/// broker nor `runner.toml` says otherwise (spec 3.3: 3 minutes).
pub const DEFAULT_LOST_KILL_S: u64 = 180;

/// The longest grace a broker may set for killing jobs while it is unreachable (one day);
/// larger values are clamped to it.
pub const MAX_LOST_KILL_S: u64 = 86_400;

/// The longest heartbeat interval a broker may set (one hour); its `heartbeat_s` is clamped to
/// `1..=MAX_HEARTBEAT_S`.
pub const MAX_HEARTBEAT_S: u64 = 3_600;

const MB_PER_GB: u64 = 1024;

/// Size and age limits of the cache (spec 3.10); `None` is no limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Retention {
    /// `max_size_gb`: above it the least recently used entries go first (`evict = "lru"`).
    pub max_size_gb: Option<u64>,
    /// `retention_days`: entries unused for longer are removed.
    pub retention_days: Option<u64>,
}

impl Retention {
    /// The size limit in bytes.
    pub fn max_bytes(&self) -> Option<u64> {
        self.max_size_gb
            .map(|gb| gb.saturating_mul(MB_PER_GB * 1024 * 1024))
    }
}

/// `path` followed by the `bin` directories of the tools directory `dir`: `dir/bin`, then
/// `dir/<name>/bin` of every subdirectory in name order. Directories that do not exist are
/// skipped. The directory is read each time the settings are read, so `reload` picks up a volume
/// filled after the runner started.
fn with_tool_bins(path: &str, dir: &std::path::Path) -> String {
    let mut bins = vec![dir.join("bin")];
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    names.sort();
    bins.extend(names.into_iter().map(|p| p.join("bin")));
    let sep = if cfg!(windows) { ';' } else { ':' };
    let mut out = path.to_string();
    for bin in bins.into_iter().filter(|b| b.is_dir()) {
        out.push(sep);
        out.push_str(&bin.to_string_lossy());
    }
    out
}

/// One usable `[programs]` entry: a program that passed its lookup and check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProgramEntry {
    /// The executable the owner named.
    pub path: Option<PathBuf>,
    /// The version the owner wrote.
    pub version: Option<String>,
}

/// The owner's settings of one runner (`runner.toml`, spec 3.10) plus the machine facts the
/// assembly detects (memory, CPU, disk, programs found, environment whitelist values).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerSettings {
    /// Runner name, unique on the broker.
    pub name: String,
    /// State directory: workspace mirrors, caches and small state files live inside.
    pub state_dir: PathBuf,
    /// Where jobs work: `workspace/`, `cache/`, `tmp/` and `services/` live inside. The state
    /// directory unless the runner was started with `--job-root`.
    pub job_root: PathBuf,
    /// Opaque platform labels.
    pub platforms: BTreeSet<String>,
    /// Declared tags.
    pub tags: BTreeSet<String>,
    /// Programs found and checked.
    pub programs: BTreeSet<String>,
    /// The usable entries of each program, in the order of `runner.toml`; set by the assembly.
    pub program_entries: BTreeMap<String, Vec<ProgramEntry>>,
    /// Memory capacity in MB.
    pub mem_mb: u64,
    /// CPU capacity.
    pub cpu: u32,
    /// Free disk in MB.
    pub disk_mb: u64,
    /// `[accept] min_mem_mb`.
    pub accept_min_mem_mb: Option<u64>,
    /// `[accept] min_free_disk_mb`: no job starts while the volume of the job root has less
    /// free disk than this (or than the job's own `disk_mb`, if larger).
    pub accept_min_free_disk_mb: Option<u64>,
    /// `[limits] max_job_timeout_s`: the timeout ceiling; `None` for none.
    pub max_job_timeout_s: Option<u64>,
    /// `[cache]`.
    pub cache: Retention,
    /// `[cache] min_free_gb`: while the volume of the cache folder has less free disk than
    /// this, unused cache content is removed, and no job starts.
    pub cache_min_free_gb: Option<u64>,
    /// `[grace] broker_lost_kill_s`: may only shorten the broker's value.
    pub broker_lost_kill_s: Option<u64>,
    /// Directory where the runners of one installation write their disk reservations
    /// (`<runner>.mb`); `None`: this runner sees no other runner's reservation.
    pub disk_ledger: Option<PathBuf>,
    /// This runner's own process (pid and start fingerprint), written into its disk
    /// reservation so other runners can skip it once the process is gone.
    pub process: Option<lr_abstractions::ProcessRef>,
    /// `[env] path`: `PATH` of every job; an empty or blank value counts as absent.
    pub path: Option<String>,
    /// `HOME` of every job.
    pub home: Option<String>,
    /// `TEMP` of every job.
    pub temp: Option<String>,
    /// `job_home`: every job gets `HOME` and `USERPROFILE` in a directory of its own inside its
    /// private temporary directory; `[job_env]` still has the last word.
    pub job_home: bool,
    /// `[service.*]`: declared services by name.
    pub services: BTreeMap<String, ServiceSpec>,
    /// `[commands]`: command lines by name, the only ones run for a client limited to named
    /// commands (`[commands] mode = "named"` of the broker, spec 3.5).
    pub commands: BTreeMap<String, String>,
    /// `[limits] enforce`: replaces the broker's enforcement mode when set.
    pub enforce: Option<Enforce>,
    /// `[limits] mem_headroom` as a percentage of the declared memory (1.25 is 125).
    pub mem_headroom_pct: Option<u32>,
    /// `[limits] disk_headroom` as a percentage of the declared disk.
    pub disk_headroom_pct: Option<u32>,
    /// `[[cleanup]]`: commands run after every job on this runner.
    pub cleanup: Vec<CleanupHook>,
    /// `[job_env]`: variables put into the environment of every job, service, cleanup hook and
    /// `[programs]` check; the owner's values win over any variable of the same name already
    /// there, `HOME` included. `PATH` (use `[env] path`), `TEMP`, `TMP`, `TMPDIR` and
    /// `LOCALRUNNER_*` cannot be set here.
    pub job_env: BTreeMap<String, String>,
    /// `[job_env] inherit`: exact names copied from the environment of the runner process at the
    /// start of each job; an explicit `[job_env]` value wins.
    pub job_env_inherit: Vec<String>,
    /// `os` or `watcher`: what enforces resource limits here; set by the assembly.
    pub enforcement: Option<String>,
    /// The `localrunner` version this runner runs; set by the assembly.
    pub version: Option<String>,
    /// Programs of `[programs]` that were not found or failed their check; set by the assembly.
    pub programs_missing: BTreeSet<String>,
    /// Whether the runner runs on the host or in a container; set by the assembly.
    pub environment: Option<RunnerEnvironment>,
    /// The operating system the runner runs on, by name; set by the assembly.
    pub os: Option<String>,
    /// `[secret.*]` by name with their source and whether it gives a value; set by the assembly.
    pub secrets: BTreeMap<String, WireSecret>,
}

/// Why `runner.toml` was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError(pub String);

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "runner.toml: {}", self.0)
    }
}

impl std::error::Error for SettingsError {}

#[derive(Deserialize, Default)]
struct RetentionFile {
    max_size_gb: Option<u64>,
    retention_days: Option<u64>,
    evict: Option<String>,
    min_free_gb: Option<u64>,
}

#[derive(Deserialize, Default)]
struct Accept {
    min_mem_mb: Option<u64>,
    min_free_disk_mb: Option<u64>,
}

#[derive(Deserialize, Default)]
struct Limits {
    max_job_timeout_s: Option<u64>,
    enforce: Option<String>,
    mem_headroom: Option<f64>,
    disk_headroom: Option<f64>,
}

#[derive(Deserialize, Default)]
struct Grace {
    broker_lost_kill_s: Option<u64>,
}

#[derive(Deserialize, Default)]
struct Env {
    path: Option<String>,
    tools_dir: Option<String>,
}

#[derive(Deserialize)]
struct File {
    name: String,
    #[serde(default)]
    platforms: BTreeSet<String>,
    #[serde(default)]
    tags: BTreeSet<String>,
    #[serde(default)]
    accept: Accept,
    #[serde(default)]
    programs: BTreeMap<String, toml::Value>,
    #[serde(default)]
    limits: Limits,
    #[serde(default)]
    cache: RetentionFile,
    #[serde(default)]
    grace: Grace,
    #[serde(default)]
    env: Env,
    #[serde(default)]
    service: BTreeMap<String, RawService>,
    #[serde(default)]
    commands: BTreeMap<String, String>,
    #[serde(default)]
    cleanup: Vec<RawCleanup>,
    #[serde(default)]
    job_env: BTreeMap<String, toml::Value>,
    #[serde(default)]
    job_home: bool,
}

fn retention(section: &str, f: RetentionFile) -> Result<Retention, SettingsError> {
    if let Some(e) = f.evict.as_deref().filter(|e| *e != "lru") {
        return Err(SettingsError(format!(
            "[{section}] evict = \"{e}\" is unknown, only \"lru\" exists"
        )));
    }
    Ok(Retention {
        max_size_gb: f.max_size_gb,
        retention_days: f.retention_days,
    })
}

impl RunnerSettings {
    /// A runner with no labels, no limits and zero capacity.
    pub fn new(name: &str, state_dir: PathBuf) -> RunnerSettings {
        RunnerSettings {
            name: name.to_string(),
            job_root: state_dir.clone(),
            state_dir,
            platforms: BTreeSet::new(),
            tags: BTreeSet::new(),
            programs: BTreeSet::new(),
            program_entries: BTreeMap::new(),
            mem_mb: 0,
            cpu: 0,
            disk_mb: 0,
            accept_min_mem_mb: None,
            accept_min_free_disk_mb: None,
            max_job_timeout_s: None,
            cache: Retention::default(),
            cache_min_free_gb: None,
            broker_lost_kill_s: None,
            disk_ledger: None,
            process: None,
            path: None,
            home: None,
            job_home: false,
            temp: None,
            services: BTreeMap::new(),
            commands: BTreeMap::new(),
            enforce: None,
            mem_headroom_pct: None,
            disk_headroom_pct: None,
            cleanup: Vec::new(),
            job_env: BTreeMap::new(),
            job_env_inherit: Vec::new(),
            enforcement: None,
            version: None,
            programs_missing: BTreeSet::new(),
            environment: None,
            os: None,
            secrets: BTreeMap::new(),
        }
    }

    /// Reads `runner.toml`. `[secret.*]` is left to its owner; `[programs]` gives the names only, their
    /// checks run in the assembly.
    pub fn from_toml(text: &str, state_dir: PathBuf) -> Result<RunnerSettings, SettingsError> {
        let f: File = toml::from_str(text).map_err(|e| SettingsError(e.message().to_string()))?;
        if f.limits.max_job_timeout_s == Some(0) {
            return Err(SettingsError(
                "[limits] max_job_timeout_s must be above 0".into(),
            ));
        }
        let mut s = RunnerSettings::new(&f.name, state_dir);
        s.platforms = f.platforms;
        if s.platforms.is_empty() {
            s.platforms.insert(std::env::consts::OS.to_string());
        }
        s.tags = f.tags;
        s.programs = f.programs.into_keys().collect();
        s.accept_min_mem_mb = f.accept.min_mem_mb;
        if f.accept.min_free_disk_mb == Some(0) {
            return Err(SettingsError(
                "[accept] min_free_disk_mb must be above 0".into(),
            ));
        }
        s.accept_min_free_disk_mb = f.accept.min_free_disk_mb;
        s.max_job_timeout_s = f.limits.max_job_timeout_s;
        s.enforce = f.limits.enforce.as_deref().map(enforce_mode).transpose()?;
        s.mem_headroom_pct = headroom_pct("mem_headroom", f.limits.mem_headroom)?;
        s.disk_headroom_pct = headroom_pct("disk_headroom", f.limits.disk_headroom)?;
        s.cleanup = cleanup_hooks(f.cleanup)?;
        (s.job_env, s.job_env_inherit) = job_env_table(f.job_env)?;
        if f.cache.min_free_gb == Some(0) {
            return Err(SettingsError("[cache] min_free_gb must be above 0".into()));
        }
        s.cache_min_free_gb = f.cache.min_free_gb;
        s.cache = retention("cache", f.cache)?;
        s.broker_lost_kill_s = f.grace.broker_lost_kill_s;
        s.path = f.env.path.filter(|p| !p.trim().is_empty()).map(|p| {
            match f.env.tools_dir.as_deref().map(str::trim) {
                Some(dir) if !dir.is_empty() => with_tool_bins(&p, std::path::Path::new(dir)),
                _ => p,
            }
        });
        s.job_home = f.job_home;
        s.services = services(f.service)?;
        if let Some(name) = f
            .commands
            .iter()
            .find(|(_, c)| c.trim().is_empty())
            .map(|(n, _)| n)
        {
            return Err(SettingsError(format!(
                "[commands] {name} has an empty command line"
            )));
        }
        s.commands = f.commands;
        Ok(s)
    }

    /// The owner's variables for one job: the `[job_env] inherit` names read from the environment
    /// of this process now, then the explicit `[job_env]` values, which win.
    pub fn owner_env(&self) -> BTreeMap<String, String> {
        self.owner_env_from(|name| std::env::var(name).ok())
    }

    /// [`RunnerSettings::owner_env`] with the process environment given by `lookup`.
    pub fn owner_env_from(
        &self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for name in &self.job_env_inherit {
            let shadowed = self.job_env.keys().any(|k| k.eq_ignore_ascii_case(name));
            if let (false, Some(value)) = (shadowed, lookup(name)) {
                out.insert(name.clone(), value);
            }
        }
        out.extend(self.job_env.clone());
        out
    }

    /// The `[job_env] inherit` names that `lookup` does not find in the process environment.
    pub fn inherited_missing(&self, lookup: impl Fn(&str) -> Option<String>) -> Vec<String> {
        self.job_env_inherit
            .iter()
            .filter(|n| lookup(n).is_none())
            .cloned()
            .collect()
    }

    /// The environment every job, service and `[programs]` check gets, before the OS variables
    /// the executor adds: `PATH`, `HOME` and `TEMP`, then the `[job_env]` variables, which
    /// replace a variable of the same name (`HOME` included).
    pub fn base_env(&self) -> Vec<(String, String)> {
        let mut env = Vec::new();
        for (name, value) in [
            ("PATH", &self.path),
            ("HOME", &self.home),
            ("TEMP", &self.temp),
        ] {
            if let Some(v) = value {
                env.push((name.to_string(), v.clone()));
            }
        }
        for (name, value) in &self.owner_env() {
            env.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
            env.push((name.clone(), value.clone()));
        }
        env
    }

    /// Seconds after which jobs are killed while the broker is unreachable: the broker's value
    /// (3 minutes without one, at most [`MAX_LOST_KILL_S`]), shortened by `[grace]
    /// broker_lost_kill_s` but never lengthened.
    pub fn lost_kill_s(&self, broker: Option<u64>) -> u64 {
        let base = broker.unwrap_or(DEFAULT_LOST_KILL_S).min(MAX_LOST_KILL_S);
        self.broker_lost_kill_s.map_or(base, |own| own.min(base))
    }

    pub(crate) fn cache_min_free_mb(&self) -> Option<u64> {
        self.cache_min_free_gb
            .map(|gb| gb.saturating_mul(MB_PER_GB))
    }

    /// The free disk below which no job starts when the cache folder is on the volume of the job
    /// root: the larger of `[accept] min_free_disk_mb` and `[cache] min_free_gb`. On different
    /// volumes each applies to its own.
    pub fn disk_floor_mb(&self) -> Option<u64> {
        self.accept_min_free_disk_mb.max(self.cache_min_free_mb())
    }

    /// What the runner offers, with the timeout ceiling, the cache limit and `cache_used_mb`.
    pub fn capabilities(&self, cache_used_mb: Option<u64>) -> WireCapabilities {
        WireCapabilities {
            core_score: None,
            bench: None,
            environment: self.environment,
            os: self.os.clone(),
            platforms: self.platforms.clone(),
            mem_mb: self.mem_mb,
            cpu: self.cpu,
            disk_mb: self.disk_mb,
            programs: self.programs.clone(),
            program_versions: self
                .program_entries
                .iter()
                .map(|(name, entries)| {
                    let versions: Vec<String> =
                        entries.iter().filter_map(|e| e.version.clone()).collect();
                    (name.clone(), versions)
                })
                .filter(|(_, versions)| !versions.is_empty())
                .collect(),
            tags: self.tags.clone(),
            max_job_timeout_s: self.max_job_timeout_s,
            services: self
                .services
                .keys()
                .map(|n| (n.clone(), WireServiceStatus::Available))
                .collect(),
            machine: None,
            accept_min_mem_mb: self.accept_min_mem_mb,
            accept_min_free_disk_mb: self.disk_floor_mb(),
            cache_max_mb: self
                .cache
                .max_size_gb
                .map(|gb| gb.saturating_mul(MB_PER_GB)),
            cache_used_mb,
            cache_free_mb: None,
            service_mem_mb: self
                .services
                .iter()
                .map(|(n, s)| (n.clone(), s.memory_mb))
                .collect(),
            commands: self.commands.keys().cloned().collect(),
            enforcement: self.enforcement.clone(),
            version: self.version.clone(),
            enforce_limit: self.enforcement.as_deref() == Some("os"),
            programs_missing: self.programs_missing.clone(),
            secrets: self.secrets.clone(),
            job_env: self
                .job_env
                .keys()
                .chain(self.job_env_inherit.iter())
                .cloned()
                .collect(),
        }
    }
}
