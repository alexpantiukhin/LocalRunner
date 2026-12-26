//! `log <job> [--step] [--tail] [-f]` (spec 8, 11.1): the log a broker stores, relayed by the
//! hub in order; `-f` keeps following a running job until it ends. The broker refuses logs its
//! visibility policy does not give this client, and every line passes the secret redactor
//! before it is printed.

use super::history_cmd::{find_job, is_moved};
use super::jobs::hub;
use super::view::{problem, reachable, read};
use super::LogArgs;
use crate::ipc_client::IpcClient;
use crate::needs_rows::masked_value;
use crate::paths::Layout;
use lr_core::JobId;
use lr_obs::{LoggingConfig, Redactor};
use lr_proto::{CliRead, CliReply, CliRequest, JobSummary, ReadReply, ReadRequest};
use regex::Regex;
use serde_json::json;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

const MAX_PENDING: usize = 64 * 1024;
const OWNER_POLL: Duration = Duration::from_secs(1);

/// Turns log text into redacted output: only whole lines pass, so a secret split across two
/// chunks is still masked; a line longer than 64 KiB passes in parts.
pub struct LogPrinter {
    redactor: Arc<Redactor>,
    pending: String,
    named: bool,
}

/// The redactor of CLI output: the built-in sensitive names plus `[redact] fields` of
/// `logging.toml` of the installation (an unreadable file leaves the built-in names).
pub fn cli_redactor(layout: &Layout) -> Arc<Redactor> {
    let fields = std::fs::read_to_string(layout.config_file("logging.toml"))
        .ok()
        .and_then(|t| LoggingConfig::parse(&t).ok())
        .map(|c| c.redact_fields)
        .unwrap_or_default();
    Arc::new(Redactor::new(&fields))
}

impl Default for LogPrinter {
    fn default() -> LogPrinter {
        LogPrinter::new(Arc::new(Redactor::new(&[])))
    }
}

impl LogPrinter {
    /// A printer that masks with `redactor` and names the rule of a value masked by a sensitive
    /// name (`***(name: command)`).
    pub fn new(redactor: Arc<Redactor>) -> LogPrinter {
        LogPrinter {
            redactor,
            pending: String::new(),
            named: true,
        }
    }

    /// A printer that masks with `redactor` and shows every mask as `***`.
    pub fn plain(redactor: Arc<Redactor>) -> LogPrinter {
        LogPrinter {
            named: false,
            ..LogPrinter::new(redactor)
        }
    }

    fn fresh(&self) -> LogPrinter {
        LogPrinter {
            redactor: self.redactor.clone(),
            pending: String::new(),
            named: self.named,
        }
    }

    fn redact(&self, text: &str) -> String {
        match self.named {
            true => self.redactor.redact_job_text(text),
            false => self.redactor.redact_text(text),
        }
    }

    /// The redacted whole lines that `text` completes.
    pub fn push(&mut self, text: &str) -> String {
        self.pending.push_str(text);
        let cut = match self.pending.rfind('\n') {
            Some(i) => i + 1,
            None if self.pending.len() > MAX_PENDING => self.pending.len(),
            None => return String::new(),
        };
        let done: String = self.pending.drain(..cut).collect();
        self.redact(&done)
    }

    /// The redacted rest after the last line end.
    pub fn finish(&mut self) -> String {
        let rest = std::mem::take(&mut self.pending);
        self.redact(&rest)
    }
}

/// What `log` asks for.
#[derive(Debug, Clone)]
pub struct LogQuery {
    /// The job.
    pub job: JobId,
    /// Only this step.
    pub step: Option<String>,
    /// Only the last lines.
    pub tail: Option<u64>,
    /// Follow a running job until it ends.
    pub follow: bool,
}

/// How long a followed log waits for the next run of a moved order this hub does not know.
pub const NEXT_RUN_WITHIN: Duration = Duration::from_secs(30);

/// Where a log was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundLog {
    /// The broker's name.
    pub broker: String,
    /// The followed order was given back, and no next run appeared within [`NEXT_RUN_WITHIN`].
    pub moved: bool,
}

impl FoundLog {
    fn at(broker: String) -> FoundLog {
        FoundLog {
            broker,
            moved: false,
        }
    }
}

/// Reads the log of `q.job` from the first broker that has it and hands the redacted text to
/// `out` as it comes; the result names the broker. A refusal of the broker ends it.
/// Without `broker` a followed log is the one of the broker that holds the order now, and it
/// goes on at the next broker when the order is given back; a log that is not followed is the
/// one of a run that was given back only when the order has no other.
pub async fn find_log(
    client: &IpcClient,
    broker: Option<&str>,
    q: &LogQuery,
    redactor: &Arc<Redactor>,
    out: &mut dyn FnMut(&str),
) -> Result<FoundLog, String> {
    find_log_with(client, broker, q, LogPrinter::new(redactor.clone()), out).await
}

enum LogEnd {
    Ended,
    Refused(ReadReply),
    Broken(String),
}

async fn read_log(
    client: &IpcClient,
    broker: &str,
    q: &LogQuery,
    mut printer: LogPrinter,
    out: &mut dyn FnMut(&str),
) -> Result<LogEnd, String> {
    let req = CliRequest::Read(CliRead {
        broker: Some(broker.to_string()),
        request: ReadRequest::Log {
            job: q.job.clone(),
            step: q.step.clone(),
            tail: q.tail,
            follow: q.follow,
            client: None,
            small_frames: false,
        },
    });
    client.send(&req).await?;
    loop {
        match client.recv::<CliReply>().await? {
            CliReply::LogChunk { text, end, .. } => {
                out(&printer.push(&text));
                if end {
                    out(&printer.finish());
                    return Ok(LogEnd::Ended);
                }
            }
            CliReply::Read { reply, .. } => return Ok(LogEnd::Refused(reply)),
            CliReply::Error(e) => {
                out(&printer.finish());
                return Ok(LogEnd::Broken(format!("broker {broker}: {}", e.message)));
            }
            _ => continue,
        }
    }
}

async fn hub_lists(
    client: &IpcClient,
    job: &JobId,
    label: &str,
    active: bool,
) -> Result<bool, String> {
    let req = CliRequest::Jobs {
        label: label.to_string(),
        active,
    };
    match client.call::<_, CliReply>(&req).await? {
        CliReply::Jobs { jobs } => Ok(jobs.iter().any(|j| j.job == *job)),
        CliReply::Error(e) => Err(e.message),
        other => Err(format!("unexpected answer: {other:?}")),
    }
}

enum Holding {
    Held,
    Over,
    Unknown,
}

async fn holding(client: &IpcClient, job: &JobId, label: &str) -> Result<Holding, String> {
    if hub_lists(client, job, label, true).await? {
        return Ok(Holding::Held);
    }
    Ok(match hub_lists(client, job, label, false).await? {
        true => Holding::Over,
        false => Holding::Unknown,
    })
}

async fn record(client: &IpcClient, broker: &str, job: &JobId) -> Option<JobSummary> {
    let req = ReadRequest::HistoryShow {
        job: job.clone(),
        client: None,
    };
    match read(client, broker, req).await {
        Ok(ReadReply::Job(d)) => Some(d.summary),
        _ => None,
    }
}

async fn without_moved(
    client: &IpcClient,
    job: &JobId,
    found: Vec<(String, String)>,
) -> Vec<(String, String)> {
    if found.len() < 2 {
        return found;
    }
    let mut kept = Vec::new();
    for (broker, text) in &found {
        let moved = record(client, broker, job)
            .await
            .is_some_and(|s| is_moved(&s));
        if !moved {
            kept.push((broker.clone(), text.clone()));
        }
    }
    if kept.is_empty() {
        found
    } else {
        kept
    }
}

async fn follow_owner(
    client: &IpcClient,
    q: &LogQuery,
    printer: &LogPrinter,
    out: &mut dyn FnMut(&str),
) -> Result<Option<FoundLog>, String> {
    let mut q = q.clone();
    let mut shown: Option<String> = None;
    let mut label = String::new();
    let mut held = true;
    let mut waiting: Option<Instant> = None;
    loop {
        let found = find_job(client, None, &q.job).await;
        if let Ok((_, d)) = &found {
            label = d.summary.label.clone().unwrap_or_default();
        }
        match found {
            Ok((b, d)) if !is_moved(&d.summary) || (!held && shown.is_none()) => {
                let moved = is_moved(&d.summary) && waiting.is_some();
                match read_log(client, &b, &q, printer.fresh(), out).await? {
                    LogEnd::Ended => {}
                    LogEnd::Refused(_) if shown.is_none() => return Ok(None),
                    LogEnd::Refused(reply) => return Err(problem(&b, &reply)),
                    LogEnd::Broken(e) => return Err(e),
                }
                let over = !held
                    || record(client, &b, &q.job)
                        .await
                        .is_none_or(|now| !is_moved(&now) && now.queued_at == d.summary.queued_at);
                if over {
                    return Ok(Some(FoundLog { broker: b, moved }));
                }
                shown = Some(b);
                q.tail = None;
                held = true;
                waiting = None;
            }
            Err(_) if shown.is_none() => return Ok(None),
            _ if !held => {
                return Ok(shown.map(|broker| FoundLog {
                    broker,
                    moved: waiting.is_some(),
                }))
            }
            _ => {
                held = match holding(client, &q.job, &label).await? {
                    Holding::Held => {
                        waiting = None;
                        true
                    }
                    Holding::Over => {
                        waiting = None;
                        false
                    }
                    Holding::Unknown => {
                        let since = waiting.get_or_insert_with(|| {
                            eprintln!(
                                "job {} was given back by its broker; waiting up to {} s for its next run",
                                q.job,
                                NEXT_RUN_WITHIN.as_secs()
                            );
                            Instant::now()
                        });
                        since.elapsed() < NEXT_RUN_WITHIN
                    }
                };
                if held {
                    tokio::time::sleep(OWNER_POLL).await;
                }
            }
        }
    }
}

/// [`find_log`] with the printer that masks the text.
pub async fn find_log_with(
    client: &IpcClient,
    broker: Option<&str>,
    q: &LogQuery,
    printer: LogPrinter,
    out: &mut dyn FnMut(&str),
) -> Result<FoundLog, String> {
    if q.follow && broker.is_none() {
        if let Some(found) = follow_owner(client, q, &printer, out).await? {
            let (_, problems) = reachable(client, None).await?;
            warn_unreachable(&problems);
            return Ok(found);
        }
    }
    let (names, mut problems) = reachable(client, broker).await?;
    let mut found: Vec<(String, String)> = Vec::new();
    for b in names {
        let mut held = String::new();
        let end = if q.follow {
            read_log(client, &b, q, printer.fresh(), out).await?
        } else {
            let mut hold = |text: &str| held.push_str(text);
            read_log(client, &b, q, printer.fresh(), &mut hold).await?
        };
        let refused = match end {
            LogEnd::Ended if q.follow => {
                warn_unreachable(&problems);
                return Ok(FoundLog::at(b));
            }
            LogEnd::Ended => {
                found.push((b, held));
                continue;
            }
            LogEnd::Refused(ReadReply::NotFound { .. }) => continue,
            LogEnd::Refused(reply) => problem(&b, &reply),
            LogEnd::Broken(text) => text,
        };
        if broker.is_some() {
            return Err(refused);
        }
        problems.push(refused);
    }
    if let Some((b, text)) = choose_log(without_moved(client, &q.job, found).await) {
        out(&text);
        warn_unreachable(&problems);
        return Ok(FoundLog::at(b));
    }
    if let Ok((_, text, _)) =
        super::read_cmd::explain_with_detail(client, &q.job, broker, None).await
    {
        return Err(no_log_error(&q.job, &text));
    }
    problems.insert(
        0,
        format!("job {} is not found on the brokers of this hub", q.job),
    );
    if broker.is_none() && problems.len() > 1 {
        problems.push("use --broker to ask one broker".to_string());
    }
    Err(problems.join("\n"))
}

/// What `log -f` says when it stops waiting for the next run of a moved order.
pub fn moved_note(job: &JobId, broker: &str) -> String {
    format!(
        "job {job} was given back by broker {broker} (moved) and no next run appeared within {} s; when it runs again, `localrunner log {job} -f` shows it",
        NEXT_RUN_WITHIN.as_secs()
    )
}

fn warn_unreachable(problems: &[String]) {
    for p in problems {
        eprintln!("warn {p}");
    }
}

/// The error for an order the brokers recorded but that has no log (a refused order never ran):
/// the order exists, and the answer of `explain` says why there is nothing to read.
pub fn no_log_error(job: &JobId, explained: &str) -> String {
    let said = explained
        .split_once("\nrouting: ")
        .map_or(explained, |(said, _)| said);
    let why = said
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default()
        .trim();
    format!("job {job} has no log: {why}")
}

/// The log to show when several brokers know the job: a moved order is known to the broker
/// that gave it back (an empty log) and to the one that ran it, so the first non-empty log
/// wins, and when every log is empty the first broker.
pub fn choose_log(found: Vec<(String, String)>) -> Option<(String, String)> {
    let first = found.first().cloned();
    found
        .into_iter()
        .find(|(_, text)| !text.is_empty())
        .or(first)
}

/// The lines of `text` that contain `needle`, with `around` lines before and after each one;
/// groups that do not touch are told apart by a line `--`. Empty when nothing matches.
pub fn grep_lines(text: &str, needle: &str, around: usize) -> String {
    matching_lines(text, around, |line| line.contains(needle))
}

/// [`grep_lines`] for the lines `pattern` matches; a line is matched without its end, so `$`
/// stands before it.
pub fn regex_lines(text: &str, pattern: &Regex, around: usize) -> String {
    matching_lines(text, around, |line| {
        let line = match line.strip_suffix('\n') {
            Some(ended) => ended.strip_suffix('\r').unwrap_or(ended),
            None => line,
        };
        pattern.is_match(line)
    })
}

fn matching_lines(text: &str, around: usize, matches: impl Fn(&str) -> bool) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let hits: Vec<usize> = (0..lines.len()).filter(|i| matches(lines[*i])).collect();
    let mut out = String::new();
    let mut next = 0usize;
    for hit in hits {
        let from = hit.saturating_sub(around).max(next);
        let to = (hit + around + 1).min(lines.len());
        if from >= to {
            continue;
        }
        if next > 0 && from > next && around > 0 {
            out.push_str("--\n");
        }
        for line in &lines[from..to] {
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push('\n');
            }
        }
        next = to;
    }
    out
}

/// The first line `log` prints: the job, its profile and the argument values of its order.
pub fn log_header(job: &JobId, profile: Option<&str>, args: &[(String, String)]) -> String {
    let mut parts = vec![format!("job {job}")];
    if let Some(profile) = profile {
        parts.push(format!("profile {profile}"));
    }
    if !args.is_empty() {
        let list: Vec<String> = args
            .iter()
            .map(|(name, value)| format!("{name}={}", value.replace(['\r', '\n'], " ")))
            .collect();
        parts.push(format!("args {}", list.join(" ")));
    }
    format!("=== {} ===\n", parts.join(" | "))
}

struct Described {
    profile: Option<String>,
    args: Vec<(String, String)>,
}

async fn describe(client: &IpcClient, broker: Option<&str>, job: &JobId) -> Described {
    let Ok((_, detail)) = super::history_cmd::find_job(client, broker, job).await else {
        return Described {
            profile: None,
            args: Vec::new(),
        };
    };
    let args = match detail.needs {
        Some(needs) if needs.bound_args.is_empty() => needs.args.into_iter().collect(),
        Some(needs) => needs.bound_args,
        None => Vec::new(),
    };
    Described {
        profile: detail.summary.profile,
        args,
    }
}

/// `log <job>` over an open hub channel; `out` receives exactly what goes to stdout.
pub async fn log_on(
    client: &IpcClient,
    a: &LogArgs,
    redactor: &Arc<Redactor>,
    out: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let q = LogQuery {
        job: JobId(a.job.clone()),
        step: a.step.clone(),
        tail: a.tail,
        follow: a.follow,
    };
    let searched = a.grep.is_some() || a.regex.is_some();
    let described = match searched && !a.json {
        true => None,
        false => Some(describe(client, a.broker.as_deref(), &q.job).await),
    };
    let mut header = described.as_ref().filter(|_| !a.json).map(|d| {
        let args: Vec<(String, String)> = d
            .args
            .iter()
            .map(|(n, v)| (n.clone(), masked_value(redactor, n, v)))
            .collect();
        redactor.redact_job_text(&log_header(&q.job, d.profile.as_deref(), &args))
    });
    let mut print = |text: &str| {
        let filtered;
        let text = match (&a.grep, &a.regex) {
            (Some(needle), _) => {
                filtered = grep_lines(text, needle, a.around);
                filtered.as_str()
            }
            (None, Some(pattern)) => {
                filtered = regex_lines(text, pattern, a.around);
                filtered.as_str()
            }
            (None, None) => text,
        };
        if text.is_empty() {
            return;
        }
        if let Some(header) = header.take() {
            out(&header);
        }
        if a.json {
            out(&format!(
                "{}\n",
                json!({ "job": q.job, "text": text, "end": false })
            ));
        } else {
            out(text);
        }
    };
    let FoundLog { broker, moved } =
        find_log(client, a.broker.as_deref(), &q, redactor, &mut print).await?;
    if let Some(header) = header.take() {
        out(&header);
    }
    if moved {
        eprintln!("warn {}", moved_note(&q.job, &broker));
    }
    if a.json {
        let mut last = json!({ "job": q.job, "broker": broker, "end": true });
        if let Some(d) = described {
            let args: serde_json::Map<String, serde_json::Value> = d
                .args
                .iter()
                .map(|(n, v)| (n.clone(), masked_value(redactor, n, v).into()))
                .collect();
            last["profile"] = d.profile.into();
            last["args"] = args.into();
        }
        out(&format!("{last}\n"));
    }
    Ok(())
}

/// `log <job>`.
pub async fn log(layout: &Layout, a: LogArgs) -> Result<i32, String> {
    let client = hub(layout).await?;
    let redactor = cli_redactor(layout);
    let mut stdout = super::slow::stdout();
    let printed = log_on(&client, &a, &redactor, &mut |text| {
        let _ = stdout.write_all(text.as_bytes());
        let _ = stdout.flush();
    })
    .await;
    client.close().await;
    printed?;
    Ok(0)
}
