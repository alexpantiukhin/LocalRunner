//! `runner.toml` as the assembly reads it (spec 3.3, 3.10, 3.12, 3.13, 4): the agent's own
//! settings plus what only the assembly uses — resources, elevation, program checks and
//! secret sources.

use lr_broker::policy::HostResources;
use lr_core::Version;
use lr_runner::{ProgramEntry, RunnerSettings, SettingsError};

use lr_runner::find_in_job_path;
pub use lr_runner::find_in_path;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Default time a `[programs]` check may take (spec 4).
pub const DEFAULT_CHECK_TIMEOUT_S: u64 = 10;

/// One `[programs]` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramSpec {
    /// Explicit path; else the program is looked up in `PATH`.
    pub path: Option<PathBuf>,
    /// Command that must exit with 0.
    pub check: Option<String>,
    /// Seconds the check may take.
    pub check_timeout_s: Option<u64>,
    /// The version the owner states: one to four numbers separated by dots.
    pub version: Option<String>,
}

fn program_specs(name: &str, value: &toml::Value) -> Result<Vec<ProgramSpec>, SettingsError> {
    let refused = |why: String| SettingsError(format!("[programs] {name}: {why}"));
    if name.contains(['@', '>', '=']) {
        return Err(refused("a program name must not contain @, > or =".into()));
    }
    let tables = match value {
        toml::Value::Array(list) => list.clone(),
        one => vec![one.clone()],
    };
    if tables.is_empty() {
        return Err(refused("the list of entries is empty".into()));
    }
    let specs = tables
        .into_iter()
        .map(|t| {
            t.try_into::<ProgramSpec>()
                .map_err(|e| refused(e.message().to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut versions: Vec<Version> = Vec::new();
    for spec in &specs {
        if specs.len() > 1 && (spec.path.is_none() || spec.version.is_none()) {
            return Err(refused(
                "each of several entries needs both path and version".into(),
            ));
        }
        let Some(text) = &spec.version else {
            continue;
        };
        let version = Version::parse(text).ok_or_else(|| {
            refused(format!(
                "version \"{text}\" is not one to four numbers separated by dots"
            ))
        })?;
        if versions.contains(&version) {
            return Err(refused(format!("version {text} is declared twice")));
        }
        versions.push(version);
        if let Some(path) = &spec.path {
            check_program_file(name, path).map_err(refused)?;
        }
    }
    Ok(specs)
}

/// The file of a versioned entry is found by the program's name once its directory is in
/// `PATH`.
fn check_program_file(name: &str, path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!(
            "path {} of a versioned entry must be absolute",
            path.display()
        ));
    }
    let is_name = |part: Option<&std::ffi::OsStr>| {
        part.and_then(|p| p.to_str()).is_some_and(|p| {
            if cfg!(windows) {
                p.eq_ignore_ascii_case(name)
            } else {
                p == name
            }
        })
    };
    if is_name(path.file_stem()) || is_name(path.file_name()) {
        return Ok(());
    }
    Err(format!(
        "the file of path {} must be named {name}",
        path.display()
    ))
}

/// Where a secret comes from (`[secret.NAME] from = "..."`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretFrom {
    /// `env:VAR`: an environment variable of the runner process.
    Env(String),
    /// `file:PATH`: the contents of a file (an absolute path), read at each request; one trailing
    /// line break is dropped. The way for an OS service, which does not see the environment of
    /// the user: the file is readable by the service account (spec 3.13).
    File(PathBuf),
    /// `keychain:ENTRY`: the OS credential store.
    Keychain(String),
}

#[derive(Deserialize)]
struct SecretEntry {
    from: String,
}

#[derive(Deserialize, Default)]
struct Extra {
    name: Option<String>,
    mem_mb: Option<u64>,
    cpu: Option<u32>,
    #[serde(default)]
    allow_elevated: bool,
    #[serde(default)]
    allow_same_user_as_broker: bool,
    #[serde(default)]
    programs: BTreeMap<String, toml::Value>,
    #[serde(default)]
    secret: BTreeMap<String, SecretEntry>,
}

/// A parsed `runner.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerConfig {
    /// What the agent works with; `programs` holds only the programs that passed their checks
    /// after [`RunnerConfig::check_programs`].
    pub settings: RunnerSettings,
    /// `allow_elevated = true`: the owner allows running as root or administrator.
    pub allow_elevated: bool,
    /// `allow_same_user_as_broker = true`: the owner accepts the risk of running next to the
    /// broker of the same OS user while it admits other clients (spec 3.12).
    pub allow_same_user_as_broker: bool,
    /// `[programs]` as written: the entries of each program in their order.
    pub programs: BTreeMap<String, Vec<ProgramSpec>>,
    /// `[secret.*]` sources.
    pub secrets: BTreeMap<String, SecretFrom>,
    /// Keys and sections of the file that nothing reads (usually a misspelling).
    pub warnings: Vec<String>,
}

fn secret_from(name: &str, text: &str) -> Result<SecretFrom, SettingsError> {
    match text.split_once(':') {
        Some(("env", var)) if !var.is_empty() => Ok(SecretFrom::Env(var.to_string())),
        Some(("file", path)) if Path::new(path).is_absolute() => {
            Ok(SecretFrom::File(PathBuf::from(path)))
        }
        Some(("file", _)) => Err(SettingsError(format!(
            "[secret.{name}] from = \"{text}\": file: takes an absolute path"
        ))),
        Some(("keychain", entry)) if !entry.is_empty() => {
            Ok(SecretFrom::Keychain(entry.to_string()))
        }
        _ => Err(SettingsError(format!(
            "[secret.{name}] from = \"{text}\": use env:VARIABLE, file:PATH or keychain:ENTRY"
        ))),
    }
}

/// The `[secret.*]` sources of an already parsed `runner.toml`; an entry that does not read
/// (a mistake `RunnerConfig::parse` reports) is left out.
pub fn secret_sources(table: &toml::Table) -> BTreeMap<String, SecretFrom> {
    let Some(secrets) = table.get("secret").and_then(toml::Value::as_table) else {
        return BTreeMap::new();
    };
    secrets
        .iter()
        .filter_map(|(name, entry)| {
            let from = entry.get("from")?.as_str()?;
            Some((name.clone(), secret_from(name, from).ok()?))
        })
        .collect()
}

impl RunnerConfig {
    /// Reads `text`. The name is `name` when given (`--name`), else `name` of the file, else
    /// `default_name` (the host name). Without `mem_mb` or `cpu` the runner offers all of
    /// `host`: one runner runs one job at a time and gives it everything it declares. `PATH`
    /// of jobs comes only from `[env] path`, which is required: the `PATH` of the runner process
    /// is not inherited.
    pub fn parse(
        text: &str,
        name: Option<&str>,
        default_name: &str,
        state_dir: PathBuf,
        host: HostResources,
    ) -> Result<RunnerConfig, SettingsError> {
        let mut table: toml::Table =
            toml::from_str(text).map_err(|e| SettingsError(e.message().to_string()))?;
        let warnings = crate::runner_keys::unknown_keys(&table);
        let extra: Extra = table
            .clone()
            .try_into()
            .map_err(|e: toml::de::Error| SettingsError(e.message().to_string()))?;
        let chosen = name
            .map(str::to_string)
            .or(extra.name)
            .unwrap_or_else(|| default_name.to_string());
        check_runner_name(&chosen).map_err(SettingsError)?;
        let programs = extra
            .programs
            .iter()
            .map(|(n, value)| Ok((n.clone(), program_specs(n, value)?)))
            .collect::<Result<BTreeMap<String, Vec<ProgramSpec>>, SettingsError>>()?;
        if extra.mem_mb == Some(0) || extra.cpu == Some(0) {
            return Err(SettingsError("mem_mb and cpu must be above 0".into()));
        }
        let mem_mb = declared("mem_mb", extra.mem_mb, host.mem_mb)?;
        let cpu = declared("cpu", extra.cpu.map(u64::from), u64::from(host.cpu))?;
        table.insert("name".into(), toml::Value::String(chosen));
        let text = toml::to_string(&table).map_err(|e| SettingsError(e.to_string()))?;
        let mut settings = RunnerSettings::from_toml(&text, state_dir)?;
        if settings.path.is_none() {
            return Err(SettingsError(
                "runner.toml has no [env] path: jobs get PATH only from it (spec 13.4); set [env] path"
                    .into(),
            ));
        }
        if settings.max_job_timeout_s.is_none() {
            return Err(SettingsError(
                "runner.toml has no [limits] max_job_timeout_s: a runner states the longest job it takes, in seconds; set [limits] max_job_timeout_s (for example 3600)"
                    .into(),
            ));
        }
        settings.mem_mb = mem_mb;
        settings.cpu = u32::try_from(cpu).unwrap_or(u32::MAX);
        add_default_job_env(&mut settings);
        let secrets = extra
            .secret
            .iter()
            .map(|(n, e)| Ok((n.clone(), secret_from(n, &e.from)?)))
            .collect::<Result<BTreeMap<String, SecretFrom>, SettingsError>>()?;
        if let Some(name) = settings
            .job_env_inherit
            .iter()
            .find(|n| secrets.keys().any(|s| s.eq_ignore_ascii_case(n)))
        {
            return Err(SettingsError(format!(
                "[job_env] inherit: {name} is a [secret.{name}] of this runner; secrets are never inherited from the process environment"
            )));
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        settings.secrets = crate::secrets::ConfigSecrets::new(secrets.clone()).states(now_ms);
        Ok(RunnerConfig {
            settings,
            allow_elevated: extra.allow_elevated,
            allow_same_user_as_broker: extra.allow_same_user_as_broker,
            programs,
            secrets,
            warnings,
        })
    }

    /// Notes for `doctor` about `[job_env]`: inherited names that `lookup` does not find in the
    /// process environment, and, on Windows, `cargo` in `[programs]` while nothing gives jobs the
    /// variables the MSVC discovery needs.
    pub fn env_notes(&self, windows: bool, lookup: impl Fn(&str) -> Option<String>) -> Vec<String> {
        let mut notes = Vec::new();
        let missing = self.settings.inherited_missing(&lookup);
        if !missing.is_empty() {
            notes.push(format!(
                "[job_env] inherit: not set in the runner process, skipped: {}",
                missing.join(", ")
            ));
        }
        let msvc = self
            .settings
            .job_env_inherit
            .iter()
            .chain(self.settings.job_env.keys());
        if windows
            && self.programs.contains_key("cargo")
            && !msvc
                .into_iter()
                .any(|n| n.eq_ignore_ascii_case("ProgramFiles(x86)"))
        {
            notes.push(
                "cargo is in [programs] but jobs get a clean environment: a native build fails with `linker link.exe not found` without ProgramFiles(x86); add inherit = [\"ProgramFiles\", \"ProgramFiles(x86)\", \"ProgramData\", \"USERPROFILE\", \"APPDATA\", \"LOCALAPPDATA\", \"SystemDrive\"] to [job_env]"
                    .to_string(),
            );
        }
        notes
    }

    /// Runs the `[programs]` lookups and checks in the `PATH` jobs get (`[env] path`) and keeps
    /// only the entries that passed; returns one line per entry that failed. A program with a
    /// `check` and no `path` is not looked up by name: the exit code of the check decides.
    pub fn check_programs(&mut self) -> Vec<String> {
        let search = self.settings.path.clone();
        let env = self.settings.base_env();
        let mut problems = Vec::new();
        self.settings.programs.clear();
        self.settings.program_entries.clear();
        self.settings.programs_missing.clear();
        for (name, specs) in &self.programs {
            for spec in specs {
                match check_program(name, spec, search.as_deref(), &env) {
                    Ok(()) => {
                        self.settings.programs.insert(name.clone());
                        self.settings
                            .program_entries
                            .entry(name.clone())
                            .or_default()
                            .push(ProgramEntry {
                                path: spec.path.clone(),
                                version: spec.version.clone(),
                            });
                    }
                    Err(why) => {
                        let shown = match &spec.version {
                            Some(version) => format!("{name} {version}"),
                            None => name.clone(),
                        };
                        problems.push(format!("program {shown}: {why}"));
                        self.settings.programs_missing.insert(shown);
                    }
                }
            }
        }
        problems
    }
}

/// The variables a job gets unless the owner sets or inherits the name in `[job_env]`: a Python
/// program then writes UTF-8 into the log, not the code page of the console (`PYTHONUTF8 = "0"`
/// in `[job_env]` turns it off). The runner itself does not know them: they are put into
/// `[job_env]` here, where the owner's values win.
pub const DEFAULT_JOB_ENV: [(&str, &str); 2] = [("PYTHONUTF8", "1"), ("PYTHONIOENCODING", "utf-8")];

fn add_default_job_env(settings: &mut RunnerSettings) {
    for (name, value) in DEFAULT_JOB_ENV {
        let named = |n: &String| n.eq_ignore_ascii_case(name);
        if !settings.job_env.keys().any(named) && !settings.job_env_inherit.iter().any(named) {
            settings.job_env.insert(name.to_string(), value.to_string());
        }
    }
}

/// The most runners one `--count` starts.
pub const MAX_COUNT: u32 = 64;

/// Names of `count` runners made from `base`: `base` alone for one, else `base-1` … `base-N`
/// (spec 11.1, `runner join --count`); `count` is 1 to [`MAX_COUNT`].
pub fn instance_names(base: &str, count: u32) -> Result<Vec<String>, String> {
    match count {
        0 => Err("--count must be at least 1".into()),
        1 => Ok(vec![base.to_string()]),
        n if n > MAX_COUNT => Err(format!("--count is at most {MAX_COUNT}")),
        n => Ok((1..=n).map(|i| format!("{base}-{i}")).collect()),
    }
}

fn windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let stem = stem.trim_end();
    matches!(stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|n| {
                n.len() == 1 && n.bytes().all(|b| b.is_ascii_digit()) && n != "0"
                    || ["¹", "²", "³"].contains(&n)
            })
        })
}

/// A runner name is also the name of its state directory on every OS: besides the key name
/// rules it must not be made of dots only (the installation root or above it), must not be a
/// Windows device name (`CON`, `NUL`, `COM1`, `con.txt`, ...) and must not end with a dot or a
/// space, which Windows drops (`box.` would share the directory of `box`).
pub fn check_runner_name(name: &str) -> Result<(), String> {
    let invalid = || Err(format!("`{name}` is not a valid runner name"));
    if name.ends_with(['.', ' ']) || name.contains(['/', '\\']) || windows_reserved(name) {
        return invalid();
    }
    lr_net::check_name(name).map_err(|e| e.to_string())?;
    if name.chars().all(|c| c == '.') {
        return invalid();
    }
    Ok(())
}

/// The elevation guarantee (spec 3.12): a runner running as root, an elevated administrator
/// or `SYSTEM` starts only with `allow_elevated = true`.
pub fn elevation_allowed(elevated: bool, allow_elevated: bool) -> Result<(), String> {
    if elevated && !allow_elevated {
        return Err("the runner refuses to start as root or administrator; set allow_elevated = true in runner.toml to allow it (spec 3.12)"
            .into());
    }
    Ok(())
}

/// `allow_same_user_as_broker` of a `runner.toml` text; `false` when the text is not TOML or
/// the key is absent or not `true`.
pub fn allows_same_user_as_broker(text: &str) -> bool {
    toml::from_str::<toml::Table>(text)
        .ok()
        .and_then(|t| {
            t.get("allow_same_user_as_broker")
                .and_then(toml::Value::as_bool)
        })
        .unwrap_or(false)
}

fn declared(key: &str, value: Option<u64>, host: u64) -> Result<u64, SettingsError> {
    match value {
        Some(v) if host > 0 && v > host => Err(SettingsError(format!(
            "{key} = {v} is more than this host has ({host}); declare at most {host}"
        ))),
        Some(v) => Ok(v),
        None if host == 0 => Err(SettingsError(format!(
            "the host's {key} could not be measured; declare {key} in runner.toml"
        ))),
        None => Ok(host),
    }
}

/// The environment of the check of `spec`: that of jobs, and for a versioned entry with a path
/// its directory first in `PATH`, as a job that gets this version has it.
fn check_env(
    spec: &ProgramSpec,
    env: &[(String, String)],
) -> Result<Vec<(String, String)>, String> {
    let mut env = env.to_vec();
    let dir = spec.path.as_deref().and_then(Path::parent);
    let (Some(dir), Some(_)) = (dir, &spec.version) else {
        return Ok(env);
    };
    if let Some((_, path)) = env.iter_mut().find(|(n, _)| n == "PATH") {
        let dirs = std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(path.as_str()));
        *path = std::env::join_paths(dirs)
            .map_err(|e| format!("the PATH of the check cannot be built: {e}"))?
            .to_string_lossy()
            .into_owned();
    }
    Ok(env)
}

fn check_program(
    name: &str,
    spec: &ProgramSpec,
    search: Option<&str>,
    env: &[(String, String)],
) -> Result<(), String> {
    match (&spec.path, search) {
        (Some(p), _) if !p.is_file() => return Err(format!("{} does not exist", p.display())),
        (Some(_), _) => {}
        (None, _) if spec.check.is_some() => {}
        (None, None) => {
            return Err("not looked up: runner.toml has no [env] path, the PATH of jobs".into())
        }
        (None, Some(search)) => {
            find_in_job_path(name, search, env).ok_or_else(|| "not found in PATH".to_string())?;
        }
    }
    let Some(check) = &spec.check else {
        return Ok(());
    };
    let timeout = Duration::from_secs(
        spec.check_timeout_s
            .unwrap_or(DEFAULT_CHECK_TIMEOUT_S)
            .max(1),
    );
    let env = &check_env(spec, env)?;
    let os = lr_exec::os_env(env);
    let mut cmd = if cfg!(windows) {
        let shell = os
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case("ComSpec"))
            .map_or("cmd", |(_, v)| v.as_str());
        let mut c = Command::new(shell);
        c.arg("/C").arg(check);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(check);
        c
    };
    cmd.env_clear()
        .envs(os)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("check cannot start: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(format!(
                    "check `{check}` ended with {status} (it runs in the job environment: PATH from [env], HOME, TEMP and [job_env])"
                ))
            }
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("check `{check}` took longer than {timeout:?}"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    }
}
