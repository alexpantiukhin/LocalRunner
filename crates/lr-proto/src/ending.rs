use crate::{JobDetail, ReasonCode, RejectReason};
use lr_core::JobState;

const MOVED: &str =
    "moved: not cancelled, the broker gave the order back and it continues at another broker";

/// How the run of `detail` ended (or is being cancelled) in words: who cancelled it and why, with
/// the reason code in brackets; one wording for `history show` and the card of the dashboard.
/// `None` for a run that ended without a reason or has not ended.
pub fn ending_words(detail: &JobDetail) -> Option<String> {
    let s = &detail.summary;
    let by = detail
        .cancelled_by
        .as_deref()
        .or(s.cancelled_by.as_deref())
        .filter(|b| !b.is_empty());
    let reason = s.reason.as_ref();
    let verb = match (s.state, reason) {
        (JobState::Cancelled | JobState::Failed, Some(ReasonCode::Moved)) => {
            return Some(MOVED.to_string())
        }
        (JobState::Cancelled, Some(code)) if code.is_rejection() => {
            let when = match code {
                ReasonCode::Rejected(RejectReason::RunnerOffline) => "after waiting an hour",
                _ => "at intake",
            };
            return Some(format!("rejected {when}: {} ({code})", code.words()));
        }
        (JobState::Cancelled, _) => "cancelled",
        (JobState::Cancelling, _) => "being cancelled",
        (JobState::Failed, Some(code @ ReasonCode::RunnerRestarted)) => {
            let cause = detail
                .cancel_text
                .as_deref()
                .and_then(|t| t.split_once("; "))
                .map(|(_, cause)| format!("; {cause}"))
                .unwrap_or_default();
            return Some(format!("{}{cause}", ended("failed", code)));
        }
        (JobState::Passed, _) => return reason.map(|code| ended("passed", code)),
        (JobState::Failed, _) => return reason.map(|code| ended("failed", code)),
        (JobState::Timeout, _) => return reason.map(|code| ended("timeout", code)),
        (JobState::Lost, _) => return reason.map(|code| ended("lost", code)),
        (JobState::Queued | JobState::Running, _) => return None,
    };
    let text = detail
        .cancel_text
        .as_deref()
        .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|t| !t.is_empty());
    match (reason, canceller(reason, by)) {
        (Some(code @ ReasonCode::CancelledByUser), Some(who)) => Some(match text {
            Some(text) => format!("{verb} by {who}: {text} ({code})"),
            None => format!("{verb} by {who} ({code})"),
        }),
        (Some(code), Some(who)) => Some(format!("{verb} by {who}: {} ({code})", code.words())),
        (Some(code), None) => Some(ended(verb, code)),
        (None, Some(who)) => Some(format!("{verb} by {who}")),
        (None, None) => None,
    }
}

fn ended(state: &str, code: &ReasonCode) -> String {
    format!("{state}: {} ({code})", code.words())
}

fn canceller(reason: Option<&ReasonCode>, by: Option<&str>) -> Option<String> {
    match (reason, by) {
        (Some(ReasonCode::SenderGone), _) => Some("the hub".to_string()),
        (Some(ReasonCode::CancelledByUser), None) => Some("the user".to_string()),
        (Some(ReasonCode::RunnerStopped), Some("lock")) => Some("an upgrade that runs".to_string()),
        (Some(ReasonCode::RunnerStopped), Some(by @ ("down" | "upgrade"))) => {
            Some(format!("`localrunner {by}`"))
        }
        (_, Some("broker")) => Some("the broker".to_string()),
        (_, Some(by)) => Some(match by.strip_prefix("dashboard:") {
            Some(user) => format!("{user} from the dashboard"),
            None => by.to_string(),
        }),
        (_, None) => None,
    }
}
