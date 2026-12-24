use super::{Engine, Job};
use lr_abstractions::{Applied, Level, OutboxKind, Transition};
use lr_core::{JobState, Zone};
use lr_proto::{BrokerToHub, QueueEvent, ReasonCode, RejectReason, Returned};

const NO_RUNNER_HINT: &str = "no runner on your installation, start it: up";

impl Engine {
    fn has_live_runner(&self, job: &Job) -> bool {
        if !job.entry.order.requirements.local_only() {
            return true;
        }
        let now = self.now();
        self.runners.iter().any(|(name, s)| {
            (s.serves(now) || s.holds_orders(now))
                && self.site.zone_between(
                    &job.entry.client.endpoint,
                    &job.entry.client.label,
                    &s.endpoint,
                    name,
                ) == Zone::Local
        })
    }

    pub(crate) async fn return_stranded(&mut self) {
        if self.restored {
            return;
        }
        let (gone, keep): (Vec<Job>, Vec<Job>) = std::mem::take(&mut self.queue)
            .into_iter()
            .partition(|j| !self.has_live_runner(j));
        self.queue = keep;
        for job in gone {
            let code = ReasonCode::Rejected(RejectReason::NoRunnerOnMachine);
            if let Some(job) = self.give_back(job, code, NO_RUNNER_HINT).await {
                self.queue.push(job);
            }
        }
    }

    pub(super) async fn give_back(
        &mut self,
        job: Job,
        code: ReasonCode,
        hint: &str,
    ) -> Option<Job> {
        let mut t = Transition::to(JobState::Cancelled, self.now());
        t.cancelled_by = Some("broker".into());
        t.cancel_reason = Some(format!("{code}: {hint}"));
        match self.store.transition(&job.key, t).await {
            Ok(Applied::Changed) => {}
            Ok(Applied::Ignored) => return None,
            Err(e) => {
                self.diag(
                    Level::Error,
                    "storage failed: could not return a same-machine order; it stays queued",
                    &[
                        ("client", &job.key.client),
                        ("job", &job.key.job.0),
                        ("error", &e.to_string()),
                    ],
                );
                return Some(job);
            }
        }
        self.waits.remove(&job.key);
        self.wait_codes.remove(&job.key);
        self.count_end(&job, JobState::Cancelled);
        let msg = BrokerToHub::Returned(Returned {
            job: job.key.job.clone(),
            seq: 0,
            code: code.clone(),
            detail: Some(hint.into()),
            runner: None,
        });
        self.notify_hub(&job.key.client, &job.key.job, OutboxKind::JobResult, &msg)
            .await;
        self.publish(
            Some(&job.key.client),
            QueueEvent::JobFinished {
                job: job.key.job.clone(),
                state: JobState::Cancelled,
                reason: Some(code),
            },
        );
        self.end_follows(&job.key);
        None
    }
}
