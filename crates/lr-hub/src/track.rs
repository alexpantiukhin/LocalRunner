use crate::engine::ConnId;
use lr_abstractions::{ActiveOrder, Frame};
use lr_core::{Identity, JobId, JobState, Source, Timestamp, Zone};
use lr_proto::{CliReply, JobSummary, OrderSpec, ProtocolError, ReasonCode};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, Notify};

/// The `Submitted` answer the hub holds back until the broker has taken the order or refused it.
pub(crate) struct Intake {
    pub(crate) reply: mpsc::Sender<CliReply>,
    pub(crate) warnings: Vec<String>,
    pub(crate) until: Timestamp,
}

/// A CLI connection following a job; `hangup` closes the connection.
pub(crate) type Watcher = (ConnId, mpsc::Sender<CliReply>, Arc<Notify>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Selecting,
    Waiting,
    Sent,
    Accepted,
    Started,
}

impl Stage {
    pub(crate) fn accepted(self) -> bool {
        matches!(self, Stage::Accepted | Stage::Started)
    }
}

pub(crate) struct Track {
    pub(crate) order: ActiveOrder,
    pub(crate) spec: Option<OrderSpec>,
    pub(crate) stage: Stage,
    pub(crate) cancelled: bool,
    /// The brokers that refused the order at intake, each until when it is not offered the
    /// order again.
    pub(crate) excluded: BTreeMap<String, Timestamp>,
    pub(crate) last_rejection: Option<(ReasonCode, String)>,
    /// What each broker that refused the order said, in the order they refused.
    pub(crate) rejections: Vec<(String, String)>,
    pub(crate) gen: u64,
    pub(crate) watchers: Vec<Watcher>,
    pub(crate) log: Option<PathBuf>,
    pub(crate) wait_reason: Option<String>,
    pub(crate) runner: Option<String>,
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) finished_at: Option<Timestamp>,
    pub(crate) next_select: Option<Timestamp>,
    /// Until when the order is left alone by the check that moves waiting orders.
    pub(crate) moved_until: Option<Timestamp>,
    /// The broker that answered `NotWaiting` to the request to give the order back: it does not
    /// queue it any more, so the check that moves waiting orders does not ask it again.
    pub(crate) move_declined: Option<String>,
    /// How many times in a row the broker holding the order was asked to give it back and it
    /// stayed there.
    pub(crate) asked_back: u32,
    /// The tail of the output of the running step, to name what a failed step did not find.
    pub(crate) last_output: String,
    /// The seq gap the broker repeats for this order: what was expected, what came, how often.
    pub(crate) gap: Option<(u64, u64, u32)>,
    /// The answer of a `submit` that asked to hear the broker's verdict; `None` once sent.
    pub(crate) intake: Option<Intake>,
}

impl Track {
    /// The text of a final refusal: the reason of every broker that refused the order, each
    /// with the broker's name, then `more`. With one refusal and nothing more it is that
    /// broker's text as it came.
    pub(crate) fn rejection_detail(&self, more: String) -> String {
        if self.rejections.is_empty() {
            return if more.is_empty() {
                "all brokers refused".into()
            } else {
                more
            };
        }
        let alone = self.rejections.len() == 1 && more.is_empty();
        let mut parts: Vec<String> = self
            .rejections
            .iter()
            .map(|(broker, detail)| {
                if alone {
                    detail.clone()
                } else {
                    format!("broker {broker}: {detail}")
                }
            })
            .collect();
        if !more.is_empty() {
            parts.push(more);
        }
        parts.join("; ")
    }

    pub(crate) fn new(order: ActiveOrder, spec: Option<OrderSpec>, stage: Stage) -> Track {
        let log = order
            .handle_path
            .as_ref()
            .map(|h| PathBuf::from(h).with_extension("log"));
        Track {
            order,
            spec,
            stage,
            cancelled: false,
            excluded: BTreeMap::new(),
            last_rejection: None,
            rejections: Vec::new(),
            gen: 0,
            watchers: Vec::new(),
            log,
            wait_reason: None,
            runner: None,
            started_at: None,
            finished_at: None,
            next_select: None,
            moved_until: None,
            move_declined: None,
            asked_back: 0,
            last_output: String::new(),
            gap: None,
            intake: None,
        }
    }

    /// Forgets the exclusions that ended by `now`; what the brokers said stays in `rejections`.
    pub(crate) fn expire_exclusions(&mut self, now: Timestamp) {
        self.excluded.retain(|_, until| *until > now);
    }

    pub(crate) fn local_only(&self) -> bool {
        self.spec
            .as_ref()
            .is_some_and(|s| crate::select::local_only(&s.requirements))
    }

    pub(crate) fn tried_on_disk(&self) -> bool {
        self.spec
            .as_ref()
            .and_then(|s| s.disk_retry.as_ref())
            .is_some_and(|r| !r.tried.is_empty())
    }

    pub(crate) fn owned_by(&self, os_user: &str, label: &str) -> bool {
        self.order.os_user == os_user && self.order.label == label
    }

    pub(crate) fn owner(&self) -> Identity {
        match &self.spec {
            Some(s) => s.identity.clone(),
            None => Identity {
                label: self.order.label.clone(),
                note: None,
                os_user: self.order.os_user.clone(),
                host: String::new(),
                sender_pid: self.order.submitter_pid,
                sender_start: self.order.submitter_start,
                cwd: PathBuf::new(),
                worktree_root: None,
                repo_root: None,
                project: String::new(),
                source: Source::Session,
            },
        }
    }

    pub(crate) fn state(&self) -> JobState {
        match self.stage {
            Stage::Started => JobState::Running,
            _ => JobState::Queued,
        }
    }

    pub(crate) fn summary(&self, state: JobState) -> JobSummary {
        let spec = self.spec.as_ref();
        JobSummary {
            zone: None,
            priority: None,
            rule: None,
            job: self.order.job.clone(),
            client_label: String::new(),
            state,
            platform: spec.and_then(|s| s.requirements.platform.clone()),
            runner: self.runner.clone(),
            queued_at: spec.map(|s| s.enqueued_at).unwrap_or_default(),
            started_at: self.started_at,
            finished_at: self.finished_at,
            exit_code: None,
            reason: None,
            project: spec.map(|s| s.identity.project.clone()),
            label: Some(self.order.label.clone()),
            profile: spec.map(|s| s.profile.clone()),
            source: spec.map(|s| match s.identity.source {
                lr_core::Source::Session => lr_proto::WireSource::Session,
                lr_core::Source::Github(_) => lr_proto::WireSource::Github,
            }),
            note: spec.and_then(|s| s.identity.note.clone()),
            cwd: spec.map(|s| s.identity.cwd.display().to_string()),
            timeout_s: spec.map(|s| s.requirements.timeout_s),
            github_run_url: spec.and_then(|s| match &s.identity.source {
                lr_core::Source::Github(g) => Some(g.run_url.clone()),
                lr_core::Source::Session => None,
            }),
            peak_mem_mb: None,
            peak_disk_mb: None,
            cpu_held: None,
            labels: spec.map(|s| s.labels.clone()).unwrap_or_default(),
            cancelled_by: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Link {
    pub(crate) zone: Option<Zone>,
    pub(crate) out: Option<mpsc::Sender<Frame>>,
    pub(crate) kill: Option<Arc<Notify>>,
    pub(crate) sent: BTreeSet<(JobId, u64)>,
    pub(crate) resend_at: Option<Timestamp>,
    pub(crate) resume_at: Option<Timestamp>,
    pub(crate) flush_later: bool,
    pub(crate) refused: Option<ProtocolError>,
    pub(crate) since: Option<Timestamp>,
    pub(crate) version: Option<String>,
    /// Whether the broker said that it runs the orders of one directory one at a time.
    pub(crate) exclusive_dir: bool,
    /// Whether the broker said that it knows the programs of a profile variant.
    pub(crate) variant_programs: bool,
    /// Whether the broker said that it computes the formulas of an order for each runner.
    pub(crate) speed_formulas: bool,
}

impl Link {
    pub(crate) fn acked(&mut self, job: &JobId, seq: u64) -> u64 {
        let top = self
            .sent
            .iter()
            .filter(|(j, s)| j == job && *s <= seq)
            .map(|(_, s)| *s)
            .max()
            .unwrap_or(0);
        self.sent.retain(|(j, s)| j != job || *s > top);
        top
    }

    pub(crate) fn forget(&mut self, job: &JobId) {
        self.sent.retain(|(j, _)| j != job);
    }

    pub(crate) fn close(&mut self) {
        if let Some(k) = &self.kill {
            k.notify_one();
        }
    }
}

pub(crate) struct Finished {
    pub(crate) label: String,
    pub(crate) os_user: String,
    pub(crate) summary: JobSummary,
    pub(crate) reply: CliReply,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(sent: &[(&str, u64)]) -> Link {
        Link {
            sent: sent
                .iter()
                .map(|(j, s)| (JobId(j.to_string()), *s))
                .collect(),
            ..Link::default()
        }
    }

    #[test]
    fn ack_is_clamped_to_the_highest_seq_sent_and_trims_the_sent_set() {
        let mut l = link(&[("a", 1), ("a", 2), ("a", 3), ("b", 1)]);
        assert_eq!(l.acked(&JobId("a".into()), u64::MAX), 3);
        assert_eq!(l.sent, link(&[("b", 1)]).sent);
        let mut l = link(&[("a", 1), ("a", 2), ("a", 3)]);
        assert_eq!(l.acked(&JobId("a".into()), 2), 2);
        assert_eq!(l.sent, link(&[("a", 3)]).sent);
        assert_eq!(l.acked(&JobId("z".into()), 7), 0);
    }
}
