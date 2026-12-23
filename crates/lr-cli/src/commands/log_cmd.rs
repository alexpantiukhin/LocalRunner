//! `log <job> [--step] [--tail] [-f]` (spec 8, 11.1): the log a broker stores, relayed by the
//! hub in order; `-f` keeps following a running job until it ends. The broker refuses logs its
//! visibility policy does not give this client, and every line passes the secret redactor
//! before it is printed.

use super::jobs::hub;
use super::view::{problem, reachable};
use super::LogArgs;
use crate::ipc_client::IpcClient;
use crate::paths::Layout;
use lr_core::JobId;
use lr_obs::{LoggingConfig, Redactor};
use lr_proto::{CliRead, CliReply, CliRequest, ReadReply, ReadRequest};
use serde_json::json;
use std::io::Write;
use std::sync::Arc;

const MAX_PENDING: usize = 64 * 1024;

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

/// Reads the log of `q.job` from the first broker that has it and hands the redacted text to
/// `out` as it comes; the result is the broker's name. A refusal of the broker ends it.
pub async fn find_log(
    client: &IpcClient,
    broker: Option<&str>,
    q: &LogQuery,
    redactor: &Arc<Redactor>,
    out: &mut dyn FnMut(&str),
) -> Result<String, String> {
    find_log_with(client, broker, q, LogPrinter::new(redactor.clone()), out).await
}

/// [`find_log`] with the printer that masks the text.
pub async fn find_log_with(
    client: &IpcClient,
    broker: Option<&str>,
    q: &LogQuery,
    printer: LogPrinter,
    out: &mut dyn FnMut(&str),
) -> Result<String, String> {
    let (names, mut problems) = reachable(client, broker).await?;
    let mut found: Vec<(String, String)> = Vec::new();
    for b in names {
        let req = CliRequest::Read(CliRead {
            broker: Some(b.clone()),
            request: ReadRequest::Log {
                job: q.job.clone(),
                step: q.step.clone(),
                tail: q.tail,
                follow: q.follow,
                client: None,
            },
        });
        client.send(&req).await?;
        let mut printer = printer.fresh();
        let mut held = String::new();
        loop {
            match client.recv::<CliReply>().await? {
                CliReply::LogChunk { text, end, .. } => {
                    let shown = printer.push(&text);
                    if q.follow {
                        out(&shown);
                    } else {
                        held.push_str(&shown);
                    }
                    if end {
                        let rest = printer.finish();
                        if q.follow {
                            out(&rest);
                            warn_unreachable(&problems);
                            return Ok(b);
                        }
                        held.push_str(&rest);
                        found.push((b, held));
                        break;
                    }
                }
                CliReply::Read {
                    reply: ReadReply::NotFound { .. },
                    ..
                } => break,
                CliReply::Read { reply, .. } => {
                    if broker.is_some() {
                        return Err(problem(&b, &reply));
                    }
                    problems.push(problem(&b, &reply));
                    break;
                }
                CliReply::Error(e) => {
                    out(&printer.finish());
                    if broker.is_some() {
                        return Err(format!("broker {b}: {}", e.message));
                    }
                    problems.push(format!("broker {b}: {}", e.message));
                    break;
                }
                _ => continue,
            }
        }
    }
    if let Some((b, text)) = choose_log(found) {
        out(&text);
        warn_unreachable(&problems);
        return Ok(b);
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
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let hits: Vec<usize> = (0..lines.len())
        .filter(|i| lines[*i].contains(needle))
        .collect();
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

fn masked_value(
    redactor: &Redactor,
    name: &str,
    value: &str,
    mask: fn(&Redactor, &str) -> String,
) -> String {
    if value.is_empty() || !redactor.is_sensitive_field(name) {
        return mask(redactor, value);
    }
    let probe = mask(redactor, &format!("{name}=x"));
    probe
        .split_once('=')
        .map_or_else(|| probe.clone(), |(_, v)| v.to_string())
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
    let described = match a.grep {
        Some(_) => None,
        None => Some(describe(client, a.broker.as_deref(), &q.job).await),
    };
    let mut header = described.as_ref().filter(|_| !a.json).map(|d| {
        let args: Vec<(String, String)> = d
            .args
            .iter()
            .map(|(n, v)| {
                let masked = masked_value(redactor, n, v, Redactor::redact_job_text);
                (n.clone(), masked)
            })
            .collect();
        log_header(&q.job, d.profile.as_deref(), &args)
    });
    let mut print = |text: &str| {
        let filtered;
        let text = match &a.grep {
            Some(needle) => {
                filtered = grep_lines(text, needle, a.around);
                filtered.as_str()
            }
            None => text,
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
    let broker = find_log(client, a.broker.as_deref(), &q, redactor, &mut print).await?;
    if let Some(header) = header.take() {
        out(&header);
    }
    if a.json {
        let mut last = json!({ "job": q.job, "broker": broker, "end": true });
        if let Some(d) = described {
            let args: serde_json::Map<String, serde_json::Value> = d
                .args
                .iter()
                .map(|(n, v)| {
                    let masked = masked_value(redactor, n, v, Redactor::redact_text);
                    (n.clone(), masked.into())
                })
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
    let mut stdout = std::io::stdout();
    let printed = log_on(&client, &a, &redactor, &mut |text| {
        let _ = stdout.write_all(text.as_bytes());
        let _ = stdout.flush();
    })
    .await;
    client.close().await;
    printed?;
    Ok(0)
}
