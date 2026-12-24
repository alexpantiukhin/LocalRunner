mod common;

use common::broker::{FakeBroker, OnWithdraw, Script};
use common::*;
use lr_core::{JobId, JobState, Zone};
use lr_hub::{parse_hub_policy, BalanceMetric, BrokerStrategy, HubPolicy};
use lr_proto::{
    BrokerLoad, BrokerToHub, CancelRequest, CancelTarget, CliRead, CliReply, CliRequest,
    DryRunVerdict, HubToBroker, JobDetail, JobSummary, NotWaiting, ReadAnswer, ReadReply,
    ReadRequest, ReasonCode, SubmitRequest,
};

fn load(running: u32, fill_bp: u32) -> BrokerLoad {
    BrokerLoad {
        running,
        own_running: Vec::new(),
        busy_ms: 0,
        runs: 0,
        fill_bp,
        covered_s: 86_400,
    }
}

fn lan(load: Option<BrokerLoad>) -> Script {
    let mut script = Script::linux(Zone::Lan).start_now(true);
    script.load = load;
    script
}

fn order() -> SubmitRequest {
    SubmitRequest {
        detach: true,
        ..submit("remote", Some("linux"))
    }
}

struct Lan {
    rig: Rig,
    hub: tokio::task::JoinHandle<()>,
    brokers: Vec<FakeBroker>,
}

impl Lan {
    async fn start(scripts: Vec<Script>, metric: BalanceMetric) -> Lan {
        let mut policy = HubPolicy::default();
        policy.brokers.strategy = BrokerStrategy::Balanced;
        policy.brokers.balance_metric = metric;
        Lan::with_policy(scripts, policy).await
    }

    async fn with_policy(scripts: Vec<Script>, policy: HubPolicy) -> Lan {
        let mut rig = Rig::new();
        rig.policy = policy;
        let mut brokers = Vec::new();
        for (script, name) in scripts.into_iter().zip(["lan-a", "lan-b", "lan-c"]) {
            rig.join(name).await;
            brokers.push(rig.broker(name, Zone::Lan, script));
        }
        let hub = rig.start();
        for b in &brokers {
            until(b, "broker connected", || b.resumed()).await;
        }
        settle().await;
        Lan { rig, hub, brokers }
    }

    async fn fill(scripts: Vec<Script>) -> Lan {
        Lan::start(scripts, BalanceMetric::Fill).await
    }

    fn placed(&self) -> Vec<usize> {
        self.brokers.iter().map(|b| b.orders().len()).collect()
    }

    async fn until_placed(&self, total: usize) {
        let all: Vec<&FakeBroker> = self.brokers.iter().collect();
        until_any(&all, "orders placed", || {
            self.placed().iter().sum::<usize>() == total
        })
        .await;
        settle().await;
    }

    async fn place(&self) -> JobId {
        let total = self.placed().iter().sum::<usize>() + 1;
        let job = self.rig.cli().await.submit(order()).await;
        self.until_placed(total).await;
        job
    }

    async fn burst(&self, count: usize) -> Vec<JobId> {
        let cli = self.rig.cli().await;
        for _ in 0..count {
            cli.send(CliRequest::Submit(order())).await;
        }
        let mut jobs = Vec::new();
        for _ in 0..count {
            match cli.reply().await {
                CliReply::Submitted { job, .. } => jobs.push(job),
                other => panic!("expected submitted, got {other:?}"),
            }
        }
        self.until_placed(count).await;
        jobs
    }
}

async fn until_acked(broker: &FakeBroker, job: &JobId, seq: u64) {
    until(broker, "message acknowledged", || {
        broker.acks().contains(&(job.clone(), seq))
    })
    .await;
    settle().await;
}

#[tokio::test]
async fn a_burst_is_spread_over_fitting_brokers() {
    let lan = Lan::fill(vec![
        lan(Some(load(0, 1000))),
        lan(Some(load(0, 2000))),
        lan(Some(load(0, 3000))),
    ])
    .await;
    let jobs = lan.burst(6).await;
    assert_eq!(lan.placed(), [2, 2, 2]);
    assert_eq!(lan.brokers[0].orders()[0].job, jobs[0]);
}

#[tokio::test]
async fn a_broker_filled_by_an_earlier_order_of_a_burst_is_not_treated_as_free() {
    let lan = Lan::fill(vec![
        lan(Some(load(0, 3000))).capacity(1),
        lan(Some(load(1, 1000))).start_now(false),
        lan(Some(load(1, 2000))).start_now(false),
    ])
    .await;
    lan.burst(4).await;
    assert_eq!(lan.placed(), [2, 1, 1]);
}

#[tokio::test]
async fn a_burst_fills_the_free_runners_whatever_the_strategy() {
    for strategy in [
        BrokerStrategy::First,
        BrokerStrategy::LeastLoaded,
        BrokerStrategy::Balanced,
    ] {
        let mut policy = HubPolicy::default();
        policy.brokers.strategy = strategy;
        let scripts = [2, 1, 1].map(|c| lan(Some(load(0, 0))).capacity(c));
        let lan = Lan::with_policy(scripts.into(), policy).await;
        lan.burst(4).await;
        assert_eq!(lan.placed(), [2, 1, 1], "{strategy:?}");
    }
}

#[tokio::test]
async fn a_burst_over_busy_brokers_is_spread_too() {
    let busy = |fill| lan(Some(load(1, fill))).start_now(false);
    let lan = Lan::fill(vec![busy(1000), busy(2000), busy(3000)]).await;
    lan.burst(6).await;
    assert_eq!(lan.placed(), [2, 2, 2]);
}

#[tokio::test]
async fn fewer_jobs_in_work_beats_a_lower_metric() {
    let lan = Lan::fill(vec![lan(Some(load(1, 0))), lan(Some(load(0, 9000)))]).await;
    lan.place().await;
    assert_eq!(lan.placed(), [0, 1]);
}

#[tokio::test]
async fn the_metric_setting_chooses_the_figure() {
    let figures = |busy_ms, runs, fill_bp| {
        lan(Some(BrokerLoad {
            busy_ms,
            runs,
            ..load(0, fill_bp)
        }))
    };
    for (metric, placed) in [
        (BalanceMetric::Fill, [1, 0]),
        (BalanceMetric::Busy, [1, 0]),
        (BalanceMetric::Runs, [0, 1]),
    ] {
        let lan = Lan::start(vec![figures(10, 5, 100), figures(20, 1, 200)], metric).await;
        lan.place().await;
        assert_eq!(lan.placed(), placed, "{metric:?}");
    }
}

#[tokio::test]
async fn a_broker_without_a_load_report_ranks_last() {
    let lan = Lan::fill(vec![lan(None), lan(Some(load(3, 9000)))]).await;
    lan.place().await;
    assert_eq!(lan.placed(), [0, 1]);
}

#[tokio::test]
async fn a_busy_broker_that_can_start_is_preferred_over_an_idle_one_that_cannot() {
    let lan = Lan::fill(vec![
        lan(Some(load(0, 0))).start_now(false),
        lan(Some(load(2, 9000))),
    ])
    .await;
    lan.place().await;
    assert_eq!(lan.placed(), [0, 1]);
}

#[tokio::test]
async fn a_started_job_is_not_counted_twice() {
    let lan = Lan::fill(vec![lan(Some(load(0, 1000))), lan(Some(load(1, 2000)))]).await;
    let job = lan.place().await;
    assert_eq!(lan.placed(), [1, 0]);
    lan.brokers[0].started(&job).await;
    until_acked(&lan.brokers[0], &job, 1).await;
    lan.brokers[0].set(|s| {
        s.load = Some(BrokerLoad {
            own_running: vec![job.clone()],
            ..load(1, 1000)
        })
    });
    lan.place().await;
    assert_eq!(lan.placed(), [2, 0]);
}

#[tokio::test]
async fn a_started_job_missing_from_an_older_load_report_still_counts() {
    let lan = Lan::fill(vec![lan(Some(load(0, 1000))), lan(Some(load(0, 2000)))]).await;
    let job = lan.place().await;
    lan.brokers[0].started(&job).await;
    until_acked(&lan.brokers[0], &job, 1).await;
    lan.place().await;
    assert_eq!(lan.placed(), [1, 1]);
}

#[tokio::test]
async fn a_finished_job_no_longer_counts() {
    let lan = Lan::fill(vec![lan(Some(load(0, 1000))), lan(Some(load(0, 2000)))]).await;
    let job = lan.place().await;
    lan.brokers[0].result(&job, JobState::Passed, Some(0)).await;
    until_acked(&lan.brokers[0], &job, 1).await;
    lan.place().await;
    assert_eq!(lan.placed(), [2, 0]);
}

#[tokio::test]
async fn a_choice_made_after_a_cancel_does_not_count() {
    let lan = Lan::fill(vec![lan(Some(load(0, 1000))), lan(Some(load(0, 2000)))]).await;
    let silent = &lan.brokers[1];
    silent.set(|s| s.answer_queries = false);
    let cli = lan.rig.cli().await;
    let job = cli.submit(order()).await;
    until(silent, "asked", || silent.queries() == 1).await;
    settle().await;
    cli.send(CliRequest::Cancel(CancelRequest {
        target: CancelTarget::Job(job.clone()),
        actor: identity("agent"),
        force: false,
        reason: None,
    }))
    .await;
    assert_eq!(cli.reply().await, CliReply::Cancelled { jobs: vec![job] });
    lan.rig.step(4).await;
    silent.set(|s| s.answer_queries = true);
    lan.place().await;
    assert_eq!(lan.placed(), [1, 0]);
}

#[tokio::test]
async fn an_order_placed_before_a_hub_restart_still_counts() {
    let mut lan = Lan::fill(vec![lan(Some(load(0, 1000))), lan(Some(load(0, 2000)))]).await;
    lan.place().await;
    assert_eq!(lan.placed(), [1, 0]);
    lan.hub = lan.rig.restart(lan.hub).await;
    for b in &lan.brokers {
        until(b, "broker connected again", || b.hellos() == 2).await;
    }
    settle().await;
    lan.place().await;
    assert_eq!(lan.placed(), [1, 1]);
}

#[tokio::test]
async fn an_order_found_at_another_broker_counts_there() {
    let lan = Lan::fill(vec![lan(Some(load(0, 1000))), lan(Some(load(0, 2000)))]).await;
    let job = lan.place().await;
    assert_eq!(lan.placed(), [1, 0]);
    lan.brokers[0]
        .send(BrokerToHub::NotWaiting(NotWaiting {
            job: job.clone(),
            state: None,
        }))
        .await;
    let other = &lan.brokers[1];
    let looked_up = || {
        other.received().into_iter().find_map(|m| match m {
            HubToBroker::Read(c) => match c.request {
                ReadRequest::HistoryShow { .. } => Some(c.req),
                _ => None,
            },
            _ => None,
        })
    };
    until(other, "asked for the record", || looked_up().is_some()).await;
    other
        .send(BrokerToHub::ReadReply(ReadAnswer {
            req: looked_up().unwrap(),
            reply: ReadReply::Job(Box::new(elsewhere(&job, JobState::Running))),
        }))
        .await;
    settle().await;
    let active = lan.rig.active(&job).await.expect("the order is not over");
    assert_eq!(active.broker.as_deref(), Some("lan-b"));
    lan.place().await;
    assert_eq!(lan.placed(), [2, 0]);
}

#[tokio::test]
async fn a_choice_that_is_not_stored_does_not_count() {
    let lan = Lan::fill(vec![lan(Some(load(0, 1000))), lan(Some(load(0, 2000)))]).await;
    lan.rig.store.fail("set_broker", 1);
    lan.rig.cli().await.submit(order()).await;
    settle().await;
    assert_eq!(lan.placed(), [0, 0]);
    assert!(lan.rig.log_text().contains("broker choice not recorded"));
    lan.place().await;
    assert_eq!(lan.placed(), [1, 0]);
}

#[tokio::test]
async fn brokers_whose_runners_are_offline_are_balanced_too() {
    let offline = |load| {
        let mut script = lan(Some(load)).start_now(false);
        script.runners[0].online = false;
        script
    };
    let lan = Lan::fill(vec![offline(load(2, 0)), offline(load(0, 9000))]).await;
    lan.place().await;
    assert_eq!(lan.placed(), [0, 1]);
    lan.place().await;
    lan.place().await;
    assert_eq!(lan.placed(), [1, 2]);
}

#[tokio::test]
async fn a_dry_run_claims_nothing() {
    let lan = Lan::fill(vec![lan(Some(load(0, 1000))), lan(Some(load(0, 2000)))]).await;
    let cli = lan.rig.cli().await;
    cli.send(CliRequest::Submit(SubmitRequest {
        dry_run: true,
        ..order()
    }))
    .await;
    match cli.reply().await {
        CliReply::DryRun { verdict, .. } => assert_eq!(
            verdict,
            DryRunVerdict::Accepted {
                broker: "lan-a".into()
            }
        ),
        other => panic!("expected a dry run, got {other:?}"),
    }
    lan.place().await;
    assert_eq!(lan.placed(), [1, 0]);
}

#[tokio::test]
async fn the_load_is_asked_only_for_a_balanced_choice() {
    for (strategy, window) in [
        (BrokerStrategy::Balanced, Some(21_600)),
        (BrokerStrategy::First, None),
    ] {
        let mut rig = Rig::new();
        rig.policy.brokers.strategy = strategy;
        rig.policy.brokers.balance_window_s = 21_600;
        rig.join("lan-a").await;
        let a = rig.broker("lan-a", Zone::Lan, lan(Some(load(0, 0))));
        rig.start();
        until(&a, "broker connected", || a.resumed()).await;
        rig.cli().await.submit(order()).await;
        until(&a, "order placed", || a.orders().len() == 1).await;
        let asked: Vec<Option<u64>> = a
            .received()
            .into_iter()
            .filter_map(|m| match m {
                HubToBroker::CapabilitiesQuery(q) => Some(q.load_window_s),
                _ => None,
            })
            .collect();
        assert_eq!(asked, [window], "{strategy:?}");
    }
}

struct Explaining {
    cli: Cli,
    req: u64,
}

async fn ask_explain(lan: &Lan, broker: usize, job: &JobId) -> Explaining {
    let name = ["lan-a", "lan-b", "lan-c"][broker];
    let cli = lan.rig.cli().await;
    cli.send(CliRequest::Read(CliRead {
        broker: Some(name.into()),
        request: ReadRequest::Explain {
            job: job.clone(),
            client: None,
        },
    }))
    .await;
    let fake = &lan.brokers[broker];
    let asked = || {
        fake.received().into_iter().find_map(|m| match m {
            HubToBroker::Read(c) => match c.request {
                ReadRequest::Explain { job: of, .. } if of == *job => Some(c.req),
                _ => None,
            },
            _ => None,
        })
    };
    until(fake, "the explain reaches the broker", || asked().is_some()).await;
    let req = asked().unwrap();
    Explaining { cli, req }
}

async fn answer_explain(lan: &Lan, broker: usize, job: &JobId, asked: Explaining) -> String {
    let Explaining { cli, req } = asked;
    lan.brokers[broker]
        .send(BrokerToHub::ReadReply(ReadAnswer {
            req,
            reply: ReadReply::Explain {
                job: job.clone(),
                text: "waits: no free runner".into(),
                detail: None,
                fits: None,
                wait: Some(Box::new(lr_proto::WaitParts {
                    reason: "no free runner".into(),
                    ..Default::default()
                })),
            },
        }))
        .await;
    match cli.reply().await {
        CliReply::Read {
            reply: ReadReply::Explain { text, wait, .. },
            ..
        } => {
            assert_eq!(
                wait.and_then(|w| w.routing),
                text.split_once('\n')
                    .map(|(_, routing)| routing.to_string())
            );
            text
        }
        other => panic!("expected an explain, got {other:?}"),
    }
}

async fn explained(lan: &Lan, broker: usize, job: &JobId) -> String {
    let asked = ask_explain(lan, broker, job).await;
    answer_explain(lan, broker, job, asked).await
}

fn heavy_rule() -> HubPolicy {
    parse_hub_policy(
        r#"
[brokers]
strategy = "balanced"

[[brokers.rule]]
name = "heavy"
when = { submitter_label = "agent" }
order = ["lan-a"]
"#,
    )
    .unwrap()
}

fn short_history() -> Vec<Script> {
    vec![
        lan(Some(BrokerLoad {
            covered_s: 3600,
            ..load(1, 4000)
        })),
        lan(Some(load(0, 1200))),
    ]
}

const HEAVY_BLOCK: &str = "waits: no free runner
routing: rule `heavy`
  1. lan-b: in work 0, fill 12%
  2. lan-a: in work 1, fill 40%, history 3600s of 86400s";

#[tokio::test]
async fn explain_shows_the_rule_and_the_candidates_load() {
    let lan = Lan::with_policy(short_history(), heavy_rule()).await;
    let job = lan.place().await;
    assert_eq!(lan.placed(), [0, 1]);
    assert_eq!(explained(&lan, 1, &job).await, HEAVY_BLOCK);
}

#[tokio::test]
async fn explain_of_a_finished_job_keeps_the_routing() {
    let lan = Lan::with_policy(short_history(), heavy_rule()).await;
    let job = lan.place().await;
    lan.brokers[1].result(&job, JobState::Passed, Some(0)).await;
    until_acked(&lan.brokers[1], &job, 1).await;
    assert_eq!(explained(&lan, 1, &job).await, HEAVY_BLOCK);
}

#[tokio::test]
async fn explain_of_a_job_the_hub_did_not_place_is_unchanged() {
    let lan = Lan::with_policy(short_history(), heavy_rule()).await;
    let other = JobId("j999-9".into());
    assert_eq!(explained(&lan, 1, &other).await, "waits: no free runner");
}

#[tokio::test]
async fn explain_by_a_broker_that_does_not_hold_the_job_is_unchanged() {
    let lan = Lan::with_policy(short_history(), heavy_rule()).await;
    let job = lan.place().await;
    assert_eq!(explained(&lan, 0, &job).await, "waits: no free runner");
}

#[tokio::test]
async fn explain_names_the_default_preference_and_the_compared_figure() {
    let figures = |running| {
        lan(Some(BrokerLoad {
            busy_ms: 90_500,
            runs: 7,
            ..load(running, 0)
        }))
    };
    for (metric, figure) in [
        (BalanceMetric::Busy, "busy 90s"),
        (BalanceMetric::Runs, "runs 7"),
    ] {
        let lan = Lan::start(vec![figures(0), lan(None)], metric).await;
        let job = lan.place().await;
        assert_eq!(
            explained(&lan, 0, &job).await,
            format!(
                "waits: no free runner\nrouting: default preference\n  1. lan-a: in work 0, {figure}\n  2. lan-b: no load report"
            )
        );
    }
}

#[tokio::test]
async fn a_reply_that_arrives_after_the_order_moved_has_no_routing() {
    let lan = Lan::with_policy(short_history(), heavy_rule()).await;
    let job = lan.place().await;
    assert_eq!(lan.placed(), [0, 1]);
    let asked = ask_explain(&lan, 1, &job).await;
    lan.brokers[1].set(|s| s.start_now = Some(false));
    lan.brokers[1].returned(&job, ReasonCode::Moved).await;
    lan.until_placed(2).await;
    assert_eq!(lan.placed(), [1, 1]);
    assert_eq!(
        answer_explain(&lan, 1, &job, asked).await,
        "waits: no free runner"
    );
}

#[tokio::test]
async fn a_job_that_ended_at_another_broker_has_no_routing_from_the_old_one() {
    let mut policy = heavy_rule();
    policy.brokers.query_timeout_s = 600;
    let lan = Lan::with_policy(short_history(), policy).await;
    let job = lan.place().await;
    assert_eq!(lan.placed(), [0, 1]);
    let asked = ask_explain(&lan, 1, &job).await;
    lan.brokers[1].set(|s| {
        s.start_now = Some(false);
        s.on_withdraw = OnWithdraw::NotWaiting;
    });
    lan.rig.leap(16).await;
    let other = &lan.brokers[0];
    let looked_up = || {
        other.received().into_iter().find_map(|m| match m {
            HubToBroker::Read(c) => match c.request {
                ReadRequest::HistoryShow { job: of, .. } if of == job => Some(c.req),
                _ => None,
            },
            _ => None,
        })
    };
    until(other, "the other broker is asked for the record", || {
        looked_up().is_some()
    })
    .await;
    other
        .send(BrokerToHub::ReadReply(ReadAnswer {
            req: looked_up().unwrap(),
            reply: ReadReply::Job(Box::new(elsewhere(&job, JobState::Passed))),
        }))
        .await;
    settle().await;
    assert_eq!(
        answer_explain(&lan, 1, &job, asked).await,
        "waits: no free runner"
    );
}

fn elsewhere(job: &JobId, state: JobState) -> JobDetail {
    JobDetail {
        summary: JobSummary {
            zone: None,
            priority: None,
            rule: None,
            job: job.clone(),
            client_label: "bob".into(),
            state,
            platform: None,
            runner: None,
            queued_at: Default::default(),
            started_at: None,
            finished_at: None,
            exit_code: None,
            reason: None,
            project: None,
            label: None,
            profile: None,
            source: None,
            note: None,
            cwd: None,
            timeout_s: None,
            github_run_url: None,
            peak_mem_mb: None,
            peak_disk_mb: None,
            labels: Vec::new(),
            cancelled_by: None,
        },
        note: None,
        cwd: None,
        os_user: None,
        source: None,
        github_run_url: None,
        steps: Vec::new(),
        secrets: Vec::new(),
        cancelled_by: None,
        wait_reason: None,
        needs: None,
        runner_os: None,
    }
}

#[tokio::test]
async fn a_reply_that_arrives_while_the_order_is_given_back_has_no_routing() {
    let lan = Lan::with_policy(short_history(), heavy_rule()).await;
    let job = lan.place().await;
    assert_eq!(lan.placed(), [0, 1]);
    let asked = ask_explain(&lan, 1, &job).await;
    let (entered, release) = lan.rig.store.hold("rebroker");
    lan.brokers[1].set(|s| s.start_now = Some(false));
    lan.brokers[1].returned(&job, ReasonCode::Moved).await;
    entered.await.unwrap();
    assert_eq!(
        answer_explain(&lan, 1, &job, asked).await,
        "waits: no free runner"
    );
    release.send(()).unwrap();
    lan.until_placed(2).await;
    assert_eq!(lan.placed(), [1, 1]);
}
