//! The `localrunner` plugin in the coding agents of this machine: `upgrade` finds the copies
//! that are older than the binary it installs and offers to update them through the CLI of the
//! agent (Claude Code, Codex).

use super::bounded::{output_within, RealPace, PLUGIN_LIST_WITHIN, UPDATE_WITHIN};
use std::path::PathBuf;
use std::time::Duration;

/// A coding agent that has a plugin CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    /// Claude Code (`claude`).
    Claude,
    /// Codex (`codex`).
    Codex,
}

impl Agent {
    /// The program name.
    pub fn program(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }

    fn other(self) -> Agent {
        match self {
            Agent::Claude => Agent::Codex,
            Agent::Codex => Agent::Claude,
        }
    }
}

/// An installed copy of the `localrunner` plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The agent it is installed in.
    pub agent: Agent,
    /// `localrunner@<marketplace>`.
    pub id: String,
    /// The installed version.
    pub version: String,
    /// The installation scope, when the agent tells it (`user`, `project`, `local`).
    pub scope: Option<String>,
    /// The project of a project-scope copy.
    pub project: Option<PathBuf>,
}

impl Installed {
    fn marketplace(&self) -> &str {
        self.id.split_once('@').map_or("", |(_, m)| m)
    }
}

/// One program to run, optionally in a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The program.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// The directory it runs in.
    pub cwd: Option<PathBuf>,
}

impl Step {
    fn new(program: &str, args: &[&str], cwd: Option<PathBuf>) -> Step {
        Step {
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd,
        }
    }

    /// The command as a person types it.
    pub fn line(&self) -> String {
        format!("{} {}", self.program, self.args.join(" "))
    }
}

/// How long `step` may take: a list of plugins much less than an update.
pub fn limit_of(step: &Step) -> Duration {
    match step.args.iter().any(|a| a == "list") {
        true => PLUGIN_LIST_WITHIN,
        false => UPDATE_WITHIN,
    }
}

/// Runs the programs of the agents.
pub trait Agents {
    /// Runs `step` and gives its standard output, or the reason it failed (the program is not
    /// installed, it exited with an error).
    fn run(&self, step: &Step) -> Result<String, String>;

    /// The highest `localrunner` version each marketplace has in the plugin cache of Codex;
    /// `None` when the cache does not tell.
    fn codex_cache(&self) -> Option<Vec<String>> {
        None
    }

    /// Whether `program` is installed.
    fn present(&self, _program: &str) -> bool {
        true
    }
}

/// The agents of this machine.
pub struct OsAgents;

impl Agents for OsAgents {
    fn codex_cache(&self) -> Option<Vec<String>> {
        let home = match std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => crate::os_service::home_dir().ok()?.join(".codex"),
        };
        codex_cache_versions(&home)
    }

    fn present(&self, program: &str) -> bool {
        let search = std::env::var("PATH").unwrap_or_default();
        crate::runner_config::find_in_path(program, &search).is_some()
    }

    fn run(&self, step: &Step) -> Result<String, String> {
        let mut cmd = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", &step.program]);
            c
        } else {
            std::process::Command::new(&step.program)
        };
        cmd.args(&step.args);
        if let Some(dir) = &step.cwd {
            cmd.current_dir(dir);
        }
        let _step = super::slow::step(format!("running `{}`", step.line()));
        let out = output_within(&mut cmd, limit_of(step), &RealPace::new())?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            let text = String::from_utf8_lossy(&out.stderr);
            let text = text.trim();
            Err(if text.is_empty() {
                format!("exit code {}", out.status.code().unwrap_or(-1))
            } else {
                text.lines().last().unwrap_or("").to_string()
            })
        }
    }
}

/// The highest `localrunner` version each marketplace has in the plugin cache under
/// `codex_home` (`plugins/cache/<marketplace>/localrunner/<version>`); `None` when there is no
/// copy, a directory cannot be read or a version directory is not named by a version.
pub fn codex_cache_versions(codex_home: &std::path::Path) -> Option<Vec<String>> {
    let mut highest = Vec::new();
    for market in subdirectories(&codex_home.join("plugins").join("cache"))? {
        let plugin = market.join("localrunner");
        if !plugin.try_exists().ok()? {
            continue;
        }
        let versions = subdirectories(&plugin)?
            .iter()
            .map(|dir| super::upgrade_cmd::parse_version(dir.file_name()?.to_str()?))
            .collect::<Option<Vec<_>>>()?;
        highest.push(versions.into_iter().max_by_key(|v| v.number)?);
    }
    highest.sort_by_key(|v| v.number);
    (!highest.is_empty()).then(|| highest.into_iter().map(|v| v.text).collect())
}

fn subdirectories(dir: &std::path::Path) -> Option<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if std::fs::metadata(&path).ok()?.is_dir() {
            found.push(path);
        }
    }
    Some(found)
}

/// The versions in the plugin cache of Codex when none of them is older than `new`.
fn current_in_cache(agents: &dyn Agents, new: &str) -> Option<Vec<String>> {
    use super::upgrade_cmd::parse_version;
    let new = parse_version(new)?;
    let cached = agents.codex_cache()?;
    cached
        .iter()
        .all(|v| parse_version(v).is_some_and(|v| v.number >= new.number))
        .then_some(cached)
}

/// The `localrunner` plugins in `claude plugin list --json`; an error when the answer is not a
/// list of plugins with an `id` each.
pub fn parse_claude_list(json: &str) -> Result<Vec<Installed>, String> {
    let unreadable = |why: String| format!("the answer is not a list of plugins: {why}");
    let items: Vec<serde_json::Value> =
        serde_json::from_str(json).map_err(|e| unreadable(e.to_string()))?;
    let mut found = Vec::new();
    for p in &items {
        let id = p
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| unreadable("an entry has no `id`".into()))?;
        if !id.starts_with("localrunner@") {
            continue;
        }
        found.push(Installed {
            agent: Agent::Claude,
            id: id.to_string(),
            version: p
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .into(),
            scope: p.get("scope").and_then(|v| v.as_str()).map(String::from),
            project: p
                .get("projectPath")
                .and_then(|v| v.as_str())
                .map(PathBuf::from),
        });
    }
    Ok(found)
}

/// The installed `localrunner` plugins in the table of `codex plugin list`.
pub fn parse_codex_list(text: &str) -> Vec<Installed> {
    text.lines()
        .filter(|l| l.starts_with("localrunner@"))
        .filter_map(|l| {
            let cols: Vec<&str> = l
                .split("  ")
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect();
            let (id, status, version) = (cols.first()?, cols.get(1)?, cols.get(2)?);
            status.starts_with("installed").then(|| Installed {
                agent: Agent::Codex,
                id: id.to_string(),
                version: version.to_string(),
                scope: None,
                project: None,
            })
        })
        .collect()
}

/// The copies in `found` older than `new` (a version such as `0.12.0`, a pre-release suffix is
/// ignored); a copy whose version cannot be read counts as older.
pub fn outdated(found: &[Installed], new: &str) -> Vec<Installed> {
    use super::upgrade_cmd::parse_version;
    let Some(new) = parse_version(new) else {
        return Vec::new();
    };
    found
        .iter()
        .filter(|p| parse_version(&p.version).is_none_or(|v| v.number < new.number))
        .cloned()
        .collect()
}

/// What updates `plugin`: the marketplace is refreshed first, so the agent sees the new
/// version, then the plugin is updated in its own scope (a project copy from its project).
pub fn update_steps(plugin: &Installed) -> Vec<Step> {
    let market = plugin.marketplace();
    match plugin.agent {
        Agent::Claude => {
            let scope = plugin.scope.as_deref().unwrap_or("user");
            vec![
                Step::new(
                    "claude",
                    &["plugin", "marketplace", "update", market],
                    plugin.project.clone(),
                ),
                Step::new(
                    "claude",
                    &["plugin", "update", &plugin.id, "--scope", scope, "--yes"],
                    plugin.project.clone(),
                ),
            ]
        }
        Agent::Codex => vec![
            Step::new("codex", &["plugin", "marketplace", "upgrade", market], None),
            Step::new("codex", &["plugin", "add", &plugin.id], None),
        ],
    }
}

/// What one agent answered about its `localrunner` plugins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    /// The agent is not installed.
    NotInstalled,
    /// `--plugins` names none of its copies, so it was not asked.
    Excluded,
    /// Its list command failed or its answer could not be read, with the command and the reason.
    Failed(String),
    /// The installed copies, empty when there is none.
    Found(Vec<Installed>),
}

type Parse = fn(&str) -> Result<Vec<Installed>, String>;

/// Asks each agent that `selection` can take a copy of for its installed `localrunner` plugins.
pub fn survey(agents: &dyn Agents, selection: Option<&Selection>) -> [(Agent, Listing); 2] {
    let ask = |agent: Agent, args: &[&str], parse: Parse| {
        if selection.is_some_and(|s| !s.asks(agent)) {
            return (agent, Listing::Excluded);
        }
        if !agents.present(agent.program()) {
            return (agent, Listing::NotInstalled);
        }
        let step = Step::new(agent.program(), args, None);
        match agents.run(&step).and_then(|out| parse(&out)) {
            Ok(found) => (agent, Listing::Found(found)),
            Err(e) => (agent, Listing::Failed(format!("`{}`: {e}", step.line()))),
        }
    };
    [
        ask(
            Agent::Claude,
            &["plugin", "list", "--json"],
            parse_claude_list,
        ),
        ask(Agent::Codex, &["plugin", "list"], |text| {
            Ok(parse_codex_list(text))
        }),
    ]
}

fn copies(listings: &[(Agent, Listing)]) -> Vec<Installed> {
    listings
        .iter()
        .filter_map(|(_, listing)| match listing {
            Listing::Found(found) => Some(found.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The installed `localrunner` plugins of both agents; an agent that is not installed or does
/// not answer adds nothing.
pub fn detect(agents: &dyn Agents) -> Vec<Installed> {
    copies(&survey(agents, None))
}

fn agent_line(agents: &dyn Agents, agent: Agent, listing: &Listing, new: &str) -> Option<String> {
    let name = agent.program();
    if agent == Agent::Codex && matches!(listing, Listing::Failed(_)) {
        if let Some(versions) = current_in_cache(agents, new) {
            return Some(format!(
                "ok    plugins in {name}: already current ({}, read from the plugin cache)",
                versions.join(", ")
            ));
        }
    }
    Some(match listing {
        Listing::NotInstalled => {
            format!("note  plugins in {name}: skipped: {name} is not in PATH")
        }
        Listing::Excluded => format!("note  plugins in {name}: skipped (not in --plugins)"),
        Listing::Failed(why) => format!(
            "warn  plugins in {name}: failed: {why}; update by hand: {} ({}), or skip {name} with `--plugins {}`",
            by_hand(agent),
            assumed(agent),
            agent.other().program()
        ),
        Listing::Found(found) if found.is_empty() => {
            format!("note  plugins in {name}: skipped: no localrunner plugin is installed")
        }
        Listing::Found(found) if outdated(found, new).is_empty() => {
            let versions: Vec<&str> = found.iter().map(|p| p.version.as_str()).collect();
            format!(
                "ok    plugins in {name}: already current ({})",
                versions.join(", ")
            )
        }
        Listing::Found(_) => return None,
    })
}

fn by_hand(agent: Agent) -> String {
    let copy = Installed {
        agent,
        id: "localrunner@al-localrunner".into(),
        version: String::new(),
        scope: None,
        project: None,
    };
    let commands: Vec<String> = update_steps(&copy).iter().map(Step::line).collect();
    commands.join(" && ")
}

fn assumed(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => {
            "the usual marketplace al-localrunner and user scope are assumed; check the localrunner@ entry, its scope and project in ~/.claude/plugins/installed_plugins.json"
        }
        Agent::Codex => {
            "the usual marketplace al-localrunner is assumed; check the localrunner@ entry in ~/.codex/config.toml"
        }
    }
}

/// One line for the plan of `upgrade`.
pub fn describe(plugin: &Installed, new: &str) -> String {
    let place = match (&plugin.scope, &plugin.project) {
        (Some(s), Some(p)) => format!(", {s} scope, {}", p.display()),
        (Some(s), None) => format!(", {s} scope"),
        _ => String::new(),
    };
    format!(
        "plugin {} in {}: {} -> {new}{place}",
        plugin.id,
        plugin.agent.program(),
        plugin.version
    )
}

fn update(agents: &dyn Agents, p: &Installed) -> String {
    for step in update_steps(p) {
        if let Err(e) = agents.run(&step) {
            return format!(
                "warn  plugin {} in {} was not updated: {e}; run: {}",
                p.id,
                p.agent.program(),
                step.line()
            );
        }
    }
    format!("ok    plugin {} in {} updated", p.id, p.agent.program())
}

/// Updates every copy of `plugins` and hands `emit` one line per copy as soon as it is done:
/// `ok ...`, or `warn ...` with the command to repeat when a step failed.
pub fn run_updates(agents: &dyn Agents, plugins: &[Installed], emit: &mut dyn FnMut(&str)) {
    for plugin in plugins {
        emit(&update(agents, plugin));
    }
}

/// Which copies `--plugins` names: `all`, `none`, or a list of `user`, `project` (every
/// project-scope copy, also of other repositories), `claude`, `codex`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// Every outdated copy.
    All,
    /// No copy.
    None,
    /// The copies that match one of the words.
    Words(Vec<String>),
}

impl std::fmt::Display for Selection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Selection::All => f.write_str("all"),
            Selection::None => f.write_str("none"),
            Selection::Words(words) => f.write_str(&words.join(",")),
        }
    }
}

impl Selection {
    /// Reads the value of `--plugins`.
    pub fn parse(text: &str) -> Result<Selection, String> {
        let words: Vec<String> = text
            .split(',')
            .map(|w| w.trim().to_lowercase())
            .filter(|w| !w.is_empty())
            .collect();
        match words.as_slice() {
            [] => Err("--plugins is empty: use all, none, or a list of user, project, claude, codex".into()),
            [w] if w == "all" => Ok(Selection::All),
            [w] if w == "none" => Ok(Selection::None),
            _ => match words.iter().find(|w| !["user", "project", "claude", "codex"].contains(&w.as_str())) {
                Some(bad) => Err(format!(
                    "--plugins: unknown word `{bad}`; use all, none, or a list of user, project, claude, codex"
                )),
                None => Ok(Selection::Words(words)),
            },
        }
    }

    fn asks(&self, agent: Agent) -> bool {
        match self {
            Selection::All => true,
            Selection::None => false,
            Selection::Words(words) => words.iter().any(|w| {
                w == "user" || w == agent.program() || (w == "project" && agent == Agent::Claude)
            }),
        }
    }

    fn takes(&self, p: &Installed) -> bool {
        match self {
            Selection::All => true,
            Selection::None => false,
            Selection::Words(words) => words.iter().any(|w| match w.as_str() {
                "user" => {
                    p.scope.as_deref() == Some("user")
                        || (p.scope.is_none() && p.agent == Agent::Codex)
                }
                "project" => p.scope.as_deref() == Some("project"),
                "claude" => p.agent == Agent::Claude,
                "codex" => p.agent == Agent::Codex,
                _ => false,
            }),
        }
    }
}

/// Whether `p` is a project-scope copy of a repository other than `here`.
pub fn is_other_project(p: &Installed, here: Option<&std::path::Path>) -> bool {
    match (&p.project, here) {
        (Some(project), Some(here)) => project != here,
        _ => false,
    }
}

/// The plugin step of `upgrade`: the copies older than `new` are listed; with `dry_run` that is
/// all. `selection` (`--plugins`) is the answer: only the copies it names are updated, without a
/// question. Without it the copies of other repositories (project scope, a project other than
/// `here`) are listed apart and left alone, and the person confirms (`yes`, or `yes` typed) the
/// rest. Without a terminal and without `--yes`, or after a no, the lines say what is left and
/// the commands to run. An agent with no older copy has one line that says why: it is not in
/// `PATH`, its list command failed (for Codex, unless its plugin cache holds only current
/// versions), it has no copy, its copies are current, or `selection` can
/// take none of them, in which case it is not asked. With
/// `--plugins none` no agent is asked and one line says that the step is skipped. `emit` gets each
/// line as soon as it is known.
#[allow(clippy::too_many_arguments)]
pub fn offer_updates_for(
    agents: &dyn Agents,
    new: &str,
    yes: bool,
    dry_run: bool,
    selection: Option<&Selection>,
    here: Option<&std::path::Path>,
    console: &mut super::confirm::Console<'_>,
    emit: &mut dyn FnMut(&str),
) {
    if let Some(Selection::None) = selection {
        emit("note  plugins: skipped (--plugins none)");
        return;
    }
    let listings = survey(agents, selection);
    let all_old = outdated(&copies(&listings), new);
    if !all_old.is_empty() {
        offer_copies(
            agents, all_old, new, yes, dry_run, selection, here, console, emit,
        );
    }
    listings
        .iter()
        .filter_map(|(agent, listing)| agent_line(agents, *agent, listing, new))
        .for_each(|line| emit(&line));
}

#[allow(clippy::too_many_arguments)]
fn offer_copies(
    agents: &dyn Agents,
    all_old: Vec<Installed>,
    new: &str,
    yes: bool,
    dry_run: bool,
    selection: Option<&Selection>,
    here: Option<&std::path::Path>,
    console: &mut super::confirm::Console<'_>,
    emit: &mut dyn FnMut(&str),
) {
    let (old, left): (Vec<Installed>, Vec<Installed>) = match selection {
        Some(s) => all_old.into_iter().partition(|p| s.takes(p)),
        None => all_old
            .into_iter()
            .partition(|p| !is_other_project(p, here)),
    };
    let describe_all = |list: &[Installed]| -> Vec<String> {
        list.iter()
            .map(|p| match is_other_project(p, here) {
                true => format!("{} (another project)", describe(p, new)),
                false => describe(p, new),
            })
            .collect()
    };
    let lines = describe_all(&old);
    let mut apart: Vec<String> = Vec::new();
    for p in &left {
        let commands: Vec<String> = update_steps(p).iter().map(Step::line).collect();
        let why = match selection {
            Some(_) => "not in --plugins",
            None => "another project, left alone",
        };
        apart.push(format!(
            "note  plugin {} in {} is {} ({why}); update it: {}",
            p.id,
            p.agent.program(),
            p.version,
            commands.join(" && ")
        ));
    }
    if dry_run {
        lines.iter().chain(&apart).for_each(|l| emit(l));
        return;
    }
    if old.is_empty() || selection.is_some() {
        run_updates(agents, &old, emit);
        apart.iter().for_each(|l| emit(l));
        return;
    }
    for l in &lines {
        let _ = writeln!(console.out, "{l}");
    }
    let go = super::confirm::confirm(
        "the plugins are older than the binary",
        "update the plugins now?",
        super::confirm::Strength::Normal,
        yes,
        console,
    );
    if matches!(go, Ok(true)) {
        run_updates(agents, &old, emit);
        apart.iter().for_each(|l| emit(l));
        return;
    }
    for p in &old {
        let commands: Vec<String> = update_steps(p).iter().map(Step::line).collect();
        emit(&format!(
            "warn  plugin {} in {} is {}, the binary is {new}; update it: {}",
            p.id,
            p.agent.program(),
            p.version,
            commands.join(" && ")
        ));
    }
    apart.iter().for_each(|l| emit(l));
}
