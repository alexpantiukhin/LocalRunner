mod common;

use common::harness::*;
use lr_core::{JobId, JobState, Requirements};
use lr_proto::*;

fn dir_req(dir: &str) -> Requirements {
    Requirements {
        exclusive_dir: Some(dir.into()),
        ..req(512, 1, 60)
    }
}

async fn pool(h: &Harness) -> (Conn, Conn, Conn) {
    let r1 = h.local_runner("alex", "lr1", linux()).await;
    let r2 = h.local_runner("alex", "lr2", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    hub.until_runner("local:lr2", true).await;
    (r1, r2, hub)
}

async fn explain(hub: &mut Conn, job: &str) -> String {
    let request = ReadRequest::Explain {
        job: JobId(job.into()),
        client: None,
    };
    match hub.read(request).await {
        ReadReply::Explain { text, .. } => text,
        other => panic!("expected explain, got {other:?}"),
    }
}

#[tokio::test]
async fn the_broker_says_that_it_knows_exclusive_directories() {
    let h = Harness::start("");
    let mut hub = h.dial(local_peer("alex")).await;
    hub.send(&hello("laptop", None)).await;
    assert!(hub.welcome().await.exclusive_dir);
}

#[tokio::test]
async fn the_second_order_of_a_directory_starts_after_the_first_ends() {
    let h = Harness::start("");
    let (mut r1, mut r2, mut hub) = pool(&h).await;
    hub.send(&order("j1", dir_req("/w"))).await;
    hub.accepted().await;
    assert_eq!(r1.assign().await.job.0, "j1");
    r1.send(&started("j1", 1)).await;
    hub.started_notice().await;
    hub.send(&order("j2", dir_req("/w"))).await;
    assert_eq!(
        hub.accepted().await.waiting.as_deref(),
        Some("the directory is held by job j1")
    );
    let text = explain(&mut hub, "j2").await;
    assert!(text.contains("the directory is held by job j1"), "{text}");
    let status = ReadRequest::Status(StatusFilter::default());
    let ReadReply::Status(s) = hub.read(status).await else {
        panic!("expected status")
    };
    assert_eq!(s.queue[0].wait_code.as_deref(), Some("directory"));
    let detail = s.queue[0].detail.as_ref().expect("the wait has a bound");
    assert_eq!(detail.blocking[0].job.0, "j1");
    assert_eq!(detail.bound_s, 60);
    r2.quiet().await;
    r1.send(&result("j1", 2, JobState::Passed, 0)).await;
    assert_eq!(r1.assign().await.job.0, "j2");
}

#[tokio::test]
async fn orders_of_two_directories_run_at_the_same_time() {
    let h = Harness::start("");
    let (mut r1, mut r2, mut hub) = pool(&h).await;
    hub.send(&order("j1", dir_req("/w"))).await;
    hub.accepted().await;
    assert_eq!(r1.assign().await.job.0, "j1");
    hub.send(&order("j2", dir_req("/other"))).await;
    hub.accepted().await;
    assert_eq!(r2.assign().await.job.0, "j2");
}

#[tokio::test]
async fn a_probed_order_of_a_held_directory_would_not_start_now() {
    let h = Harness::start("");
    let (mut r1, _r2, mut hub) = pool(&h).await;
    hub.send(&order("j1", dir_req("/w"))).await;
    hub.accepted().await;
    r1.assign().await;
    for (req, dir, now) in [(1, "/w", false), (2, "/other", true)] {
        let HubToBroker::Order(probe) = order("probe", dir_req(dir)) else {
            panic!("an order")
        };
        hub.send(&HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
            req,
            probe: Some(probe.spec),
            load_window_s: None,
            more_windows_s: Vec::new(),
        }))
        .await;
        let reply = loop {
            if let BrokerToHub::CapabilitiesReply(c) = hub.hub().await {
                break c;
            }
        };
        assert_eq!(reply.start_now, Some(now), "{dir}");
    }
}

#[tokio::test]
async fn a_restarted_broker_still_knows_who_holds_the_directory() {
    let h = Harness::start("");
    let (mut r1, _r2, mut hub) = pool(&h).await;
    hub.send(&order("j1", dir_req("/w"))).await;
    hub.accepted().await;
    r1.assign().await;
    r1.send(&started("j1", 1)).await;
    hub.started_notice().await;

    let h = h.restart().await;
    let mut r2 = h.local_runner("alex", "lr2", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr2", true).await;
    hub.send(&order("j2", dir_req("/w"))).await;
    assert_eq!(
        hub.accepted().await.waiting.as_deref(),
        Some("the directory is held by job j1")
    );
    r2.quiet().await;
}
