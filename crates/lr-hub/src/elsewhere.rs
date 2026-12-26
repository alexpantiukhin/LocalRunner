use crate::engine::{Engine, Event, MOVE_PAUSE_S};
use crate::track::Stage;
use lr_abstractions::Level;
use lr_core::{JobId, JobState};
use lr_proto::{BrokerToHub, HubToBroker, ReadCall, ReadReply, ReadRequest, ReasonCode};
use std::time::Duration;

/// What another broker records of an order that the broker holding it no longer queues.
pub(crate) struct Found {
    pub(crate) broker: String,
    pub(crate) state: JobState,
    pub(crate) exit_code: Option<i32>,
    pub(crate) reason: Option<ReasonCode>,
    pub(crate) cpu_held: Option<lr_core::CpuHeld>,
}

impl Engine {
    /// A broker answered `NotWaiting` to the withdraw of an order the hub still holds there as
    /// waiting: asks the other brokers whether one of them has a record of it.
    pub(crate) fn on_not_waiting(&mut self, from: &str, job: &JobId) {
        let now = self.now();
        let Some(track) = self.tracks.get_mut(job) else {
            return;
        };
        if track.stage != Stage::Accepted || track.cancelled {
            return;
        }
        track.moved_until = Some(now.plus_secs(MOVE_PAUSE_S));
        track.move_declined = Some(from.to_string());
        let gen = track.gen;
        let others: Vec<_> = self
            .links
            .iter()
            .filter(|(n, _)| n.as_str() != from)
            .filter_map(|(n, l)| l.out.clone().map(|o| (n.clone(), o)))
            .collect();
        let wait = Duration::from_secs(self.policy.brokers.query_timeout_s);
        let (s, tx, job, from) = (
            self.s.clone(),
            self.tx.clone(),
            job.clone(),
            from.to_string(),
        );
        tokio::spawn(async move {
            let mut found = None;
            for (name, out) in others {
                let req = s.next_req();
                let rx = s.pending.register(req, &name);
                let call = HubToBroker::Read(ReadCall {
                    req,
                    request: ReadRequest::HistoryShow {
                        job: job.clone(),
                        client: None,
                    },
                });
                let sent =
                    lr_abstractions::Frame::json(&call).is_ok_and(|f| out.try_send(f).is_ok());
                let answer = if sent {
                    tokio::select! {
                        biased;
                        a = rx => a.ok(),
                        _ = s.clock.sleep(wait) => None,
                    }
                } else {
                    None
                };
                s.pending.forget(req, &name);
                if let Some(BrokerToHub::ReadReply(a)) = answer {
                    if let ReadReply::Job(d) = a.reply {
                        if d.summary.reason == Some(ReasonCode::Moved) {
                            continue;
                        }
                        found = Some(Found {
                            broker: name,
                            state: d.summary.state,
                            exit_code: d.summary.exit_code,
                            reason: d.summary.reason,
                            cpu_held: d.summary.cpu_held,
                        });
                        break;
                    }
                }
            }
            let _ = tx
                .send(Event::OrderElsewhere {
                    job,
                    gen,
                    from,
                    found,
                })
                .await;
        });
    }

    /// The answer of the other brokers: the order ended or runs at one of them (the hub follows
    /// it there), or none of them knows it and it is closed as lost.
    pub(crate) async fn on_order_elsewhere(
        &mut self,
        job: &JobId,
        gen: u64,
        from: &str,
        found: Option<Found>,
    ) {
        let Some(track) = self.tracks.get_mut(job) else {
            return;
        };
        if track.gen != gen
            || track.stage != Stage::Accepted
            || track.cancelled
            || track.order.broker.as_deref() != Some(from)
        {
            return;
        }
        let Some(found) = found else {
            self.s.diag(
                Level::Warn,
                "a broker does not hold a waiting order and no other broker knows it, the order is closed as lost",
                &[("job", &job.0), ("from", from)],
            );
            self.log_copy(
                job,
                &format!("=== lost: {from} does not hold the order and no other broker has a record of it ===\n"),
            )
            .await;
            let reason = Some(ReasonCode::BrokerUnavailable);
            return self.final_result(job, JobState::Lost, None, reason).await;
        };
        let line = format!(
            "=== moved: {from} no longer holds the order, {} has it: {} ===\n",
            found.broker,
            format!("{:?}", found.state).to_lowercase()
        );
        self.log_copy(job, &line).await;
        if found.state.is_final() {
            self.s.ledger().hold(job.clone(), gen, found.broker.clone());
            return self
                .reported_result(
                    job,
                    found.state,
                    found.exit_code,
                    found.reason,
                    found.cpu_held,
                )
                .await;
        }
        if let Err(e) = self.s.store.set_broker(job, Some(&found.broker)).await {
            self.store_failed("storage failed: broker choice not recorded", job, &e);
            return;
        }
        if let Some(l) = self.links.get_mut(from) {
            l.forget(job);
        }
        if let Some(track) = self.tracks.get_mut(job) {
            self.s
                .ledger()
                .hold(job.clone(), track.gen, found.broker.clone());
            track.order.broker = Some(found.broker.clone());
            track.asked_back = 0;
            track.order.last_seq = 0;
        }
    }
}
