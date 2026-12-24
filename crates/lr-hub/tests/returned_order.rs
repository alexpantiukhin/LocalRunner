mod common;

use common::broker::{FakeBroker, Script};
use common::*;
use lr_core::{JobId, JobState, Zone};
use lr_proto::{
    BrokerToHub, CancelRequest, CancelTarget, CliReply, CliRequest, HubToBroker, ReasonCode,
    RejectReason, Returned, SubmitRequest,
};

const OFFLINE: ReasonCode = ReasonCode::Rejected(RejectReason::RunnerOffline);

fn resumes(broker: &FakeBroker, job: &JobId) -> Vec<u64> {
    broker
        .received()
        .iter()
        .filter_map(|m| match m {
            HubToBroker::Resume(r) => Some(r.last_seq(job)),
            _ => None,
        })
        .collect()
}

fn waiting(profile: &str, platform: Option<&str>) -> SubmitRequest {
    SubmitRequest {
        wait: true,
        ..submit(profile, platform)
    }
}

struct Placed {
    rig: Rig,
    holder: FakeBroker,
    other: FakeBroker,
    cli: Cli,
    job: JobId,
    given_back: Option<BrokerToHub>,
}

impl Placed {
    async fn start(profile: &str, platform: Option<&str>) -> Placed {
        let mut rig = Rig::new();
        rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
        rig.join("lan-a").await;
        rig.join("lan-b").await;
        let a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
        let b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
        let local = rig.local_broker(Script::local_runner());
        rig.start();
        for broker in [&a, &b, &local] {
            until(broker, "connected", || broker.resumed()).await;
        }
        settle().await;
        let (holder, other) = if platform.is_some() {
            (a, b)
        } else {
            (local, b)
        };
        let cli = rig.cli().await;
        let job = cli.submit(waiting(profile, platform)).await;
        until(&holder, "placed", || holder.orders().len() == 1).await;
        settle().await;
        Placed {
            rig,
            holder,
            other,
            cli,
            job,
            given_back: None,
        }
    }

    async fn give_back(&mut self, code: ReasonCode, runner: Option<&str>) {
        let returned = BrokerToHub::Returned(Returned {
            job: self.job.clone(),
            seq: self.holder.next_seq(&self.job),
            code,
            detail: Some("given back".into()),
            runner: runner.map(str::to_string),
        });
        self.holder.send(returned.clone()).await;
        self.given_back = Some(returned);
        settle().await;
    }

    async fn kept_until_the_hub_asks_again(&mut self) {
        assert!(!self.acked(), "the broker would drop the message");
        let stored = self.rig.active(&self.job).await.expect("still active");
        assert_eq!(stored.last_seq, 0);
        assert!(self.other.orders().is_empty());
        assert_eq!(resumes(&self.holder, &self.job), [0]);
        self.rig.step(5).await;
        until(&self.holder, "asked to send it again", || {
            resumes(&self.holder, &self.job) == [0, 0]
        })
        .await;
        let again = self.given_back.clone().expect("given back before");
        self.holder.send(again).await;
        until(&self.holder, "acknowledged", || self.acked()).await;
        settle().await;
    }

    fn acked(&self) -> bool {
        self.holder.acks().contains(&(self.job.clone(), 1))
    }

    async fn cancel(&self) {
        let cli = self.rig.cli().await;
        cli.send(CliRequest::Cancel(CancelRequest {
            actor: identity("agent"),
            target: CancelTarget::Job(self.job.clone()),
            force: false,
            reason: None,
        }))
        .await;
        assert!(matches!(cli.reply().await, CliReply::Cancelled { .. }));
        settle().await;
    }

    fn log(&self) -> String {
        let copy = self.rig.store.file(&log_path(&self.job));
        String::from_utf8(copy.unwrap_or_default()).unwrap()
    }
}

#[tokio::test]
async fn an_order_whose_new_placement_is_not_stored_is_placed_when_it_is_sent_again() {
    let mut p = Placed::start("remote", Some("linux")).await;
    p.rig.store.fail("rebroker", 1);
    p.give_back(OFFLINE, None).await;
    p.kept_until_the_hub_asks_again().await;
    assert_eq!(p.other.orders().len(), 1);
    let stored = p.rig.active(&p.job).await.expect("active");
    assert_eq!(stored.broker.as_deref(), Some("lan-b"));
}

#[tokio::test]
async fn an_order_moved_twice_by_a_failing_store_is_reported_moved_once() {
    let mut p = Placed::start("remote", Some("linux")).await;
    p.holder.set(|s| s.start_now = Some(false));
    p.other.set(|s| s.start_now = Some(true));
    p.rig.store.fail("rebroker", 1);
    p.give_back(ReasonCode::Moved, None).await;
    p.kept_until_the_hub_asks_again().await;
    assert_eq!(p.other.orders().len(), 1);
    assert_eq!(p.log().matches("=== moved: ").count(), 1, "{}", p.log());
}

#[tokio::test]
async fn the_end_of_a_cancelled_order_given_back_waits_for_the_store() {
    let mut p = Placed::start("remote", Some("linux")).await;
    p.cancel().await;
    p.rig.store.fail("finish", 1);
    p.give_back(OFFLINE, None).await;
    p.kept_until_the_hub_asks_again().await;
    assert!(p.rig.active(&p.job).await.is_none());
    match p.cli.reply().await {
        CliReply::Exit { state, .. } => assert_eq!(state, JobState::Cancelled),
        other => panic!("expected exit, got {other:?}"),
    }
    assert!(p.other.orders().is_empty());
}

#[tokio::test]
async fn the_refusal_of_a_local_order_given_back_waits_for_the_store() {
    let mut p = Placed::start("local-only", None).await;
    p.rig.store.fail("finish", 1);
    p.give_back(OFFLINE, None).await;
    p.kept_until_the_hub_asks_again().await;
    assert!(p.rig.active(&p.job).await.is_none());
    match p.cli.reply().await {
        CliReply::Rejected { code, .. } => assert_eq!(code, OFFLINE),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_disk_failure_that_can_be_neither_retried_nor_ended_is_handled_when_it_is_sent_again() {
    let mut p = Placed::start("remote", Some("linux")).await;
    p.rig.store.fail("set_spec", 1);
    p.rig.store.fail("finish", 1);
    p.give_back(ReasonCode::DiskInsufficient, Some("r1")).await;
    p.kept_until_the_hub_asks_again().await;
    assert_eq!(p.other.orders().len(), 1);
}

#[tokio::test]
async fn a_refused_order_whose_new_placement_is_not_stored_is_offered_again() {
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let refuses = common::broker::OnOrder::Reject(OFFLINE, "no".into());
    let a = rig.broker(
        "lan-a",
        Zone::Lan,
        Script::linux(Zone::Lan).on_order(refuses),
    );
    let b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    for broker in [&a, &b] {
        until(broker, "connected", || broker.resumed()).await;
    }
    settle().await;
    rig.store.fail("rebroker", 1);
    let cli = rig.cli().await;
    cli.submit(waiting("remote", Some("linux"))).await;
    until(&a, "offered", || a.orders().len() == 1).await;
    settle().await;
    assert!(b.orders().is_empty());
    rig.step(5).await;
    until(&b, "placed at the other broker", || b.orders().len() == 1).await;
    assert_eq!(a.orders().len(), 2);
}
