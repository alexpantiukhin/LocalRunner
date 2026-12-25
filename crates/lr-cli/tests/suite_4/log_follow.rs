use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::log_cmd::{find_log, LogQuery, NEXT_RUN_WITHIN};
use lr_cli::ipc_client::IpcClient;
use lr_core::{Endpoint, JobId, JobState, Timestamp, Zone};
use lr_obs::Redactor;
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, HubOrder, IpcChannel, IpcOpenReply, JobDetail,
    JobSummary, ReadReply, ReadRequest, ReasonCode, PROTOCOL_VERSION,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const NAMES: [&str; 2] = ["old", "new"];
const LABEL: &str = "agent-1";
const HANG: Duration = Duration::from_secs(20);

#[derive(Clone, Copy)]
struct Run {
    state: JobState,
    moved: bool,
    queued: u64,
    log: &'static str,
}

#[derive(Clone, Copy)]
struct Phase {
    runs: [Option<Run>; 2],
    held: bool,
    known: bool,
    truncated: bool,
}

fn run(state: JobState, log: &'static str) -> Option<Run> {
    Some(Run {
        state,
        moved: false,
        queued: 1,
        log,
    })
}

fn second_run(state: JobState, log: &'static str) -> Option<Run> {
    run(state, log).map(|r| Run { queued: 9, ..r })
}

fn moved(state: JobState, log: &'static str) -> Option<Run> {
    Some(Run {
        state,
        moved: true,
        queued: 1,
        log,
    })
}

fn held(runs: [Option<Run>; 2]) -> Phase {
    Phase {
        runs,
        held: true,
        known: true,
        truncated: false,
    }
}

fn over(runs: [Option<Run>; 2]) -> Phase {
    Phase {
        runs,
        held: false,
        known: true,
        truncated: false,
    }
}

fn foreign(runs: [Option<Run>; 2]) -> Phase {
    Phase {
        known: false,
        ..over(runs)
    }
}

fn summary(state: JobState, reason: Option<ReasonCode>) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        job: JobId("j1".into()),
        client_label: "dev".into(),
        state,
        platform: None,
        runner: Some("r1".into()),
        queued_at: Timestamp(1),
        started_at: Some(Timestamp(2)),
        finished_at: None,
        exit_code: None,
        reason,
        project: None,
        label: Some(LABEL.into()),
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
    }
}

fn detail(run: Run) -> JobDetail {
    JobDetail {
        runner_os: None,
        summary: JobSummary {
            queued_at: Timestamp(run.queued),
            ..summary(run.state, run.moved.then_some(ReasonCode::Moved))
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
    }
}

struct Script {
    phases: Vec<Phase>,
    at: usize,
    asked: Vec<(String, Option<u64>)>,
}

impl Script {
    fn now(&self) -> Phase {
        self.phases[self.at]
    }

    fn advance(&mut self) {
        self.at = (self.at + 1).min(self.phases.len() - 1);
    }

    fn run_at(&self, broker: &Option<String>) -> Option<Run> {
        let index = NAMES
            .iter()
            .position(|n| Some(*n) == broker.as_deref())
            .expect("a known broker");
        self.now().runs[index]
    }

    fn answer(&mut self, req: CliRequest) -> CliReply {
        match req {
            CliRequest::Brokers => CliReply::Brokers {
                brokers: NAMES
                    .iter()
                    .map(|n| BrokerStatus {
                        name: n.to_string(),
                        zone: Some(Zone::Lan),
                        available: true,
                        outbox: 0,
                        since: None,
                        version: None,
                    })
                    .collect(),
            },
            CliRequest::Orders => {
                let orders = self.now().held.then(|| HubOrder {
                    broker: None,
                    outbox: true,
                    summary: summary(JobState::Queued, None),
                    log: None,
                });
                let truncated = self.now().truncated;
                self.advance();
                CliReply::Orders {
                    orders: orders.into_iter().collect(),
                    truncated,
                }
            }
            CliRequest::Jobs { label, active } => {
                let now = self.now();
                let listed = match active {
                    true => now.held.then_some(JobState::Queued),
                    false => now.known.then_some(JobState::Cancelled),
                };
                if active {
                    self.advance();
                }
                CliReply::Jobs {
                    jobs: listed
                        .filter(|_| label == LABEL)
                        .map(|state| summary(state, None))
                        .into_iter()
                        .collect(),
                }
            }
            CliRequest::Read(CliRead { broker, request }) => {
                let name = broker.clone().expect("one broker is asked");
                let Some(run) = self.run_at(&broker) else {
                    return CliReply::Read {
                        broker: name,
                        reply: ReadReply::NotFound {
                            what: "job j1".into(),
                        },
                    };
                };
                match request {
                    ReadRequest::HistoryShow { .. } => CliReply::Read {
                        broker: name,
                        reply: ReadReply::Job(Box::new(detail(run))),
                    },
                    ReadRequest::Log { tail, .. } => {
                        self.asked.push((name.clone(), tail));
                        self.advance();
                        CliReply::LogChunk {
                            broker: name,
                            text: run.log.into(),
                            end: true,
                        }
                    }
                    other => panic!("log asked {other:?}"),
                }
            }
            other => panic!("log asked {other:?}"),
        }
    }
}

async fn hub(script: Arc<Mutex<Script>>) -> IpcClient {
    let peer = || Peer {
        endpoint: Endpoint::Ipc {
            os_user: "alex".into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer(), peer());
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let reply = script.lock().unwrap().answer(req);
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel")
}

struct Followed {
    broker: String,
    moved: bool,
    waited: Duration,
    text: String,
    asked: Vec<(String, Option<u64>)>,
}

async fn followed(phases: Vec<Phase>) -> Followed {
    read(phases, true).await
}

async fn read(phases: Vec<Phase>, follow: bool) -> Followed {
    let script = Arc::new(Mutex::new(Script {
        phases,
        at: 0,
        asked: Vec::new(),
    }));
    let client = hub(script.clone()).await;
    let query = LogQuery {
        job: JobId("j1".into()),
        step: None,
        tail: Some(5),
        follow,
    };
    let redactor = Arc::new(Redactor::new(&[]));
    let mut text = String::new();
    let mut out = |t: &str| text.push_str(t);
    let reading = find_log(&client, None, &query, &redactor, &mut out);
    let start = tokio::time::Instant::now();
    let found = tokio::time::timeout(HANG + NEXT_RUN_WITHIN, reading)
        .await
        .expect("the read never ends")
        .expect("the log is read");
    let asked = script.lock().unwrap().asked.clone();
    Followed {
        broker: found.broker,
        moved: found.moved,
        waited: start.elapsed(),
        text,
        asked,
    }
}

async fn follows_the_new_owner(state: JobState) {
    let f = followed(vec![held([
        moved(state, "old\n"),
        run(JobState::Passed, "new\n"),
    ])])
    .await;
    assert_eq!((f.broker.as_str(), f.text.as_str()), ("new", "new\n"));
}

#[tokio::test(start_paused = true)]
async fn a_follow_skips_a_failed_run_that_was_given_back() {
    follows_the_new_owner(JobState::Failed).await;
}

#[tokio::test(start_paused = true)]
async fn a_follow_skips_a_cancelled_run_that_was_given_back() {
    follows_the_new_owner(JobState::Cancelled).await;
}

#[tokio::test(start_paused = true)]
async fn a_follow_goes_on_at_the_broker_that_takes_the_order_over() {
    let given_back = moved(JobState::Failed, "first\n");
    let f = followed(vec![
        held([run(JobState::Running, "first\n"), None]),
        held([given_back, None]),
        held([given_back, None]),
        held([given_back, run(JobState::Passed, "second\n")]),
    ])
    .await;
    assert_eq!(
        (f.broker.as_str(), f.text.as_str()),
        ("new", "first\nsecond\n")
    );
    let asked = [("old".to_string(), Some(5)), ("new".to_string(), None)];
    assert_eq!(f.asked, asked, "nothing of the next run is cut");
}

#[tokio::test(start_paused = true)]
async fn a_follow_goes_on_when_the_same_broker_takes_the_order_again() {
    let f = followed(vec![
        held([run(JobState::Running, "first\n"), None]),
        held([moved(JobState::Failed, "first\n"), None]),
        held([run(JobState::Passed, "second\n"), None]),
    ])
    .await;
    assert_eq!(
        (f.broker.as_str(), f.text.as_str()),
        ("old", "first\nsecond\n")
    );
}

#[tokio::test(start_paused = true)]
async fn a_follow_ends_when_the_hub_no_longer_holds_the_moved_order() {
    let given_back = moved(JobState::Failed, "first\n");
    let f = followed(vec![
        held([run(JobState::Running, "first\n"), None]),
        over([given_back, None]),
    ])
    .await;
    assert_eq!((f.broker.as_str(), f.text.as_str()), ("old", "first\n"));
    assert_eq!((f.moved, f.waited), (false, Duration::ZERO));
}

#[tokio::test(start_paused = true)]
async fn a_follow_of_an_order_of_another_client_goes_on_at_its_next_run() {
    let given_back = moved(JobState::Failed, "first\n");
    let f = followed(vec![
        foreign([run(JobState::Running, "first\n"), None]),
        foreign([given_back, None]),
        foreign([given_back, None]),
        foreign([given_back, run(JobState::Passed, "second\n")]),
    ])
    .await;
    assert_eq!(
        (f.broker.as_str(), f.text.as_str(), f.moved),
        ("new", "first\nsecond\n", false)
    );
    assert!(f.waited < NEXT_RUN_WITHIN, "{:?}", f.waited);
}

#[tokio::test(start_paused = true)]
async fn a_follow_of_an_order_of_another_client_waits_for_the_next_run_of_a_moved_one() {
    let given_back = moved(JobState::Failed, "first\n");
    let f = followed(vec![
        foreign([given_back, None]),
        foreign([given_back, None]),
        foreign([given_back, run(JobState::Passed, "second\n")]),
    ])
    .await;
    assert_eq!(
        (f.broker.as_str(), f.text.as_str(), f.moved),
        ("new", "second\n", false)
    );
}

#[tokio::test(start_paused = true)]
async fn a_follow_of_an_order_of_another_client_stops_waiting_and_says_it_moved() {
    let given_back = moved(JobState::Failed, "first\n");
    for first in [run(JobState::Running, "first\n"), given_back] {
        let f = followed(vec![foreign([first, None]), foreign([given_back, None])]).await;
        assert_eq!(
            (f.broker.as_str(), f.text.as_str(), f.moved),
            ("old", "first\n", true)
        );
        assert_eq!(f.waited, NEXT_RUN_WITHIN);
    }
}

#[tokio::test(start_paused = true)]
async fn a_follow_ends_when_the_order_ended_and_the_list_of_orders_is_truncated() {
    let given_back = moved(JobState::Failed, "first\n");
    let gone = Phase {
        truncated: true,
        ..over([given_back, None])
    };
    let f = followed(vec![held([run(JobState::Running, "first\n"), None]), gone]).await;
    assert_eq!((f.broker.as_str(), f.text.as_str()), ("old", "first\n"));
}

#[tokio::test(start_paused = true)]
async fn a_follow_shows_a_second_run_that_is_over_before_it_is_noticed() {
    let f = followed(vec![
        held([run(JobState::Running, "first\n"), None]),
        over([second_run(JobState::Passed, "second\n"), None]),
    ])
    .await;
    assert_eq!(
        (f.broker.as_str(), f.text.as_str()),
        ("old", "first\nsecond\n")
    );
}

#[tokio::test(start_paused = true)]
async fn a_finished_run_is_shown_once() {
    let f = followed(vec![
        held([run(JobState::Running, "first\n"), None]),
        over([run(JobState::Passed, "first\n"), None]),
    ])
    .await;
    assert_eq!((f.broker.as_str(), f.text.as_str()), ("old", "first\n"));
}

#[tokio::test(start_paused = true)]
async fn the_log_of_a_moved_order_that_ended_nowhere_else_is_still_shown() {
    for follow in [true, false] {
        let f = read(
            vec![over([moved(JobState::Failed, "first\n"), None])],
            follow,
        )
        .await;
        assert_eq!((f.broker.as_str(), f.text.as_str()), ("old", "first\n"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_plain_log_skips_the_run_that_was_given_back() {
    let runs = [
        moved(JobState::Failed, "old\n"),
        run(JobState::Passed, "new\n"),
    ];
    let f = read(vec![over(runs)], false).await;
    assert_eq!((f.broker.as_str(), f.text.as_str()), ("new", "new\n"));
}

#[tokio::test(start_paused = true)]
async fn a_plain_log_of_a_later_run_without_output_is_empty() {
    let runs = [moved(JobState::Failed, "old\n"), run(JobState::Running, "")];
    let f = read(vec![held(runs)], false).await;
    assert_eq!((f.broker.as_str(), f.text.as_str()), ("new", ""));
}
