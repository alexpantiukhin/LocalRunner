use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::log_cmd::{find_log, LogQuery};
use lr_cli::ipc_client::IpcClient;
use lr_core::{Endpoint, JobId, JobState, Timestamp, Zone};
use lr_obs::Redactor;
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, HubOrder, IpcChannel, IpcOpenReply, JobDetail,
    JobSummary, ReadReply, ReadRequest, ReasonCode, PROTOCOL_VERSION,
};
use std::sync::{Arc, Mutex};

const NAMES: [&str; 2] = ["old", "new"];

#[derive(Clone, Copy)]
struct Run {
    state: JobState,
    moved: bool,
    log: &'static str,
}

#[derive(Clone, Copy)]
struct Phase {
    runs: [Option<Run>; 2],
    held: bool,
}

fn run(state: JobState, log: &'static str) -> Option<Run> {
    Some(Run {
        state,
        moved: false,
        log,
    })
}

fn moved(state: JobState, log: &'static str) -> Option<Run> {
    Some(Run {
        state,
        moved: true,
        log,
    })
}

fn held(runs: [Option<Run>; 2]) -> Phase {
    Phase { runs, held: true }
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
    }
}

fn detail(run: Run) -> JobDetail {
    JobDetail {
        runner_os: None,
        summary: summary(run.state, run.moved.then_some(ReasonCode::Moved)),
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
                self.advance();
                CliReply::Orders {
                    orders: orders.into_iter().collect(),
                    truncated: false,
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
    text: String,
    asked: Vec<(String, Option<u64>)>,
}

async fn followed(phases: Vec<Phase>) -> Followed {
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
        follow: true,
    };
    let redactor = Arc::new(Redactor::new(&[]));
    let mut text = String::new();
    let broker = find_log(&client, None, &query, &redactor, &mut |t| text.push_str(t))
        .await
        .expect("the log is followed");
    let asked = script.lock().unwrap().asked.clone();
    Followed {
        broker,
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
    let gone = Phase {
        runs: [given_back, None],
        held: false,
    };
    let f = followed(vec![held([run(JobState::Running, "first\n"), None]), gone]).await;
    assert_eq!((f.broker.as_str(), f.text.as_str()), ("old", "first\n"));
}

#[tokio::test(start_paused = true)]
async fn the_log_of_a_moved_order_that_ended_nowhere_else_is_still_shown() {
    let f = followed(vec![Phase {
        runs: [moved(JobState::Failed, "first\n"), None],
        held: false,
    }])
    .await;
    assert_eq!((f.broker.as_str(), f.text.as_str()), ("old", "first\n"));
}
