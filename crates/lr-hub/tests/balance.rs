mod common;

use common::broker::{FakeBroker, OnWithdraw, Script};
use common::*;
use lr_core::{JobId, JobState, Leftover, Zone};
use lr_hub::{parse_hub_policy, HubPolicy};
use lr_proto::{
    BrokerLoad, BrokerToHub, CancelRequest, CancelTarget, CliRead, CliReply, CliRequest,
    DryRunVerdict, HubToBroker, JobDetail, JobSummary, NotWaiting, ReadAnswer, ReadReply,
    ReadRequest, ReasonCode, SubmitRequest, WindowLoad,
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
    async fn start(scripts: Vec<Script>, metric: &str) -> Lan {
        let policy = staged(&format!(
            r#"[{{ by = "load", metric = "jobs" }}, {{ by = "load", metric = "{metric}" }}]"#
        ));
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
        Lan::start(scripts, "fill").await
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
async fn a_burst_fills_the_free_runners_whatever_the_stages() {
    for stages in [
        "[]",
        MOST_RUNNERS,
        r#"[{ by = "load", metric = "jobs" }]"#,
        r#"[{ by = "resources", prefer = "smallest", measure = "memory" }]"#,
    ] {
        let policy = staged(stages);
        let scripts = [2, 1, 1].map(|c| lan(Some(load(0, 0))).capacity(c));
        let lan = Lan::with_policy(scripts.into(), policy).await;
        lan.burst(4).await;
        assert_eq!(lan.placed(), [2, 1, 1], "{stages}");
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
    for (metric, placed) in [("fill", [1, 0]), ("busy", [1, 0]), ("runs", [0, 1])] {
        let lan = Lan::start(vec![figures(10, 5, 100), figures(20, 1, 200)], metric).await;
        lan.place().await;
        assert_eq!(lan.placed(), placed, "{metric}");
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
async fn the_load_is_asked_only_for_a_load_stage() {
    for (stages, window, more) in [
        (
            r#"[{ by = "load", metric = "jobs" }, { by = "load", metric = "fill", window = "6h" }]"#,
            Some(21_600),
            vec![],
        ),
        (
            r#"[{ by = "load", metric = "runs", window = "6h" }, { by = "load", metric = "busy", window = "1h" }, { by = "load", metric = "fill", window = "6h" }]"#,
            Some(21_600),
            vec![3600],
        ),
        (r#"[{ by = "load", metric = "jobs" }]"#, Some(60), vec![]),
        ("[]", None, vec![]),
    ] {
        let mut rig = Rig::new();
        rig.policy = staged(stages);
        rig.join("lan-a").await;
        let a = rig.broker("lan-a", Zone::Lan, lan(Some(load(0, 0))));
        rig.start();
        until(&a, "broker connected", || a.resumed()).await;
        rig.cli().await.submit(order()).await;
        until(&a, "order placed", || a.orders().len() == 1).await;
        let asked: Vec<(Option<u64>, Vec<u64>)> = a
            .received()
            .into_iter()
            .filter_map(|m| match m {
                HubToBroker::CapabilitiesQuery(q) => Some((q.load_window_s, q.more_windows_s)),
                _ => None,
            })
            .collect();
        assert_eq!(asked, [(window, more)], "{stages}");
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
stage = [{ by = "zone", order = ["local", "lan", "remote"] }, { by = "load", metric = "jobs" }, { by = "load", metric = "fill" }]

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
  stages: zone local > lan > remote; load jobs; load fill over 24h; then the configured order
  1. lan-b: zone lan; in work 0; fill 12%
  2. lan-a: zone lan; in work 1; fill 40%, history 3600s of 86400s";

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
    for (metric, figure) in [("busy", "busy 90s"), ("runs", "runs 7")] {
        let lan = Lan::start(vec![figures(0), lan(None)], metric).await;
        let job = lan.place().await;
        assert_eq!(
            explained(&lan, 0, &job).await,
            format!(
                "waits: no free runner\nrouting: default preference\n  stages: load jobs; load {metric} over 24h; then the configured order\n  1. lan-a: in work 0; {figure}\n  2. lan-b: no load report"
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
            cpu_held: None,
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
        cancel_text: None,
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

fn leaves(mem_mb: u64, cpu: u32, share_bp: u32) -> Script {
    let mut script = lan(None);
    script.leftover = Some(Leftover {
        mem_mb,
        cpu,
        share_bp,
    });
    script
}

async fn first_of(scripts: Vec<Script>, stages: &str) -> (usize, String) {
    let lan = Lan::with_policy(scripts, staged(stages)).await;
    let job = lan.place().await;
    let chosen = lan.placed().iter().position(|n| *n == 1).unwrap();
    (chosen, explained(&lan, chosen, &job).await)
}

#[tokio::test]
async fn the_broker_with_the_smallest_leftover_goes_first_and_an_unknown_one_last() {
    let scripts = || {
        vec![
            lan(None),
            leaves(30_000, 2, 9_000),
            leaves(2_000, 12, 5_000),
        ]
    };
    let by = |prefer: &str, measure: &str| {
        format!(r#"[{{ by = "resources", prefer = "{prefer}", measure = "{measure}" }}]"#)
    };
    for (prefer, measure, chosen) in [
        ("smallest", "memory", 2),
        ("largest", "memory", 1),
        ("smallest", "cpu", 1),
        ("largest", "cpu", 2),
        ("smallest", "fill", 2),
        ("largest", "fill", 1),
    ] {
        let (first, _) = first_of(scripts(), &by(prefer, measure)).await;
        assert_eq!(first, chosen, "{prefer} {measure}");
    }
    let (_, text) = first_of(scripts(), &by("smallest", "memory")).await;
    assert_eq!(
        text,
        "waits: no free runner
routing: default preference
  stages: resources smallest memory; then the configured order
  1. lan-c: 2000 MB left
  2. lan-b: 30000 MB left
  3. lan-a: no resources report"
    );
}

#[tokio::test]
async fn brokers_equal_within_a_step_go_to_the_next_stage() {
    let with_jobs = |mem_mb, running| {
        let mut script = leaves(mem_mb, 1, 100);
        script.load = Some(load(running, 0));
        script
    };
    let scripts = || vec![with_jobs(1_000, 3), with_jobs(3_000, 1)];
    let stages = |step: &str| {
        format!(
            r#"[{{ by = "resources", prefer = "smallest", measure = "memory"{step} }}, {{ by = "load", metric = "jobs" }}]"#
        )
    };
    assert_eq!(first_of(scripts(), &stages("")).await.0, 0);
    let (chosen, text) = first_of(scripts(), &stages(", step = 4096")).await;
    assert_eq!(chosen, 1);
    assert!(
        text.contains("stages: resources smallest memory, step 4096 MB; load jobs;"),
        "{text}"
    );
    assert!(text.contains("1. lan-b: 3000 MB left; in work 1"), "{text}");
}

#[tokio::test]
async fn each_load_stage_reads_the_load_of_its_own_window() {
    let runs = |day, hour| {
        let mut script = lan(Some(BrokerLoad {
            runs: day,
            ..load(0, 0)
        }));
        script.more_loads = vec![WindowLoad {
            window_s: 3600,
            load: BrokerLoad {
                runs: hour,
                ..load(0, 0)
            },
        }];
        script
    };
    let stages = r#"[{ by = "load", metric = "runs", step = 10 }, { by = "load", metric = "runs", window = "1h" }]"#;
    let (chosen, text) = first_of(vec![runs(3, 9), runs(8, 2)], stages).await;
    assert_eq!(chosen, 1);
    assert!(text.contains("1. lan-b: runs 8; runs 2"), "{text}");
}

#[tokio::test]
async fn a_zone_stage_that_is_not_the_first_only_breaks_ties() {
    for (far_runs, near_runs, chosen) in [(0, 5, 0), (5, 5, 1)] {
        let mut rig = Rig::new();
        rig.policy = staged(
            r#"[{ by = "load", metric = "runs" }, { by = "zone", order = ["local", "lan", "remote"] }]"#,
        );
        rig.join("far").await;
        rig.join("near").await;
        let script = |zone, runs| {
            let mut s = Script::linux(zone).start_now(true);
            s.load = Some(BrokerLoad { runs, ..load(0, 0) });
            s
        };
        let far = rig.broker("far", Zone::Remote, script(Zone::Remote, far_runs));
        let near = rig.broker("near", Zone::Lan, script(Zone::Lan, near_runs));
        rig.start();
        let all = [&far, &near];
        for b in all {
            until(b, "broker connected", || b.resumed()).await;
        }
        settle().await;
        rig.cli().await.submit(order()).await;
        let placed = || all.map(|b| b.orders().len());
        until_any(&all, "order placed", || placed().iter().sum::<usize>() == 1).await;
        assert_eq!(placed()[chosen], 1, "{far_runs} {near_runs}");
    }
}

#[tokio::test]
async fn zones_of_one_step_are_compared_by_the_next_stage() {
    let mut rig = Rig::new();
    rig.policy = staged(
        r#"[{ by = "zone", order = ["remote+lan", "local"] }, { by = "resources", prefer = "smallest", measure = "memory" }]"#,
    );
    rig.join("far").await;
    rig.join("near").await;
    let script = |zone, mem_mb| {
        let mut s = leaves(mem_mb, 1, 0);
        s.runners[0].zone = zone;
        s
    };
    let far = rig.broker("far", Zone::Remote, script(Zone::Remote, 9_000));
    let near = rig.broker("near", Zone::Lan, script(Zone::Lan, 1_000));
    rig.start();
    let all = [&far, &near];
    for b in all {
        until(b, "broker connected", || b.resumed()).await;
    }
    settle().await;
    rig.cli().await.submit(order()).await;
    until(&near, "order placed", || near.orders().len() == 1).await;
    assert!(far.orders().is_empty());
}

#[tokio::test]
async fn the_order_and_the_probe_carry_the_stages_for_the_runners() {
    let stages = r#"[{ by = "zone", order = ["remote", "lan", "local"] }, { by = "load", metric = "jobs" }, { by = "resources", prefer = "smallest", measure = "memory" }]"#;
    for (policy, sent) in [(staged(stages), 2), (HubPolicy::default(), 0)] {
        let lan = Lan::with_policy(vec![lan(None)], policy).await;
        lan.place().await;
        assert_eq!(lan.brokers[0].orders()[0].spec.runner_stages.len(), sent);
        let probes: Vec<usize> = lan.brokers[0]
            .received()
            .into_iter()
            .filter_map(|m| match m {
                HubToBroker::CapabilitiesQuery(q) => Some(q.probe?.runner_stages.len()),
                _ => None,
            })
            .collect();
        assert_eq!(probes, [sent]);
    }
}

#[tokio::test]
async fn zone_then_the_tightest_fit_then_the_least_busy() {
    let stages = r#"[{ by = "zone", order = ["remote", "lan", "local"] }, { by = "resources", prefer = "smallest", measure = "memory" }, { by = "load", metric = "busy" }]"#;
    let brokers = [
        ("near", Zone::Lan, 100, 0),
        ("roomy", Zone::Remote, 9_000, 0),
        ("tight-busy", Zone::Remote, 2_000, 50_000),
        ("tight-idle", Zone::Remote, 2_000, 1_000),
    ];
    let place = |free: [bool; 4]| async move {
        let mut rig = Rig::new();
        rig.policy = staged(stages);
        for (name, ..) in brokers {
            rig.join(name).await;
        }
        let mut all = Vec::new();
        for ((name, zone, mem_mb, busy_ms), free) in brokers.into_iter().zip(free) {
            let mut script = Script::linux(zone).start_now(free);
            script.leftover = Some(Leftover {
                mem_mb,
                cpu: 1,
                share_bp: 0,
            });
            script.load = Some(BrokerLoad {
                busy_ms,
                ..load(0, 0)
            });
            all.push(rig.broker(name, zone, script));
        }
        rig.start();
        for b in &all {
            until(b, "broker connected", || b.resumed()).await;
        }
        settle().await;
        rig.cli().await.submit(order()).await;
        let refs: Vec<&_> = all.iter().collect();
        let chosen = || all.iter().position(|b| b.orders().len() == 1);
        until_any(&refs, "order placed", || chosen().is_some()).await;
        brokers[chosen().unwrap()].0
    };
    assert_eq!(place([true; 4]).await, "tight-idle");
    assert_eq!(place([true, true, true, false]).await, "tight-busy");
    assert_eq!(place([true, true, false, false]).await, "roomy");
    assert_eq!(place([true, false, false, false]).await, "near");
}
