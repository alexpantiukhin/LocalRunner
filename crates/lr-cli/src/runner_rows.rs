use crate::commands::history_cmd::shown_state;
use crate::commands::read_cmd::{
    behind_text, is_unmanaged, kind_text, liveness_text, missing_programs_text, speed_text_of,
    unmanaged_state_text, version_behind,
};
use crate::commands::timefmt::format_time;
use lr_core::{JobId, JobState};
use lr_proto::{
    CardRow, CardTone, FreezeState, JobSummary, RunnerInfo, ServiceState, UnmanagedInfo,
    UnmanagedKind, UnmanagedState, WireCapabilities, WireServiceStatus,
};
use std::collections::BTreeSet;

/// How many finished jobs the `jobs` row of a runner card names, newest first.
pub const FINISHED_JOBS: usize = 5;

/// A job on a runner, for the `jobs` row of its card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerJob {
    /// The job.
    pub job: JobId,
    /// Its state word.
    pub state: String,
    /// Its profile.
    pub profile: String,
}

/// The jobs of the runner `runner` among `jobs` for the `jobs` row of its card: those running
/// on it now, then the last [`FINISHED_JOBS`] finished ones, newest first. The caller passes
/// the jobs of the runner's broker only.
pub fn runner_jobs(runner: &str, jobs: &[JobSummary]) -> Vec<RunnerJob> {
    let mine: Vec<&JobSummary> = jobs
        .iter()
        .filter(|s| s.runner.as_deref() == Some(runner))
        .collect();
    let mut finished: Vec<&JobSummary> = mine
        .iter()
        .copied()
        .filter(|s| s.state.is_final())
        .collect();
    finished.sort_by_key(|s| std::cmp::Reverse(s.finished_at));
    let mut seen = BTreeSet::new();
    mine.iter()
        .copied()
        .filter(|s| !s.state.is_final() && s.state != JobState::Queued)
        .chain(finished.into_iter().take(FINISHED_JOBS))
        .filter(|s| seen.insert(s.job.clone()))
        .map(|s| RunnerJob {
            job: s.job.clone(),
            state: shown_state(s),
            profile: s.profile.clone().unwrap_or_default(),
        })
        .collect()
}

fn listed(items: &BTreeSet<String>) -> String {
    items
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The programs of a runner, each with its versions in the order of the runner:
/// `git; tool 0.5.0, 0.6.0`. Without any version they are joined by `separator`.
pub fn programs_text(caps: &WireCapabilities, separator: &str) -> String {
    let mut versioned = false;
    let entries: Vec<String> = caps
        .programs
        .iter()
        .map(|name| match caps.program_versions.get(name) {
            Some(versions) if !versions.is_empty() => {
                versioned = true;
                format!("{name} {}", versions.join(", "))
            }
            _ => name.clone(),
        })
        .collect();
    entries.join(if versioned { "; " } else { separator })
}

fn gb(mb: u64) -> u64 {
    (mb + 512) / 1024
}

fn live_tone(r: &RunnerInfo) -> CardTone {
    match (r.liveness, r.online) {
        (Some(lr_proto::RunnerLiveness::Stale), _) => CardTone::Warn,
        (Some(lr_proto::RunnerLiveness::Online), _) | (None, true) => CardTone::Ok,
        _ => CardTone::Bad,
    }
}

fn service_rows(r: &RunnerInfo) -> Vec<CardRow> {
    let mut seen = BTreeSet::new();
    let mut words: Vec<(String, String, CardTone)> = Vec::new();
    for (name, status) in &r.caps.services {
        seen.insert(name.clone());
        let live = r.services.iter().find(|s| &s.name == name);
        let (word, tone) = match live {
            Some(s) => (
                format!("{:?}", s.state).to_lowercase(),
                service_tone(s.state),
            ),
            None => match status {
                WireServiceStatus::Available => ("available".to_string(), CardTone::Ok),
                WireServiceStatus::Unavailable => ("unavailable".to_string(), CardTone::Warn),
                WireServiceStatus::Unknown => ("unknown".to_string(), CardTone::Warn),
            },
        };
        words.push((name.clone(), word, tone));
    }
    for s in &r.services {
        if !seen.contains(&s.name) {
            words.push((
                s.name.clone(),
                format!("{:?}", s.state).to_lowercase(),
                service_tone(s.state),
            ));
        }
    }
    words
        .into_iter()
        .enumerate()
        .map(|(i, (name, word, tone))| {
            CardRow::new(
                if i == 0 { "services" } else { "" },
                format!("{name}: {word}"),
                tone,
            )
        })
        .collect()
}

fn service_tone(state: ServiceState) -> CardTone {
    match state {
        ServiceState::Failed => CardTone::Warn,
        _ => CardTone::Plain,
    }
}

fn enforcement_text(r: &RunnerInfo) -> String {
    let c = &r.caps;
    let older = if c.enforce_limit {
        ""
    } else {
        match c.enforcement.as_deref() {
            Some("watcher") => " (limit mode not supported: runs as warn; no systemd here, so the memory of a job is not limited; in a container the total limit is set by Docker: mem_limit, cpus)",
            _ => " (limit mode not supported: runs as warn; an earlier version, or the runner has not reported it yet)",
        }
    };
    format!("{}{older}", c.enforcement.as_deref().unwrap_or("unknown"))
}

/// How an unmanaged runner is kept from taking a job while another one holds the slot.
fn freezing_text(freeze: FreezeState) -> Option<(&'static str, CardTone)> {
    Some(match freeze {
        FreezeState::Off => ("off (--no-freeze)", CardTone::Plain),
        FreezeState::Container => ("not freezable: it runs in a container", CardTone::Plain),
        FreezeState::NoDirectory => ("not freezable: no directory is registered", CardTone::Plain),
        FreezeState::NoHelper => (
            "no helper runs: localrunner unmanaged helper on",
            CardTone::Warn,
        ),
        FreezeState::NotFound => (
            "its listener is not seen yet: see localrunner doctor",
            CardTone::Warn,
        ),
        FreezeState::Ready => ("ready", CardTone::Ok),
        FreezeState::Frozen => ("frozen: another runner holds the slot", CardTone::Plain),
        FreezeState::LeftFrozen => (
            "left frozen by a helper that is gone: localrunner unmanaged helper on",
            CardTone::Warn,
        ),
        FreezeState::Unknown => return None,
    })
}

fn unmanaged_rows(r: &RunnerInfo, u: &UnmanagedInfo, jobs: &[RunnerJob]) -> Vec<CardRow> {
    let state = unmanaged_state_text(u);
    let tone = match state {
        "frozen" if u.freeze == Some(FreezeState::Frozen) => CardTone::Plain,
        "unknown" | "frozen" => CardTone::Warn,
        "holds the pool" => CardTone::Plain,
        _ => CardTone::Ok,
    };
    let kind = match u.kind {
        UnmanagedKind::Actions => "unmanaged (actions)",
        UnmanagedKind::Unknown => "unmanaged (?)",
    };
    let slot = match (u.state, u.held_since) {
        (UnmanagedState::Idle, _) if u.hooks_seen_at.is_none() => "unknown".to_string(),
        (UnmanagedState::Held, Some(at)) => format!("held since {}", format_time(at)),
        (UnmanagedState::Held, None) => "held".to_string(),
        (UnmanagedState::Waiting, _) => "waiting for the pool".to_string(),
        (UnmanagedState::Idle, _) => "free".to_string(),
        (UnmanagedState::Unknown, _) => "unknown".to_string(),
    };
    let mut rows = vec![
        CardRow::new("name", r.name.clone(), CardTone::Plain),
        CardRow::new("state", state, tone),
        CardRow::new("kind", kind, CardTone::Plain),
    ];
    if let Some(z) = r.zone {
        rows.push(CardRow::new("zone", z.as_str(), CardTone::Plain));
    }
    rows.push(CardRow::new(
        "dir",
        u.dir.clone().unwrap_or_else(|| "not set".into()),
        CardTone::Plain,
    ));
    rows.push(CardRow::new(
        "ttl",
        format!("{} s (a held slot is taken back after it)", u.ttl_s),
        CardTone::Plain,
    ));
    if let Some(label) = &u.label {
        rows.push(CardRow::new("label", label.clone(), CardTone::Plain));
    }
    rows.push(CardRow::new("slot", slot, CardTone::Plain));
    rows.push(match u.hooks_seen_at {
        Some(at) => CardRow::new("hooks seen", format_time(at), CardTone::Plain),
        None => CardRow::new("hooks seen", "never", CardTone::Warn),
    });
    if let Some((text, tone)) = u.freeze.and_then(freezing_text) {
        rows.push(CardRow::new("freezing", text, tone));
    }
    if let Some(hook) = &u.last_hook {
        rows.push(CardRow::new("last hook", hook.clone(), CardTone::Plain));
    }
    if !jobs.is_empty() {
        rows.insert(
            1,
            CardRow::new(
                "jobs",
                jobs.iter()
                    .map(|j| format!("{} {}", j.job, j.state))
                    .collect::<Vec<_>>()
                    .join(", "),
                CardTone::Plain,
            ),
        );
    }
    rows
}

/// Everything known about one runner as rows, in the order of the card: the CLI prints them and
/// the dashboard shows the same rows. A row with an empty value is left out; `jobs` are the
/// jobs on the runner.
pub fn runner_rows(r: &RunnerInfo, jobs: &[RunnerJob]) -> Vec<CardRow> {
    if let Some(u) = r.unmanaged.as_ref().filter(|_| is_unmanaged(r)) {
        return unmanaged_rows(r, u, jobs);
    }
    let c = &r.caps;
    let mine = env!("CARGO_PKG_VERSION");
    let mut rows: Vec<CardRow> = Vec::new();
    let mut add = |label: &str, value: String, tone: CardTone| {
        if !value.is_empty() {
            rows.push(CardRow::new(label, value, tone));
        }
    };
    add("name", r.name.clone(), CardTone::Plain);
    add(
        "jobs",
        jobs.iter()
            .map(|j| match j.profile.as_str() {
                "" => format!("{} {}", j.job, j.state),
                p => format!("{} {} ({p})", j.job, j.state),
            })
            .collect::<Vec<_>>()
            .join(", "),
        CardTone::Plain,
    );
    add(
        "machine",
        c.machine.as_ref().map(|m| m.0.clone()).unwrap_or_default(),
        CardTone::Plain,
    );
    let mut state = liveness_text(r);
    if let (Some(busy), Some(can)) = (r.busy, r.can_start_now) {
        state = format!(
            "{state}{}; can start a job now: {}",
            match busy {
                _ if state == "busy" => "",
                true => ", busy",
                false => ", idle",
            },
            if can { "yes" } else { "no" }
        );
    }
    add("state", state, live_tone(r));
    add(
        "kind",
        kind_text(r).unwrap_or_default().to_string(),
        CardTone::Plain,
    );
    add(
        "zone",
        r.zone.map(|z| z.as_str().to_string()).unwrap_or_default(),
        CardTone::Plain,
    );
    add("os", c.os.clone().unwrap_or_default(), CardTone::Plain);
    match c.version.as_deref() {
        Some(v) if v == mine => add("version", v.to_string(), CardTone::Plain),
        Some(v) => add(
            "version",
            format!("{v} (this binary: {mine})"),
            CardTone::Warn,
        ),
        None => add(
            "version",
            format!("unknown (this binary: {mine})"),
            CardTone::Warn,
        ),
    }
    if version_behind(c.version.as_deref(), mine) {
        add("", behind_text(c.version.as_deref(), mine), CardTone::Warn);
    }
    add(
        "last seen",
        r.last_seen.map_or("-".into(), format_time),
        CardTone::Plain,
    );
    add("platforms", listed(&c.platforms), CardTone::Plain);
    add(
        "mem_mb",
        format!(
            "{} ({} GB), free in the pool {}",
            c.mem_mb,
            gb(c.mem_mb),
            r.free_mem_mb
        ),
        CardTone::Plain,
    );
    add(
        "cpu",
        format!("{}, free in the pool {}", c.cpu, r.free_cpu),
        CardTone::Plain,
    );
    if let Some(speed) = speed_text_of(r) {
        add("speed", speed, CardTone::Plain);
    }
    add(
        "disk",
        format!("{} MB free ({} GB)", c.disk_mb, gb(c.disk_mb)),
        CardTone::Plain,
    );
    add("tags", listed(&c.tags), CardTone::Plain);
    for t in &r.held_tags {
        let holder = if t.job.0.is_empty() {
            String::new()
        } else {
            format!(" by {}", t.job)
        };
        let kind = if t.exclusive { " (exclusive)" } else { "" };
        add(
            "tag held",
            format!("{}{holder}{kind}", t.tag),
            CardTone::Plain,
        );
    }
    if !c.programs.is_empty() {
        add(
            "programs",
            format!(
                "{} (only the programs declared in [programs] are listed)",
                programs_text(c, ", ")
            ),
            CardTone::Plain,
        );
    }
    if !c.programs_missing.is_empty() {
        add(
            "",
            missing_programs_text(&c.programs_missing),
            CardTone::Warn,
        );
    }
    for row in service_rows(r) {
        add(&row.label, row.value, row.tone);
    }
    add(
        "max_job_timeout_s",
        match c.max_job_timeout_s {
            Some(s) => format!("{s} (orders above it are refused)"),
            None => "no limit".into(),
        },
        CardTone::Plain,
    );
    add(
        "min_mem_mb",
        c.accept_min_mem_mb
            .map(|m| format!("{m} (orders needing less are refused)"))
            .unwrap_or_default(),
        CardTone::Plain,
    );
    add(
        "min_free_disk_mb",
        c.accept_min_free_disk_mb
            .map(|m| format!("{m} ({} GB free now)", gb(c.disk_mb)))
            .unwrap_or_default(),
        CardTone::Plain,
    );
    add("commands", listed(&c.commands), CardTone::Plain);
    let names_reported = c.version.as_deref().is_some_and(lr_proto::reports_names);
    add(
        "names of secrets and variables",
        if names_reported {
            String::new()
        } else {
            "not reported by this runner: upgrade it".to_string()
        },
        CardTone::Warn,
    );
    add(
        "secrets",
        c.secrets
            .iter()
            .map(|(n, s)| {
                let state = match (s.source.as_str(), s.set) {
                    ("keychain", _) => "not checked",
                    (_, true) => "set",
                    (_, false) => "not set",
                };
                match s.checked_at {
                    Some(at) if s.source != "keychain" => format!(
                        "{n}: {}, {state}, checked {}",
                        s.source,
                        crate::commands::timefmt::format_time(lr_core::Timestamp(at))
                    ),
                    _ => format!("{n}: {}, {state}", s.source),
                }
            })
            .collect::<Vec<_>>()
            .join("; "),
        CardTone::Plain,
    );
    add(
        "job_env",
        if c.job_env.is_empty() {
            String::new()
        } else {
            format!("{} (names only)", listed(&c.job_env))
        },
        CardTone::Plain,
    );
    add("enforcement", enforcement_text(r), CardTone::Plain);
    if let (Some(used), Some(max)) = (c.cache_used_mb, c.cache_max_mb) {
        add("cache", format!("{used}/{max} MB"), CardTone::Plain);
    }
    for u in &r.unmet {
        add("unmet", u.clone(), CardTone::Bad);
    }
    rows
}
