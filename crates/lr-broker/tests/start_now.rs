mod common;

use common::harness::*;
use lr_core::{JobId, JobState};
use lr_proto::*;
use std::time::Duration;

fn spec_of(msg: HubToBroker) -> Box<OrderSpec> {
    let HubToBroker::Order(o) = msg else {
        panic!("an order")
    };
    o.spec
}

async fn reply_to(hub: &mut Conn, req: u64, probe: Option<Box<OrderSpec>>) -> CapabilitiesReply {
    hub.send(&HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
        req,
        probe,
        load_window_s: None,
    }))
    .await;
    loop {
        if let BrokerToHub::CapabilitiesReply(c) = hub.hub().await {
            assert_eq!(c.req, req);
            return c;
        }
    }
}

async fn start_now(hub: &mut Conn, req: u64, probe: Option<Box<OrderSpec>>) -> Option<bool> {
    reply_to(hub, req, probe).await.start_now
}

#[tokio::test]
async fn an_idle_runner_would_start_the_probed_order_now() {
    let h = Harness::start("");
    let _r = h.local_runner("alex", "lr1", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    let probe = spec_of(order("probe", req(512, 1, 60)));
    assert_eq!(start_now(&mut hub, 1, Some(probe)).await, Some(true));
}

#[tokio::test]
async fn a_busy_runner_would_not_start_the_probed_order_now() {
    let h = Harness::start("");
    let mut r = h.local_runner("alex", "lr1", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    hub.send(&order("j1", req(512, 1, 60))).await;
    hub.accepted().await;
    assert_eq!(r.assign().await.job.0, "j1");
    let probe = spec_of(order("probe", req(512, 1, 60)));
    assert_eq!(start_now(&mut hub, 2, Some(probe)).await, Some(false));
}

#[tokio::test]
async fn a_query_without_an_order_has_no_start_now() {
    let h = Harness::start("");
    let _r = h.local_runner("alex", "lr1", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    assert_eq!(start_now(&mut hub, 3, None).await, None);
}

#[tokio::test]
async fn an_order_that_does_not_fit_the_pool_would_not_start_now() {
    let h = Harness::start("");
    let _r = h.local_runner("alex", "lr1", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    let probe = spec_of(order("probe", req(1_000_000, 1, 60)));
    assert_eq!(start_now(&mut hub, 4, Some(probe)).await, Some(false));
}

#[tokio::test]
async fn probing_leaves_the_queue_unchanged() {
    let h = Harness::start("");
    let mut r = h.local_runner("alex", "lr1", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    let probe = spec_of(order("probe", req(512, 1, 60)));
    assert_eq!(start_now(&mut hub, 5, Some(probe)).await, Some(true));
    hub.send(&order("j1", req(512, 1, 60))).await;
    hub.accepted().await;
    assert_eq!(r.assign().await.job.0, "j1");
}

#[tokio::test]
async fn an_order_the_policy_would_refuse_gets_a_refusal_with_the_reason_and_does_not_start() {
    let h = Harness::start("");
    let _r = h.local_runner("alex", "lr1", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    let mut needs = req(512, 1, 60);
    needs.secrets.insert("token".into());
    let probe = spec_of(order("probe", needs));
    let reply = reply_to(&mut hub, 6, Some(probe)).await;
    let refusal = reply.refusal.expect("the broker would refuse the order");
    assert_eq!(
        refusal.code,
        ReasonCode::Rejected(RejectReason::SecretNotAllowed)
    );
    assert!(
        refusal.detail.contains("secret token is not allowed"),
        "{}",
        refusal.detail
    );
    assert_eq!(reply.start_now, Some(false));
}

#[tokio::test]
async fn an_order_the_broker_takes_has_no_refusal() {
    let h = Harness::start("");
    let _r = h.local_runner("alex", "lr1", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    let probe = spec_of(order("probe", req(512, 1, 60)));
    assert_eq!(reply_to(&mut hub, 7, Some(probe)).await.refusal, None);
}

async fn load_of(hub: &mut Conn, req: u64, window_s: Option<u64>) -> Option<BrokerLoad> {
    hub.send(&HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
        req,
        probe: None,
        load_window_s: window_s,
    }))
    .await;
    loop {
        if let BrokerToHub::CapabilitiesReply(c) = hub.hub().await {
            assert_eq!(c.req, req);
            return c.load;
        }
    }
}

/// Lets `seconds` pass in steps the connections survive.
async fn pass(h: &Harness, runner: &Conn, hubs: &mut [&mut Conn], seconds: u64) {
    for _ in 0..seconds / 10 {
        h.clock.advance(Duration::from_secs(10));
        h.heartbeat(runner, "r1").await;
        for hub in hubs.iter_mut() {
            hub.send(&HubToBroker::Heartbeat).await;
            hub.sync().await;
        }
    }
}

#[tokio::test]
async fn a_query_with_a_window_reports_the_brokers_load() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut a = h.local_hub("alex").await;
    let mut b = h.member_hub("laptop", "agent", "10.0.0.20").await;
    a.send(&order("a1", req(512, 1, 600))).await;
    a.accepted().await;
    r.assign().await;
    r.send(&started("a1", 1)).await;
    while !matches!(a.hub().await, BrokerToHub::Started(_)) {}
    pass(&h, &r, &mut [&mut a, &mut b], 60).await;
    r.send(&result("a1", 2, JobState::Passed, 0)).await;
    r.acked(2).await;
    a.sync().await;
    b.send(&order("b1", req(512, 1, 600))).await;
    b.accepted().await;
    r.assign().await;
    r.send(&started("b1", 1)).await;
    while !matches!(b.hub().await, BrokerToHub::Started(_)) {}
    pass(&h, &r, &mut [&mut a, &mut b], 30).await;

    let load = load_of(&mut a, 8, Some(3600)).await.expect("a load");
    assert_eq!(load.running, 1);
    assert!(load.own_running.is_empty(), "{load:?}");
    assert_eq!(load.runs, 2);
    assert_eq!(load.busy_ms, 90_000);
    assert_eq!(load.covered_s, 90);
    let cpu_bp = 90_000 * 10_000 / (8 * 3_600_000);
    let mem_bp = 512 * 90_000 * 10_000 / (16_384 * 3_600_000u64);
    assert_eq!(u64::from(load.fill_bp), mem_bp.max(cpu_bp));
    let own = load_of(&mut b, 9, Some(3600)).await.expect("a load");
    assert_eq!(own.own_running, vec![JobId("b1".into())]);
}

#[tokio::test]
async fn a_held_slot_counts_as_running_and_a_broker_without_runs_covers_nothing() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    hook.send(&HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "ci".into(),
        kind: UnmanagedKind::Actions,
        dir: None,
        ttl_s: 3600,
        label: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::UnmanagedDone(_)));
    hook.send(&HubToBroker::SlotAcquire(SlotAcquire {
        name: "ci".into(),
        progress: false,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::SlotGranted(_)));
    let mut a = h.local_hub("alex").await;
    let load = load_of(&mut a, 10, Some(3600)).await.expect("a load");
    assert_eq!((load.running, load.runs, load.covered_s), (1, 0, 0));
    assert!(load.own_running.is_empty());
}

#[tokio::test]
async fn a_query_without_a_window_has_no_load() {
    let h = Harness::start("");
    let mut a = h.local_hub("alex").await;
    assert_eq!(load_of(&mut a, 11, None).await, None);
}
