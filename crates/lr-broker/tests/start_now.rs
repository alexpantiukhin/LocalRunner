mod common;

use common::harness::*;
use lr_core::{JobId, JobState, Leftover, Measure, Prefer, ResourceStage, RunnerStage};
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
        more_windows_s: Vec::new(),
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
        more_windows_s: Vec::new(),
    }))
    .await;
    loop {
        if let BrokerToHub::CapabilitiesReply(c) = hub.hub().await {
            assert_eq!(c.req, req);
            return c.load;
        }
    }
}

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
        freeze: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::UnmanagedDone(_)));
    hook.send(&HubToBroker::SlotAcquire(SlotAcquire {
        name: "ci".into(),
        progress: false,
        job: None,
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

fn sized(mem_mb: u64, cpu: u32) -> WireCapabilities {
    WireCapabilities {
        core_score: None,
        bench: None,
        mem_mb,
        cpu,
        ..linux()
    }
}

fn smallest_first() -> Vec<RunnerStage> {
    vec![RunnerStage::Resources(ResourceStage {
        prefer: Prefer::Smallest,
        measure: Measure::Memory,
        step: None,
    })]
}

fn staged(job: &str, mem_mb: u64) -> HubToBroker {
    let HubToBroker::Order(mut o) = order(job, req(mem_mb, 1, 60)) else {
        panic!("an order")
    };
    o.spec.runner_stages = smallest_first();
    HubToBroker::Order(o)
}

fn left(mem_mb: u64, cpu: u32, share_bp: u32) -> Option<Leftover> {
    Some(Leftover {
        mem_mb,
        cpu,
        share_bp,
    })
}

#[tokio::test]
async fn the_stages_of_the_order_choose_the_runner_and_its_leftover_is_reported() {
    let h = Harness::start("");
    let mut small = h.local_runner("alex", "small", sized(4096, 4)).await;
    let mut big = h.local_runner("alex", "big", sized(16_384, 8)).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:small", true).await;
    hub.until_runner("local:big", true).await;
    let plain = reply_to(&mut hub, 20, Some(spec_of(order("p", req(1024, 1, 60))))).await;
    assert_eq!(plain.leftover, left(15_360, 7, 8_750));
    let probe = reply_to(&mut hub, 21, Some(spec_of(staged("p", 1024)))).await;
    assert_eq!(probe.start_now, Some(true));
    assert_eq!(probe.leftover, left(3_072, 3, 7_500));
    hub.send(&staged("j1", 1024)).await;
    hub.accepted().await;
    assert_eq!(small.assign().await.job.0, "j1");
    hub.send(&order("j2", req(1024, 1, 60))).await;
    hub.accepted().await;
    assert_eq!(big.assign().await.job.0, "j2");
}

#[tokio::test]
async fn the_leftover_counts_the_memory_that_running_orders_hold() {
    let h = Harness::start("");
    let mut a = h.local_runner("alex", "a", sized(16_384, 8)).await;
    let _b = h.local_runner("alex", "b", sized(16_384, 8)).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:a", true).await;
    hub.until_runner("local:b", true).await;
    hub.send(&order("j1", req(12_288, 6, 60))).await;
    hub.accepted().await;
    assert_eq!(a.assign().await.job.0, "j1");
    let reply = reply_to(&mut hub, 22, Some(spec_of(order("p", req(1024, 1, 60))))).await;
    assert_eq!(reply.start_now, Some(true));
    assert_eq!(reply.leftover, left(3_072, 1, 1_250));
    let waits = reply_to(&mut hub, 23, Some(spec_of(order("p", req(8192, 1, 60))))).await;
    assert_eq!(waits.start_now, Some(false));
    assert_eq!(waits.leftover, left(8_192, 7, 5_000));
}

#[tokio::test]
async fn the_probe_and_the_assignment_order_the_runners_by_what_is_free_now() {
    for (prefer, on_small, leftover) in [
        (Prefer::Largest, true, left(3_072, 3, 7_500)),
        (Prefer::Smallest, false, left(5_120, 6, 3_125)),
    ] {
        let h = Harness::start("");
        let mut busy = h.local_runner("alex", "busy", sized(16_384, 8)).await;
        let mut hub = h.local_hub("alex").await;
        hub.until_runner("local:busy", true).await;
        hub.send(&order("held", req(10_240, 1, 60))).await;
        hub.accepted().await;
        assert_eq!(busy.assign().await.job.0, "held");
        let mut small = h.local_runner("alex", "small", sized(4_096, 4)).await;
        let mut large = h.local_runner("alex", "large", sized(16_384, 8)).await;
        hub.until_runner("local:small", true).await;
        hub.until_runner("local:large", true).await;
        let asked = || {
            let HubToBroker::Order(mut o) = order("j1", req(1_024, 1, 60)) else {
                panic!("an order")
            };
            o.spec.runner_stages = vec![RunnerStage::Resources(ResourceStage {
                prefer,
                measure: Measure::Fill,
                step: None,
            })];
            HubToBroker::Order(o)
        };
        let reply = reply_to(&mut hub, 27, Some(spec_of(asked()))).await;
        assert_eq!(reply.start_now, Some(true));
        assert_eq!(reply.leftover, leftover, "{prefer:?}");
        hub.send(&asked()).await;
        hub.accepted().await;
        let chosen = if on_small { &mut small } else { &mut large };
        assert_eq!(chosen.assign().await.job.0, "j1");
    }
}

fn serving(mem_mb: u64, service_mb: u64) -> WireCapabilities {
    let mut caps = sized(mem_mb, 8);
    caps.services
        .insert("daemon".into(), WireServiceStatus::Available);
    caps.service_mem_mb.insert("daemon".into(), service_mb);
    caps
}

fn with_daemon(job: &str, mem_mb: u64, stages: Vec<RunnerStage>) -> HubToBroker {
    let mut needs = req(mem_mb, 1, 60);
    needs.services = vec!["daemon".into()];
    let HubToBroker::Order(mut o) = order(job, needs) else {
        panic!("an order")
    };
    o.spec.runner_stages = stages;
    HubToBroker::Order(o)
}

#[tokio::test]
async fn the_runners_are_ordered_with_the_services_each_would_have_to_start() {
    for (prefer, on_light, leftover) in [
        (Prefer::Largest, true, left(4_096, 7, 6_666)),
        (Prefer::Smallest, false, left(3_072, 7, 3_750)),
    ] {
        let h = Harness::start("");
        let mut light = h.local_runner("alex", "light", serving(6_144, 1_024)).await;
        let mut heavy = h.local_runner("alex", "heavy", serving(8_192, 4_096)).await;
        let mut hub = h.local_hub("alex").await;
        hub.until_runner("local:light", true).await;
        hub.until_runner("local:heavy", true).await;
        let stages = vec![RunnerStage::Resources(ResourceStage {
            prefer,
            measure: Measure::Memory,
            step: None,
        })];
        let asked = || with_daemon("j1", 1_024, stages.clone());
        let reply = reply_to(&mut hub, 28, Some(spec_of(asked()))).await;
        assert_eq!(reply.start_now, Some(true));
        assert_eq!(reply.leftover, leftover, "{prefer:?}");
        hub.send(&asked()).await;
        hub.accepted().await;
        let chosen = if on_light { &mut light } else { &mut heavy };
        assert_eq!(chosen.assign().await.job.0, "j1");
    }
}

#[tokio::test]
async fn the_leftover_counts_the_services_a_running_order_has_not_started_yet() {
    let h = Harness::start("");
    let mut a = h.local_runner("alex", "a", serving(16_384, 4_096)).await;
    let _b = h.local_runner("alex", "b", sized(16_384, 8)).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:a", true).await;
    hub.until_runner("local:b", true).await;
    hub.send(&with_daemon("j1", 8_192, Vec::new())).await;
    hub.accepted().await;
    assert_eq!(a.assign().await.job.0, "j1");
    let reply = reply_to(&mut hub, 29, Some(spec_of(order("p", req(1_024, 1, 60))))).await;
    assert_eq!(reply.start_now, Some(true));
    assert_eq!(reply.leftover, left(3_072, 6, 1_875));
}

#[tokio::test]
async fn an_order_no_runner_suits_has_no_leftover() {
    let h = Harness::start("");
    let mut hub = h.local_hub("alex").await;
    let probe = spec_of(order("p", req(1024, 1, 60)));
    assert_eq!(reply_to(&mut hub, 24, Some(probe)).await.leftover, None);
    assert_eq!(reply_to(&mut hub, 25, None).await.leftover, None);
}

#[tokio::test]
async fn every_window_a_hub_policy_may_have_is_answered() {
    let further: Vec<u64> = (1..lr_proto::MAX_LOAD_WINDOWS as u64)
        .map(|i| i * 7200)
        .collect();
    let h = Harness::start("");
    let mut hub = h.local_hub("alex").await;
    hub.send(&HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
        req: 26,
        probe: None,
        load_window_s: Some(3600),
        more_windows_s: further.clone(),
    }))
    .await;
    let reply = loop {
        if let BrokerToHub::CapabilitiesReply(c) = hub.hub().await {
            break c;
        }
    };
    assert!(reply.load.is_some());
    let windows: Vec<u64> = reply.more_loads.iter().map(|l| l.window_s).collect();
    assert_eq!(windows, further);
}

#[tokio::test]
async fn a_probe_that_would_wait_says_what_for() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    let _r = h.local_runner("alex", "lr1", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    let probe = spec_of(order("probe", req(512, 1, 60)));
    let idle = reply_to(&mut hub, 1, Some(probe.clone())).await;
    assert_eq!(idle.wait, None);
    hook.send(&HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "ci".into(),
        kind: UnmanagedKind::Actions,
        dir: None,
        ttl_s: 3600,
        label: None,
        freeze: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::UnmanagedDone(_)));
    hook.send(&HubToBroker::SlotAcquire(SlotAcquire {
        name: "ci".into(),
        progress: false,
        job: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::SlotGranted(_)));
    let held = reply_to(&mut hub, 2, Some(probe)).await;
    assert_eq!(held.start_now, Some(false));
    let wait = held.wait.expect("why it would wait");
    assert!(wait.starts_with("slot of ci: "), "{wait}");
}

fn wants_tag(job: &str) -> HubToBroker {
    let mut needs = req(512, 1, 60);
    needs.exclusive.insert("gpu".into());
    order(job, needs)
}

#[tokio::test]
async fn a_probe_names_no_slot_and_no_job_of_another_client() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    let mut a = h.local_runner("alex", "lr1", tagged("gpu")).await;
    let _b = h.local_runner("alex", "lr2", tagged("gpu")).await;
    let mut own = h.local_hub("alex").await;
    let mut other = h.member_hub("laptop", "agent", "10.0.0.20").await;
    own.until_runner("local:lr1", true).await;
    own.until_runner("local:lr2", true).await;
    own.send(&wants_tag("private-job")).await;
    own.accepted().await;
    let runner = a.assign().await;
    assert_eq!(runner.job.0, "private-job");
    let probe = || Some(spec_of(wants_tag("probe")));
    let shown = reply_to(&mut own, 1, probe()).await.wait.unwrap();
    assert!(shown.contains("private-job"), "{shown}");
    let hidden = reply_to(&mut other, 2, probe()).await.wait.unwrap();
    assert!(
        hidden.contains("tag gpu is held") && !hidden.contains("private-job"),
        "{hidden}"
    );
    a.send(&started("private-job", 1)).await;
    a.send(&result("private-job", 2, JobState::Passed, 0)).await;
    a.acked(2).await;
    hook.send(&HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "secret-ci".into(),
        kind: UnmanagedKind::Actions,
        dir: None,
        ttl_s: 3600,
        label: None,
        freeze: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::UnmanagedDone(_)));
    hook.send(&HubToBroker::SlotAcquire(SlotAcquire {
        name: "secret-ci".into(),
        progress: false,
        job: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::SlotGranted(_)));
    let hidden = reply_to(&mut other, 3, probe()).await.wait.unwrap();
    assert!(
        hidden.starts_with("a slot: ") && !hidden.contains("secret-ci"),
        "{hidden}"
    );
}

fn tagged(tag: &str) -> WireCapabilities {
    let mut caps = linux();
    caps.tags.insert(tag.into());
    caps
}

#[tokio::test]
async fn a_probe_that_waits_for_something_else_does_not_blame_the_slot() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    let r = h.local_runner("alex", "lr1", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.until_runner("local:lr1", true).await;
    r.close().await;
    hub.until_runner("local:lr1", false).await;
    hook.send(&HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "ci".into(),
        kind: UnmanagedKind::Actions,
        dir: None,
        ttl_s: 3600,
        label: None,
        freeze: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::UnmanagedDone(_)));
    hook.send(&HubToBroker::SlotAcquire(SlotAcquire {
        name: "ci".into(),
        progress: false,
        job: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::SlotGranted(_)));
    let probe = spec_of(order("probe", req(512, 1, 60)));
    let wait = reply_to(&mut hub, 1, Some(probe)).await.wait.unwrap();
    assert!(wait.contains("offline") && !wait.contains("slot"), "{wait}");
}
