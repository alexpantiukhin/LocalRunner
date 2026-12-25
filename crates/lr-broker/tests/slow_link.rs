mod common;

use common::harness::*;
use common::listeners::Stall;
use lr_abstractions::{BrokerStore, JobKey, OutboxEntry, OutboxKind};
use lr_core::{JobId, JobState, Timestamp};
use lr_proto::*;
use std::time::Duration;

const LINK_BYTES_PER_S: usize = 20_000;
const QUERY_TIMEOUT_S: usize = 3;
const FRAME_TEXT: usize = 8 * 1024;

fn waiting_log(h: &Harness, chunks: u64) {
    *h.faults.pending.lock().unwrap() = (1..=chunks)
        .map(|seq| OutboxEntry {
            job: JobId("j1".into()),
            seq,
            kind: OutboxKind::Chunk,
            payload: serde_json::to_string(&BrokerToHub::Chunk(Chunk {
                job: JobId("j1".into()),
                seq: 0,
                step: Some(0),
                text: "x".repeat(FRAME_TEXT),
            }))
            .unwrap(),
            created_at: Timestamp(START),
        })
        .collect();
}

fn resume() -> HubToBroker {
    HubToBroker::Resume(Resume {
        points: vec![ResumePoint {
            job: JobId("j1".into()),
            last_seq: 0,
        }],
        incomplete: false,
    })
}

fn read(req: u64, request: ReadRequest) -> HubToBroker {
    HubToBroker::Read(ReadCall { req, request })
}

fn log(req: u64, small_frames: bool) -> HubToBroker {
    read(
        req,
        ReadRequest::Log {
            job: JobId("j1".into()),
            step: None,
            tail: None,
            follow: false,
            client: None,
            small_frames,
        },
    )
}

fn capabilities(req: u64) -> HubToBroker {
    serde_json::from_value(serde_json::json!({ "type": "capabilities_query", "req": req })).unwrap()
}

async fn ask(h: &Harness, stall: &Stall, hub: &Conn, messages: &[HubToBroker]) {
    let all = stall.reads_started() + messages.len();
    for m in messages {
        hub.send(m).await;
    }
    until_changed(stall.changes(), "the engine has every message", || {
        std::future::ready(stall.reads_started() >= all)
    })
    .await;
    h.handle.revoked("nobody-at-all").await;
}

async fn ask_and_write(h: &Harness, stall: &Stall, hub: &Conn, message: HubToBroker) {
    let before = stall.writes_started();
    ask(h, stall, hub, &[message]).await;
    until_changed(stall.changes(), "the first frame is being written", || {
        std::future::ready(stall.writes_started() > before)
    })
    .await;
}

async fn until_answered(hub: &mut Conn) -> Vec<BrokerToHub> {
    let mut before = Vec::new();
    let (mut state, mut caps) = (false, false);
    while !(state && caps) {
        match hub.hub().await {
            BrokerToHub::ReadReply(a) if a.req == 1 => state = true,
            BrokerToHub::CapabilitiesReply(r) if r.req == 2 => caps = true,
            other => before.push(other),
        }
    }
    before
}

async fn finished_with_log(h: &Harness, bytes: usize) -> String {
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&order("j1", req(512, 1, 60))).await;
    hub.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    r.send(&result("j1", 2, JobState::Passed, 0)).await;
    r.acked(2).await;
    let line = "0123456789abcdef0123456789abcde\n";
    let text = line.repeat(bytes / line.len());
    h.store
        .append_log(
            &JobKey::new("local:alex", "j1"),
            text.as_bytes(),
            Timestamp(START),
            1 << 30,
        )
        .await
        .unwrap();
    text
}

async fn whole_log(hub: &mut Conn, req: u64) -> Vec<String> {
    let mut parts = Vec::new();
    loop {
        if let BrokerToHub::LogChunk(l) = hub.hub().await {
            assert_eq!(l.req, req);
            parts.push(l.text);
            if l.end {
                return parts;
            }
        }
    }
}

#[tokio::test]
async fn state_queries_are_answered_in_time_while_job_output_waits_for_a_slow_link() {
    let (h, stall) = Harness::stalling("");
    waiting_log(&h, 500);
    let mut hub = h.local_hub("alex").await;
    stall.slow_down();
    let status = read(1, ReadRequest::Runners);
    ask_and_write(&h, &stall, &hub, resume()).await;
    ask(&h, &stall, &hub, &[status, capabilities(2)]).await;
    stall.carry(LINK_BYTES_PER_S * QUERY_TIMEOUT_S);
    let before = until_answered(&mut hub).await;
    let seqs: Vec<u64> = before
        .iter()
        .map(|m| match m {
            BrokerToHub::Chunk(c) => c.seq,
            other => panic!("expected job output, got {other:?}"),
        })
        .collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());
    let next = match hub.hub().await {
        BrokerToHub::Chunk(c) => c.seq,
        other => panic!("expected job output, got {other:?}"),
    };
    assert_eq!(next, seqs.len() as u64 + 1, "the output keeps its order");
}

#[tokio::test]
async fn state_queries_are_answered_in_time_while_a_large_log_is_read_over_a_slow_link() {
    let (h, stall) = Harness::stalling("");
    finished_with_log(&h, 32 << 20).await;
    let mut hub = h.local_hub("alex").await;
    stall.slow_down();
    let status = read(1, ReadRequest::Runners);
    ask_and_write(&h, &stall, &hub, log(9, true)).await;
    ask(&h, &stall, &hub, &[status, capabilities(2)]).await;
    stall.carry(LINK_BYTES_PER_S * QUERY_TIMEOUT_S);
    until_answered(&mut hub).await;
}

#[tokio::test]
async fn a_due_heartbeat_goes_before_the_waiting_output() {
    let (h, stall) = Harness::stalling("");
    waiting_log(&h, 100);
    let mut hub = h.local_hub("alex").await;
    stall.slow_down();
    ask_and_write(&h, &stall, &hub, resume()).await;
    h.clock.advance(Duration::from_secs(HEARTBEAT_INTERVAL_S));
    stall.carry(LINK_BYTES_PER_S * QUERY_TIMEOUT_S);
    let first = hub.raw().await.unwrap();
    let second = hub.raw().await.unwrap();
    assert_eq!(first["type"], "chunk", "the frame that was being written");
    assert_eq!(second["type"], "heartbeat");
}

#[tokio::test]
async fn a_stream_of_queries_does_not_stop_the_job_output() {
    let (h, stall) = Harness::stalling("[limits]\napi_requests_per_min = 100000\n");
    waiting_log(&h, 30);
    let mut hub = h.local_hub("alex").await;
    stall.slow_down();
    let mut messages: Vec<_> = (0..300).map(|i| read(i, ReadRequest::Runners)).collect();
    messages.push(resume());
    ask(&h, &stall, &hub, &messages).await;
    stall.carry(100 << 20);
    let (mut answers, mut output, mut run, mut longest) = (0, 0, 0, 0);
    while output < 30 {
        match hub.hub().await {
            BrokerToHub::ReadReply(_) => {
                answers += 1;
                run += 1;
                longest = longest.max(run);
            }
            BrokerToHub::Chunk(c) => {
                output += 1;
                assert_eq!(c.seq, output);
                run = 0;
            }
            other => panic!("expected an answer or job output, got {other:?}"),
        }
    }
    assert!(
        longest <= 9,
        "{longest} answers in a row while output waits"
    );
    assert!(answers < 300, "the output waited for every answer");
}

#[tokio::test]
async fn a_large_log_is_read_in_small_frames() {
    let h = Harness::start("");
    let text = finished_with_log(&h, 32 << 20).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&log(9, true)).await;
    let parts = whole_log(&mut hub, 9).await;
    assert!(parts.iter().all(|p| p.len() <= FRAME_TEXT));
    assert!(parts.concat() == text);
}

#[tokio::test]
async fn a_large_log_fits_the_1024_frames_an_older_hub_holds_for_one_read() {
    let h = Harness::start("");
    let text = finished_with_log(&h, 32 << 20).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&log(9, false)).await;
    let parts = whole_log(&mut hub, 9).await;
    assert!(parts.len() < 1024, "{} frames", parts.len());
    assert!(parts.concat() == text);
}

#[tokio::test]
async fn a_large_piece_of_output_reaches_the_hub_in_small_frames() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&order("j1", req(512, 1, 60))).await;
    hub.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    let first = hub.started_notice().await;
    let text = "y".repeat(3 * FRAME_TEXT + 5);
    r.send(&chunk("j1", 2, &text)).await;
    let mut got = String::new();
    let mut seq = first.seq;
    while got.len() < text.len() {
        if let BrokerToHub::Chunk(c) = hub.hub().await {
            assert!(c.text.len() <= FRAME_TEXT, "{} bytes", c.text.len());
            seq += 1;
            assert_eq!(c.seq, seq);
            got.push_str(&c.text);
        }
    }
    assert_eq!(got, text);
}
