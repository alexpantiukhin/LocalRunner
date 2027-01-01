//! `status` and `brokers` (spec 9.1, 11.1): text for people, `--json` for agents. Every job of
//! the JSON carries its project, source and label (absent values are `null`).

use super::history_cmd::{is_over, reason_text, show_lines, shown_state};
use super::jobs::{hub, read_source, ReadSource};
use super::log_cmd::cli_redactor;
use super::timefmt::{format_ms, format_time, Recent};
use super::SourceArg;
use crate::broker_local::BrokerLink;
use crate::ipc_client::IpcClient;
use crate::needs_rows::mask_needs;
use crate::paths::Layout;
use crate::render::{Cell, Out, Table, Tone};
use lr_core::{JobId, Timestamp};
use lr_obs::Redactor;
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, HeldSlot, JobDetail, JobSummary, QueueItem,
    ReadReply, ReadRequest, RecentFilter, RunnerInfo, RunnerLiveness, StatusFilter, StatusView,
    WaitingSlot, WireSource,
};
use serde_json::{json, Map, Value};

fn item(summary: &JobSummary, extra: Value) -> Value {
    let mut v = serde_json::to_value(summary).unwrap_or(Value::Null);
    if let (Value::Object(o), Value::Object(e)) = (&mut v, extra) {
        o.extend(e);
    }
    if let Value::Object(o) = &mut v {
        o.insert(
            "finished".into(),
            json!(is_over(summary.state, summary.reason.as_ref())),
        );
    }
    v
}

/// The JSON of `status --json`: per broker its pool load, running jobs (with steps and last
/// lines), the queue (with position and wait reason), recent jobs and the next order.
pub fn status_json(views: &[(String, StatusView)]) -> Value {
    let brokers: Vec<Value> = views
        .iter()
        .map(|(broker, v)| {
            json!({
                "broker": broker,
                "pool": v.pool,
                "next": v.next,
                "running": v.running.iter().map(|r| item(&r.summary, json!({
                    "steps": r.steps,
                    "last_lines": r.last_lines,
                    "last_output_ago_ms": r.last_output_ago_ms,
                    "requested": r.requested,
                    "needs": r.needs,
                }))).collect::<Vec<_>>(),
                "queue": v.queue.iter().map(|q| item(&q.summary, json!({
                    "position": q.position,
                    "wait_reason": q.wait_reason,
                    "priority": q.priority,
                    "requested": q.requested,
                    "needs": q.needs,
                    "detail": q.detail,
                }))).collect::<Vec<_>>(),
                "recent": v.recent.iter().map(|s| item(s, Value::Object(Map::new()))).collect::<Vec<_>>(),
                "slots": v.slots,
                "waiting_slots": v.waiting_slots,
            })
        })
        .collect();
    json!({ "brokers": brokers })
}

/// Masks the last lines of running jobs and the arguments of running and queued ones with
/// `redactor` before anything prints them.
pub fn mask_status(views: &mut [(String, StatusView)], redactor: &Redactor) {
    for (_, v) in views.iter_mut() {
        for r in v.running.iter_mut() {
            for l in r.last_lines.iter_mut() {
                *l = redactor.redact_job_text(l);
            }
            if let Some(needs) = r.needs.as_mut() {
                mask_needs(needs, redactor);
            }
        }
        for q in v.queue.iter_mut() {
            if let Some(needs) = q.needs.as_mut() {
                mask_needs(needs, redactor);
            }
        }
    }
}

fn age_ms(s: &JobSummary, now: Timestamp) -> u64 {
    now.0.saturating_sub(s.queued_at.0)
}

/// Adds `age_s` (seconds since the job was queued, by `now` of this machine) to every job of
/// a `status --json` document.
pub fn add_ages(doc: &mut Value, now: Timestamp) {
    let Some(brokers) = doc["brokers"].as_array_mut() else {
        return;
    };
    for b in brokers {
        for list in ["running", "queue", "recent"] {
            let Some(jobs) = b[list].as_array_mut() else {
                continue;
            };
            for j in jobs {
                let queued = j["queued_at"].as_u64().unwrap_or(now.0);
                j["age_s"] = json!(now.0.saturating_sub(queued) / 1000);
            }
        }
    }
}

pub(crate) fn source_name(source: Option<WireSource>) -> &'static str {
    match source {
        Some(WireSource::Session) => "session",
        Some(WireSource::Github) => "github",
        None => "-",
    }
}

fn job_row(s: &JobSummary, detail: String, now: Timestamp) -> (Vec<Cell>, Option<String>) {
    let state = format!("{:?}", s.state);
    let tone = if state == "Running" {
        Tone::Ok
    } else {
        Tone::Plain
    };
    let dash = |v: Option<&str>| match v {
        Some(v) => Cell::plain(v),
        None => Cell::dim("-"),
    };
    let row = vec![
        Cell::plain(s.job.to_string()),
        Cell::new(state, tone),
        dash(s.project.as_deref()),
        Cell::plain(source_name(s.source)),
        dash(s.label.as_deref()),
        dash(s.runner.as_deref()),
        Cell::plain(format_ms(age_ms(s, now))),
        Cell::plain(detail.trim().to_string()),
    ];
    let mut details = Vec::new();
    if let Some(d) = &s.cwd {
        details.push(format!("dir {d}"));
    }
    if let Some(n) = &s.note {
        details.push(format!("note: {n}"));
    }
    if !s.labels.is_empty() {
        details.push(format!("labels: {}", s.labels.join(", ")));
    }
    (row, (!details.is_empty()).then(|| details.join("  ")))
}

/// The text of `status` at `now` without colors; see [`status_lines`].
pub fn status_text(views: &[(String, StatusView)], now: Timestamp) -> String {
    status_lines(views, now, &Out::plain()).join("\n")
}

/// The lines of `status` at `now`: per broker the pool load, then a table of the running and
/// queued jobs with their age and step or wait reason; where known, the directory and
/// note of a job follow on a dimmed line under it.
pub fn status_lines(views: &[(String, StatusView)], now: Timestamp, out: &Out) -> Vec<String> {
    let mut lines = Vec::new();
    for (broker, v) in views {
        lines.push(format!(
            "{}: memory {}/{} MB, cpu {}/{}",
            out.paint(&format!("broker {broker}"), Tone::Head),
            v.pool.used_mem_mb,
            v.pool.total_mem_mb,
            v.pool.used_cpu,
            v.pool.total_cpu
        ));
        if v.running.is_empty()
            && v.queue.is_empty()
            && v.slots.is_empty()
            && v.waiting_slots.is_empty()
        {
            lines.push("  (no jobs)".into());
            continue;
        }
        let mut table = Table::new(&[
            "JOB",
            "STATE",
            "PROJECT",
            "SOURCE",
            "LABEL",
            "RUNNER",
            "AGE",
            "STEP OR WAIT",
        ])
        .fixed(0)
        .fixed(1)
        .fixed(3)
        .fixed(6);
        let mut notes = Vec::new();
        for r in &v.running {
            let step = r
                .steps
                .iter()
                .rev()
                .find(|s| s.started_at.is_some())
                .map(|s| format!("step {}", s.name))
                .unwrap_or_default();
            let quiet = r
                .last_output_ago_ms
                .map(|ms| format!("  last output {} ago", format_ms(ms)))
                .unwrap_or_default();
            let (row, note) = job_row(&r.summary, format!("{step}{quiet}"), now);
            table.row(row);
            notes.push(note);
        }
        for s in &v.slots {
            table.row(slot_row(s));
            notes.push(None);
        }
        for q in &v.queue {
            let why = match wait_text(q) {
                Some(text) if slot_wait(q).is_some() => format!("#{} {text}", q.position),
                Some(text) => format!("#{} waits: {text}", q.position),
                None => format!("#{}", q.position),
            };
            let priority = q
                .priority
                .map(|p| format!("  priority {p}"))
                .unwrap_or_default();
            let (row, note) = job_row(&q.summary, format!("{why}{priority}"), now);
            table.row(row);
            notes.push(note);
        }
        for s in &v.waiting_slots {
            table.row(waiting_slot_row(s));
            notes.push(None);
        }
        let rendered = table.lines(out);
        lines.push(format!("  {}", rendered[0]));
        for (row, note) in rendered[1..].iter().zip(notes) {
            lines.push(format!("  {row}"));
            if let Some(n) = note {
                lines.push(format!("    {}", out.paint(&n, Tone::Dim)));
            }
        }
    }
    lines
}

fn slot_row(s: &HeldSlot) -> Vec<Cell> {
    vec![
        Cell::plain(format!("{} (slot)", s.runner)),
        Cell::new("Running", Tone::Ok),
        Cell::dim("-"),
        Cell::dim("-"),
        Cell::dim("-"),
        Cell::plain(s.runner.clone()),
        Cell::plain(format_ms(s.held_s.saturating_mul(1000))),
        Cell::plain(format!(
            "slot of the unmanaged runner, TTL {} (a ceiling: the hook releases it when its job ends)",
            format_ms(s.ttl_s.saturating_mul(1000))
        ) + &slot_standing(s.client_label.as_deref(), s.priority)),
    ]
}

/// The client label and the priority of a slot as the tail of its `status` line.
pub fn slot_standing(label: Option<&str>, priority: Option<i64>) -> String {
    let label = label.map(|l| format!("  client {l}")).unwrap_or_default();
    let priority = priority
        .map(|p| format!("  priority {p}"))
        .unwrap_or_default();
    format!("{label}{priority}")
}

fn waiting_slot_row(s: &WaitingSlot) -> Vec<Cell> {
    vec![
        Cell::plain(format!("{} (slot)", s.runner)),
        Cell::plain("Waiting"),
        Cell::dim("-"),
        Cell::dim("-"),
        Cell::dim("-"),
        Cell::plain(s.runner.clone()),
        Cell::plain(format_ms(s.waiting_s.saturating_mul(1000))),
        Cell::plain(
            match s.position {
                Some(p) => format!("#{p} "),
                None => String::new(),
            } + &waiting_slot_text(s)
                + &slot_standing(s.client_label.as_deref(), s.priority),
        ),
    ]
}

/// What a waiting slot waits for, as `status` and the dashboard show it:
/// `slot of the unmanaged runner waits: needs 16384 MB, 15872 free`.
pub fn waiting_slot_text(s: &WaitingSlot) -> String {
    match &s.wait_reason {
        Some(reason) => format!("slot of the unmanaged runner waits: {reason}"),
        None => "slot of the unmanaged runner waits for the pool".to_string(),
    }
}

fn slot_wait(q: &QueueItem) -> Option<String> {
    q.detail.as_ref().and_then(|d| d.slot_wait())
}

/// The wait of a queued order as `status` and the dashboard show it: the reason with who holds
/// the runner and the upper bound, led by the held slot that blocks it
/// (`waits for the slot of ci (held 6 min): ...`); `None` without a reason.
pub fn wait_text(q: &QueueItem) -> Option<String> {
    let w = q.wait_reason.as_deref()?;
    let tail = wait_tail(q);
    Some(match slot_wait(q) {
        Some(slot) => format!("{slot}: {w}{tail}"),
        None => format!("{w}{tail}"),
    })
}

/// What follows the reason of a waiting order in `status`: who holds the runner and the upper
/// bound of the wait; empty without a detail.
pub fn wait_tail(q: &QueueItem) -> String {
    let Some(d) = &q.detail else {
        return String::new();
    };
    let holders = match (q.wait_code.as_deref(), d.blockers()) {
        (Some("runner_busy"), b) if !b.is_empty() => format!(" with {b}"),
        _ => String::new(),
    };
    let typical = d
        .typical_s
        .map(|s| {
            format!(
                "; {} (by finished runs of the same profiles)",
                super::wait_estimate::typical_text(u64::from(s))
            )
        })
        .unwrap_or_default();
    format!("{holders}{typical}; {}", d.bound())
}

/// Fills `typical_s` of the wait details of the queued orders of `views` from the passed runs of
/// each broker's history; an order whose blockers have no run to go by keeps none.
pub async fn add_typical_waits(client: &IpcClient, views: &mut [(String, StatusView)]) {
    for (broker, v) in views.iter_mut() {
        if v.queue.iter().all(|q| q.detail.is_none()) {
            continue;
        }
        let filter = lr_proto::HistoryFilter {
            state: Some(lr_core::JobState::Passed),
            limit: Some(200),
            ..Default::default()
        };
        let Ok(ReadReply::History { jobs, .. }) =
            read(client, broker, ReadRequest::History(filter)).await
        else {
            continue;
        };
        let m = super::wait_estimate::medians(&jobs);
        for q in &mut v.queue {
            if let Some(d) = &mut q.detail {
                d.typical_s = super::wait_estimate::typical_wait_s(d, &m)
                    .map(|s| u32::try_from(s).unwrap_or(u32::MAX));
            }
        }
    }
}

/// The `recent` block of `status --recent` without colors; see [`recent_lines_for`].
pub fn recent_lines(views: &[(String, StatusView)]) -> Vec<String> {
    recent_lines_for(views, &Out::plain())
}

/// The `recent` block of `status --recent`: per broker a table of the orders that left the
/// queue, newest end first, each with its final state, the reason and who ended it, and when.
pub fn recent_lines_for(views: &[(String, StatusView)], out: &Out) -> Vec<String> {
    let mut lines = Vec::new();
    for (broker, v) in views {
        lines.push(out.paint(&format!("broker {broker}: recent"), Tone::Head));
        if v.recent.is_empty() {
            lines.push("  (none)".into());
            continue;
        }
        let mut table = Table::new(&["JOB", "STATE", "REASON", "ENDED"])
            .fixed(0)
            .fixed(1)
            .fixed(3);
        for s in &v.recent {
            let state = shown_state(s);
            let tone = match state.as_str() {
                "Completed" | "Passed" => Tone::Ok,
                "Failed" | "Timeout" | "Lost" => Tone::Bad,
                _ => Tone::Plain,
            };
            table.row(vec![
                Cell::plain(s.job.to_string()),
                Cell::new(state, tone),
                Cell::plain(reason_text(s)),
                Cell::plain(s.finished_at.map_or("-".into(), format_time)),
            ]);
        }
        lines.extend(table.lines(out).into_iter().map(|l| format!("  {l}")));
    }
    lines
}

/// The hub's known brokers.
pub async fn known_brokers(client: &IpcClient) -> Result<Vec<BrokerStatus>, String> {
    match client.call::<_, CliReply>(&CliRequest::Brokers).await? {
        CliReply::Brokers { brokers } => Ok(brokers),
        CliReply::Error(e) => Err(e.message),
        other => Err(format!("unexpected answer: {other:?}")),
    }
}

/// The line for a broker the hub is not connected to: the hub retries on its own, every 1 to
/// 30 s, with no limit.
pub fn unreachable_line(name: &str, since: Option<Timestamp>) -> String {
    match since {
        Some(t) => format!(
            "broker {name} unreachable since {} (the hub retries on its own)",
            super::timefmt::format_time(t)
        ),
        None => format!("broker {name} unreachable (the hub retries on its own)"),
    }
}

/// The lines of `status` for a broker the hub cannot reach: its queue is not known, and the
/// orders the hub still remembers for it are told apart as its last known state, with the time
/// the broker was last heard, so they are not taken for the queue of the broker.
pub fn unknown_queue_lines(
    name: &str,
    since: Option<Timestamp>,
    orders: &[lr_proto::HubOrder],
) -> Vec<String> {
    let at = since.map_or(String::new(), |t| {
        format!(" at {}", super::timefmt::format_time(t))
    });
    let mine: Vec<&lr_proto::HubOrder> = orders
        .iter()
        .filter(|o| o.broker.as_deref() == Some(name) && !o.outbox)
        .collect();
    let mut lines = vec![format!(
        "broker {name}: the queue is unknown (the broker is unreachable)"
    )];
    if !mine.is_empty() {
        lines.push(format!(
            "  the hub remembers {} order(s) for it, last known state{at}:",
            mine.len()
        ));
        for o in mine {
            lines.push(format!(
                "    {}  {:?}  {}",
                o.summary.job,
                o.summary.state,
                o.summary.profile.as_deref().unwrap_or("-")
            ));
        }
    }
    lines
}

/// The reachable brokers to ask (only `broker` when given) and a line per broker that is not
/// reachable or not known.
pub async fn reachable(
    client: &IpcClient,
    broker: Option<&str>,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut names = Vec::new();
    let mut problems = Vec::new();
    for b in known_brokers(client).await? {
        if broker.is_some_and(|w| w != b.name) {
            continue;
        }
        if b.available {
            names.push(b.name);
        } else {
            problems.push(unreachable_line(&b.name, b.since));
        }
    }
    if let Some(w) = broker.filter(|_| names.is_empty() && problems.is_empty()) {
        problems.push(format!("broker {w} is not known to this hub"));
    }
    Ok((names, problems))
}

/// One line for an answer of `broker` that is not the data asked for.
pub fn problem(broker: &str, reply: &ReadReply) -> String {
    match reply {
        ReadReply::NotFound { what } => format!("broker {broker}: {what} not found"),
        ReadReply::Denied { reason } => format!("broker {broker}: refused: {reason}"),
        ReadReply::Failed { message } => format!("broker {broker}: {message}"),
        ReadReply::Unknown => format!("broker {broker}: the broker does not know this request"),
        other => format!("broker {broker}: unexpected answer {other:?}"),
    }
}

/// The runners of an answer to `Runners`; `None` for a broker that does not know the request.
pub fn runners_of(reply: ReadReply) -> Option<Vec<RunnerInfo>> {
    match reply {
        ReadReply::Runners { runners, .. } => Some(runners),
        _ => None,
    }
}

fn not_serving(r: &RunnerInfo) -> Option<&'static str> {
    if r.long_offline() {
        return None;
    }
    if r.reconnecting && !r.online {
        return Some("busy");
    }
    match (r.liveness, r.online) {
        (Some(RunnerLiveness::Stale), _) => Some("stale"),
        (Some(RunnerLiveness::Offline), _) | (None, false) => Some("offline"),
        _ => None,
    }
}

/// Adds `runners` to every broker of a `status --json` document that answered `Runners`: the
/// runners that are `stale` or `offline`, with their last seen time and the silence in seconds.
pub fn add_runners(doc: &mut Value, per: &[(String, Vec<RunnerInfo>)]) {
    let Some(brokers) = doc["brokers"].as_array_mut() else {
        return;
    };
    for b in brokers {
        let Some((_, runners)) = per.iter().find(|(name, _)| b["broker"] == name.as_str()) else {
            continue;
        };
        let listed: Vec<Value> = runners
            .iter()
            .filter_map(|r| {
                not_serving(r).map(|state| {
                    json!({
                        "name": r.name,
                        "liveness": state,
                        "last_seen": r.last_seen,
                        "silent_for_s": r.silent_for_s,
                    })
                })
            })
            .collect();
        b["runners"] = json!(listed);
        let unmanaged: Vec<Value> = runners
            .iter()
            .filter(|r| super::read_cmd::is_unmanaged(r))
            .filter_map(|r| r.unmanaged.as_ref().map(|u| json!({ "name": r.name, "state": u.state, "held_since": u.held_since, "hooks_seen_at": u.hooks_seen_at, "freeze": u.freeze })))
            .collect();
        if !unmanaged.is_empty() {
            b["unmanaged"] = json!(unmanaged);
        }
        let long = runners.iter().filter(|r| r.long_offline()).count();
        if long > 0 {
            b["long_offline_hidden"] = json!(long);
        }
        let current = env!("CARGO_PKG_VERSION");
        let notes: Vec<Value> = runners
            .iter()
            .filter(|r| !runner_notes(r, current).is_empty())
            .map(|r| {
                let mut note = json!({ "name": r.name });
                if !r.caps.programs_missing.is_empty() {
                    note["programs_missing"] = json!(r.caps.programs_missing);
                }
                if super::read_cmd::version_behind(r.caps.version.as_deref(), current) {
                    note["version_behind"] = json!(r.caps.version.as_deref().unwrap_or("unknown"));
                }
                note
            })
            .collect();
        if !notes.is_empty() {
            b["runner_notes"] = json!(notes);
        }
    }
}

/// What `status` says about one runner besides its liveness: the programs it declared and did
/// not find, and a version that lags behind `current`. The runner stays online.
fn runner_notes(r: &RunnerInfo, current: &str) -> Vec<String> {
    let mut notes = Vec::new();
    if super::read_cmd::is_unmanaged(r) {
        return notes;
    }
    if !r.caps.programs_missing.is_empty() {
        notes.push(super::read_cmd::missing_programs_text(
            &r.caps.programs_missing,
        ));
    }
    if super::read_cmd::version_behind(r.caps.version.as_deref(), current) {
        notes.push(super::read_cmd::behind_text(
            r.caps.version.as_deref(),
            current,
        ));
    }
    notes
}

/// The lines of `status` about runners that serve but have a problem (programs not found, a
/// version behind this binary), one block per broker; empty when none has.
pub fn runner_note_lines(per: &[(String, Vec<RunnerInfo>)]) -> Vec<String> {
    runner_note_lines_for(per, env!("CARGO_PKG_VERSION"))
}

/// [`runner_note_lines`] against version `current`.
pub fn runner_note_lines_for(per: &[(String, Vec<RunnerInfo>)], current: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (broker, runners) in per {
        let lines: Vec<String> = runners
            .iter()
            .flat_map(|r| {
                runner_notes(r, current)
                    .into_iter()
                    .map(move |n| format!("  {}  {n}", r.name))
            })
            .collect();
        if lines.is_empty() {
            continue;
        }
        out.push(format!("broker {broker}: runners with a problem"));
        out.extend(lines);
    }
    out
}

/// One line per broker with runners: how many of them take work, by name; with none up, a warning
/// and the command that starts one, since a queue that waits for a runner that is not there looks
/// like a busy one. A broker with no runners at all gets nothing.
pub fn runners_up_lines(per: &[(String, Vec<RunnerInfo>)]) -> Vec<String> {
    let mut out = Vec::new();
    for (broker, runners) in per {
        let known: Vec<&RunnerInfo> = runners
            .iter()
            .filter(|r| !r.long_offline() && !super::read_cmd::is_unmanaged(r))
            .collect();
        if known.is_empty() {
            continue;
        }
        let up: Vec<&str> = known
            .iter()
            .filter(|r| not_serving(r).is_none_or(|state| state == "busy"))
            .map(|r| r.name.as_str())
            .collect();
        match up.is_empty() {
            true => out.push(format!(
                "warn: broker {broker}: runners: 0 of {} up: nothing runs until one is started (`localrunner up`, the skill up-runner)",
                known.len()
            )),
            false => out.push(format!(
                "broker {broker}: runners: {} of {} up ({})",
                up.len(),
                known.len(),
                up.join(", ")
            )),
        }
    }
    out
}

/// The lines of `status` about unmanaged runners, one block per broker that has any: each runner
/// with its state, so a pool held by a runner the broker does not start is visible.
pub fn unmanaged_lines(per: &[(String, Vec<RunnerInfo>)]) -> Vec<String> {
    let mut out = Vec::new();
    for (broker, runners) in per {
        let lines: Vec<String> = runners
            .iter()
            .filter_map(|r| {
                r.unmanaged
                    .as_ref()
                    .filter(|_| super::read_cmd::is_unmanaged(r))
                    .map(|u| (r, u))
            })
            .map(|(r, u)| {
                let since = match (u.state, u.held_since) {
                    (lr_proto::UnmanagedState::Held, Some(at)) => {
                        format!(" since {}", format_time(at))
                    }
                    _ => String::new(),
                };
                format!(
                    "  {}  {}{since}",
                    r.name,
                    super::read_cmd::unmanaged_state_text(u)
                )
            })
            .collect();
        if lines.is_empty() {
            continue;
        }
        out.push(format!("broker {broker}: unmanaged runners"));
        out.extend(lines);
    }
    out
}

/// The lines of `status` for runners that are `stale` or `offline`; empty when all serve.
pub fn not_serving_lines(per: &[(String, Vec<RunnerInfo>)]) -> Vec<String> {
    let mut out = Vec::new();
    for (broker, runners) in per {
        let bad: Vec<(&RunnerInfo, &str)> = runners
            .iter()
            .filter_map(|r| not_serving(r).map(|s| (r, s)))
            .collect();
        let long = runners.iter().filter(|r| r.long_offline()).count();
        if bad.is_empty() {
            if long > 0 {
                out.push(super::read_cmd::hidden_long_offline_text(broker, long));
            }
            continue;
        }
        out.push(format!("broker {broker}: runners that do not take work"));
        for (r, state) in bad {
            let silent = r.silent_for_s.map_or(String::new(), |s| {
                format!(", silent {}", format_ms(s * 1000))
            });
            out.push(format!(
                "  {}  {state}  last seen {}{silent}",
                r.name,
                r.last_seen.map_or("-".into(), format_time)
            ));
        }
        if long > 0 {
            out.push(super::read_cmd::hidden_long_offline_text(broker, long));
        }
    }
    out
}

/// The lines of `status <job>`: the `explain` text and the record of `history show`, when the
/// broker gave one.
pub fn job_lines(broker: &str, job: &JobId, text: &str, detail: Option<&JobDetail>) -> Vec<String> {
    let mut out = vec![format!("{job} (broker {broker}): {text}")];
    if let Some(d) = detail {
        out.extend(show_lines(broker, d));
    }
    out
}

/// The JSON of `status <job> --json`: the `explain` text, the record of `history show` and, from
/// that record, `state` and `finished` (both `null` without one).
pub fn job_status_document(
    broker: &str,
    job: &str,
    text: &str,
    detail: Option<&JobDetail>,
) -> Value {
    json!({
        "broker": broker,
        "job": job,
        "text": text,
        "detail": detail,
        "state": detail.map(|d| d.summary.state),
        "finished": detail.map(|d| is_over(d.summary.state, d.summary.reason.as_ref())),
    })
}

/// `status <job>`: the answer of the first broker that has the job.
pub async fn status_job(
    layout: &Layout,
    job: String,
    broker: Option<String>,
    run_client: Option<String>,
    json_out: bool,
) -> Result<i32, String> {
    let client = hub(layout).await?;
    let found = find_job(&client, &JobId(job.clone()), broker.as_deref(), run_client).await;
    client.close().await;
    let (b, text, mut detail) = found?;
    if let Some(needs) = detail.as_mut().and_then(|d| d.needs.as_mut()) {
        mask_needs(needs, &cli_redactor(layout));
    }
    if json_out {
        print_json(&job_status_document(&b, &job, &text, detail.as_ref()))?;
    } else {
        for l in job_lines(&b, &JobId(job), &text, detail.as_ref()) {
            println!("{l}");
        }
    }
    Ok(0)
}

pub async fn find_job(
    client: &IpcClient,
    job: &JobId,
    broker: Option<&str>,
    run_client: Option<String>,
) -> Result<(String, String, Option<JobDetail>), String> {
    let (names, mut problems) = reachable(client, broker).await?;
    let mut ambiguous = Vec::new();
    let mut found: Vec<(String, String, Option<JobDetail>)> = Vec::new();
    for b in names {
        let ask = ReadRequest::Explain {
            job: job.clone(),
            client: run_client.clone(),
        };
        match read(client, &b, ask).await {
            Ok(ReadReply::Explain { text, .. }) => {
                let show = ReadRequest::HistoryShow {
                    job: job.clone(),
                    client: run_client.clone(),
                };
                let detail = match read(client, &b, show).await {
                    Ok(ReadReply::Job(d)) => Some(*d),
                    _ => None,
                };
                found.push((b, text, detail));
            }
            Ok(ReadReply::NotFound { what }) if is_plain_missing(&what, job) => {}
            Ok(ReadReply::NotFound { what }) => ambiguous.push(format!("broker {b}: {what}")),
            Ok(other) => problems.push(problem(&b, &other)),
            Err(e) => problems.push(e),
        }
    }
    match choose_job(found) {
        Some(answer) => Ok(answer),
        None => Err(missing_job_error(job, ambiguous, problems)),
    }
}

/// The answer to show when several brokers know the job: a moved order is recorded by the
/// broker that gave it back (`cancelled, moved`) and by the one that holds it now, so the
/// record that is not a move wins, and the text names the brokers that gave the order back.
pub fn choose_job(
    found: Vec<(String, String, Option<JobDetail>)>,
) -> Option<(String, String, Option<JobDetail>)> {
    let moved = |d: &Option<JobDetail>| {
        d.as_ref()
            .is_some_and(|d| d.summary.reason == Some(lr_proto::ReasonCode::Moved))
    };
    let gave_back: Vec<String> = found
        .iter()
        .filter(|(_, _, d)| moved(d))
        .map(|(b, _, _)| b.clone())
        .collect();
    let first = found.first().cloned();
    let (b, text, detail) = found.into_iter().find(|(_, _, d)| !moved(d)).or(first)?;
    if gave_back.is_empty() || gave_back.contains(&b) {
        return Some((b, text, detail));
    }
    let text = format!("{text} (moved here from {})", gave_back.join(", "));
    Some((b, text, detail))
}

/// Whether what of a NotFound answer just says that job does not exist, as against the
/// broker's remark that the id is used by several clients.
pub fn is_plain_missing(what: &str, job: &JobId) -> bool {
    what == format!("job {job}")
}

/// The error for a job no broker answered: the brokers' remarks on an ambiguous id when there
/// are any (the job exists, --client picks one), else that it is not found, then the problems.
pub fn missing_job_error(job: &JobId, ambiguous: Vec<String>, problems: Vec<String>) -> String {
    let mut lines = if ambiguous.is_empty() {
        vec![format!(
            "job {job} is not found on the brokers of this hub: none of them recorded an order with this id (refused and cancelled orders are recorded too)"
        )]
    } else {
        ambiguous
    };
    lines.extend(problems);
    lines.join("\n")
}

/// Prints `value` as pretty JSON.
pub fn print_json(value: &impl serde::Serialize) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(value).map_err(|e| e.to_string())?
    );
    Ok(())
}

/// Asks one broker through the hub.
pub async fn read(
    client: &IpcClient,
    broker: &str,
    request: ReadRequest,
) -> Result<ReadReply, String> {
    let req = CliRequest::Read(CliRead {
        broker: Some(broker.to_string()),
        request,
    });
    match client.call::<_, CliReply>(&req).await? {
        CliReply::Read { reply, .. } => Ok(reply),
        CliReply::Error(e) => Err(format!("broker {broker}: {}", e.message)),
        other => Err(format!("unexpected answer: {other:?}")),
    }
}

fn request_kind(r: &ReadRequest) -> &'static str {
    match r {
        ReadRequest::Status(_) => "status",
        ReadRequest::Runners => "runners",
        _ => "other",
    }
}

fn reply_kind(r: &ReadReply) -> Option<&'static str> {
    match r {
        ReadReply::Status(_) => Some("status"),
        ReadReply::Runners { .. } => Some("runners"),
        _ => None,
    }
}

/// Asks all `requests` at once and collects the answers in the order of the requests, so one
/// slow broker costs its own wait and not the sum of the waits. The hub relays each request on
/// its own; an answer carries its broker, and the kind of the data tells a `status` from a
/// `runners`; a refusal that names a broker (`broker X did not answer`) goes to that broker's
/// first open request, any other to the first open one.
pub async fn read_all(
    client: &IpcClient,
    requests: Vec<(String, ReadRequest)>,
) -> Vec<Result<ReadReply, String>> {
    let mut slots: Vec<Option<Result<ReadReply, String>>> = requests.iter().map(|_| None).collect();
    for (broker, request) in &requests {
        let req = CliRequest::Read(CliRead {
            broker: Some(broker.clone()),
            request: request.clone(),
        });
        if let Err(e) = client.send(&req).await {
            return requests.iter().map(|_| Err(e.clone())).collect();
        }
    }
    while slots.iter().any(Option::is_none) {
        let reply = match client.recv::<CliReply>().await {
            Ok(r) => r,
            Err(e) => {
                for s in slots.iter_mut().filter(|s| s.is_none()) {
                    *s = Some(Err(e.clone()));
                }
                break;
            }
        };
        let open =
            |slots: &Vec<Option<Result<ReadReply, String>>>, broker: &str, kind: Option<&str>| {
                requests.iter().enumerate().position(|(i, (b, r))| {
                    slots[i].is_none() && b == broker && kind.is_none_or(|k| request_kind(r) == k)
                })
            };
        match reply {
            CliReply::Read { broker, reply } => {
                let at = open(&slots, &broker, reply_kind(&reply))
                    .or_else(|| open(&slots, &broker, None));
                if let Some(i) = at {
                    slots[i] = Some(Ok(reply));
                }
            }
            CliReply::Error(e) => {
                let at = requests
                    .iter()
                    .enumerate()
                    .position(|(i, (b, _))| {
                        slots[i].is_none() && e.message.contains(&format!("broker {b} "))
                    })
                    .or_else(|| slots.iter().position(Option::is_none));
                if let Some(i) = at {
                    slots[i] = Some(Err(format!("broker {}: {}", requests[i].0, e.message)));
                }
            }
            _ => continue,
        }
    }
    slots
        .into_iter()
        .map(|s| s.unwrap_or_else(|| Err("no answer".into())))
        .collect()
}

/// Applies `recent` to the orders that left the queue on this side too: a broker older than
/// the filter ignores it and sends its latest ones, which are cut here to those that ended at
/// or after `since` and to at most `count`, newest first as they came.
pub fn clip_recent(view: &mut StatusView, recent: &RecentFilter) {
    if let Some(since) = recent.since {
        view.recent
            .retain(|s| s.finished_at.is_some_and(|end| end >= since));
    }
    if let Some(count) = recent.count {
        view.recent
            .truncate(usize::try_from(count).unwrap_or(usize::MAX));
    }
}

/// What `status` asks for.
#[derive(Debug, Clone, Default)]
pub struct StatusArgs {
    /// Only this project.
    pub project: Option<String>,
    /// Only this source.
    pub source: Option<SourceArg>,
    /// Only this label.
    pub label: Option<String>,
    /// Only this broker.
    pub broker: Option<String>,
    /// Also list the orders that left the queue.
    pub recent: Option<Recent>,
}

/// The orders the hub itself refused at intake, which no broker has a record of.
pub async fn refused_at_intake(
    client: &IpcClient,
    filter: lr_proto::HistoryFilter,
) -> Vec<lr_proto::JobSummary> {
    match read(client, "hub", ReadRequest::History(filter)).await {
        Ok(ReadReply::History { jobs, .. }) => jobs,
        _ => Vec::new(),
    }
}

/// Gives the waiting orders of every broker their number in the one sequence of the hub
/// (`order`, sorted), the same numbers the dashboard shows; an order that `order` does not
/// hold keeps the number of its broker.
pub fn number_hub_queue(
    views: &mut [(String, StatusView)],
    order: &[crate::dashboard_model::QueueKey],
) {
    for (b, v) in views.iter_mut() {
        for q in v.queue.iter_mut() {
            let key = crate::dashboard_model::queue_key(
                q.priority,
                q.summary.queued_at,
                b,
                &q.summary.job,
            );
            if let Ok(at) = order.binary_search(&key) {
                q.position = at as u32 + 1;
            }
        }
    }
}

struct StatusRead {
    views: Vec<(String, StatusView)>,
    problems: Vec<String>,
    down: Vec<(String, Option<Timestamp>)>,
    remembered: Vec<lr_proto::HubOrder>,
    per_runners: Vec<(String, Vec<RunnerInfo>)>,
}

async fn status_of_local_broker(
    mut link: BrokerLink,
    filter: &StatusFilter,
) -> Result<StatusRead, String> {
    let mut view = match link.read(ReadRequest::Status(filter.clone())).await? {
        ReadReply::Status(v) => *v,
        other => return Err(problem("local", &other)),
    };
    if let Some(r) = &filter.recent {
        clip_recent(&mut view, r);
    }
    let runners = link
        .read(ReadRequest::Runners)
        .await
        .ok()
        .and_then(runners_of);
    link.close().await;
    Ok(StatusRead {
        views: vec![("local".to_string(), view)],
        problems: Vec::new(),
        down: Vec::new(),
        remembered: Vec::new(),
        per_runners: runners
            .map(|r| ("local".to_string(), r))
            .into_iter()
            .collect(),
    })
}

async fn status_of_hub(
    client: &IpcClient,
    broker: Option<&str>,
    filter: &StatusFilter,
    recent: bool,
) -> Result<StatusRead, String> {
    let mut views = Vec::new();
    let mut problems = Vec::new();
    let mut down: Vec<(String, Option<Timestamp>)> = Vec::new();
    for b in known_brokers(client).await? {
        if broker.is_some_and(|w| w != b.name) {
            continue;
        }
        if !b.available {
            problems.push(unreachable_line(&b.name, b.since));
            down.push((b.name.clone(), b.since));
            continue;
        }
        match read(client, &b.name, ReadRequest::Status(filter.clone())).await {
            Ok(ReadReply::Status(v)) => {
                let mut v = *v;
                if let Some(r) = &filter.recent {
                    clip_recent(&mut v, r);
                }
                views.push((b.name, v))
            }
            Ok(other) => problems.push(format!("broker {}: {other:?}", b.name)),
            Err(e) => problems.push(e),
        }
    }
    if recent && broker.is_none_or(|b| b == "hub") {
        let refused = refused_at_intake(
            client,
            lr_proto::HistoryFilter {
                label: filter.label.clone(),
                project: filter.project.clone(),
                since: filter.recent.as_ref().and_then(|r| r.since),
                limit: filter.recent.as_ref().and_then(|r| r.count),
                ..Default::default()
            },
        )
        .await;
        if !refused.is_empty() {
            views.push((
                "hub".to_string(),
                StatusView {
                    slots: Vec::new(),
                    waiting_slots: Vec::new(),
                    running: Vec::new(),
                    queue: Vec::new(),
                    recent: refused,
                    pool: lr_proto::PoolLoad {
                        used_mem_mb: 0,
                        total_mem_mb: 0,
                        used_cpu: 0,
                        total_cpu: 0,
                    },
                    next: None,
                    queue_total: None,
                },
            ));
        }
    }
    let narrowed = broker.is_some()
        || filter.project.is_some()
        || filter.label.is_some()
        || filter.source.is_some();
    let mut order: Vec<_> = if narrowed {
        let live: Vec<String> = known_brokers(client)
            .await?
            .into_iter()
            .filter(|b| b.available)
            .map(|b| b.name)
            .collect();
        crate::dashboard_model::whole_queue_keys(client, &live).await
    } else {
        views
            .iter()
            .flat_map(|(b, v)| {
                v.queue.iter().map(|q| {
                    crate::dashboard_model::queue_key(
                        q.priority,
                        q.summary.queued_at,
                        b,
                        &q.summary.job,
                    )
                })
            })
            .collect()
    };
    order.sort();
    number_hub_queue(&mut views, &order);
    add_typical_waits(client, &mut views).await;
    let remembered = match down.is_empty() {
        true => Vec::new(),
        false => crate::dashboard_model::hub_orders(client).await,
    };
    let mut per_runners = Vec::new();
    for (name, _) in &views {
        if let Ok(reply) = read(client, name, ReadRequest::Runners).await {
            if let Some(runners) = runners_of(reply) {
                per_runners.push((name.clone(), runners));
            }
        }
    }
    Ok(StatusRead {
        views,
        problems,
        down,
        remembered,
        per_runners,
    })
}

/// `status`.
pub async fn status(layout: &Layout, args: StatusArgs, json_out: bool) -> Result<i32, String> {
    let ended = crate::run_mark::unexpected_here(layout);
    if !json_out {
        for line in &ended {
            println!("{line}");
        }
    }
    let shown = status_read(layout, args, json_out, &ended).await;
    if shown.is_err() && json_out && !ended.is_empty() {
        println!("{}", json!({ "unexpected_end": ended }));
    }
    shown
}

async fn status_read(
    layout: &Layout,
    args: StatusArgs,
    json_out: bool,
    ended: &[String],
) -> Result<i32, String> {
    let StatusArgs {
        project,
        source,
        label,
        broker,
        recent,
    } = args;
    let filter = StatusFilter {
        project,
        source: source.map(|s| match s {
            SourceArg::Session => WireSource::Session,
            SourceArg::Github => WireSource::Github,
        }),
        label,
        recent: recent.map(|r| r.filter(super::timefmt::now())),
        ..StatusFilter::default()
    };
    let mut read = match read_source(layout, "status", broker.as_deref()).await? {
        ReadSource::Hub(client) => {
            status_of_hub(&client, broker.as_deref(), &filter, recent.is_some()).await?
        }
        ReadSource::Broker(link) => status_of_local_broker(link, &filter).await?,
    };
    let StatusRead {
        views,
        problems,
        down,
        remembered,
        per_runners,
    } = &mut read;
    mask_status(views, &cli_redactor(layout));
    let now = super::timefmt::now();
    let drift = crate::config_drift::lines(layout).await;
    if json_out {
        let mut out = status_json(views);
        add_ages(&mut out, now);
        add_runners(&mut out, per_runners);
        out["config_drift"] = json!(drift);
        if let Some(lock) = crate::upgrade_lock::live_here(layout) {
            out["upgrade"] = json!(crate::upgrade_lock::describe(&lock));
        }
        if !ended.is_empty() {
            out["unexpected_end"] = json!(ended);
        }
        out["problems"] = json!(problems);
        out["unknown_queues"] = json!(down
            .iter()
            .map(|(name, since)| json!({
                "broker": name,
                "since": since,
                "last_known_orders": remembered
                    .iter()
                    .filter(|o| o.broker.as_deref() == Some(name.as_str()) && !o.outbox)
                    .map(|o| json!({"job": o.summary.job, "state": o.summary.state, "profile": o.summary.profile}))
                    .collect::<Vec<_>>(),
            }))
            .collect::<Vec<_>>());
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        if let Some(lock) = crate::upgrade_lock::live_here(layout) {
            println!("{}", crate::upgrade_lock::describe(&lock));
        }
        let out = Out::detect();
        let alive = super::up_cmd::running_roles(layout).await.runners;
        let starting = super::read_cmd::starting_among(
            per_runners.iter().flat_map(|(_, runners)| runners),
            &alive,
        );
        super::read_cmd::settle_runners(
            per_runners.iter_mut().map(|(_, runners)| runners).collect(),
            &alive,
        );
        for line in status_lines(views, now, &out) {
            println!("{line}");
        }
        if recent.is_some() {
            for line in recent_lines_for(views, &out) {
                println!("{line}");
            }
        }
        for (name, since) in down.iter() {
            for line in unknown_queue_lines(name, *since, remembered) {
                println!("{line}");
            }
        }
        for line in runners_up_lines(per_runners) {
            println!("{line}");
        }
        for line in unmanaged_lines(per_runners) {
            println!("{line}");
        }
        for line in not_serving_lines(per_runners) {
            println!("{line}");
        }
        for line in runner_note_lines(per_runners) {
            println!("{line}");
        }
        for name in &starting {
            println!(
                "{}",
                out.paint(&super::read_cmd::starting_text(name), Tone::Warn)
            );
        }
        for line in &drift {
            println!("warn: {line}");
        }
        for p in problems.iter() {
            eprintln!("{p}");
        }
    }
    Ok(0)
}

/// The table of `brokers`: name, zone, state, version, outbox. A version other than this
/// binary's is highlighted.
pub fn brokers_lines(list: &[BrokerStatus], out: &Out) -> Vec<String> {
    let mine = env!("CARGO_PKG_VERSION");
    let mut table = Table::new(&["NAME", "ZONE", "STATE", "VERSION", "OUTBOX"])
        .right(4)
        .fixed(1)
        .fixed(2)
        .fixed(3);
    for b in list {
        let zone = b
            .zone
            .map_or("-".to_string(), |z| format!("{z:?}").to_lowercase());
        let state = if b.available {
            Cell::ok("available")
        } else {
            Cell::bad("unreachable")
        };
        let version = match b.version.as_deref() {
            Some(v) if v == mine => Cell::plain(v),
            Some(v) => Cell::warn(v),
            None => Cell::dim("-"),
        };
        table.row(vec![
            Cell::plain(b.name.clone()),
            Cell::plain(zone),
            state,
            version,
            Cell::plain(b.outbox.to_string()),
        ]);
    }
    let mut lines = table.lines(out);
    let others: Vec<&str> = list
        .iter()
        .filter_map(|b| b.version.as_deref())
        .filter(|v| *v != mine)
        .collect();
    if !others.is_empty() {
        let note = format!("a version other than this binary's ({mine}) is highlighted");
        lines.push(out.paint(&note, Tone::Warn));
    }
    lines
}

/// `brokers`.
pub async fn brokers(layout: &Layout, json_out: bool) -> Result<i32, String> {
    let client = hub(layout).await?;
    let list = known_brokers(&client).await?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?
        );
    } else {
        let out = Out::detect();
        for line in brokers_lines(&list, &out) {
            println!("{line}");
        }
    }
    Ok(0)
}
