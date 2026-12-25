//! The Docker runners of the compose files named with `upgrade --compose FILE`: a runner in a
//! container is pinned by the image tag of its compose file, so `upgrade` replaces the tag,
//! recreates the services that have no running job and names the others with the command to run
//! later. A file that is not named, Docker on other machines and runners outside Docker are never
//! touched.

use super::bounded::{output_within, RealPace, LIST_WITHIN, UPDATE_WITHIN};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const MARKERS: [&str; 3] = [
    "al-localrunner:",
    "al.localrunner:",
    "alexpantiukhin/localrunner:",
];

/// Runs `docker compose`.
pub trait Docker {
    /// `docker compose -f FILE args...`; the reason it failed (Docker is not installed, it
    /// exited with an error) otherwise.
    fn compose(&self, file: &Path, args: &[String]) -> Result<(), String>;
}

/// The Docker of this machine.
pub struct OsDocker;

impl Docker for OsDocker {
    fn compose(&self, file: &Path, args: &[String]) -> Result<(), String> {
        let _step = super::slow::step(format!("running `docker compose {}`", args.join(" ")));
        let out = output_within(
            std::process::Command::new("docker")
                .arg("compose")
                .arg("-f")
                .arg(file)
                .args(args),
            UPDATE_WITHIN,
            &RealPace::new(),
        )?;
        if out.status.success() {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&out.stderr);
        Err(text.trim().lines().last().map_or_else(
            || format!("exit code {}", out.status.code().unwrap_or(-1)),
            str::to_string,
        ))
    }
}

/// The containers of this machine that Docker runs, as far as the hint after `upgrade` needs.
pub trait Containers {
    /// For every running container that Compose started: its image and the value of its
    /// `com.docker.compose.project.config_files` label (comma-separated paths). Empty without
    /// Docker or without containers.
    fn compose_containers(&self) -> Vec<(String, String)>;
}

impl Containers for OsDocker {
    fn compose_containers(&self) -> Vec<(String, String)> {
        let search = std::env::var("PATH").unwrap_or_default();
        if crate::runner_config::find_in_path("docker", &search).is_none() {
            return Vec::new();
        }
        let _step = super::slow::step("running `docker ps`");
        let listed = output_within(
            std::process::Command::new("docker").args([
                "ps",
                "--format",
                "{{.Image}}\t{{.Label \"com.docker.compose.project.config_files\"}}",
            ]),
            LIST_WITHIN,
            &RealPace::new(),
        );
        let out = match listed {
            Ok(out) => out,
            Err(why) => {
                eprintln!("warn  compose files: not looked for: `docker ps` failed: {why}");
                return Vec::new();
            }
        };
        if !out.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let (image, files) = l.split_once('\t')?;
                (!files.trim().is_empty()).then(|| (image.to_string(), files.trim().to_string()))
            })
            .collect()
    }
}

/// The hint after an `upgrade` run without `--compose`: for each compose file that started a
/// running `localrunner` container of this machine (its image tag is a `localrunner` one) and
/// still names a tag other than `new`, the command that updates it. The files come from the
/// containers Docker reports, never from a search of the disk; `read` gives a file's text, and
/// nothing is changed. Empty when Docker is not there, nothing runs, or every file is current.
pub fn hint_lines(
    docker: &dyn Containers,
    new: &str,
    read: impl Fn(&Path) -> Option<String>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    for (image, files) in docker.compose_containers() {
        if !MARKERS.iter().any(|m| image.contains(m)) {
            continue;
        }
        for file in files.split(',').map(str::trim).filter(|f| !f.is_empty()) {
            let path = PathBuf::from(file);
            if !seen.insert(path.clone()) {
                continue;
            }
            let Some(text) = read(&path) else { continue };
            let (_, old) = retag(&text, new);
            if old.is_empty() {
                continue;
            }
            lines.push(format!(
                "compose {file}: runs localrunner containers on {}, not {new}; update them with: localrunner upgrade --compose \"{file}\" (it asks first, `--yes` agrees)",
                old.iter().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
    }
    lines
}

/// A service of a compose file that runs `localrunner`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The service name.
    pub name: String,
    /// The runner name when the service is a runner: its `--name`, else its `hostname`, else
    /// the service name.
    pub runner: Option<String>,
    /// Whether its lines name a `localrunner` image tag.
    pub tagged: bool,
}

fn spans(line: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for marker in MARKERS {
        for (i, _) in line.match_indices(marker) {
            let start = i + marker.len();
            if !line[start..].starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            let len = line[start..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(line.len() - start);
            out.push((start, start + len));
        }
    }
    out.sort_unstable();
    out
}

/// `text` with every `localrunner` image tag set to `new`, and the other tags it replaced.
pub fn retag(text: &str, new: &str) -> (String, BTreeSet<String>) {
    let mut out = String::with_capacity(text.len());
    let mut old = BTreeSet::new();
    for line in text.split_inclusive('\n') {
        let mut at = 0;
        for (start, end) in spans(line) {
            out.push_str(&line[at..start]);
            if &line[start..end] != new {
                old.insert(line[start..end].to_string());
            }
            out.push_str(new);
            at = end;
        }
        out.push_str(&line[at..]);
    }
    (out, old)
}

fn words(line: &str) -> Vec<String> {
    line.replace(['"', '\'', ',', '[', ']'], " ")
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// The services of `text` (a compose file) that name a `localrunner` tag or run a runner.
pub fn services(text: &str) -> Vec<Service> {
    let mut blocks: Vec<(String, Vec<&str>)> = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let indent = line.len() - line.trim_start().len();
        let body = line.trim();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        if indent == 0 {
            inside = body == "services:";
            continue;
        }
        if !inside {
            continue;
        }
        if indent == 2 && body.ends_with(':') {
            blocks.push((body.trim_end_matches(':').to_string(), Vec::new()));
        } else if let Some((_, lines)) = blocks.last_mut() {
            lines.push(body);
        }
    }
    blocks
        .into_iter()
        .filter_map(|(name, lines)| {
            let tagged = lines.iter().any(|l| !spans(l).is_empty());
            let runs = lines.iter().any(|l| {
                let w = words(l);
                w.windows(2).any(|p| p[0] == "runner" && p[1] == "run")
            });
            if !tagged && !runs {
                return None;
            }
            let flag = lines.iter().find_map(|l| {
                let w = words(l);
                let i = w.iter().position(|x| x == "--name")?;
                w.get(i + 1).cloned()
            });
            let host = lines
                .iter()
                .find_map(|l| l.strip_prefix("hostname:").map(|h| h.trim().to_string()));
            let runner = runs.then(|| flag.or(host).unwrap_or_else(|| name.clone()));
            Some(Service {
                name,
                runner,
                tagged,
            })
        })
        .collect()
}

/// What `offer` needs besides the files.
pub struct Inputs<'a> {
    /// The version of the new binary.
    pub new: &'a str,
    /// Agree without asking.
    pub yes: bool,
    /// Only list what would be done.
    pub dry_run: bool,
    /// The names of the runners that have a running job now.
    pub busy: &'a BTreeSet<String>,
}

fn recreate(file: &Path, names: &[&str]) -> String {
    format!(
        "docker compose -f {} up -d --build {}",
        file.display(),
        names.join(" ")
    )
}

/// The offer of `upgrade --compose`: for each file the replacement of the image tag and the
/// recreation of the services without a running job, asked once per file (`yes` agrees; without
/// a terminal and without it, or after a no, the lines say what is left and the command). A
/// runner that has a running job is named with the command to run when it is idle; the other
/// services of the file (the broker) wait with it while any runner of the file is busy.
pub fn offer(
    files: &[PathBuf],
    inputs: &Inputs<'_>,
    docker: &dyn Docker,
    console: &mut super::confirm::Console<'_>,
) -> Vec<String> {
    let mut lines = Vec::new();
    for file in files {
        lines.extend(one(file, inputs, docker, console));
    }
    lines
}

fn one(
    file: &Path,
    inputs: &Inputs<'_>,
    docker: &dyn Docker,
    console: &mut super::confirm::Console<'_>,
) -> Vec<String> {
    let shown = file.display();
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => return vec![format!("warn  compose {shown}: cannot read it: {e}")],
    };
    let (new_text, old) = retag(&text, inputs.new);
    let all = services(&text);
    if old.is_empty() {
        return match all.iter().any(|s| s.tagged) {
            true => vec![format!(
                "compose {shown}: images are already {}",
                inputs.new
            )],
            false => vec![format!(
                "warn  compose {shown}: no al-localrunner image tag found, nothing to update"
            )],
        };
    }
    let busy = |s: &Service| {
        s.runner
            .as_ref()
            .is_some_and(|r| inputs.busy.contains(r.as_str()))
    };
    let any_runner_busy = all.iter().any(busy);
    let (later, now): (Vec<&Service>, Vec<&Service>) = all
        .iter()
        .filter(|s| s.tagged)
        .partition(|s| busy(s) || (s.runner.is_none() && any_runner_busy));
    let now: Vec<&str> = now.iter().map(|s| s.name.as_str()).collect();
    let later: Vec<&str> = later.iter().map(|s| s.name.as_str()).collect();
    let was = old.iter().cloned().collect::<Vec<_>>().join(", ");
    let mut lines = vec![format!(
        "compose {shown}: image tag {was} -> {}; recreates: {}",
        inputs.new,
        if now.is_empty() {
            "none".into()
        } else {
            now.join(", ")
        }
    )];
    if !later.is_empty() {
        lines.push(format!(
            "compose {shown}: not now, a running job (or a runner of this file has one): {}; recreate when idle: {}",
            later.join(", "),
            recreate(file, &later)
        ));
    }
    if inputs.dry_run {
        return lines;
    }
    for l in &lines {
        let _ = writeln!(console.out, "{l}");
    }
    let go = super::confirm::confirm(
        "the Docker runners are on an older version",
        "update the compose file and recreate these services now?",
        super::confirm::Strength::Normal,
        inputs.yes,
        console,
    );
    if !matches!(go, Ok(true)) {
        return vec![format!(
            "warn  compose {shown}: images are on {was}, the binary is {}; set the tag to {} and run: {}",
            inputs.new,
            inputs.new,
            recreate(file, &all.iter().filter(|s| s.tagged).map(|s| s.name.as_str()).collect::<Vec<_>>())
        )];
    }
    if let Err(e) = std::fs::write(file, new_text) {
        return vec![format!("warn  compose {shown}: cannot write it: {e}")];
    }
    let mut out = Vec::new();
    if !now.is_empty() {
        let mut args = vec!["up".to_string(), "-d".into(), "--build".into()];
        args.extend(now.iter().map(|s| s.to_string()));
        match docker.compose(file, &args) {
            Ok(()) => out.push(format!(
                "ok    compose {shown}: {} recreated on {}",
                now.join(", "),
                inputs.new
            )),
            Err(e) => out.push(format!(
                "warn  compose {shown}: docker compose failed: {e}; run: {}",
                recreate(file, &now)
            )),
        }
    }
    if !later.is_empty() {
        out.push(format!(
            "warn  compose {shown}: {} still run the old version (a running job); when idle: {}",
            later.join(", "),
            recreate(file, &later)
        ));
    }
    out
}
