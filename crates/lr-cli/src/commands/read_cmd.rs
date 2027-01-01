//! `explain`, `stats` and `runners` (spec 8, 9.1, 11.1): answers of the brokers through the hub,
//! as text or `--json`.

use super::explain_view::waiting_card;
use super::jobs::{hub, read_source, ReadSource};
use super::timefmt::{format_ms, now};
use super::view::{is_plain_missing, missing_job_error, print_json, problem, reachable, read};
use super::{ExplainArgs, RunnersArgs, StatsArgs};
use crate::broker_local::BrokerLink;
use crate::ipc_client::IpcClient;
use crate::paths::Layout;
use crate::render::{Card, Cell, Out, Table, Tone};
use crate::runner_rows::{programs_text, runner_jobs, runner_rows, RunnerJob};
use lr_abstractions::ceiling_rule;
use lr_core::JobId;
use lr_proto::{
    CardTone, FreezeState, HistoryFilter, JobSummary, PoolInfo, ReadReply, ReadRequest, RunnerInfo,
    RunnerKind, RunnerLiveness, SpreadView, StatsFilter, StatsView, StatusFilter, UnmanagedInfo,
    UnmanagedState, WaitDetail, WaitParts,
};
use serde_json::json;

/// A broker with its runners and the pools they draw on.
pub type RunnerView = (String, Vec<RunnerInfo>, Vec<PoolInfo>);

/// Why `job` waits, from the first broker that has it: the broker's name and its text, which
/// names the policy rule that holds the order.
pub async fn explain(
    client: &IpcClient,
    job: &JobId,
    broker: Option<&str>,
) -> Result<(String, String), String> {
    explain_for(client, job, broker, None).await
}

/// Like `explain`, for the run of the client key `run_client` when several clients use `job`.
pub async fn explain_for(
    client: &IpcClient,
    job: &JobId,
    broker: Option<&str>,
    run_client: Option<String>,
) -> Result<(String, String), String> {
    let (broker, text, _) = explain_with_detail(client, job, broker, run_client).await?;
    Ok((broker, text))
}

/// [`explain_for`] with the structured part of the answer: who the order waits for and the
/// upper bound of the wait, when the broker gave them.
pub async fn explain_with_detail(
    client: &IpcClient,
    job: &JobId,
    broker: Option<&str>,
    run_client: Option<String>,
) -> Result<(String, String, Option<WaitDetail>), String> {
    let found = explained(client, job, broker, run_client).await?;
    Ok((found.broker, found.text, found.detail))
}

struct Explained {
    broker: String,
    text: String,
    detail: Option<WaitDetail>,
    wait: Option<Box<WaitParts>>,
}

async fn explained(
    client: &IpcClient,
    job: &JobId,
    broker: Option<&str>,
    run_client: Option<String>,
) -> Result<Explained, String> {
    let (names, mut problems) = reachable(client, broker).await?;
    let mut ambiguous = Vec::new();
    for b in names {
        let req = ReadRequest::Explain {
            job: job.clone(),
            client: run_client.clone(),
        };
        match read(client, &b, req).await {
            Ok(ReadReply::Explain {
                text, detail, wait, ..
            }) => {
                return Ok(Explained {
                    broker: b,
                    text,
                    detail: detail.map(|d| *d),
                    wait,
                })
            }
            Ok(ReadReply::NotFound { what }) if is_plain_missing(&what, job) => {}
            Ok(ReadReply::NotFound { what }) => ambiguous.push(format!("broker {b}: {what}")),
            Ok(other) => problems.push(problem(&b, &other)),
            Err(e) => problems.push(e),
        }
    }
    Err(missing_job_error(job, ambiguous, problems))
}

/// The line `=== hint: exit 127: ... ===` the hub wrote into a log, without the markers.
pub fn hint_of(log: &str) -> Option<String> {
    log.lines().rev().find_map(|l| {
        l.trim()
            .strip_prefix("=== hint: ")
            .and_then(|h| h.strip_suffix(" ==="))
            .map(str::to_string)
    })
}

/// The hint for a finished order one of whose steps ended with exit code 127: the program the
/// shell named in the last lines of the log, and how to declare it. The broker's log has no
/// hint of the hub, so it is made here from the same rule.
async fn log_hint(
    layout: &Layout,
    client: &IpcClient,
    job: &JobId,
    broker: &str,
) -> Option<String> {
    let detail = match read(
        client,
        broker,
        ReadRequest::HistoryShow {
            job: job.clone(),
            client: None,
        },
    )
    .await
    .ok()?
    {
        ReadReply::Job(d) => *d,
        _ => return None,
    };
    if !detail.steps.iter().any(|s| s.exit_code == Some(127)) {
        return None;
    }
    let q = super::log_cmd::LogQuery {
        job: job.clone(),
        step: None,
        tail: Some(8),
        follow: false,
    };
    let mut text = String::new();
    let redactor = super::log_cmd::cli_redactor(layout);
    super::log_cmd::find_log(client, Some(broker), &q, &redactor, &mut |t| {
        text.push_str(t)
    })
    .await
    .ok()?;
    let runner = detail.summary.runner.unwrap_or_default();
    lr_hub::not_found_hint(&runner, Some(127), &text).and_then(|h| hint_of(&h))
}

/// What the runners of the brokers other than `holder` say about the order: one line per runner
/// with `fits` or `does not fit`, and the reasons after it. A waiting order can be moved to
/// such a broker (the hub takes it back when a variant for that zone fits), so `explain` names
/// them. Empty when no other broker has a runner.
pub fn other_broker_lines(holder: &str, rows: &[crate::dashboard::FitRow]) -> Vec<String> {
    rows.iter()
        .filter(|r| r.broker != holder)
        .map(|r| {
            let values = super::profile_summary::scaled_text(&r.fit)
                .map_or_else(String::new, |v| format!(", {v}"));
            let verdict = if r.fit.fits {
                format!("fits{values}")
            } else {
                format!("does not fit{values}: {}", r.fit.reasons.join("; "))
            };
            format!("broker {}, runner {}: {verdict}", r.broker, r.fit.runner)
        })
        .collect()
}

/// The one line that names why a job ended at a declared ceiling, `stopped:` only when the text
/// says the job was stopped and `failed:` when it was held there or does not say, read from the
/// text of `explain` (the runner writes `declared mem_mb exceeded: declared 4000 MB, ceiling
/// 5000 MB, peak 5200 MB; raise mem_mb in the profile`): the resource, the claim, the peak and
/// the ceiling, and what to do. `None` when the text names no such stop.
pub fn exceeded_line(explained: &str) -> Option<String> {
    let (head, rest) = explained.split_once(" exceeded: declared ")?;
    let key = head.rsplit(' ').next()?;
    let what = match key {
        "mem_mb" => "memory",
        "disk_mb" => "disk",
        _ => return None,
    };
    let mb = |text: &str, after: &str| -> Option<u64> {
        let from = text.find(after)? + after.len();
        let digits: String = text[from..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().ok()
    };
    let claim = rest.split_once(" MB")?.0.trim().parse::<u64>().ok()?;
    let ceiling = mb(rest, "ceiling ")?;
    let peak = mb(rest, "peak ")?;
    let rule = ceiling_rule(key, claim, ceiling);
    let (verdict, place, ended) = if rest.contains("the job was stopped there") {
        ("stopped", "above", ": the job was stopped there")
    } else if rest.contains("the job was held at the ceiling") {
        ("failed", "at", ": the job was held at the ceiling")
    } else {
        ("failed", "at", "")
    };
    Some(format!(
        "{verdict}: {what} {place} the runner ceiling (claim {claim} MB, peak {peak} MB, ceiling {ceiling} MB); {rule}; the peak is a lower bound{ended}; raise {key} in the profile"
    ))
}

/// [`exceeded_line`] of the order `job`, asked from the brokers; `None` when it was not stopped
/// for a ceiling or the brokers do not answer.
pub async fn exceeded_note(client: &IpcClient, job: &JobId) -> Option<String> {
    let (_, text, _) = explain_with_detail(client, job, None, None).await.ok()?;
    exceeded_line(&text)
}

/// Where a finished order ran: the runner, the broker that holds the run and the platform.
pub struct RanOn {
    /// The runner as `broker:runner`.
    pub runner: Option<String>,
    /// The broker whose history holds the run.
    pub broker: String,
    /// The platform the order asked for, when it named one.
    pub platform: Option<String>,
    /// The operating system the runner reported.
    pub runner_os: Option<String>,
}

impl RanOn {
    /// The runner, its broker and its system on one line; an unknown part is left out.
    pub fn line(&self) -> String {
        let runner = self.runner.as_deref().unwrap_or("-");
        let mut line = format!("runner {runner}, broker {}", self.broker);
        if let Some(os) = self.runner_os.as_deref().or(self.platform.as_deref()) {
            line.push_str(&format!(", {os}"));
        }
        line
    }
}

async fn ran_on(client: &IpcClient, job: &JobId) -> Option<RanOn> {
    let (broker, detail) = super::history_cmd::find_job(client, None, job).await.ok()?;
    let runner_os = super::history_cmd::os_of(client, &broker, &detail).await;
    Some(RanOn {
        runner: detail
            .summary
            .runner
            .is_some()
            .then(|| super::history_cmd::runner_shown(&broker, &detail.summary.runner)),
        broker,
        platform: detail.summary.platform,
        runner_os,
    })
}

/// `explain <job>`.
pub async fn explain_cmd(layout: &Layout, a: ExplainArgs) -> Result<i32, String> {
    let client = hub(layout).await?;
    let job = JobId(a.job.clone());
    let found = explained(&client, &job, a.broker.as_deref(), a.client.clone()).await;
    let hint = match &found {
        Ok(e) if e.text.starts_with("finished") => log_hint(layout, &client, &job, &e.broker).await,
        _ => None,
    };
    let ran = match &found {
        Ok(e) if e.text.starts_with("finished") => ran_on(&client, &job).await,
        _ => None,
    };
    let rows = match &found {
        Ok(e) if e.text.starts_with("waits") => {
            match crate::dashboard::fits_of(&client, &job).await {
                Ok(Some(rows)) => rows,
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    };
    client.close().await;
    let Explained {
        broker,
        text,
        detail,
        wait,
    } = found?;
    let others = other_broker_lines(&broker, &rows);
    if a.json {
        let mut doc = json!({ "broker": broker, "job": job, "text": text });
        if !others.is_empty() {
            doc["other_brokers"] = json!(others);
        }
        if let Some(h) = &hint {
            doc["hint"] = json!(h);
        }
        if let Some(r) = &ran {
            doc["ran"] = json!({
                "runner": r.runner,
                "broker": r.broker,
                "platform": r.platform,
                "runner_os": r.runner_os,
            });
        }
        if let Some(detail) = detail {
            doc["detail"] = json!(detail);
        }
        print_json(&doc)?;
    } else if let Some(parts) = wait {
        let card = waiting_card(&a, &broker, &parts, detail.as_ref(), &rows);
        for line in card.lines(&Out::detect()) {
            println!("{line}");
        }
    } else {
        let mut card = Card::new();
        card.row("job", job.to_string());
        card.row("broker", broker);
        card.row("waits", text);
        if let Some(r) = ran {
            card.row("ran on", r.line());
        }
        if let Some(h) = hint {
            card.row("hint", h);
        }
        if !others.is_empty() {
            card.row("other brokers", others.join("\n"));
        }
        for line in card.lines(&Out::detect()) {
            println!("{line}");
        }
    }
    Ok(0)
}

fn spread(s: &SpreadView) -> String {
    let f = |v: Option<u64>| v.map_or("-".into(), format_ms);
    format!("median {} p95 {}", f(s.median), f(s.p95))
}

fn share(part: u64, all: u64) -> String {
    match all {
        0 => "-".into(),
        _ => format!("{}%", part * 100 / all),
    }
}

fn memory_line(m: &lr_proto::MemoryStatsView) -> String {
    let mb = |v: Option<u64>| v.map_or("-".to_string(), |v| format!("{v} MB"));
    let verdict = match (m.declared_mb, m.max_mb) {
        (Some(d), Some(max)) if max > d => " (the peak is above the declared value: raise mem_mb)",
        (Some(d), Some(max)) if max.saturating_mul(2) < d => {
            " (the declared value is more than twice the peak: it can be lowered)"
        }
        _ => "",
    };
    format!(
        "memory: declared {}; peak median {}, max {} over {} runs{verdict}",
        mb(m.declared_mb),
        mb(m.median_mb),
        mb(m.max_mb),
        m.measured
    )
}

/// The statistics of every broker as plain text; see [`stats_lines_for`].
pub fn stats_lines(per: &[(String, StatsView)]) -> Vec<String> {
    stats_lines_for(per, &Out::plain())
}

/// The statistics of every broker: per broker a table of its profiles (a failure count in red),
/// the memory verdict and the steps of a profile on lines under it, then a table of the clients.
pub fn stats_lines_for(per: &[(String, StatsView)], out: &Out) -> Vec<String> {
    let mut lines = Vec::new();
    for (b, v) in per {
        lines.push(out.paint(&format!("broker {b}"), Tone::Head));
        if v.own_only == Some(true) {
            lines.push("  only your own runs are counted (you do not own this broker)".into());
        }
        if let Some(o) = &v.others {
            lines.push(format!(
                "  others: {} runs, busy {}",
                o.runs,
                format_ms(o.busy_ms)
            ));
        }
        if v.profiles.is_empty() && v.clients.is_empty() {
            lines.push("  (no finished runs)".into());
        }
        if !v.profiles.is_empty() {
            let mut table = Table::new(&[
                "PROFILE",
                "RUNS",
                "PASSED",
                "FAILED",
                "TIMEOUTS",
                "CANCELLED",
                "LOST",
                "WAIT",
                "DURATION",
            ])
            .right(1)
            .right(2)
            .right(3)
            .right(4)
            .right(5)
            .right(6)
            .fixed(0);
            let mut notes: Vec<Vec<String>> = Vec::new();
            for p in &v.profiles {
                let count = |n: u64, tone: Tone| {
                    if n > 0 {
                        Cell::new(n.to_string(), tone)
                    } else {
                        Cell::plain(n.to_string())
                    }
                };
                table.row(vec![
                    Cell::plain(p.profile.clone()),
                    Cell::plain(p.runs.to_string()),
                    Cell::plain(share(p.passed, p.runs)),
                    count(p.failed, Tone::Bad),
                    count(p.timeouts, Tone::Bad),
                    count(p.cancelled, Tone::Warn),
                    count(p.lost, Tone::Bad),
                    Cell::plain(spread(&p.wait_ms)),
                    Cell::plain(spread(&p.duration_ms)),
                ]);
                let mut sub = Vec::new();
                if let Some(m) = p
                    .mem
                    .as_ref()
                    .filter(|m| m.declared_mb.is_some() || m.measured > 0)
                {
                    sub.push(memory_line(m));
                }
                for s in &p.steps {
                    sub.push(format!(
                        "step {}: {} runs, {} passed; duration {}",
                        s.name,
                        s.runs,
                        share(s.passed, s.runs),
                        spread(&s.duration_ms)
                    ));
                }
                notes.push(sub);
            }
            let rendered = table.lines(out);
            lines.push(format!("  {}", rendered[0]));
            for (row, sub) in rendered[1..].iter().zip(notes) {
                lines.push(format!("  {row}"));
                for n in sub {
                    lines.push(format!("    {}", out.paint(&n, Tone::Dim)));
                }
            }
        }
        if !v.clients.is_empty() {
            let mut table = Table::new(&["CLIENT", "LABEL", "RUNS", "BUSY"])
                .right(2)
                .fixed(2)
                .fixed(3);
            for c in &v.clients {
                table.row(vec![
                    Cell::plain(c.client.clone()),
                    Cell::plain(c.label.clone()),
                    Cell::plain(c.runs.to_string()),
                    Cell::plain(format_ms(c.busy_ms)),
                ]);
            }
            lines.extend(table.lines(out).into_iter().map(|l| format!("  {l}")));
        }
    }
    lines
}

/// The `stats --json` answer: the statistics per broker and the brokers that did not answer.
pub fn stats_document(per: &[(String, StatsView)], problems: &[String]) -> serde_json::Value {
    let brokers: Vec<_> = per
        .iter()
        .map(|(b, v)| json!({ "broker": b, "stats": v }))
        .collect();
    json!({ "brokers": brokers, "problems": problems })
}

/// `stats`.
pub async fn stats(layout: &Layout, a: StatsArgs) -> Result<i32, String> {
    let client = hub(layout).await?;
    let filter = StatsFilter {
        client: a.client,
        project: a.project,
        profile: a.profile,
        since: a.since.map(|s| s.resolve(now())),
    };
    let (names, mut problems) = reachable(&client, a.broker.as_deref()).await?;
    let mut per = Vec::new();
    for b in names {
        match read(&client, &b, ReadRequest::Stats(filter.clone())).await {
            Ok(ReadReply::Stats(v)) => per.push((b, v)),
            Ok(other) => problems.push(problem(&b, &other)),
            Err(e) => problems.push(e),
        }
    }
    client.close().await;
    if a.json {
        print_json(&stats_document(&per, &problems))?;
    } else {
        for line in stats_lines_for(&per, &Out::detect()) {
            println!("{line}");
        }
        for p in &problems {
            eprintln!("{p}");
        }
    }
    Ok(0)
}

fn listed<'a>(items: impl Iterator<Item = &'a String>) -> String {
    let all: Vec<&str> = items.map(String::as_str).collect();
    if all.is_empty() {
        "-".into()
    } else {
        all.join(",")
    }
}

/// `programs not found: a, b`: what `runners` and `status` say next to a runner that declares
/// programs it did not find; the runner still shows as online.
pub fn missing_programs_text(missing: &std::collections::BTreeSet<String>) -> String {
    format!(
        "programs not found: {}",
        missing
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// Whether a runner that reports `runner` as its version lags behind `current`: it is older,
/// or it reports none (a runner of an earlier version). A version that does not parse is not
/// judged.
pub fn version_behind(runner: Option<&str>, current: &str) -> bool {
    use super::upgrade_cmd::parse_version;
    let Some(current) = parse_version(current) else {
        return false;
    };
    match runner {
        None => true,
        Some(v) => parse_version(v).is_some_and(|v| v.number < current.number),
    }
}

/// What `runners` and `status` say about a runner whose version lags behind.
pub fn behind_text(runner: Option<&str>, current: &str) -> String {
    format!(
        "version {} is behind {current}: run `localrunner upgrade` on its machine",
        runner.unwrap_or("unknown")
    )
}

pub(crate) fn liveness_text(r: &RunnerInfo) -> String {
    if r.reconnecting && !r.online {
        return "busy".into();
    }
    match (r.liveness, r.online) {
        (Some(RunnerLiveness::Stale), _) => match r.silent_for_s {
            Some(s) => format!("stale (silent {s} s)"),
            None => "stale".into(),
        },
        (Some(RunnerLiveness::Online), _) | (None, true) => "online".into(),
        _ => "offline".into(),
    }
}

pub(crate) fn kind_text(r: &RunnerInfo) -> Option<&'static str> {
    match r.kind {
        Some(RunnerKind::Local) => Some("local"),
        Some(RunnerKind::Joined) => Some("joined"),
        Some(RunnerKind::Unmanaged) => Some("unmanaged"),
        Some(RunnerKind::Unknown) => Some("?"),
        None => None,
    }
}

pub(crate) fn is_unmanaged(r: &RunnerInfo) -> bool {
    r.kind == Some(RunnerKind::Unmanaged)
}

/// The state word of an unmanaged runner: what it does with the slot of the pool, `frozen` while it is
/// kept from taking a job, or `unknown`
/// while no hook of it has reached the broker.
pub(crate) fn unmanaged_state_text(u: &UnmanagedInfo) -> &'static str {
    match u.state {
        UnmanagedState::Held => "holds the pool",
        UnmanagedState::Waiting => "waiting",
        _ if matches!(
            u.freeze,
            Some(FreezeState::Frozen | FreezeState::LeftFrozen)
        ) =>
        {
            "frozen"
        }
        UnmanagedState::Idle if u.hooks_seen_at.is_some() => "idle",
        UnmanagedState::Idle | UnmanagedState::Unknown => "unknown",
    }
}

pub(crate) fn unmanaged_tone(u: &UnmanagedInfo) -> Tone {
    match unmanaged_state_text(u) {
        "frozen" if u.freeze == Some(FreezeState::Frozen) => Tone::Plain,
        "unknown" | "frozen" => Tone::Warn,
        "holds the pool" => Tone::Plain,
        _ => Tone::Ok,
    }
}

fn state_cell(r: &RunnerInfo) -> Cell {
    if let Some(u) = r.unmanaged.as_ref().filter(|_| is_unmanaged(r)) {
        return Cell::new(unmanaged_state_text(u), unmanaged_tone(u));
    }
    let tone = match (r.liveness, r.online) {
        (Some(RunnerLiveness::Stale), _) => Tone::Warn,
        (Some(RunnerLiveness::Online), _) | (None, true) => Tone::Ok,
        _ if r.reconnecting => Tone::Plain,
        _ => Tone::Bad,
    };
    Cell::new(liveness_text(r), tone)
}

fn version_cell(r: &RunnerInfo, mine: &str) -> Cell {
    let behind = version_behind(r.caps.version.as_deref(), mine);
    let tone = if behind { Tone::Warn } else { Tone::Plain };
    Cell::new(r.caps.version.as_deref().unwrap_or("unknown"), tone)
}

fn ready_cell(r: &RunnerInfo) -> Cell {
    match (r.can_start_now, r.busy) {
        (Some(true), _) => Cell::ok("yes"),
        (Some(false), Some(true)) => Cell::warn("busy"),
        (Some(false), _) => Cell::warn("no"),
        (None, _) => Cell::dim("-"),
    }
}

fn has_details(r: &RunnerInfo) -> bool {
    !r.held_tags.is_empty()
        || !r.services.is_empty()
        || !r.unmet.is_empty()
        || !r.caps.programs_missing.is_empty()
}

/// The speed of a runner as it is shown: `1.00`, or `0.50 set` for one set by hand; `None`
/// when it is not known.
pub fn speed_text_of(r: &RunnerInfo) -> Option<String> {
    let speed = lr_core::speed_text(r.speed_milli?);
    Some(match r.speed_manual {
        true => format!("{speed} set"),
        false => speed,
    })
}

fn unmanaged_row(r: &RunnerInfo, u: &UnmanagedInfo, wide: bool) -> Vec<Cell> {
    let held = u.state == UnmanagedState::Held;
    let share = |text: String| {
        if held {
            Cell::plain(text)
        } else {
            Cell::dim("-")
        }
    };
    let mut row = vec![
        Cell::plain(r.name.clone()),
        state_cell(r),
        Cell::plain("unmanaged"),
        r.zone
            .map_or_else(|| Cell::dim("-"), |z| Cell::plain(z.as_str())),
        Cell::dim("-"),
        Cell::dim("-"),
        share(memory_pair(r.free_mem_mb, r.caps.mem_mb)),
        share(format!("{}/{}", r.free_cpu, r.caps.cpu)),
        Cell::dim("-"),
        Cell::dim("-"),
        Cell::dim("-"),
        Cell::dim("-"),
    ];
    if wide {
        row.extend([Cell::dim("-"), Cell::dim("-"), Cell::dim("-")]);
    }
    row
}

/// The table of the runners of one pool or broker; `wide` adds programs, enforcement and cache.
pub fn runner_table(runners: &[&RunnerInfo], wide: bool) -> Table {
    let mine = env!("CARGO_PKG_VERSION");
    let mut headers = vec![
        "NAME", "STATE", "KIND", "ZONE", "VERSION", "PLATFORM", "MEMORY", "CPU", "SPEED", "DISK",
        "TAGS", "READY",
    ];
    if wide {
        headers.extend(["PROGRAMS", "ENFORCEMENT", "CACHE"]);
    }
    let mut table = Table::new(&headers)
        .fixed(0)
        .fixed(1)
        .fixed(2)
        .fixed(3)
        .fixed(4)
        .fixed(6)
        .fixed(7)
        .fixed(8)
        .fixed(9)
        .fixed(11);
    for r in runners {
        let c = &r.caps;
        if let Some(u) = r.unmanaged.as_ref().filter(|_| is_unmanaged(r)) {
            table.row(unmanaged_row(r, u, wide));
            continue;
        }
        let mut row = vec![
            Cell::plain(r.name.clone()),
            state_cell(r),
            kind_text(r).map_or_else(|| Cell::dim("-"), Cell::plain),
            r.zone
                .map_or_else(|| Cell::dim("-"), |z| Cell::plain(z.as_str())),
            version_cell(r, mine),
            Cell::plain(listed(c.platforms.iter())),
            Cell::plain(memory_pair(r.free_mem_mb, c.mem_mb)),
            Cell::plain(format!("{}/{}", r.free_cpu, c.cpu)),
            speed_text_of(r).map_or_else(|| Cell::dim("-"), Cell::plain),
            Cell::plain(lr_core::scheduler::disk_text(c.disk_mb, false)),
            Cell::plain(listed(c.tags.iter())),
            ready_cell(r),
        ];
        if wide {
            row.push(Cell::plain(match programs_text(c, ",") {
                text if text.is_empty() => "-".into(),
                text => text,
            }));
            row.push(Cell::plain(c.enforcement.as_deref().unwrap_or("unknown")));
            row.push(match (c.cache_used_mb, c.cache_max_mb) {
                (Some(used), Some(max)) => Cell::plain(format!("{used}/{max} MB")),
                _ => Cell::dim("-"),
            });
        }
        table.row(row);
    }
    table
}

/// Everything known about one runner, a label and a value per line.
pub fn runner_card(r: &RunnerInfo) -> Card {
    runner_card_with(r, &[])
}

/// [`runner_card`] with the `jobs` row naming `jobs`, without links.
pub fn runner_card_with(r: &RunnerInfo, jobs: &[RunnerJob]) -> Card {
    let mut card = Card::new();
    for row in runner_rows(r, jobs) {
        let tone = match row.tone {
            CardTone::Plain => Tone::Plain,
            CardTone::Ok => Tone::Ok,
            CardTone::Warn => Tone::Warn,
            CardTone::Bad => Tone::Bad,
            CardTone::Dim => Tone::Dim,
        };
        card.row(&row.label, Cell::new(row.value, tone));
    }
    card
}

fn gigabytes(mb: u64) -> String {
    let text = format!("{:.1}", mb as f64 / 1024.0);
    match text.strip_suffix(".0") {
        Some(whole) => whole.to_string(),
        None => text,
    }
}

fn memory_pair(free_mb: u64, total_mb: u64) -> String {
    if total_mb < 1024 {
        format!("{free_mb}/{total_mb} MB")
    } else if free_mb < 1024 {
        format!("{free_mb} MB/{} GB", gigabytes(total_mb))
    } else {
        format!("{}/{} GB", gigabytes(free_mb), gigabytes(total_mb))
    }
}

fn pool_header(p: &PoolInfo) -> String {
    let mut tags: Vec<&str> = p.held_tags.iter().map(|t| t.tag.as_str()).collect();
    tags.sort_unstable();
    tags.dedup();
    let held = if tags.is_empty() {
        "none".to_string()
    } else {
        tags.join(", ")
    };
    let memory = memory_pair(p.mem_free_mb, p.mem_total_mb);
    let reserved = if p.reserves.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = p
            .reserves
            .iter()
            .map(|r| format!("{} ({} MB, {} cpu)", r.name, r.mem_mb, r.cpu))
            .collect();
        format!(
            ", reserved for load outside the broker: {}",
            list.join(", ")
        )
    };
    format!(
        "  pool {}: memory {memory} free, cpu {}/{} free, tags held: {held}{reserved}",
        p.name, p.cpu_free, p.cpu_total
    )
}

/// The runners of every broker as plain text, flat.
pub fn runner_lines(per: &[(String, Vec<RunnerInfo>)]) -> Vec<String> {
    let view: Vec<RunnerView> = per
        .iter()
        .map(|(b, r)| (b.clone(), r.clone(), Vec::new()))
        .collect();
    pool_runner_lines(&view)
}

/// The runners of every broker as plain text, one table per pool.
pub fn pool_runner_lines(per: &[RunnerView]) -> Vec<String> {
    runner_listing(per, &Out::plain(), false)
}

fn indented(lines: Vec<String>) -> impl Iterator<Item = String> {
    lines.into_iter().map(|l| format!("  {l}"))
}

/// The runners of every broker for `out`: per broker its name, then per pool the pool line and
/// a table of its runners (a broker that reports no pools has one table), then a note for
/// every runner whose version lags behind. `wide` adds the columns that are cards otherwise.
pub fn runner_listing(per: &[RunnerView], out: &Out, wide: bool) -> Vec<String> {
    let mine = env!("CARGO_PKG_VERSION");
    let mut lines = Vec::new();
    for (b, runners, pools) in per {
        lines.push(out.paint(&format!("broker {b}"), Tone::Head));
        if runners.is_empty() {
            lines.push("  (no runners)".into());
            continue;
        }
        let mut shown = vec![false; runners.len()];
        for p in pools {
            lines.push(format!("  {}", pool_header(p).trim_start()));
            let members: Vec<&RunnerInfo> = runners
                .iter()
                .enumerate()
                .filter(|(_, r)| r.pool.as_deref() == Some(p.name.as_str()))
                .map(|(i, r)| {
                    shown[i] = true;
                    r
                })
                .collect();
            lines.extend(indented(runner_table(&members, wide).lines(out)));
        }
        let rest: Vec<&RunnerInfo> = runners
            .iter()
            .enumerate()
            .filter(|(i, _)| !shown[*i])
            .map(|(_, r)| r)
            .collect();
        lines.extend(indented(runner_table(&rest, wide).lines(out)));
        for r in runners {
            if !is_unmanaged(r) && version_behind(r.caps.version.as_deref(), mine) {
                let note = format!(
                    "{}: {}",
                    r.name,
                    behind_text(r.caps.version.as_deref(), mine)
                );
                lines.push(format!("  {}", out.paint(&note, Tone::Warn)));
            }
        }
        if !wide && runners.iter().any(has_details) {
            let hint = "more of one runner: localrunner runners <name>; every column: --wide";
            lines.push(format!("  {}", out.paint(hint, Tone::Dim)));
        }
    }
    lines
}

/// The cards of the runners called `name`, per broker that has one.
pub fn runner_cards(
    per: &[RunnerView],
    name: &str,
    jobs: &[(String, Vec<JobSummary>)],
    out: &Out,
) -> Vec<String> {
    let mut lines = Vec::new();
    for (b, runners, _) in per {
        let on_broker = jobs
            .iter()
            .find(|(j, _)| j == b)
            .map_or(&[][..], |(_, s)| s.as_slice());
        for r in runners.iter().filter(|r| same_runner(&r.name, name)) {
            lines.push(out.paint(&format!("broker {b}"), Tone::Head));
            let card = runner_card_with(r, &runner_jobs(name, on_broker));
            lines.extend(indented(card.lines(out)));
        }
    }
    lines
}

/// The jobs of the runner `name` on each broker of `per` that has it: those running now and
/// its latest finished runs, for the `jobs` row of its card.
pub async fn jobs_on_runner(
    client: &IpcClient,
    per: &[RunnerView],
    name: &str,
) -> Vec<(String, Vec<JobSummary>)> {
    let mut found = Vec::new();
    for (b, runners, _) in per {
        if !runners.iter().any(|r| same_runner(&r.name, name)) {
            continue;
        }
        let mut jobs = Vec::new();
        if let Ok(ReadReply::Status(s)) =
            read(client, b, ReadRequest::Status(StatusFilter::default())).await
        {
            jobs.extend(s.running.into_iter().map(|r| r.summary));
        }
        let finished = HistoryFilter {
            runner: Some(name.to_string()),
            limit: Some(crate::runner_rows::FINISHED_JOBS as u64 * 4),
            ..HistoryFilter::default()
        };
        if let Ok(ReadReply::History { jobs: done, .. }) =
            read(client, b, ReadRequest::History(finished)).await
        {
            jobs.extend(done);
        }
        found.push((b.clone(), jobs));
    }
    found
}

/// The document of `runners --json`.
pub fn runners_document(per: &[RunnerView], problems: &[String]) -> serde_json::Value {
    let brokers: Vec<_> = per
        .iter()
        .map(|(b, r, p)| json!({ "broker": b, "runners": r, "pools": p }))
        .collect();
    json!({ "brokers": brokers, "problems": problems })
}

/// Runners per reachable broker (only `broker` when given) and a line per broker that failed.
pub async fn fetch_runners(
    client: &IpcClient,
    broker: Option<&str>,
) -> Result<(Vec<(String, Vec<RunnerInfo>)>, Vec<String>), String> {
    let (view, problems) = fetch_runner_view(client, broker).await?;
    Ok((view.into_iter().map(|(b, r, _)| (b, r)).collect(), problems))
}

/// Runners and pools per reachable broker; a broker too old to report pools gives none.
pub async fn fetch_runner_view(
    client: &IpcClient,
    broker: Option<&str>,
) -> Result<(Vec<RunnerView>, Vec<String>), String> {
    let (names, mut problems) = reachable(client, broker).await?;
    let mut per = Vec::new();
    for b in names {
        match read(client, &b, ReadRequest::Runners).await {
            Ok(ReadReply::Runners { runners, pools }) => per.push((b, runners, pools)),
            Ok(other) => problems.push(problem(&b, &other)),
            Err(e) => problems.push(e),
        }
    }
    Ok((per, problems))
}

async fn local_runner_view(
    link: &mut BrokerLink,
) -> Result<(Vec<RunnerView>, Vec<String>), String> {
    match link.read(ReadRequest::Runners).await? {
        ReadReply::Runners { runners, pools } => {
            Ok((vec![("local".to_string(), runners, pools)], Vec::new()))
        }
        other => Err(problem("local", &other)),
    }
}

async fn running_on_local_broker(link: &mut BrokerLink) -> Vec<(String, Vec<JobSummary>)> {
    match link
        .read(ReadRequest::Status(StatusFilter::default()))
        .await
    {
        Ok(ReadReply::Status(s)) => vec![(
            "local".to_string(),
            s.running.into_iter().map(|r| r.summary).collect(),
        )],
        _ => Vec::new(),
    }
}

/// Splits the runners that have been offline for [`lr_proto::LONG_OFFLINE_S`] or longer off `per`:
/// what is left to list, and for each broker that lost some, how many. One that its broker gives a
/// reason for (it refuses the runner) stays.
pub fn without_long_offline(per: Vec<RunnerView>) -> (Vec<RunnerView>, Vec<(String, usize)>) {
    let mut hidden = Vec::new();
    let kept = per
        .into_iter()
        .map(|(broker, mut runners, pools)| {
            let before = runners.len();
            runners.retain(|r| !r.long_offline() || !r.unmet.is_empty());
            if runners.len() < before {
                hidden.push((broker.clone(), before - runners.len()));
            }
            (broker, runners, pools)
        })
        .collect();
    (kept, hidden)
}

/// The line that says how many runners of `broker` a list left out.
pub fn hidden_long_offline_text(broker: &str, count: usize) -> String {
    let noun = if count == 1 { "runner" } else { "runners" };
    format!(
        "broker {broker}: {count} {noun} offline for more than 7 days hidden; `localrunner runners --all` lists them"
    )
}

/// Whether the runner listed as `listed` is the one asked for as `asked`: a runner of the local
/// broker is listed as `local:NAME` and asked for as `NAME` by `up` and `down`, either form
/// names it.
pub fn same_runner(listed: &str, asked: &str) -> bool {
    listed.trim_start_matches("local:") == asked.trim_start_matches("local:")
}

/// The name `asked` as the brokers of `per` list it; `asked` itself when none does.
pub fn listed_name(per: &[RunnerView], asked: &str) -> String {
    per.iter()
        .flat_map(|(_, runners, _)| runners)
        .find(|r| same_runner(&r.name, asked))
        .map_or_else(|| asked.to_string(), |r| r.name.clone())
}

/// The runners of this installation whose process answers on its control channel while no
/// broker lists them as online: started, and not reported yet.
pub fn starting_runners(
    per: &[RunnerView],
    alive: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    starting_among(per.iter().flat_map(|(_, runners, _)| runners), alive)
}

/// The names of `alive` that none of `rows` shows as connected or as having a job.
pub(crate) fn starting_among<'a>(
    rows: impl Iterator<Item = &'a RunnerInfo> + Clone,
    alive: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    alive
        .iter()
        .filter(|name| {
            !rows.clone().any(|r| {
                (r.online || r.reconnecting || r.busy == Some(true)) && same_runner(&r.name, name)
            })
        })
        .cloned()
        .collect()
}

/// Rewrites the rows of runners whose process runs on this machine (`alive`) and that a broker
/// does not see connected, for the text views: one with a job is shown as reconnecting, another
/// one is left out, since it is shown as starting. A process that runs is never shown offline.
pub fn settle_runners(
    lists: Vec<&mut Vec<RunnerInfo>>,
    alive: &std::collections::BTreeSet<String>,
) {
    let online: Vec<String> = lists
        .iter()
        .flat_map(|runners| runners.iter())
        .filter(|r| r.online)
        .map(|r| r.name.clone())
        .collect();
    for runners in lists {
        runners.retain_mut(|r| {
            let runs = !r.online && alive.iter().any(|name| same_runner(&r.name, name));
            if !runs {
                return true;
            }
            r.reconnecting |= r.busy == Some(true);
            r.reconnecting && !online.iter().any(|name| same_runner(name, &r.name))
        });
    }
}

/// The line about a runner that is `starting`.
pub fn starting_text(name: &str) -> String {
    format!(
        "{name}: starting: its process runs and has not reported to the broker yet; `localrunner runners {name}` shows it once it does"
    )
}

/// `runners [--broker B] [--all]`.
pub async fn runners(layout: &Layout, a: RunnersArgs) -> Result<i32, String> {
    let mut source = read_source(layout, "runners", a.broker.as_deref()).await?;
    let fetched = match &mut source {
        ReadSource::Hub(client) => fetch_runner_view(client, a.broker.as_deref()).await,
        ReadSource::Broker(link) => local_runner_view(link).await,
    };
    let asked = match (&fetched, a.name.as_deref()) {
        (Ok((per, _)), Some(name)) => Some(listed_name(per, name)),
        _ => a.name.clone(),
    };
    let jobs = match (&fetched, asked.as_deref()) {
        (Ok((per, _)), Some(name)) if !a.json => match &mut source {
            ReadSource::Hub(client) => jobs_on_runner(client, per, name).await,
            ReadSource::Broker(link) => running_on_local_broker(link).await,
        },
        _ => Vec::new(),
    };
    match source {
        ReadSource::Hub(client) => client.close().await,
        ReadSource::Broker(link) => link.close().await,
    }
    let (per, problems) = fetched?;
    let alive = super::up_cmd::running_roles(layout).await.runners;
    let starting = starting_runners(&per, &alive);
    let mut per = per;
    if !a.json {
        settle_runners(
            per.iter_mut().map(|(_, runners, _)| runners).collect(),
            &alive,
        );
    }
    let (per, hidden) = if a.all || a.name.is_some() {
        (per, Vec::new())
    } else {
        without_long_offline(per)
    };
    if a.json {
        let mut out = runners_document(&per, &problems);
        if !starting.is_empty() {
            out["starting"] = json!(starting);
        }
        if !hidden.is_empty() {
            out["hidden_long_offline"] = json!(hidden
                .iter()
                .cloned()
                .collect::<std::collections::BTreeMap<_, _>>());
        }
        if let Some(lock) = crate::upgrade_lock::live_here(layout) {
            out["upgrade"] = json!(crate::upgrade_lock::describe(&lock));
        }
        print_json(&out)?;
    } else {
        if let Some(lock) = crate::upgrade_lock::live_here(layout) {
            println!("{}", crate::upgrade_lock::describe(&lock));
        }
        let out = Out::detect();
        let lines = match asked.as_deref() {
            Some(name) => {
                let cards = runner_cards(&per, name, &jobs, &out);
                if cards.is_empty() {
                    if let Some(s) = starting.iter().find(|s| same_runner(s, name)) {
                        println!("{}", starting_text(s));
                        return Ok(0);
                    }
                    let near = match name.strip_prefix("local:") {
                        Some(_) => String::new(),
                        None => format!("; did you mean `local:{name}`?"),
                    };
                    return Err(format!(
                        "no runner called {name} on the brokers asked{near}"
                    ));
                }
                cards
            }
            None => runner_listing(&per, &out, a.wide),
        };
        for line in lines {
            println!("{line}");
        }
        if asked.is_none() {
            for s in &starting {
                println!("{}", out.paint(&starting_text(s), Tone::Warn));
            }
        }
        for (broker, count) in &hidden {
            println!(
                "{}",
                out.paint(&hidden_long_offline_text(broker, *count), Tone::Dim)
            );
        }
        for p in &problems {
            eprintln!("{p}");
        }
    }
    Ok(0)
}
