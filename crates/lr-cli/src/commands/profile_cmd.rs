//! `profile check`: a summary of the project profiles and the secrets they ask for, checked before a run.

use super::args::ProfileAction;
use super::profile_summary::{
    command_line_warnings, compact_fit_lines, compact_secret_lines, fit_lines, on_any_platform,
    platform_narrowing_warnings, run_warnings, summarize, summary_lines_for, totals, totals_line,
    zones_suffix, BrokerFits, Problem, ProfileFits, ProfileSummary,
};
use super::slow::{self, Step};
use crate::ipc_client::IpcClient;
use crate::layer_store;
use crate::paths::Layout;
use crate::profiles_page::judge;
use crate::profiles_view::{self, RowFilter};
use crate::runner_config::SecretFrom;
use lr_broker::policy::PolicyFile;
use lr_core::{Profile, ResourceLayer, Zone};
use lr_hub::NotDerived;
use lr_proto::{CliReply, CliRequest, JobNeeds, ReadReply, ReadRequest};
use lr_runner::secret_var;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What `profile check` knows about the machine.
pub struct Machine {
    /// The policy of the broker, when it can be read here.
    pub policy: Option<PolicyFile>,
    /// The client label the policy compares with.
    pub label: String,
    /// The `[secret.*]` sources of every runner, by runner name.
    pub runners: Vec<(String, BTreeMap<String, SecretFrom>)>,
    /// Whether an environment variable is set to a non-empty value in this shell.
    pub env_set: fn(&str) -> bool,
    /// What the broker of this machine says when the policy cannot be read here.
    pub answered: Option<SecretAnswer>,
}

/// The answer of a broker about the secrets of the profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretAnswer {
    /// The label of this client at the broker.
    pub label: String,
    /// The names that label may use.
    pub allowed: BTreeSet<String>,
}

fn wanted(profile: &Profile) -> BTreeSet<String> {
    profile
        .secrets
        .iter()
        .chain(profile.steps.iter().flat_map(|s| s.secrets.iter()))
        .cloned()
        .collect()
}

/// The report lines for `profiles`; the flag is false when something would stop a run.
pub fn report(profiles: &[Profile], machine: &Machine) -> (Vec<String>, bool) {
    let found = report_checked(profiles, machine);
    let ok = !found.1.iter().any(|p| p.level == "error");
    (found.0, ok)
}

/// [`report`] with the findings: the policy that does not allow a secret is an error; a runner
/// that cannot give it is an error only when no runner of this installation can, a warning
/// while another one provides it.
pub fn report_checked(profiles: &[Profile], machine: &Machine) -> (Vec<String>, Vec<Problem>) {
    let mut out = Vec::new();
    let mut problems = Vec::new();
    for p in profiles {
        let names = wanted(p);
        if names.is_empty() {
            continue;
        }
        out.push(format!("profile {}", p.name));
        for name in names {
            out.push(format!(
                "  secret {name}: the job gets it as the variable {}",
                secret_var(&name)
            ));
            let mut problem = |level: &'static str, message: String| {
                problems.push(Problem {
                    profile: p.name.clone(),
                    check: "secrets",
                    level,
                    message,
                });
            };
            let allowed = match (&machine.policy, &machine.answered) {
                (Some(file), _) => Some(file.secrets_allowed(&machine.label).contains(&name)),
                (None, Some(a)) if a.label == machine.label => Some(a.allowed.contains(&name)),
                _ => None,
            };
            match allowed {
                None => out.push(match &machine.answered {
                    Some(a) => format!(
                        "    policy: not checked for the label \"{}\": policy.toml is not readable here and the broker answers only for your own label \"{}\"",
                        machine.label, a.label
                    ),
                    None => "    policy: not checked, policy.toml is not readable here (ask the machine owner)"
                        .into(),
                }),
                Some(true) => out.push(format!(
                    "    policy: allowed for the label \"{}\"",
                    machine.label
                )),
                Some(false) => {
                    let text = format!(
                        "policy: NOT allowed for the label \"{}\": add it to a [[secrets.allow]] entry with this label (the label of the [[local_user]] entry, not the --as of a run)",
                        machine.label
                    );
                    problem("error", format!("secret {name}: {text}"));
                    out.push(format!("    {text}"));
                }
            }
            if machine.runners.is_empty() {
                out.push("    runner: no runner of this installation to check".into());
            }
            let mut issues: Vec<(String, String)> = Vec::new();
            let mut provided = 0usize;
            for (runner, sources) in &machine.runners {
                match sources.get(&name) {
                    None => {
                        let text =
                            format!("runner {runner}: no [secret.{name}] in its runner.toml");
                        issues.push((text.clone(), text.clone()));
                        out.push(format!("    {text}"));
                    }
                    Some(SecretFrom::Env(var)) if (machine.env_set)(var) => {
                        provided += 1;
                        out.push(format!(
                            "    runner {runner}: env:{var}, set in this shell (a runner started earlier does not see it: restart it)"
                        ));
                    }
                    Some(SecretFrom::Env(var)) => {
                        let text = format!(
                            "runner {runner}: env:{var} is not set in this shell; the variable must exist in the environment of the runner process"
                        );
                        issues.push((text.clone(), text.clone()));
                        out.push(format!("    {text}"));
                    }
                    Some(SecretFrom::File(path)) if path.is_file() => {
                        provided += 1;
                        out.push(format!(
                            "    runner {runner}: file:{} exists (not read by this check)",
                            path.display()
                        ));
                    }
                    Some(SecretFrom::File(path)) => {
                        let text = format!(
                            "runner {runner}: file:{} does not exist; create it before the runner needs the secret",
                            path.display()
                        );
                        issues.push((text.clone(), text.clone()));
                        out.push(format!("    {text}"));
                    }
                    Some(SecretFrom::Keychain(entry)) => {
                        provided += 1;
                        out.push(format!(
                            "    runner {runner}: keychain:{entry} (not read by this check)"
                        ));
                    }
                }
            }
            let level = if provided == 0 { "error" } else { "warning" };
            for (_, text) in issues {
                problem(level, format!("secret {name}: {text}"));
            }
        }
    }
    if out.is_empty() {
        out.push("no profile asks for a secret".into());
    }
    (out, problems)
}

fn var_set(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty())
}

fn os_user() -> Option<String> {
    ["USERNAME", "USER"]
        .iter()
        .find_map(|k| std::env::var(k).ok())
        .filter(|v| !v.is_empty())
}

fn local_label(policy: &PolicyFile) -> Option<String> {
    let me = os_user()?.to_lowercase();
    policy
        .local_users
        .iter()
        .find(|u| u.name.to_lowercase().rsplit('\\').next() == Some(me.as_str()))
        .map(|u| u.label.clone())
}

fn read_policy(layout: &Layout) -> Option<PolicyFile> {
    let path = if layout.broker_is_service() {
        crate::paths::service_root().join("policy.toml")
    } else {
        layout.config_file("policy.toml")
    };
    lr_broker::policy::load(&std::fs::read_to_string(path).ok()?).ok()
}

fn runner_sources(layout: &Layout) -> Vec<(String, BTreeMap<String, SecretFrom>)> {
    let mut names = layout.runner_names();
    if names.is_empty() {
        names.push("(template)".into());
    }
    let host = crate::host::resources();
    names
        .into_iter()
        .filter_map(|name| {
            let path = crate::runner_file::in_use(layout, &name).ok().flatten()?;
            let text = std::fs::read_to_string(path).ok()?;
            let host_name = crate::facts::host_name();
            let cfg = crate::runner_config::RunnerConfig::parse(
                &text,
                Some(name.as_str()).filter(|n| *n != "(template)"),
                &host_name,
                layout.root.clone(),
                host,
            )
            .ok()?;
            Some((name, cfg.secrets))
        })
        .collect()
}

/// Asks the broker of this machine, through the hub, which of the secrets of `profiles` this
/// client may use; `None` without a secret, a hub or a broker that answers it.
async fn broker_answer(layout: &Layout, profiles: &[Profile]) -> Option<SecretAnswer> {
    let names: BTreeSet<String> = profiles.iter().flat_map(wanted).collect();
    if names.is_empty() {
        return None;
    }
    let client = super::jobs::hub(layout).await.ok()?;
    let request = ReadRequest::SecretAccess { names };
    let reply = super::view::read(&client, lr_hub::LOCAL_BROKER, request).await;
    client.close().await;
    match reply {
        Ok(ReadReply::SecretAccess { label, allowed }) => Some(SecretAnswer { label, allowed }),
        _ => None,
    }
}

/// The options of `submit` that change what an order needs, as `profile check` takes them.
#[derive(Debug, Clone, Default)]
pub struct Shape {
    /// `--platform`.
    pub platform: Option<String>,
    /// `--arg name=value`, in the order given.
    pub args: Vec<(String, String)>,
    /// `--zones` (or `--max-zone`).
    pub zones: Option<BTreeSet<Zone>>,
    /// `--timeout`, `--mem` and `--cpu`.
    pub run: lr_hub::RunResources,
    /// The argument names the whole file declares, when every profile of it is checked: such an
    /// argument goes only to the profiles that declare it.
    pub declared: BTreeSet<String>,
    /// The hub values of each profile, for those written as formulas of the speed of a runner.
    pub formulas: BTreeMap<String, ResourceLayer>,
}

/// Pairs of a profile name and a line about it.
pub type PlatformFindings = Vec<(String, String)>;

/// What `--platform` means for each of `profiles`: the first list holds the profiles that refuse
/// the value as `submit` does, with the error text, the second the profiles that list no
/// platforms, for which the value is matched against the platform label of the runners as is.
pub fn platform_findings(
    profiles: &[Profile],
    platform: Option<&str>,
) -> (PlatformFindings, PlatformFindings) {
    let (mut refused, mut notes) = (Vec::new(), Vec::new());
    let Some(platform) = platform else {
        return (refused, notes);
    };
    for p in profiles {
        match lr_core::resolve_for_platform(p, platform) {
            Err(e) => refused.push((p.name.clone(), e.to_string())),
            Ok(_) if lr_core::listed_platforms(p).is_empty() => notes.push((
                p.name.clone(),
                format!(
                    "profile {} lists no platforms: --platform {platform} is matched against the platform label of the runners as is",
                    p.name
                ),
            )),
            Ok(_) => {}
        }
    }
    (refused, notes)
}

/// The note of `profile check` when no hub answers.
pub const NO_HUB: &str = "the hub is not running: only the variants are checked, against the runners of this installation (localrunner up starts it)";

fn zone_names(p: &Profile) -> Vec<String> {
    lr_core::effective_zones(p)
        .iter()
        .map(ToString::to_string)
        .collect()
}

fn declares(profile: &Profile, name: &str) -> bool {
    profile.args.iter().any(|a| a.name == name)
}

/// The `--arg` values that concern `profile` when `profiles` are checked together: the ones it
/// declares, and the ones neither `declared` nor `profiles` name, so that a mistyped name is
/// still refused.
fn args_of(
    profile: &Profile,
    profiles: &[Profile],
    declared: &BTreeSet<String>,
    given: &[(String, String)],
) -> Vec<(String, String)> {
    given
        .iter()
        .filter(|(n, _)| {
            declares(profile, n)
                || !(declared.contains(n) || profiles.iter().any(|p| declares(p, n)))
        })
        .cloned()
        .collect()
}

/// Opens the step that names the broker whose answer is awaited.
pub type Awaiting<'a> = &'a (dyn Fn(&str) -> Step + Sync);

/// What the step around the wait for `broker` is called.
pub fn awaiting_text(broker: &str) -> String {
    format!("waiting for broker {broker} to check the profiles")
}

fn awaiting_broker(broker: &str) -> Step {
    slow::step(awaiting_text(broker))
}

fn judged_platforms(p: &Profile, named: Option<&str>) -> Vec<Option<String>> {
    let listed = lr_core::listed_platforms(p);
    match named {
        None if listed.len() > 1 => listed.into_iter().map(Some).collect(),
        _ => vec![named.map(str::to_string)],
    }
}

/// Asks every broker the hub knows which of its runners suit an order of each of `profiles`,
/// with the requirements derived as `submit` derives them with the options of `shape`. A profile
/// that leaves `--timeout`, `--mem` or `--cpu` to the run and does not get them from `shape` is
/// not checked, and nothing is asked for it. A profile that lists several platforms and gets no
/// `--platform` is judged for each: a runner that takes it on one of them fits. No order is
/// created; an error means the hub did not list its brokers.
pub async fn hub_fits(
    client: &IpcClient,
    profiles: &[Profile],
    shape: &Shape,
) -> Result<Vec<ProfileFits>, String> {
    hub_fits_awaiting(client, profiles, shape, &awaiting_broker).await
}

/// [`hub_fits`] with the caller's step around the wait for each broker.
pub async fn hub_fits_awaiting(
    client: &IpcClient,
    profiles: &[Profile],
    shape: &Shape,
    awaiting: Awaiting<'_>,
) -> Result<Vec<ProfileFits>, String> {
    let (names, unreachable) = super::view::reachable(client, None).await?;
    let mut out = Vec::new();
    for p in profiles {
        if !platform_findings(std::slice::from_ref(p), shape.platform.as_deref())
            .0
            .is_empty()
        {
            continue;
        }
        let args = args_of(p, profiles, &shape.declared, &shape.args);
        let mut found = ProfileFits {
            profile: p.name.clone(),
            error: None,
            left_to_run: Vec::new(),
            brokers: None,
            problems: Vec::new(),
            zones: zone_names(p),
        };
        let mut needs = Vec::new();
        let mut left = Vec::new();
        for platform in judged_platforms(p, shape.platform.as_deref()) {
            let derived = lr_hub::checked_needs(
                p.clone(),
                platform.as_deref(),
                shape.zones.as_ref(),
                &args,
                shape.run,
            );
            match derived {
                Ok(mut requirements) => {
                    if let Some(values) = shape.formulas.get(&p.name) {
                        requirements.scaling = scaling_of(values, shape.run, &requirements);
                    }
                    needs.push((platform, requirements));
                }
                Err(NotDerived::Refused(e)) => {
                    found.error = Some(e);
                    break;
                }
                Err(NotDerived::LeftToRun(flags)) => {
                    for flag in flags {
                        if !left.contains(&flag) {
                            left.push(flag);
                        }
                    }
                }
            }
        }
        if found.error.is_none() && !left.is_empty() {
            found.error = Some(format!(
                "the run brings {}; pass them to profile check as to submit",
                left.join("/")
            ));
            found.left_to_run = left.into_iter().map(str::to_string).collect();
        }
        if found.error.is_some() {
            out.push(found);
            continue;
        }
        found.problems = unreachable.clone();
        let mut brokers = Vec::new();
        for broker in &names {
            let (mut told, mut untold) = (Vec::new(), Vec::new());
            for (platform, requirements) in &needs {
                let request = ReadRequest::Fits {
                    needs: JobNeeds {
                        requirements: requirements.clone(),
                        args: args.iter().cloned().collect(),
                        bound_args: Vec::new(),
                        zones_default: false,
                        ran_with: None,
                    },
                };
                let _step = awaiting(broker);
                let problem = match super::view::read(client, broker, request).await {
                    Ok(ReadReply::Fits { fits }) => {
                        told.push((platform.clone(), fits));
                        continue;
                    }
                    Ok(other) => super::view::problem(broker, &other),
                    Err(e) => e,
                };
                untold.push((
                    platform.clone(),
                    vec!["the broker did not answer".to_string()],
                ));
                if !found.problems.contains(&problem) {
                    found.problems.push(problem);
                }
            }
            if told.is_empty() {
                continue;
            }
            let fits = match needs.len() {
                1 => told.into_iter().flat_map(|(_, fits)| fits).collect(),
                _ => on_any_platform(told, &untold),
            };
            brokers.push(BrokerFits {
                broker: broker.clone(),
                fits,
            });
        }
        found.brokers = Some(brokers);
        out.push(found);
    }
    Ok(out)
}

/// The formulas of `values` for an order that needs `needs`, without those a run flag replaces.
fn scaling_of(
    values: &ResourceLayer,
    run: lr_hub::RunResources,
    needs: &lr_core::Requirements,
) -> Option<Box<lr_core::Scaling>> {
    let mut values = values.clone();
    if run.timeout_s.is_some() {
        values.timeout_s = None;
    }
    if run.cpu.is_some() {
        values.cpu = None;
    }
    lr_core::Scaling::of(&values, needs)
}

/// Which hub values `profile check` takes.
pub struct HubValues {
    /// The project named with `--project`.
    pub project: Option<String>,
    /// Whether the hub values are left out.
    pub repo_only: bool,
}

/// The project a command works with and the folder of its profiles, unknown for a project
/// named by a name that is not the current one.
fn target(project: Option<&str>) -> (String, Option<PathBuf>) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let (current, root) = crate::facts::project_of(&cwd);
    match project {
        Some(p) if !lr_core::same_project(p, &current) => {
            let folder = Path::new(p);
            match folder.is_absolute() && folder.is_dir() {
                true => {
                    let (key, root) = crate::facts::project_of(folder);
                    (key, Some(root))
                }
                false => (p.to_string(), None),
            }
        }
        _ => (current, Some(root)),
    }
}

/// The profiles file of a command: the given one, else that of the named project, else that of
/// the current directory.
pub fn profiles_file(file: Option<&Path>, project: Option<&str>) -> Result<PathBuf, String> {
    let relative = || Path::new(".localrunner").join("profiles.toml");
    match (file, project) {
        (Some(file), _) => Ok(file.to_path_buf()),
        (None, None) => Ok(relative()),
        (None, Some(_)) => match target(project) {
            (_, Some(root)) => Ok(root.join(".localrunner").join("profiles.toml")),
            (name, None) => Err(format!(
                "no folder of project {name}: run the command in it, or pass the folder to --project"
            )),
        },
    }
}

/// Puts the hub values of the project over `profiles`; with `broken` (a check of the whole
/// file) names the entries without a profile.
fn apply_hub_values(
    layout: &Layout,
    project: Option<&str>,
    profiles: &mut [Profile],
    broken: Option<&[lr_core::BrokenProfile]>,
) -> Result<(Vec<String>, BTreeMap<String, ResourceLayer>), String> {
    let dir = layer_store::profiles_dir(layout)?;
    let (key, _) = target(project);
    let Some((file, layer)) = layer_store::layer_of(&dir, &key)? else {
        return Ok(Default::default());
    };
    let lines = broken.map_or_else(Vec::new, |broken| {
        let known: Vec<String> = profiles
            .iter()
            .map(|p| p.name.clone())
            .chain(broken.iter().map(|b| b.name.clone()))
            .collect();
        layer_store::orphans(&layer, &known)
            .into_iter()
            .map(|name| {
                format!("{file}: values for profile {name}, which the repository does not have")
            })
            .collect()
    });
    for p in profiles {
        if let Some(values) = layer.profiles.get(&p.name) {
            lr_core::apply_layer(p, values);
        }
    }
    Ok((lines, layer.profiles))
}

struct Table {
    project: String,
    file: PathBuf,
    layer: Option<(String, lr_core::LayerFile)>,
    parsed: lr_core::ProfileFile,
}

fn table_of(
    layout: &Layout,
    file: Option<&Path>,
    project: Option<&str>,
    repo_only: bool,
) -> Result<Table, String> {
    let (project, root) = target(project);
    let file = match (file, root) {
        (Some(file), _) => file.to_path_buf(),
        (None, Some(root)) => root.join(".localrunner").join("profiles.toml"),
        (None, None) => {
            return Err(format!(
                "no folder of project {project}: run the command in it, or pass the folder to --project"
            ))
        }
    };
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let parsed = lr_core::parse_profile_file(&text).map_err(|e| e.to_string())?;
    let layer = match repo_only {
        true => None,
        false => layer_store::layer_of(&layer_store::profiles_dir(layout)?, &project)?,
    };
    Ok(Table {
        project,
        file,
        layer,
        parsed,
    })
}

struct Listed {
    project: String,
    file: PathBuf,
    hub_file: Option<String>,
    rows: Vec<profiles_view::ProfileRow>,
    orphans: Vec<String>,
}

async fn listed(
    layout: &Layout,
    project: Option<&str>,
    repo_only: bool,
    filter: &RowFilter,
    awaiting: Awaiting<'_>,
) -> Result<Listed, String> {
    let table = table_of(layout, None, project, repo_only)?;
    let layer = table.layer.as_ref().map(|(_, l)| l);
    let mut rows = profiles_view::rows(&table.parsed, layer);
    let known: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
    let orphans = layer.map_or_else(Vec::new, |l| layer_store::orphans(l, &known));
    let mut profiles = table.parsed.profiles.clone();
    for p in &mut profiles {
        if let Some(values) = layer.and_then(|l| l.profiles.get(&p.name)) {
            lr_core::apply_layer(p, values);
        }
    }
    rows.retain(|r| filter.shows(r));
    profiles.retain(|p| rows.iter().any(|r| r.name == p.name));
    match super::jobs::hub(layout).await {
        Ok(client) => {
            judge(Ok(&client), &profiles, &mut rows, awaiting).await;
            client.close().await;
        }
        Err(_) => judge(Err(NO_HUB), &profiles, &mut rows, awaiting).await,
    }
    Ok(Listed {
        project: table.project,
        file: table.file,
        hub_file: table.layer.map(|(file, _)| file),
        rows,
        orphans,
    })
}

fn document(listed: &Listed) -> serde_json::Value {
    serde_json::json!({
        "project": listed.project,
        "file": listed.file.display().to_string(),
        "hub_file": listed.hub_file,
        "profiles": listed.rows,
        "orphans": listed.orphans,
    })
}

/// What `profile list --json` prints.
pub async fn listing(
    layout: &Layout,
    project: Option<&str>,
    repo_only: bool,
) -> Result<serde_json::Value, String> {
    let listed = listed(
        layout,
        project,
        repo_only,
        &RowFilter::default(),
        &awaiting_broker,
    )
    .await?;
    Ok(document(&listed))
}

/// `profile list` printed to `out`, with the caller's step around the wait for each broker.
pub async fn list_to(
    layout: &Layout,
    project: Option<&str>,
    repo_only: bool,
    json: bool,
    filter: &RowFilter,
    awaiting: Awaiting<'_>,
    out: &mut (dyn std::io::Write + Send),
) -> Result<i32, String> {
    let listed = listed(layout, project, repo_only, filter, awaiting).await?;
    let mut text = match json {
        true => vec![serde_json::to_string(&document(&listed)).map_err(|e| e.to_string())?],
        false => vec![profiles_view::text(&listed.rows)],
    };
    if !json && listed.rows.is_empty() && *filter != RowFilter::default() {
        text = vec!["no profile matches the filters".to_string()];
    }
    if !json {
        if let Some(file) = &listed.hub_file {
            text.push(format!("hub values of {}: {file}", listed.project));
        }
        text.extend(listed.orphans.iter().map(|name| {
            format!("warning: hub values for profile {name}, which the repository does not have")
        }));
    }
    writeln!(out, "{}", text.join("\n")).map_err(|e| e.to_string())?;
    Ok(0)
}

/// `profile show --origin`: the resources with the source of each, then the arguments.
fn show_origin(
    layout: &Layout,
    profile: &str,
    file: Option<&Path>,
    project: Option<&str>,
    repo_only: bool,
    json: bool,
) -> Result<i32, String> {
    let table = table_of(layout, file, project, repo_only)?;
    let layer = table.layer.as_ref().map(|(_, l)| l);
    let row = profiles_view::rows(&table.parsed, layer)
        .into_iter()
        .find(|r| r.name == profile)
        .ok_or_else(|| format!("no profile {profile} in {}", table.file.display()))?;
    if let Some(error) = &row.error {
        return Err(error.clone());
    }
    if json {
        let commands = table
            .parsed
            .profiles
            .into_iter()
            .find(|p| p.name == profile)
            .map(|mut p| {
                if let Some(values) = layer.and_then(|l| l.profiles.get(profile)) {
                    lr_core::apply_layer(&mut p, values);
                }
                lr_core::command_rows(&p)
            });
        let doc = serde_json::json!({
            "project": table.project,
            "profile": row,
            "commands": commands,
        });
        println!(
            "{}",
            serde_json::to_string(&doc).map_err(|e| e.to_string())?
        );
        return Ok(0);
    }
    for (key, cell) in [
        ("timeout_s", &row.timeout_s),
        ("mem_mb", &row.mem_mb),
        ("cpu", &row.cpu),
        ("disk_mb", &row.disk_mb),
    ] {
        let number = |v: Option<u64>| v.map_or_else(|| "-".to_string(), |v| v.to_string());
        let source = match cell.hub {
            true => format!("hub (repository: {})", number(cell.repo)),
            false => "repo".to_string(),
        };
        let value = match &cell.formula {
            Some(formula) => format!("{formula} = {}", number(cell.value)),
            None => number(cell.value),
        };
        println!("{key:<10} {value:<8} {source}");
    }
    show(profile, Some(&table.file), false)
}

/// `profile set`.
fn set(
    layout: &Layout,
    profile: &str,
    values: &ResourceLayer,
    project: Option<&str>,
) -> Result<i32, String> {
    if *values == ResourceLayer::default() {
        return Err("give at least one of --mem, --cpu, --timeout, --disk".into());
    }
    let (project, root) = target(project);
    let file = root.map(|r| r.join(".localrunner").join("profiles.toml"));
    if let Some(file) = file.filter(|f| f.is_file()) {
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let parsed = lr_core::parse_profile_file(&text).map_err(|e| e.to_string())?;
        let known = parsed.profiles.iter().any(|p| p.name == profile)
            || parsed.broken.iter().any(|b| b.name == profile);
        if !known {
            return Err(format!("no profile {profile} in {}", file.display()));
        }
    }
    let dir = layer_store::profiles_dir(layout)?;
    let written = layer_store::set_values(&dir, &project, profile, values)?;
    println!(
        "hub values of profile {profile} of {project} written to {}",
        written.display()
    );
    Ok(0)
}

/// `profile unset`.
fn unset(
    layout: &Layout,
    profile: &str,
    keys: &[String],
    project: Option<&str>,
) -> Result<i32, String> {
    let (project, _) = target(project);
    let dir = layer_store::profiles_dir(layout)?;
    let written = layer_store::unset_values(&dir, &project, profile, keys)?;
    println!(
        "hub values of profile {profile} of {project} removed in {}",
        written.display()
    );
    Ok(0)
}

/// `profile forget`.
async fn forget(layout: &Layout, project: &str, yes: bool) -> Result<i32, String> {
    let mut stdio = super::confirm::Stdio::new();
    let names = [project.to_string(), target(Some(project)).0];
    let client = super::jobs::hub(layout).await?;
    let done =
        crate::project_forget::forget_asked(layout, &client, &names, yes, &mut stdio.console())
            .await;
    client.close().await;
    done
}

/// `profile show <name>`: the arguments the profile takes and its commands.
pub fn show(profile: &str, file: Option<&Path>, json: bool) -> Result<i32, String> {
    let default = Path::new(".localrunner").join("profiles.toml");
    let path = file.unwrap_or(&default);
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let parsed = lr_core::parse_profile_file(&text).map_err(|e| e.to_string())?;
    if let Some(b) = parsed.broken.iter().find(|b| b.name == profile) {
        return Err(b.error.to_string());
    }
    let found = parsed
        .profiles
        .iter()
        .find(|p| p.name == profile)
        .ok_or_else(|| format!("no profile {profile} in {}", path.display()))?;
    let specs: Vec<super::profile_summary::ArgSummary> = found
        .args
        .iter()
        .map(|a| super::profile_summary::ArgSummary::of(found, a))
        .collect();
    let commands = lr_core::command_rows(found);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "profile": profile,
                "platforms": platforms_of(found),
                "args": specs,
                "commands": commands,
            })
        );
        return Ok(0);
    }
    println!("{}", platforms_line(found));
    let out = crate::render::Out::detect();
    let args = super::profile_summary::arg_lines(profile, &specs, &out);
    for line in args
        .into_iter()
        .chain(super::profile_summary::command_lines(&commands, &out))
    {
        println!("{line}");
    }
    Ok(0)
}

/// The platforms `p` serves: its `platforms` and the keys of its `[platform.<OS>]` sections;
/// empty when it names none and serves every platform.
pub fn platforms_of(p: &Profile) -> Vec<String> {
    lr_core::listed_platforms(p)
}

/// The line of `profile show` with the platforms the profile serves.
pub fn platforms_line(p: &Profile) -> String {
    match platforms_of(p) {
        list if list.is_empty() => format!("profile {} serves every platform", p.name),
        list if p.platforms.is_empty() => format!(
            "profile {} serves only {} (its [platform.<OS>] sections limit it: `platforms` is not set)",
            p.name,
            list.join(", ")
        ),
        list => format!("profile {} serves {}", p.name, list.join(", ")),
    }
}

/// Tells a running hub about the project of a `profile` command, so the dashboard can show its
/// profiles. A hub that is not running, or too old to know the request, changes nothing.
async fn remember(layout: &Layout, project: Option<&str>) {
    let (project, Some(root)) = target(project) else {
        return;
    };
    if !root.join(".localrunner").join("profiles.toml").is_file() {
        return;
    }
    let Ok(client) = super::jobs::hub(layout).await else {
        return;
    };
    let request = CliRequest::SeeProject {
        project,
        root: root.display().to_string(),
    };
    let _ = client.call::<_, CliReply>(&request).await;
    client.close().await;
}

/// Replaces a `--project` that names a project by its folder with the path of that project.
async fn resolve_folder_name(layout: &Layout, project: &mut Option<String>) -> Result<(), String> {
    let Some(name) = project.as_deref() else {
        return Ok(());
    };
    if name.contains(['/', '\\']) {
        return Ok(());
    }
    let (current, _) = target(None);
    let client = super::jobs::hub(layout).await.ok();
    let found =
        crate::project_forget::named_by_folder(layout, client.as_ref(), &current, name).await;
    if let Some(client) = client {
        client.close().await;
    }
    if let Some(found) = found? {
        *project = Some(found);
    }
    Ok(())
}

/// `profile check ...`: dispatches the action.
pub async fn run(layout: &Layout, mut action: ProfileAction) -> Result<i32, String> {
    match &mut action {
        ProfileAction::Forget { .. } => {}
        ProfileAction::Show { project, .. }
        | ProfileAction::Check { project, .. }
        | ProfileAction::List { project, .. }
        | ProfileAction::Set { project, .. }
        | ProfileAction::Unset { project, .. } => resolve_folder_name(layout, project).await?,
    }
    let seen = match &action {
        ProfileAction::Forget { .. } => None,
        ProfileAction::Show { project, .. }
        | ProfileAction::Check { project, .. }
        | ProfileAction::List { project, .. }
        | ProfileAction::Set { project, .. }
        | ProfileAction::Unset { project, .. } => Some(project.clone()),
    };
    if let Some(project) = seen {
        remember(layout, project.as_deref()).await;
    }
    match action {
        ProfileAction::Forget { project, yes } => forget(layout, &project, yes).await,
        ProfileAction::Show {
            profile,
            file,
            json,
            origin,
            project,
            repo_only,
        } => match origin {
            false => {
                let file = profiles_file(file.as_deref(), project.as_deref())?;
                show(&profile, Some(&file), json)
            }
            true => show_origin(
                layout,
                &profile,
                file.as_deref(),
                project.as_deref(),
                repo_only,
                json,
            ),
        },
        ProfileAction::List {
            project,
            repo_only,
            json,
            filter,
        } => {
            let mut out = slow::stdout();
            let (project, filter) = (project.as_deref(), filter.rows());
            list_to(
                layout,
                project,
                repo_only,
                json,
                &filter,
                &awaiting_broker,
                &mut out,
            )
            .await
        }
        ProfileAction::Set {
            profile,
            mem,
            cpu,
            timeout,
            disk,
            project,
        } => {
            let amount = |key: &str, text: Option<String>| {
                text.map(|text| layer_store::parse_amount(key, &text))
                    .transpose()
            };
            let values = ResourceLayer {
                timeout_s: amount("timeout", timeout)?,
                mem_mb: mem,
                cpu: amount("cpu", cpu)?,
                disk_mb: disk,
            };
            set(layout, &profile, &values, project.as_deref())
        }
        ProfileAction::Unset {
            profile,
            keys,
            project,
        } => unset(layout, &profile, &keys, project.as_deref()),
        ProfileAction::Check {
            profile,
            label,
            file,
            platform,
            args,
            zones,
            max_zone,
            timeout,
            mem,
            cpu,
            json,
            verbose,
            strict,
            project,
            repo_only,
        } => {
            let hub = HubValues { project, repo_only };
            let shape = Shape {
                declared: BTreeSet::new(),
                formulas: BTreeMap::new(),
                platform,
                args,
                zones: zones.or(max_zone.map(Zone::up_to)),
                run: lr_hub::RunResources {
                    timeout_s: timeout,
                    mem_mb: mem,
                    cpu,
                },
            };
            check(
                layout,
                profile.as_deref(),
                label.as_deref(),
                file.as_deref(),
                &shape,
                json,
                verbose,
                strict,
                &hub,
            )
            .await
        }
    }
}

async fn runners_of_hub(
    layout: &Layout,
    profiles: &[Profile],
    shape: &Shape,
) -> Result<Vec<ProfileFits>, String> {
    let Ok(client) = super::jobs::hub(layout).await else {
        return Err(NO_HUB.to_string());
    };
    let found = hub_fits(&client, profiles, shape).await;
    client.close().await;
    found.map_err(|e| {
        format!("the hub did not list its brokers ({e}): only the variants are checked, against the runners of this installation")
    })
}

/// `profile check [profile] [--label L] [--file path] [--platform P] [--arg n=v] [--zones Z]
/// [--timeout S] [--mem SIZE] [--cpu N] [--json] [--strict]`: the summary, the warnings, the verdict of every runner of the hub and the secrets
/// report.
#[allow(clippy::too_many_arguments)]
pub async fn check(
    layout: &Layout,
    profile: Option<&str>,
    label: Option<&str>,
    file: Option<&Path>,
    shape: &Shape,
    json: bool,
    verbose: bool,
    strict: bool,
    hub: &HubValues,
) -> Result<i32, String> {
    let path = profiles_file(file, hub.project.as_deref())?;
    let path = path.as_path();
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let parsed = lr_core::parse_profile_file(&text).map_err(|e| e.to_string())?;
    let mut profiles = parsed.profiles;
    let (mut broken, mut needs) = (parsed.broken, parsed.broken_needs);
    let ignored = lr_core::ignored_sections(&text).map_err(|e| e.to_string())?;
    let mut shape = shape.clone();
    if profile.is_none() {
        shape.declared = lr_core::declared_arg_names(&text).map_err(|e| e.to_string())?;
    }
    let shape = &shape;
    if let Some(name) = profile {
        if let Some(b) = broken.iter().find(|b| b.name == name) {
            return Err(b.error.to_string());
        }
        broken.clear();
        needs.clear();
        profiles.retain(|p| p.name == name);
        if profiles.is_empty() {
            return Err(format!("no profile {name} in {}", path.display()));
        }
    }
    let (hub_lines, formulas) = match hub.repo_only {
        true => Default::default(),
        false => apply_hub_values(
            layout,
            hub.project.as_deref(),
            &mut profiles,
            profile.is_none().then_some(broken.as_slice()),
        )?,
    };
    let policy = read_policy(layout);
    let answered = match &policy {
        Some(_) => None,
        None => broker_answer(layout, &profiles).await,
    };
    let label = label
        .map(str::to_string)
        .or_else(|| policy.as_ref().and_then(local_label))
        .or_else(|| answered.as_ref().map(|a| a.label.clone()))
        .unwrap_or_default();
    let machine = Machine {
        policy,
        label,
        runners: runner_sources(layout),
        env_set: var_set,
        answered,
    };
    let (secret_lines, secret_problems) = report_checked(&profiles, &machine);
    let shape = &Shape {
        formulas,
        ..shape.clone()
    };
    let runners = runners_of_hub(layout, &profiles, shape).await;
    let facts = match &runners {
        Ok(_) => Vec::new(),
        Err(_) => super::variant_check::local_facts(layout),
    };
    let (runners, note) = match runners {
        Ok(list) => (Some(list), None),
        Err(note) => (None, Some(note)),
    };
    let variant_lines: Vec<String> = profiles
        .iter()
        .flat_map(|p| super::variant_check::variant_warnings(p, &facts))
        .collect();
    let summaries: Vec<ProfileSummary> = profiles.iter().map(summarize).collect();
    let (platform_refused, platform_notes) =
        platform_findings(&profiles, shape.platform.as_deref());
    let run_lines = run_warnings(&summaries);
    let length_lines: Vec<String> = profiles.iter().flat_map(command_line_warnings).collect();
    let narrow_lines = platform_narrowing_warnings(&profiles);
    let zone_lines: Vec<String> = profiles
        .iter()
        .filter_map(lr_core::dropped_zones_warning)
        .collect();
    let undeclared_args: BTreeSet<&str> = shape
        .args
        .iter()
        .map(|(n, _)| n.as_str())
        .filter(|n| profile.is_none() && !shape.declared.contains(*n))
        .collect();
    let mut problems: Vec<Problem> = Vec::new();
    let finding =
        |profile: &str, check: &'static str, level: &'static str, message: String| Problem {
            profile: profile.to_string(),
            check,
            level,
            message,
        };
    for b in &broken {
        problems.push(finding(&b.name, "profile", "error", b.error.to_string()));
    }
    for (name, message) in &platform_refused {
        problems.push(finding(name, "platform", "error", message.clone()));
    }
    for e in &needs {
        problems.push(finding("", "needs", "error", e.to_string()));
    }
    if profiles.is_empty() && broken.is_empty() && needs.is_empty() {
        problems.push(finding(
            "",
            "profile",
            "error",
            format!("no profiles in {}", path.display()),
        ));
    }
    for name in &undeclared_args {
        problems.push(finding(
            "",
            "args",
            "error",
            format!("argument `{name}`: no profile of the file declares it"),
        ));
    }
    problems.extend(secret_problems);
    for w in &variant_lines {
        problems.push(finding("", "variants", "warning", w.clone()));
    }
    for w in &run_lines {
        problems.push(finding("", "run", "warning", w.clone()));
    }
    for w in &length_lines {
        problems.push(finding("", "command", "warning", w.clone()));
    }
    for w in &narrow_lines {
        problems.push(finding("", "platform", "warning", w.clone()));
    }
    for w in &zone_lines {
        problems.push(finding("", "zones", "warning", w.clone()));
    }
    for w in &hub_lines {
        problems.push(finding("", "hub", "warning", w.clone()));
    }
    let counted = totals(profiles.len() + broken.len(), &problems);
    let ok = counted.passes(strict);
    let variant_lines: Vec<String> = variant_lines
        .into_iter()
        .chain(run_lines)
        .chain(length_lines)
        .chain(narrow_lines)
        .chain(zone_lines)
        .chain(hub_lines)
        .collect();
    if json {
        let doc = serde_json::json!({
            "file": path.display().to_string(),
            "ok": ok,
            "summary": counted,
            "problems": problems,
            "profiles": summaries,
            "ignored_sections": ignored,
            "broken": broken
                .iter()
                .map(|b| serde_json::json!({ "profile": b.name, "error": b.error.to_string() }))
                .collect::<Vec<_>>(),
            "broken_needs": needs.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "variant_warnings": variant_lines,
            "runners": runners,
            "note": note,
            "platform_notes": platform_notes.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>(),
            "secrets": { "ok": !problems.iter().any(|p| p.check == "secrets" && p.level == "error"), "lines": secret_lines },
        });
        println!("{doc}");
        return Ok(i32::from(!ok));
    }
    for name in &ignored {
        println!(
            "warning: ignored top-level section [{name}]: only [profile.<name>], [needs.<name>], [defaults] and [snippet] are read"
        );
    }
    for e in &needs {
        println!("error: {e}");
    }
    for b in &broken {
        println!("error: profile {} cannot be used: {}", b.name, b.error);
    }
    for (_, message) in &platform_refused {
        println!("error: {message}");
    }
    for p in problems.iter().filter(|p| p.check == "args") {
        println!("error: {}", p.message);
    }
    for (_, message) in &platform_notes {
        println!("note: {message}");
    }
    if profiles.is_empty() && broken.is_empty() && needs.is_empty() {
        println!("no profiles in {}", path.display());
    }
    let compact = profile.is_none() && !verbose;
    let described = match (compact, &runners) {
        (false, _) => summary_lines_for(&summaries, true),
        (true, Some(_)) => Vec::new(),
        (true, None) => summaries
            .iter()
            .flat_map(|s| {
                summary_lines_for(std::slice::from_ref(s), false)
                    .into_iter()
                    .filter(|l| !l.starts_with(' '))
                    .map(|l| l + &zones_suffix(", ", &s.allowed_zones))
            })
            .collect(),
    };
    let runner_lines = match (&runners, &note) {
        (Some(list), _) if compact => compact_fit_lines(list),
        (Some(list), _) => fit_lines(list),
        (None, Some(note)) => vec![format!("note: {note}")],
        (None, None) => Vec::new(),
    };
    let secret_lines = match compact {
        true => compact_secret_lines(&secret_lines, &problems),
        false => secret_lines,
    };
    for l in described
        .into_iter()
        .chain(variant_lines.into_iter().map(|w| format!("warning: {w}")))
        .chain(runner_lines)
        .chain(secret_lines)
    {
        println!("{l}");
    }
    println!("{}", totals_line(&counted));
    Ok(i32::from(!ok))
}
