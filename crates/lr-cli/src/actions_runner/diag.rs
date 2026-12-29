//! What the log of the Actions listener says about the request it works on. The first line about a
//! job, `Acknowledging runner request`, comes at least a second before the listener takes the job,
//! so a listener without an open request in its log has taken none.

use crate::commands::timefmt::parse_time;
use lr_core::Timestamp;
use std::path::{Path, PathBuf};

const MOST_PAGES: usize = 3;

struct Request {
    since: Timestamp,
    job: Option<String>,
}

struct Entry<'a> {
    at: Timestamp,
    source: &'a str,
    message: &'a str,
}

fn entry(line: &str) -> Option<Entry<'_>> {
    let rest = line.strip_prefix('[')?;
    let at = parse_time(rest)?;
    let (head, message) = rest.get(20..)?.split_once("] ")?;
    Some(Entry {
        at,
        source: head.split_whitespace().nth(1)?,
        message,
    })
}

fn begins_a_process(e: &Entry<'_>) -> bool {
    e.source == "Listener" && e.message.starts_with("Version: ")
}

fn received(message: &str) -> Option<&str> {
    let text = message.strip_prefix("Job request ")?;
    Some(text.strip_suffix(" received.")?.rsplit_once(" job ")?.1)
}

fn ended(message: &str) -> Option<&str> {
    if let Some(rest) = message.strip_prefix("finish job request for job ") {
        return rest.split_once(" with result: ").map(|(job, _)| job);
    }
    if let Some(rest) = message.strip_prefix("Unable to renew job request for job ") {
        let (job, why) = rest.split_once(' ')?;
        return why.contains("stop dispatching job").then_some(job);
    }
    let rest = message.strip_prefix("Job request ")?;
    rest.split_once(" processed ").map(|(job, _)| job)
}

/// Since when the listener whose log is `text` has worked on a request that has not ended; `None`
/// when it is idle. An error when the text is not the log of a listener that waits for jobs as this
/// version knows it: then nothing is known about its requests.
pub fn parse(text: &str) -> Result<Option<Timestamp>, String> {
    if !text.is_empty() {
        return Ok(None);
    }
    if !text.ends_with('\n') {
        return Err("the last line of the runner log is not complete".into());
    }
    let mut open: Vec<Request> = Vec::new();
    let (mut started, mut listening, mut known) = (false, false, false);
    for e in text.lines().filter_map(entry) {
        if begins_a_process(&e) {
            started = true;
            listening = false;
            open.clear();
        }
        known |= e.source.ends_with("MessageListener") || e.source == "JobDispatcher";
        if let Some(line) = e.message.strip_prefix("WRITE LINE: ") {
            listening |= line.ends_with("Z: Listening for Jobs");
            if line.contains("Z: Running job: ") && open.is_empty() {
                return Err("the runner log names a job without its request".into());
            }
        } else if e.message.starts_with("Acknowledging runner request '") {
            open.retain(|r| r.job.is_some());
            open.push(Request {
                since: e.at,
                job: None,
            });
        } else if e.message.starts_with("Skipping message Job.") {
            open.retain(|r| r.job.is_some());
        } else if let Some(job) = received(e.message) {
            match open.iter_mut().find(|r| r.job.is_none()) {
                Some(request) => request.job = Some(job.to_string()),
                None => open.push(Request {
                    since: e.at,
                    job: Some(job.to_string()),
                }),
            }
        } else if let Some(job) = ended(e.message) {
            open.retain(|r| r.job.as_deref() != Some(job));
        }
    }
    if started && !listening {
        return Err("the runner log does not say yet that it listens for jobs".into());
    }
    if !started && !known {
        return Err("the runner log has none of the expected lines".into());
    }
    Ok(open.iter().map(|r| r.since).min())
}

fn logs(diag: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = std::fs::read_dir(diag).map_err(|e| format!("{}: {e}", diag.display()))?;
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with("Runner_") && name.ends_with(".log")
        })
        .collect();
    found.sort();
    Ok(found)
}

/// [`parse`] of the newest log of the runner installed in `dir`. A log that goes on in a new file
/// is read from the file its process began.
pub fn open_request(dir: &Path) -> Result<Option<Timestamp>, String> {
    let diag = dir.join("_diag");
    let logs = logs(&diag)?;
    if logs.is_empty() {
        return Err(format!("no runner log in {}", diag.display()));
    }
    let mut text = String::new();
    for path in logs.iter().rev().take(MOST_PAGES) {
        let page = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let page = String::from_utf8_lossy(&page).into_owned();
        let begins = page.lines().filter_map(entry).any(|e| begins_a_process(&e));
        text = page + &text;
        if begins {
            break;
        }
    }
    parse(&text)
}
