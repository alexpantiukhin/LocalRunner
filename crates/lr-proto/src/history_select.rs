//! The search of the history: which finished runs it selects. One matcher for the broker that
//! searches its history and for the dashboard that searches the answers of an older broker.

use crate::api::{JobDetail, JobSummary, WireSource};
use crate::reason::ReasonCode;
use lr_core::{JobState, Timestamp};
use serde::{Deserialize, Serialize};

/// A search in the finished runs of a broker; every set field must match, and a run that is not
/// final never does. Zone, result and source are compared as words, so that a word a broker does
/// not know matches nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistorySelect {
    /// The name the asker knows the broker by: runners are searched as the asker shows them.
    pub broker: String,
    /// Substring, in any case, of the job, project, profile, directory, runner, broker, wait
    /// reason or note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Substring of the project, in any case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Source kind: `session` or `github`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Substring of the `--as` label, in any case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Substring of the runner as [`shown_runner`] names it, in any case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// Exactly this zone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// Exactly this result: `passed`, `failed`, `timeout`, `cancelled`, `rejected`, `moved` or
    /// `lost`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// Only runs queued at or after this time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
}

/// What a search reads of a run, as the reader may see it: a hidden field is `None`.
#[derive(Debug, Clone, Copy)]
pub struct SearchedRun<'a> {
    /// The summary.
    pub summary: &'a JobSummary,
    /// Source of the identity.
    pub source: Option<WireSource>,
    /// Working directory.
    pub cwd: Option<&'a str>,
    /// Note of the submitter.
    pub note: Option<&'a str>,
    /// Why the run waited or was refused.
    pub wait_reason: Option<&'a str>,
}

impl<'a> From<&'a JobDetail> for SearchedRun<'a> {
    fn from(run: &'a JobDetail) -> SearchedRun<'a> {
        SearchedRun {
            summary: &run.summary,
            source: run.source,
            cwd: run.cwd.as_deref(),
            note: run.note.as_deref(),
            wait_reason: run.wait_reason.as_deref(),
        }
    }
}

/// The runner `runner` of `broker` as a view over several brokers names it: a local runner by the
/// name of its broker.
pub fn shown_runner(broker: &str, runner: &str) -> String {
    match runner.strip_prefix("local:") {
        Some(name) if !broker.is_empty() && broker != "local" => format!("{broker}:{name}"),
        _ => runner.to_string(),
    }
}

/// Whether the run was refused at intake and never started.
pub fn is_rejected(s: &JobSummary) -> bool {
    s.state == JobState::Cancelled && matches!(s.reason, Some(ReasonCode::Rejected(_)))
}

/// Whether the record is the one a broker closed when it gave the order back: the order was not
/// cancelled, it continues at another broker.
pub fn is_moved(s: &JobSummary) -> bool {
    matches!(s.state, JobState::Cancelled | JobState::Failed) && s.reason == Some(ReasonCode::Moved)
}

fn has(value: &str, wanted: &Option<String>) -> bool {
    wanted
        .as_ref()
        .is_none_or(|w| value.to_lowercase().contains(&w.to_lowercase()))
}

fn ended_as(s: &JobSummary, result: &str) -> bool {
    if is_moved(s) {
        return result == "moved";
    }
    match result {
        "passed" => s.state == JobState::Passed,
        "failed" => s.state == JobState::Failed,
        "timeout" => s.state == JobState::Timeout,
        "cancelled" => s.state == JobState::Cancelled && !is_rejected(s),
        "rejected" => is_rejected(s),
        "lost" => s.state == JobState::Lost,
        _ => false,
    }
}

impl HistorySelect {
    /// Whether the search selects `run`.
    pub fn matches(&self, run: &SearchedRun<'_>) -> bool {
        let s = run.summary;
        let project = s.project.as_deref().unwrap_or_default();
        let label = s.label.as_deref().unwrap_or_default();
        let runner = shown_runner(&self.broker, s.runner.as_deref().unwrap_or_default());
        let source = run.source.map(|w| match w {
            WireSource::Session => "session",
            WireSource::Github => "github",
        });
        let text = || {
            [
                s.job.0.as_str(),
                project,
                label,
                &s.labels.join(", "),
                s.profile.as_deref().unwrap_or_default(),
                run.cwd.unwrap_or_default(),
                &runner,
                &self.broker,
                run.wait_reason.unwrap_or_default(),
                run.note.unwrap_or_default(),
            ]
            .join(" ")
        };
        let same = |wanted: &Option<String>, value: Option<&str>| {
            wanted.as_deref().is_none_or(|w| value == Some(w))
        };
        s.state.is_final()
            && self.since.is_none_or(|t| s.queued_at >= t)
            && same(&self.zone, s.zone.map(|z| z.as_str()))
            && same(&self.source, source)
            && self.result.as_deref().is_none_or(|w| ended_as(s, w))
            && has(project, &self.project)
            && has(label, &self.label)
            && has(&runner, &self.runner)
            && (self.text.is_none() || has(&text(), &self.text))
    }
}
