//! `history [filters]` and `history show <job>` (spec 8, 11.1): runs come from the brokers
//! through the hub, most recently finished first, by default only this client's. What a broker's visibility
//! policy hides arrives empty and is printed as `-`.

use super::jobs::hub;
use super::timefmt::{format_ms, format_time, now};
use super::view::{print_json, problem, reachable, read, read_all, source_name};
use super::{HistoryFilters, ResultArg, ShowArgs, SourceArg};
use crate::ipc_client::IpcClient;
use crate::needs_rows::{mask_needs, needs_rows};
use crate::paths::Layout;
use crate::render::{Card, Cell, Out, Table, Tone};
use lr_core::{JobId, JobState, Timestamp};
use lr_proto::{
    ending_words, HistoryFilter, HistorySelect, JobDetail, JobSummary, ReadReply, ReadRequest,
    ReasonCode, WireSource, HISTORY_LIMIT_MAX,
};
pub use lr_proto::{is_moved, is_rejected};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// The broker's filter from the flags: without `--client` and `--all` only this client's runs;
/// an order that was given back is neither `cancelled` nor `failed`.
pub fn history_filter(f: &HistoryFilters, now: Timestamp) -> HistoryFilter {
    HistoryFilter {
        client: f.client.clone(),
        project: f.project.clone(),
        source: f.source.map(|s| match s {
            SourceArg::Session => WireSource::Session,
            SourceArg::Github => WireSource::Github,
        }),
        label: f.label.clone(),
        profile: f.profile.clone(),
        state: f.result.map(|r| r.state()),
        platform: f.platform.clone(),
        runner: f.runner.clone(),
        since: f.since.map(|s| s.resolve(now)),
        ran_since: f.ran_since.map(|s| s.resolve(now)),
        ran_until: f.ran_until.map(|s| s.resolve(now)),
        active_only: false,
        limit: f.limit,
        cursor: None,
        offset: None,
        mine: f.client.is_none() && !f.all,
        kind: f.kind.map(|k| match k {
            super::read_args::KindArg::Order => lr_proto::RunKind::Order,
            super::read_args::KindArg::Slot => lr_proto::RunKind::Slot,
        }),
        moved: matches!(f.result, Some(ResultArg::Cancelled | ResultArg::Failed)).then_some(false),
        search: (f.result == Some(ResultArg::Rejected)).then(|| {
            Box::new(HistorySelect {
                result: Some("rejected".into()),
                ..HistorySelect::default()
            })
        }),
        jobs: None,
    }
}

/// The `finished` of every JSON: the state is final and the record is not one of an order that
/// was given back (`moved`) and continues elsewhere.
pub fn is_over(state: JobState, reason: Option<&ReasonCode>) -> bool {
    state.is_final() && reason != Some(&ReasonCode::Moved)
}

/// The broker that holds the order a moved record continues at: another row of `rows` with the
/// same job of the same client that is not itself moved.
pub fn continues_at(rows: &[(String, JobSummary)], broker: &str, s: &JobSummary) -> Option<String> {
    if !is_moved(s) {
        return None;
    }
    rows.iter()
        .find(|(b, o)| {
            b != broker && o.job == s.job && o.client_label == s.client_label && !is_moved(o)
        })
        .map(|(b, _)| b.clone())
}

/// The state as `history` shows it: a refused order is `rejected`, not a plain cancellation.
pub fn shown_state(s: &JobSummary) -> String {
    if is_rejected(s) {
        "rejected".into()
    } else if is_moved(s) {
        "moved".into()
    } else {
        state_name(s.state)
    }
}

/// Why the run ended as `history` and `status --recent` show it: `cancelled by <actor>: <code>`
/// for a cancelled run whose canceller is known, the reason code otherwise (a refusal is
/// already `rejected` in the state), `-` without one.
pub fn reason_text(s: &JobSummary) -> String {
    if is_moved(s) {
        return format!(
            "moved: not cancelled, it continues at another broker (localrunner status {})",
            s.job
        );
    }
    let by = s.cancelled_by.as_ref().filter(|b| !b.is_empty());
    match (&s.reason, by) {
        (Some(code), Some(by)) if s.state == JobState::Cancelled && !is_rejected(s) => {
            format!("cancelled by {by}: {code}")
        }
        (Some(code), _) => code.to_string(),
        (None, Some(by)) if s.state == JobState::Cancelled => format!("cancelled by {by}"),
        (None, _) => "-".into(),
    }
}

/// Whether the run was running at some moment of the window: it started at or before `until`
/// and did not finish before `since`; a run that is still going overlaps, one that never
/// started does not. A missing end leaves that side open.
pub fn overlaps(s: &JobSummary, since: Option<Timestamp>, until: Option<Timestamp>) -> bool {
    if since.is_none() && until.is_none() {
        return true;
    }
    let Some(started) = s.started_at else {
        return false;
    };
    until.is_none_or(|u| started <= u) && since.is_none_or(|t| s.finished_at.is_none_or(|f| f >= t))
}

/// The runs of every broker as one list, the most recently finished first (ties by job id,
/// runs without a finish time last in the order they came), at most `limit`.
pub fn newest_first(
    per: Vec<(String, Vec<JobSummary>)>,
    limit: usize,
) -> Vec<(String, JobSummary)> {
    let mut rows: Vec<(String, JobSummary)> = per
        .into_iter()
        .flat_map(|(b, jobs)| jobs.into_iter().map(move |j| (b.clone(), j)))
        .collect();
    rows.sort_by(|a, b| match (a.1.finished_at, b.1.finished_at) {
        (Some(x), Some(y)) => (y, &b.1.job).cmp(&(x, &a.1.job)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    rows.truncate(limit);
    rows
}

fn dash(v: &Option<String>) -> &str {
    v.as_deref().unwrap_or("-")
}

/// The runner of a run as the table shows it: a runner that is local to a broker other than
/// this machine's `local` one is named after that broker (`vps:r1`), not `local:r1`, which
/// would read as a runner of this machine.
pub fn runner_shown(broker: &str, runner: &Option<String>) -> String {
    match runner.as_deref() {
        Some(r) => match r.strip_prefix("local:") {
            Some(rest) if broker != "local" => format!("{broker}:{rest}"),
            _ => r.to_string(),
        },
        None => "-".into(),
    }
}

/// The state as the protocol names it (`passed`, `timeout`).
pub fn state_name(s: JobState) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn span(from: Option<Timestamp>, to: Option<Timestamp>) -> String {
    match (from, to) {
        (Some(a), Some(b)) => format_ms(b.0.saturating_sub(a.0)),
        _ => "-".into(),
    }
}

/// A header and one line per run, without colors; see [`history_lines_for`].
pub fn history_lines(rows: &[(String, JobSummary)]) -> Vec<String> {
    history_lines_for(rows, &Out::plain())
}

/// A table of the runs: a header and one line per run, the state in its color; one line that
/// says so when there is no run.
pub fn history_lines_for(rows: &[(String, JobSummary)], out: &Out) -> Vec<String> {
    if rows.is_empty() {
        return vec!["no runs match".into()];
    }
    let mut table = Table::new(&[
        "JOB",
        "STATE",
        "QUEUED",
        "STARTED",
        "FINISHED",
        "DURATION",
        "PROFILE",
        "PROJECT",
        "SOURCE",
        "CLIENT_LABEL",
        "CLIENT",
        "RUNNER",
        "ZONE",
        "PRIORITY",
        "PEAK_MEM_MB",
        "PEAK_DISK_MB",
        "BROKER",
        "REASON",
    ])
    .fixed(0)
    .fixed(1)
    .fixed(2)
    .fixed(3)
    .fixed(4)
    .fixed(5)
    .right(13)
    .right(14)
    .right(15);
    for (b, s) in rows {
        let state = shown_state(s);
        let tone = match state.as_str() {
            "passed" => Tone::Ok,
            "failed" | "timeout" | "lost" => Tone::Bad,
            "cancelled" | "rejected" => Tone::Warn,
            _ => Tone::Plain,
        };
        let client = if s.client_label.is_empty() {
            "-"
        } else {
            &s.client_label
        };
        table.row(vec![
            Cell::plain(s.job.to_string()),
            Cell::new(state, tone),
            Cell::plain(format_time(s.queued_at)),
            Cell::plain(when(s.started_at)),
            Cell::plain(when(s.finished_at)),
            Cell::plain(span(s.started_at, s.finished_at)),
            Cell::plain(dash(&s.profile)),
            Cell::plain(dash(&s.project)),
            Cell::plain(source_name(s.source)),
            Cell::plain(dash(&s.label)),
            Cell::plain(client),
            Cell::plain(runner_shown(b, &s.runner)),
            Cell::plain(s.zone.map_or("-".into(), |z| z.as_str().to_string())),
            Cell::plain(s.priority.map_or("-".into(), |p| p.to_string())),
            Cell::plain(mb(s.peak_mem_mb)),
            Cell::plain(mb(s.peak_disk_mb)),
            Cell::plain(b.clone()),
            Cell::plain(match continues_at(rows, b, s) {
                Some(to) => format!("moved to {to}, job {}", s.job),
                None => reason_text(s),
            }),
        ]);
    }
    table.lines(out)
}

fn labels_text(labels: &[String]) -> String {
    if labels.is_empty() {
        "-".into()
    } else {
        labels.join(", ")
    }
}

fn mb(v: Option<u64>) -> String {
    v.map_or("-".into(), |v| v.to_string())
}

/// A time as the list commands print it, `-` when unknown.
pub fn when(t: Option<Timestamp>) -> String {
    t.map_or("-".into(), format_time)
}

/// The operating system the runner of `detail` reported when the order was assigned (kept with
/// the run); for an order granted before the broker kept it, the one the runner record says now.
pub async fn os_of(
    client: &IpcClient,
    broker: &str,
    detail: &lr_proto::JobDetail,
) -> Option<String> {
    match &detail.runner_os {
        Some(os) => Some(os.clone()),
        None => runner_os_of(client, broker, &detail.summary.runner).await,
    }
}

/// The operating system of `runner` as its broker reports it now; `None` when the order has no
/// runner, the runner was removed or it did not tell.
pub async fn runner_os_of(
    client: &IpcClient,
    broker: &str,
    runner: &Option<String>,
) -> Option<String> {
    let name = runner.as_deref()?;
    match read(client, broker, ReadRequest::Runners).await {
        Ok(ReadReply::Runners { runners, .. }) => runners
            .into_iter()
            .find(|r| r.name == name)
            .and_then(|r| r.caps.os),
        _ => None,
    }
}

/// The card of `history show` without colors; see [`show_lines_for`].
pub fn show_lines(broker: &str, d: &JobDetail) -> Vec<String> {
    show_lines_for(broker, d, &Out::plain())
}

/// The card of `history show`: a label and a value per line, then a table of the steps.
pub fn show_lines_for(broker: &str, d: &JobDetail, out: &Out) -> Vec<String> {
    show_lines_on(broker, d, out, None)
}

/// [`show_lines_for`] with the operating system of the runner that ran the order, read from the
/// runner record at display time.
pub fn show_lines_on(
    broker: &str,
    d: &JobDetail,
    out: &Out,
    runner_os: Option<&str>,
) -> Vec<String> {
    show_lines_full(broker, d, out, runner_os, None, &[])
}

/// [`show_lines_on`] with the line that names why the job was stopped for a ceiling (see
/// [`super::read_cmd::exceeded_line`]) and the brokers that gave the order back before `broker`
/// (see [`moves_of`]).
pub fn show_lines_full(
    broker: &str,
    d: &JobDetail,
    out: &Out,
    runner_os: Option<&str>,
    stopped: Option<&str>,
    moved_from: &[String],
) -> Vec<String> {
    let s = &d.summary;
    let source = source_name(d.source.or(s.source));
    let exit = s.exit_code.map_or("-".into(), |c| c.to_string());
    let reason = s
        .reason
        .as_ref()
        .map_or(String::new(), |r| format!(", {r}"));
    let state = shown_state(s);
    let tone = match state.as_str() {
        "passed" => Tone::Ok,
        "failed" | "timeout" | "lost" => Tone::Bad,
        "cancelled" | "rejected" => Tone::Warn,
        _ => Tone::Plain,
    };
    let mut card = Card::new();
    card.row("job", format!("{} (broker {broker})", s.job));
    card.row(
        "state",
        Cell::new(format!("{state}, exit {exit}{reason}"), tone),
    );
    card.row("project", dash(&s.project));
    card.row("client_label", dash(&s.label));
    card.row("client", s.client_label.clone());
    card.row("profile", dash(&s.profile));
    card.row("labels", labels_text(&s.labels));
    card.row("source", source);
    card.row("note", dash(&d.note));
    card.row("directory", dash(&d.cwd));
    card.row("os user", dash(&d.os_user));
    card.row("platform", dash(&s.platform));
    card.row("runner", runner_shown(broker, &s.runner));
    card.row("runner os", runner_os.unwrap_or("-"));
    card.row_opt("zone", s.zone.map(|z| z.as_str().to_string()));
    card.row_opt("priority", s.priority.map(|p| p.to_string()));
    card.row_opt("rule", s.rule.clone());
    card.row("queued", format_time(s.queued_at));
    card.row("started", when(s.started_at));
    card.row("finished", when(s.finished_at));
    if let Some(line) = stopped {
        match line.strip_prefix("failed: ") {
            Some(rest) => card.row("failed", rest.to_string()),
            None => card.row("stopped", line.to_string()),
        }
    }
    if let Some(m) = s.peak_mem_mb {
        card.row("peak mem", format!("{m} MB"));
    }
    if let Some(m) = s.peak_disk_mb {
        card.row("peak disk", format!("{m} MB"));
    }
    card.row_opt("cpu", s.cpu_held.map(|h| h.note()));
    card.row_opt("github", d.github_run_url.clone());
    card.row_opt("outcome", ending_words(d));
    card.row_opt("moved", way_text(moved_from, broker));
    card.row_opt("waits", d.wait_reason.clone());
    if !d.secrets.is_empty() {
        card.row("secrets", d.secrets.join(", "));
    }
    let mut lines = card.lines(out);
    let needs = d.needs.as_ref().map(needs_rows).unwrap_or_default();
    if !needs.is_empty() {
        lines.push(out.paint("needs from a runner", Tone::Head));
        let mut wanted = Card::new();
        for row in needs {
            wanted.row(&row.label, row.value);
        }
        lines.extend(wanted.lines(out).into_iter().map(|l| format!("  {l}")));
    }
    if !d.steps.is_empty() {
        lines.push(out.paint("steps", Tone::Head));
        let mut table = Table::new(&["#", "STEP", "STATE", "EXIT", "TIME", "TIMEOUT"])
            .fixed(0)
            .fixed(2)
            .fixed(3)
            .fixed(4)
            .fixed(5);
        for st in &d.steps {
            let state = serde_json::to_value(st.state)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            let tone = match state.as_str() {
                "passed" => Tone::Ok,
                "failed" | "timeout" | "lost" => Tone::Bad,
                _ => Tone::Plain,
            };
            table.row(vec![
                Cell::plain(st.ord.to_string()),
                Cell::plain(st.name.clone()),
                Cell::new(state, tone),
                Cell::plain(st.exit_code.map_or("-".into(), |c| c.to_string())),
                Cell::plain(span(st.started_at, st.finished_at)),
                Cell::plain(format!("{}s", st.timeout_s)),
            ]);
        }
        lines.extend(table.lines(out).into_iter().map(|l| format!("  {l}")));
    }
    lines
}

/// Runs per reachable broker (only `broker` when given) and a line per broker that failed.
pub async fn fetch_history(
    client: &IpcClient,
    broker: Option<&str>,
    filter: &HistoryFilter,
) -> Result<(Vec<(String, Vec<JobSummary>)>, Vec<String>), String> {
    let (per, problems, _) = fetch_history_counted(client, broker, filter).await?;
    Ok((per, problems))
}

/// What one broker answered to a history read.
struct Answer {
    broker: String,
    jobs: Vec<JobSummary>,
    total: Option<u64>,
    selected: bool,
    full: bool,
}

/// The answer of every reachable broker and of the hub with its refused orders, and a line per
/// broker that failed. A broker that is too old to know the filter `moved` answers with the moved
/// records too, and they are left out here.
async fn answers(
    client: &IpcClient,
    broker: Option<&str>,
    filter: &HistoryFilter,
) -> Result<(Vec<Answer>, Vec<String>), String> {
    let (names, mut problems) = reachable(client, broker).await?;
    let mut answers = Vec::new();
    for b in names {
        match read(client, &b, ReadRequest::History(filter.clone())).await {
            Ok(ReadReply::History {
                mut jobs,
                total,
                selected,
                ..
            }) => {
                let answered = jobs.len();
                jobs.retain(|s| !(filter.moved == Some(false) && is_moved(s)));
                let left_out = (answered - jobs.len()) as u64;
                answers.push(Answer {
                    broker: b,
                    jobs,
                    total: total.map(|t| t.saturating_sub(left_out)),
                    selected,
                    full: answered as u64 >= filter.effective_limit(),
                });
            }
            Ok(other) => problems.push(problem(&b, &other)),
            Err(e) => problems.push(e),
        }
    }
    if broker.is_none_or(|b| b == "hub") {
        let refused = super::view::refused_at_intake(client, filter.clone()).await;
        if !refused.is_empty() {
            answers.push(Answer {
                broker: "hub".to_string(),
                total: Some(refused.len() as u64),
                jobs: refused,
                selected: false,
                full: false,
            });
        }
    }
    Ok((answers, problems))
}

/// [`fetch_history`] and how many records the brokers match in all (their `total` summed with
/// the refused orders of the hub); `None` when a broker did not say.
pub async fn fetch_history_counted(
    client: &IpcClient,
    broker: Option<&str>,
    filter: &HistoryFilter,
) -> Result<(Vec<(String, Vec<JobSummary>)>, Vec<String>, Option<u64>), String> {
    let (answers, problems) = answers(client, broker, filter).await?;
    let total = answers
        .iter()
        .try_fold(0, |sum, a| a.total.map(|t| sum + t));
    let per = answers.into_iter().map(|a| (a.broker, a.jobs)).collect();
    Ok((per, problems, total))
}

/// The entries of the JSON list: a moved record is folded into the record of the broker that
/// runs the order (it gets `moved_from`), so a job is counted once; a moved record whose
/// continuation is not in the page stays as it is.
pub fn json_entries(rows: &[(String, JobSummary)]) -> Vec<Value> {
    let mut out = Vec::new();
    for (b, s) in rows {
        let to = continues_at(rows, b, s);
        if to.is_some() {
            continue;
        }
        let mut v = serde_json::to_value(s).unwrap_or(Value::Null);
        v["broker"] = json!(b);
        v["outcome"] = json!(shown_state(s));
        v["continues"] = json!(Option::<String>::None);
        let from = rows
            .iter()
            .find(|(ob, o)| {
                is_moved(o)
                    && o.job == s.job
                    && o.client_label == s.client_label
                    && continues_at(rows, ob, o).as_deref() == Some(b.as_str())
            })
            .map(|(ob, _)| ob.clone());
        if let Some(from) = from {
            v["moved_from"] = json!(from);
        }
        out.push(v);
    }
    out
}

struct Found {
    rows: Vec<(String, JobSummary)>,
    problems: Vec<String>,
    limit: usize,
    total: u64,
    cut: bool,
}

async fn found(client: &IpcClient, f: &HistoryFilters, now: Timestamp) -> Result<Found, String> {
    let filter = history_filter(f, now);
    let (answers, problems) = answers(client, f.broker.as_deref(), &filter).await?;
    let rejected_only = f.result == Some(ResultArg::Rejected);
    let (mut total, mut cut) = (0, false);
    let mut per = Vec::new();
    for Answer {
        broker,
        mut jobs,
        total: said,
        selected,
        full,
    } in answers
    {
        let answered = jobs.len();
        jobs.retain(|s| {
            (!rejected_only || is_rejected(s)) && overlaps(s, filter.ran_since, filter.ran_until)
        });
        let kept = jobs.len() as u64;
        let dropped = jobs.len() < answered;
        let applied = !dropped && (!rejected_only || selected);
        match said {
            _ if broker == "hub" => total += kept,
            Some(t) if t <= answered as u64 => total += kept,
            Some(t) if applied => total += t,
            Some(_) => {
                total += kept;
                cut = true;
            }
            None => {
                total += kept;
                cut |= full;
            }
        }
        per.push((broker, jobs));
    }
    let limit = filter.effective_limit() as usize;
    let rows = newest_first(per, limit);
    Ok(Found {
        rows,
        problems,
        limit,
        total,
        cut,
    })
}

/// The records of the orders of `rows` at the brokers that gave them back, the latest first, and
/// a line per broker that could not be asked. A read by a result leaves these records out.
async fn moves_behind(
    client: &IpcClient,
    rows: &[(String, JobSummary)],
    asked: &HistoryFilter,
) -> Result<(Vec<(String, JobSummary)>, Vec<String>), String> {
    let orders: BTreeSet<(&JobId, &str)> = rows
        .iter()
        .map(|(_, s)| (&s.job, s.client_label.as_str()))
        .collect();
    if orders.is_empty() {
        return Ok(Default::default());
    }
    let (names, mut problems) = reachable(client, None).await?;
    let mut per = Vec::new();
    for b in names {
        let mut kept = Vec::new();
        let mut pos = 0;
        loop {
            let filter = HistoryFilter {
                client: asked.client.clone(),
                mine: asked.mine,
                moved: Some(true),
                limit: Some(HISTORY_LIMIT_MAX),
                offset: (pos > 0).then_some(pos),
                ..HistoryFilter::default()
            };
            let (jobs, total) = match read(client, &b, ReadRequest::History(filter)).await {
                Ok(ReadReply::History {
                    jobs, total, moved, ..
                }) => (jobs, total.filter(|_| moved.is_some())),
                Ok(other) => {
                    problems.push(problem(&b, &other));
                    break;
                }
                Err(e) => {
                    problems.push(e);
                    break;
                }
            };
            let got = jobs.len() as u64;
            pos += got;
            kept.extend(
                jobs.into_iter()
                    .filter(|s| is_moved(s) && orders.contains(&(&s.job, s.client_label.as_str()))),
            );
            if got == 0 || total.is_none_or(|t| pos >= t) {
                break;
            }
        }
        per.push((b, kept));
    }
    Ok((newest_first(per, usize::MAX), problems))
}

/// The warning for a `--limit` above the most a broker gives back.
pub fn limit_warning(limit: Option<u64>) -> Option<String> {
    limit
        .is_some_and(|l| l > HISTORY_LIMIT_MAX)
        .then(|| format!("--limit above {HISTORY_LIMIT_MAX}: showing at most {HISTORY_LIMIT_MAX}"))
}

/// The answer of `history --json`. With a result the moves are read apart, so that the entry of
/// an order still says where it came from.
pub async fn history_json(
    client: &IpcClient,
    f: &HistoryFilters,
    now: Timestamp,
) -> Result<Value, String> {
    let Found {
        mut rows,
        mut problems,
        limit,
        total,
        cut,
    } = found(client, f, now).await?;
    let shown = rows.len() as u64;
    if f.result.is_some() {
        let (moves, unread) = moves_behind(client, &rows, &history_filter(f, now)).await?;
        rows.extend(moves);
        for p in unread {
            if !problems.contains(&p) {
                problems.push(p);
            }
        }
    }
    Ok(json!({
        "jobs": json_entries(&rows),
        "problems": problems,
        "limit": limit,
        "total": total,
        "truncated": cut || total > shown,
    }))
}

/// `history [filters]`.
pub async fn history(layout: &Layout, f: HistoryFilters) -> Result<i32, String> {
    if let Some(warning) = limit_warning(f.limit) {
        eprintln!("{warning}");
    }
    let client = hub(layout).await?;
    if f.json {
        let answer = history_json(&client, &f, now()).await;
        client.close().await;
        print_json(&answer?)?;
    } else {
        let answer = found(&client, &f, now()).await;
        client.close().await;
        let Found { rows, problems, .. } = answer?;
        let out = match f.wide {
            true => Out::detect().unshortened(),
            false => Out::detect(),
        };
        for line in history_lines_for(&rows, &out) {
            println!("{line}");
        }
        for p in &problems {
            eprintln!("{p}");
        }
    }
    Ok(0)
}

/// The full record of `job` from the broker that holds it: a broker that gave the order back
/// keeps only an empty record that says `moved`, so the record of another broker wins over it.
pub async fn find_job(
    client: &IpcClient,
    broker: Option<&str>,
    job: &JobId,
) -> Result<(String, JobDetail), String> {
    let (names, mut problems) = reachable(client, broker).await?;
    let later = |a: &JobDetail, b: &JobDetail| a.summary.finished_at > b.summary.finished_at;
    let mut moved: Option<(String, JobDetail)> = None;
    for b in names {
        let req = ReadRequest::HistoryShow {
            job: job.clone(),
            client: None,
        };
        match read(client, &b, req).await {
            Ok(ReadReply::Job(d)) if is_moved(&d.summary) => {
                if moved.as_ref().is_none_or(|(_, m)| later(&d, m)) {
                    moved = Some((b, *d));
                }
            }
            Ok(ReadReply::Job(d)) => return Ok((b, *d)),
            Ok(ReadReply::NotFound { .. }) => {}
            Ok(other) => problems.push(problem(&b, &other)),
            Err(e) => problems.push(e),
        }
    }
    if let Some(found) = moved {
        return Ok(found);
    }
    problems.insert(
        0,
        format!("job {job} is not found on the brokers of this hub"),
    );
    Err(problems.join("\n"))
}

fn way_text(moved_from: &[String], broker: &str) -> Option<String> {
    let way = moved_from.iter().map(String::as_str).chain([broker]);
    (!moved_from.is_empty()).then(|| way.collect::<Vec<_>>().join(" -> "))
}

/// The brokers that gave `job` of the client `client_label` back, the earliest first, and a line
/// per broker that could not be asked.
pub async fn moves_of(
    client: &IpcClient,
    job: &JobId,
    client_label: &str,
) -> Result<(Vec<String>, Vec<String>), String> {
    let (names, mut problems) = reachable(client, None).await?;
    let asked = names
        .iter()
        .map(|b| {
            let show = ReadRequest::HistoryShow {
                job: job.clone(),
                client: None,
            };
            (b.clone(), show)
        })
        .collect();
    let mut moves = Vec::new();
    for (broker, reply) in names.into_iter().zip(read_all(client, asked).await) {
        match reply {
            Ok(ReadReply::Job(d)) => {
                if is_moved(&d.summary) && d.summary.client_label == client_label {
                    moves.push((d.summary.finished_at, broker));
                }
            }
            Ok(ReadReply::NotFound { .. }) => {}
            Ok(other) => problems.push(problem(&broker, &other)),
            Err(e) => problems.push(e),
        }
    }
    moves.sort();
    Ok((moves.into_iter().map(|(_, b)| b).collect(), problems))
}

/// `history show <job>`.
pub async fn show(layout: &Layout, a: ShowArgs) -> Result<i32, String> {
    let client = hub(layout).await?;
    let found = find_job(&client, a.broker.as_deref(), &JobId(a.job)).await;
    let os = match &found {
        Ok((broker, detail)) => os_of(&client, broker, detail).await,
        Err(_) => None,
    };
    let stopped = match &found {
        Ok((_, detail))
            if detail.summary.reason == Some(lr_proto::ReasonCode::ResourceExceeded) =>
        {
            super::read_cmd::exceeded_note(&client, &detail.summary.job)
                .await
                .map(|line| line.trim_start_matches("stopped: ").to_string())
        }
        _ => None,
    };
    let (mut moved_from, problems) = match &found {
        Ok((_, d)) => moves_of(&client, &d.summary.job, &d.summary.client_label)
            .await
            .unwrap_or_default(),
        Err(_) => Default::default(),
    };
    client.close().await;
    let (broker, mut detail) = found?;
    moved_from.retain(|b| *b != broker);
    if is_moved(&detail.summary) {
        problems.iter().for_each(|p| eprintln!("{p}"));
    }
    if let Some(needs) = detail.needs.as_mut() {
        mask_needs(needs, &super::log_cmd::cli_redactor(layout));
    }
    if a.json {
        print_json(&json!({
            "broker": broker,
            "runner_os": os,
            "stopped": stopped,
            "outcome": ending_words(&detail),
            "moved_from": moved_from,
            "job": detail,
        }))?;
    } else {
        for line in show_lines_full(
            &broker,
            &detail,
            &Out::detect(),
            os.as_deref(),
            stopped.as_deref(),
            &moved_from,
        ) {
            println!("{line}");
        }
    }
    Ok(0)
}
