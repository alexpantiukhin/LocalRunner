use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::view::read_all;
use lr_cli::dashboard_model::{detail_of, number_queue, QueueKey};
use lr_cli::ipc_client::IpcClient;
use lr_core::{Endpoint, JobId, JobState, Timestamp};
use lr_proto::{
    CliRead, CliReply, CliRequest, DashboardJob, DashboardList, DashboardSnapshot, IpcChannel,
    IpcOpenReply, JobSummary, ReadReply, ReadRequest, PROTOCOL_VERSION,
};
use std::sync::Arc;

async fn hub_answering_out_of_order() -> IpcClient {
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
        let mut asked = Vec::new();
        while asked.len() < 3 {
            let frame = hub.recv().await.unwrap();
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            asked.push(req);
        }
        for req in asked.into_iter().rev() {
            let CliRequest::Read(CliRead {
                broker: Some(b), ..
            }) = req
            else {
                panic!("read_all asked {req:?}");
            };
            let reply = if b == "slow" {
                CliReply::Error(lr_proto::ProtocolError {
                    code: lr_proto::ProtocolErrorCode::Unavailable,
                    message: "broker slow did not answer".into(),
                    supported: None,
                })
            } else {
                CliReply::Read {
                    broker: b,
                    reply: ReadReply::Failed {
                        message: "refused".into(),
                    },
                }
            };
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel")
}

#[tokio::test]
async fn every_answer_goes_to_the_request_of_its_broker_whatever_the_order() {
    let client = hub_answering_out_of_order().await;
    let got = read_all(
        &client,
        vec![
            ("a".into(), ReadRequest::Runners),
            ("slow".into(), ReadRequest::Runners),
            ("b".into(), ReadRequest::Runners),
        ],
    )
    .await;
    assert_eq!(got.len(), 3);
    assert!(
        matches!(&got[0], Ok(ReadReply::Failed { .. })),
        "{:?}",
        got[0]
    );
    let slow = got[1].as_ref().expect_err("the slow broker did not answer");
    assert!(
        slow.contains("broker slow") && slow.contains("did not answer"),
        "{slow}"
    );
    assert!(
        matches!(&got[2], Ok(ReadReply::Failed { .. })),
        "{:?}",
        got[2]
    );
}

fn queued(broker: &str, job: &str, priority: Option<i64>, queued_at: u64) -> DashboardJob {
    let summary = JobSummary {
        zone: None,
        priority,
        rule: None,
        job: JobId(job.into()),
        client_label: "dev".into(),
        state: JobState::Queued,
        platform: None,
        runner: None,
        queued_at: Timestamp(queued_at),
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
    };
    DashboardJob {
        slot: None,
        waiting_slot: None,
        broker: Some(broker.into()),
        list: DashboardList::Queued,
        position: Some(1),
        detail: detail_of(summary, Vec::new(), None),
        last_lines: Vec::new(),
        stale: false,
        wait_code: None,
        priority,
        requested: None,
        needs: Vec::new(),
        ending: None,
        moved_from: Vec::new(),
    }
}

#[test]
fn the_queue_of_all_brokers_is_one_sequence_by_priority_then_age() {
    let mut snap = DashboardSnapshot {
        taken_at: Timestamp(0),
        brokers: Vec::new(),
        jobs: vec![
            queued("local", "a", None, 10),
            queued("vps", "b", Some(5), 30),
            queued("vps2", "c", None, 5),
            queued("local", "d", None, 20),
        ],
        runners: Vec::new(),
        history_silent: Vec::new(),
        queue_silent: Vec::new(),
        runner_cards: Vec::new(),
        history_page: None,
        queue_count: None,
    };
    let order: Vec<QueueKey> = Vec::new();
    number_queue(&mut snap, &order);
    assert!(
        snap.jobs.iter().all(|j| j.position == Some(1)),
        "an empty order changes nothing"
    );
    let keys = |j: &DashboardJob| {
        (
            std::cmp::Reverse(j.priority.unwrap_or(0)),
            j.detail.summary.queued_at,
            j.broker.clone().unwrap(),
            j.detail.summary.job.0.clone(),
        )
    };
    let mut order: Vec<QueueKey> = snap.jobs.iter().map(keys).collect();
    order.sort();
    number_queue(&mut snap, &order);
    let n = |id: &str| {
        snap.jobs
            .iter()
            .find(|j| j.detail.summary.job.0 == id)
            .and_then(|j| j.position)
    };
    assert_eq!(
        (n("b"), n("c"), n("a"), n("d")),
        (Some(1), Some(2), Some(3), Some(4))
    );
}

fn status_view(items: &[(&str, Option<i64>, u64)]) -> lr_proto::StatusView {
    lr_proto::StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: Vec::new(),
        queue: items
            .iter()
            .map(|(job, priority, at)| lr_proto::QueueItem {
                summary: queued("any", job, *priority, *at).detail.summary,
                position: 1,
                wait_reason: None,
                wait_code: None,
                priority: *priority,
                requested: None,
                detail: None,
                needs: None,
            })
            .collect(),
        recent: Vec::new(),
        pool: lr_proto::PoolLoad {
            used_mem_mb: 0,
            total_mem_mb: 0,
            used_cpu: 0,
            total_cpu: 0,
        },
        next: None,
        queue_total: None,
    }
}

fn positions(views: &[(String, lr_proto::StatusView)]) -> Vec<(String, u32)> {
    views
        .iter()
        .flat_map(|(_, v)| {
            v.queue
                .iter()
                .map(|q| (q.summary.job.0.clone(), q.position))
        })
        .collect()
}

#[test]
fn status_numbers_the_waiting_orders_of_all_brokers_in_one_sequence() {
    use lr_cli::commands::view::number_hub_queue;
    use lr_cli::dashboard_model::queue_key;
    let mut views = vec![
        (
            "a".to_string(),
            status_view(&[("a1", None, 20), ("a2", Some(5), 30)]),
        ),
        ("b".to_string(), status_view(&[("b1", None, 10)])),
    ];
    let mut order: Vec<QueueKey> = views
        .iter()
        .flat_map(|(b, v)| {
            v.queue
                .iter()
                .map(|q| queue_key(q.priority, q.summary.queued_at, b, &q.summary.job))
        })
        .collect();
    order.sort();
    number_hub_queue(&mut views, &order);
    assert_eq!(
        positions(&views),
        vec![("a1".into(), 3), ("a2".into(), 1), ("b1".into(), 2)]
    );
}

#[test]
fn a_status_of_one_broker_keeps_the_numbers_of_the_whole_hub() {
    use lr_cli::commands::view::number_hub_queue;
    use lr_cli::dashboard_model::queue_key;
    let whole = [
        queue_key(Some(5), Timestamp(30), "a", &JobId("a2".into())),
        queue_key(None, Timestamp(10), "b", &JobId("b1".into())),
        queue_key(None, Timestamp(20), "a", &JobId("a1".into())),
    ];
    let mut order = whole.to_vec();
    order.sort();
    let mut views = vec![("b".to_string(), status_view(&[("b1", None, 10)]))];
    number_hub_queue(&mut views, &order);
    assert_eq!(positions(&views), vec![("b1".into(), 2)]);
}

#[test]
fn a_speed_measurement_is_number_one_and_the_waiting_orders_come_after_it() {
    use lr_cli::commands::view::number_hub_queue;
    use lr_cli::dashboard_model::queue_key;
    let mut views = vec![(
        "a".to_string(),
        status_view(&[("speed-measurement", None, 40), ("a1", Some(5), 20)]),
    )];
    let mut order: Vec<QueueKey> = views
        .iter()
        .flat_map(|(b, v)| {
            v.queue
                .iter()
                .map(|q| queue_key(q.priority, q.summary.queued_at, b, &q.summary.job))
        })
        .collect();
    order.sort();
    number_hub_queue(&mut views, &order);
    assert_eq!(
        positions(&views),
        vec![("speed-measurement".into(), 1), ("a1".into(), 2)]
    );
}
