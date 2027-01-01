mod common;

use common::faulty::FaultyStore;
use common::harness::*;
use lr_abstractions::{BrokerStore, MachineKind, ReserveRow};
use lr_core::{JobId, JobState, Timestamp};
use lr_proto::*;
use std::time::Duration;

const CAROL_CI: &str = "[[local_user]]\nname = \"carol\"\nlabel = \"ci\"\n";
const CI_FIRST: &str =
    "[[rule]]\nname = \"ci-first\"\nwhen = { client_label = \"ci\" }\npriority = 50\n";
const LEFT_FROZEN: &str = "a client that froze runners went away before it let them run again";
const DROPPED: &str = "a waiting slot is dropped: its connection closed";

fn add_kind(name: &str, kind: UnmanagedKind, ttl_s: u64) -> HubToBroker {
    HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: name.into(),
        kind,
        dir: Some("/opt/actions-runner".into()),
        ttl_s,
        label: None,
        freeze: None,
    })
}

fn add(name: &str, ttl_s: u64) -> HubToBroker {
    add_kind(name, UnmanagedKind::Actions, ttl_s)
}

fn remove(name: &str) -> HubToBroker {
    HubToBroker::UnmanagedRemove(UnmanagedRemove { name: name.into() })
}

fn acquire(name: &str) -> HubToBroker {
    HubToBroker::SlotAcquire(SlotAcquire {
        name: name.into(),
        progress: false,
        job: None,
    })
}

fn release(name: &str) -> HubToBroker {
    HubToBroker::SlotRelease(SlotRelease {
        name: name.into(),
        job: None,
    })
}

fn acquire_for(job: &str) -> HubToBroker {
    HubToBroker::SlotAcquire(SlotAcquire {
        name: "ci".into(),
        progress: false,
        job: Some(job.into()),
    })
}

async fn released_for(c: &mut Conn, job: &str) -> bool {
    c.send(&HubToBroker::SlotRelease(SlotRelease {
        name: "ci".into(),
        job: Some(job.into()),
    }))
    .await;
    match c.hub().await {
        BrokerToHub::SlotReleased(r) => r.held,
        other => panic!("expected slot_released, got {other:?}"),
    }
}

async fn added(c: &mut Conn, name: &str, ttl_s: u64) {
    c.send(&add(name, ttl_s)).await;
    match c.hub().await {
        BrokerToHub::UnmanagedDone(d) => assert_eq!(d.name, name),
        other => panic!("expected unmanaged_done, got {other:?}"),
    }
}

async fn added_labelled(c: &mut Conn, name: &str, label: &str) {
    let mut msg = add(name, 3600);
    if let HubToBroker::UnmanagedAdd(a) = &mut msg {
        a.label = Some(label.into());
    }
    c.send(&msg).await;
    match c.hub().await {
        BrokerToHub::UnmanagedDone(d) => assert_eq!(d.name, name),
        other => panic!("expected unmanaged_done, got {other:?}"),
    }
}

async fn labelled(c: &mut Conn, name: &str, label: Option<&str>) {
    c.send(&HubToBroker::UnmanagedLabel(UnmanagedLabel {
        name: name.into(),
        label: label.map(str::to_string),
    }))
    .await;
    match c.hub().await {
        BrokerToHub::UnmanagedDone(d) => assert_eq!(d.name, name),
        other => panic!("expected unmanaged_done, got {other:?}"),
    }
}

async fn granted(c: &mut Conn) -> SlotGranted {
    match c.hub().await {
        BrokerToHub::SlotGranted(g) => g,
        other => panic!("expected slot_granted, got {other:?}"),
    }
}

async fn denied(c: &mut Conn) -> SlotDenied {
    match c.hub().await {
        BrokerToHub::SlotDenied(d) => d,
        other => panic!("expected slot_denied, got {other:?}"),
    }
}

fn partial(name: &str) -> ReserveRow {
    ReserveRow {
        name: name.into(),
        mem_mb: 1000,
        cpu: 1,
        tags: Vec::new(),
        exclusive: Vec::new(),
        taken_at: Timestamp(0),
        expires_at: Timestamp(0),
        slot: false,
    }
}

async fn legacy(h: &Harness, mut row: ReserveRow, ttl_s: u64) -> Harness {
    row.taken_at = Timestamp(START);
    row.expires_at = Timestamp(START).plus_secs(ttl_s);
    h.store.put_reserve(row).await.unwrap();
    h.restart().await
}

async fn released(c: &mut Conn, name: &str) -> bool {
    c.send(&release(name)).await;
    match c.hub().await {
        BrokerToHub::SlotReleased(r) => {
            assert_eq!(r.name, name);
            r.held
        }
        other => panic!("expected slot_released, got {other:?}"),
    }
}

async fn refused(c: &mut Conn, msg: &HubToBroker) -> ProtocolError {
    c.send(msg).await;
    match c.hub().await {
        BrokerToHub::Error(e) => e,
        other => panic!("expected an error for {msg:?}, got {other:?}"),
    }
}

async fn listing(c: &mut Conn) -> (Vec<RunnerInfo>, Vec<PoolInfo>) {
    match c.read(ReadRequest::Runners).await {
        ReadReply::Runners { runners, pools } => (runners, pools),
        other => panic!("expected runners, got {other:?}"),
    }
}

async fn unmanaged_of(c: &mut Conn, name: &str) -> Option<(RunnerInfo, UnmanagedInfo)> {
    let (runners, _) = listing(c).await;
    let info = runners.into_iter().find(|r| r.name == name)?;
    let unmanaged = info.unmanaged.clone().expect("an unmanaged runner says so");
    Some((info, unmanaged))
}

async fn state_of(c: &mut Conn, name: &str) -> UnmanagedState {
    unmanaged_of(c, name).await.expect("registered").1.state
}

async fn busy_runner(h: &Harness) -> (Conn, Conn) {
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    agent.send(&order("j1", req(512, 1, 600))).await;
    assert_eq!(agent.accepted().await.waiting, None);
    assert_eq!(r.assign().await.job, JobId("j1".into()));
    (r, agent)
}

async fn end_j1(r: &Conn) {
    r.send(&result("j1", 1, JobState::Passed, 0)).await;
}

fn status_of(reply: ReadReply) -> StatusView {
    match reply {
        ReadReply::Status(v) => *v,
        other => panic!("expected status, got {other:?}"),
    }
}

async fn held_with_a_waiting_order(h: &Harness, ttl_s: u64) -> (Conn, Conn, Conn) {
    let r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", ttl_s).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    agent.send(&order("j2", req(512, 1, 600))).await;
    assert!(agent.accepted().await.waiting.is_some());
    (r, hook, agent)
}

fn explain_of(job: &str) -> ReadRequest {
    ReadRequest::Explain {
        job: JobId(job.into()),
        client: None,
    }
}

async fn refused_read(c: &mut Conn, request: ReadRequest) -> ProtocolError {
    refused(c, &HubToBroker::Read(ReadCall { req: 1, request })).await
}

#[tokio::test]
async fn a_slot_connection_reads_the_runners_and_the_status() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let mut hook = h.local_slot("alex").await;
    let (runners, _) = listing(&mut hook).await;
    let r1 = runners.iter().find(|r| r.name == "r1").expect("listed");
    assert_eq!(r1.busy, Some(true));
    let status = status_of(
        hook.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(status.running.len(), 1);
    assert_eq!(status.running[0].summary.job, JobId("j1".into()));
    assert_eq!(status.running[0].summary.runner.as_deref(), Some("r1"));
}

#[tokio::test]
async fn a_slot_connection_reads_nothing_but_runners_and_status() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let mut hook = h.local_slot("alex").await;
    let log = ReadRequest::Log {
        job: JobId("j1".into()),
        step: None,
        tail: None,
        client: None,
        follow: false,
        small_frames: false,
    };
    for request in [log, ReadRequest::History(HistoryFilter::default())] {
        let e = refused_read(&mut hook, request).await;
        assert_eq!(e.code, ProtocolErrorCode::Unauthorized, "{e:?}");
    }
}

const OF_ALEX: [&str; 9] = [
    "\"j0\"",
    "\"j1\"",
    "\"j2\"",
    "agent-1",
    "owner/repo",
    "/work/repo",
    "/work/app",
    "\"unit\"",
    "\"why\"",
];

async fn others_hidden() -> (Harness, Conn, Conn) {
    let h = Harness::start("[visibility]\nothers_orders = \"none\"\n");
    let mut caps = linux();
    caps.tags.insert("gpu".into());
    caps.tags.insert("db".into());
    let mut r = h.member_runner("r1", "10.0.0.7", caps).await;
    let mut alex = h.local_hub("alex").await;
    let mut tagged = req(512, 1, 600);
    tagged.tags.insert("gpu".into());
    tagged.exclusive.insert("db".into());
    for job in ["j0", "j1", "j2"] {
        alex.send(&order(job, tagged.clone())).await;
        alex.accepted().await;
        if job == "j0" {
            r.assign().await;
            r.send(&result("j0", 1, JobState::Passed, 0)).await;
            r.acked(1).await;
        }
    }
    assert_eq!(r.assign().await.job, JobId("j1".into()));
    (h, r, alex)
}

fn recent_status() -> ReadRequest {
    ReadRequest::Status(StatusFilter {
        recent: Some(RecentFilter {
            count: Some(10),
            since: None,
        }),
        ..StatusFilter::default()
    })
}

#[tokio::test]
async fn a_slot_connection_shows_no_hidden_order_of_another_user_in_status() {
    let (h, _r, _alex) = others_hidden().await;
    let mut own = h.local_slot("alex").await;
    let seen = status_of(own.read(recent_status()).await);
    assert_eq!(
        (seen.running.len(), seen.queue.len(), seen.recent.len()),
        (1, 1, 1)
    );

    let mut bob = h.local_slot("bob").await;
    let status = status_of(bob.read(recent_status()).await);
    assert!(status.running.is_empty(), "{status:?}");
    assert!(status.queue.is_empty(), "{status:?}");
    assert!(status.recent.is_empty(), "{status:?}");
    assert_eq!(status.queue_total, Some(0));
    let text = serde_json::to_string(&status).unwrap();
    for private in OF_ALEX {
        assert!(!text.contains(private), "{private}: {text}");
    }
}

#[tokio::test]
async fn a_slot_connection_shows_a_busy_runner_and_its_pool_without_the_hidden_order() {
    let (h, _r, _alex) = others_hidden().await;
    let mut own = h.local_slot("alex").await;
    let (runners, pools) = listing(&mut own).await;
    assert_eq!(runners[0].held_tags[0].job, JobId("j1".into()));
    assert_eq!(pools[0].held_tags[0].job, JobId("j1".into()));

    let mut bob = h.local_slot("bob").await;
    let (runners, pools) = listing(&mut bob).await;
    assert_eq!(runners[0].busy, Some(true));
    assert!(!runners[0].held_tags.is_empty(), "{runners:?}");
    assert!(!pools[0].held_tags.is_empty(), "{pools:?}");
    for held in runners[0].held_tags.iter().chain(&pools[0].held_tags) {
        assert_eq!(held.job, JobId(String::new()), "{held:?}");
    }
    let text = serde_json::to_string(&(&runners, &pools)).unwrap();
    for private in OF_ALEX {
        assert!(!text.contains(private), "{private}: {text}");
    }
}

#[tokio::test]
async fn add_registers_and_the_runner_is_listed_as_unmanaged_unknown_until_a_hook_is_seen() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 21600).await;
    let (runners, pools) = listing(&mut alex).await;
    let ci = runners.iter().find(|r| r.name == "ci").expect("listed");
    assert_eq!(ci.kind, Some(RunnerKind::Unmanaged));
    assert_eq!(ci.can_start_now, Some(false));
    assert_eq!(ci.busy, Some(false));
    let u = ci.unmanaged.as_ref().expect("unmanaged info");
    assert_eq!(u.kind, UnmanagedKind::Actions);
    assert_eq!(u.dir.as_deref(), Some("/opt/actions-runner"));
    assert_eq!(u.ttl_s, 21600);
    assert_eq!(u.state, UnmanagedState::Unknown);
    assert_eq!(u.held_since, None);
    assert_eq!(u.hooks_seen_at, None);
    assert!(pools[0].runners.contains(&"ci".to_string()));
    let rows = h.store.unmanaged().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "actions");
}

#[tokio::test]
async fn add_refuses_empty_colon_and_real_runner_names() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    for msg in [add("", 60), add("a:b", 60), add("r1", 60), add("ci", 0)] {
        refused(&mut alex, &msg).await;
    }
    added(&mut alex, "ci", 60).await;
    added(&mut alex, "ci", 120).await;
    let other = refused(&mut alex, &add_kind("ci", UnmanagedKind::Unknown, 60)).await;
    assert_eq!(other.code, ProtocolErrorCode::NameTaken);
    let rows = h.store.unmanaged().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].ttl_s, 120);
}

#[tokio::test]
async fn acquire_of_an_unknown_name_is_denied_with_the_add_command_named() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    alex.send(&acquire("ci")).await;
    match alex.hub().await {
        BrokerToHub::SlotDenied(d) => {
            assert_eq!(d.name, "ci");
            assert!(d.message.contains("unmanaged add"), "{}", d.message);
        }
        other => panic!("expected slot_denied, got {other:?}"),
    }
}

#[tokio::test]
async fn acquire_on_an_idle_pool_is_granted_at_once_and_holds_the_whole_pool() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    let g = granted(&mut hook).await;
    assert_eq!(g.name, "ci");
    assert_eq!(g.expires_at, Timestamp(START).plus_secs(3600));
    let (runners, pools) = listing(&mut hook).await;
    assert_eq!(pools[0].mem_free_mb, 0);
    assert_eq!(pools[0].cpu_free, 0);
    let ci = runners.iter().find(|r| r.name == "ci").expect("listed");
    assert_eq!(ci.busy, Some(true));
    let u = ci.unmanaged.as_ref().expect("unmanaged info");
    assert_eq!(u.state, UnmanagedState::Held);
    assert_eq!(u.held_since, Some(Timestamp(START)));
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    agent.send(&order("j2", req(512, 1, 600))).await;
    assert!(agent.accepted().await.waiting.is_some());
    r.quiet().await;
    let ReadReply::Explain { detail, text, .. } = agent.read(explain_of("j2")).await else {
        panic!("explain")
    };
    let detail = detail.expect("a capacity wait names what holds the pool");
    assert!(
        detail
            .blocking
            .iter()
            .any(|b| b.job == JobId("ci (slot)".into()) && b.running),
        "{detail:?}"
    );
    assert!(!text.contains("slot:ci"), "{text}");
}

#[tokio::test]
async fn acquire_waits_for_a_running_order_and_is_granted_when_it_ends() {
    let h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    let mut alex = h.local_hub("alex").await;
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Waiting);
    hook.quiet().await;
    end_j1(&r).await;
    assert_eq!(granted(&mut hook).await.name, "ci");
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Held);
}

#[tokio::test]
async fn a_slot_is_ordered_by_the_priority_rules_like_an_order() {
    let h = Harness::start(&format!("{CAROL_CI}{CI_FIRST}"));
    let (r, _agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "a", 3600).await;
    added(&mut alex, "b", 3600).await;
    alex.send(&acquire("a")).await;
    assert!(alex.sync().await.is_empty());
    let mut carol = h.local_hub("carol").await;
    carol.send(&acquire("b")).await;
    assert!(carol.sync().await.is_empty());
    end_j1(&r).await;
    assert_eq!(granted(&mut carol).await.name, "b");
    alex.quiet().await;
    assert!(released(&mut carol, "b").await);
    assert_eq!(granted(&mut alex).await.name, "a");
}

#[tokio::test]
async fn a_slot_registered_with_a_label_is_ordered_by_the_rules_of_that_label() {
    let h = Harness::start(CI_FIRST);
    let (r, _agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "a", 3600).await;
    added_labelled(&mut alex, "b", "ci").await;
    alex.send(&acquire("a")).await;
    assert!(alex.sync().await.is_empty());
    let mut second = h.local_hub("alex").await;
    second.send(&acquire("b")).await;
    assert!(second.sync().await.is_empty());
    end_j1(&r).await;
    assert_eq!(granted(&mut second).await.name, "b");
    alex.quiet().await;
    assert!(released(&mut second, "b").await);
    assert_eq!(granted(&mut alex).await.name, "a");
}

#[tokio::test]
async fn waiting_and_held_slots_report_their_label_and_priority() {
    let h = Harness::start(CI_FIRST);
    let (r, mut agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added_labelled(&mut alex, "b", "ci").await;
    alex.send(&acquire("b")).await;
    assert!(alex.sync().await.is_empty());
    let view = status_of(
        agent
            .read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(view.waiting_slots.len(), 1, "{view:?}");
    assert_eq!(view.waiting_slots[0].client_label.as_deref(), Some("ci"));
    assert_eq!(view.waiting_slots[0].priority, Some(50));
    end_j1(&r).await;
    assert_eq!(granted(&mut alex).await.name, "b");
    let view = status_of(
        agent
            .read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(view.slots[0].client_label.as_deref(), Some("ci"));
    assert_eq!(view.slots[0].priority, Some(50));
    labelled(&mut alex, "b", None).await;
    let view = status_of(
        agent
            .read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(view.slots[0].client_label.as_deref(), Some("ci"));
    assert_eq!(view.slots[0].priority, Some(50));
}

fn history_ids(reply: ReadReply) -> Vec<(JobId, JobState)> {
    match reply {
        ReadReply::History { jobs, .. } => jobs.into_iter().map(|j| (j.job, j.state)).collect(),
        other => panic!("expected history, got {other:?}"),
    }
}

async fn history_of(c: &mut Conn, kind: Option<RunKind>) -> Vec<(JobId, JobState)> {
    history_ids(
        c.read(ReadRequest::History(HistoryFilter {
            kind,
            ..HistoryFilter::default()
        }))
        .await,
    )
}

#[tokio::test]
async fn a_released_slot_is_a_passed_history_record_that_the_kind_filter_selects() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    h.clock.advance(Duration::from_secs(20));
    assert!(released(&mut hook, "ci").await);
    let mut alex = h.local_hub("alex").await;
    let all = history_of(&mut alex, None).await;
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(all[0].0 .0.starts_with("ci (slot @"), "{all:?}");
    assert_eq!(all[0].1, JobState::Passed);
    assert_eq!(history_of(&mut alex, Some(RunKind::Slot)).await, all);
    assert!(history_of(&mut alex, Some(RunKind::Order)).await.is_empty());
}

#[tokio::test]
async fn stats_count_the_wait_for_a_slot_as_wait_and_the_hold_as_the_run() {
    let h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    h.clock.advance(Duration::from_secs(5));
    end_j1(&r).await;
    granted(&mut hook).await;
    h.clock.advance(Duration::from_secs(20));
    assert!(released(&mut hook, "ci").await);
    let mut alex = h.local_hub("alex").await;
    let ReadReply::Stats(stats) = alex.read(ReadRequest::Stats(StatsFilter::default())).await
    else {
        panic!("stats")
    };
    let slot = stats
        .profiles
        .iter()
        .find(|p| p.profile.is_empty())
        .expect("the slot is counted");
    assert_eq!(slot.runs, 1, "{stats:?}");
    assert_eq!(slot.wait_ms.median, Some(5_000), "{slot:?}");
    assert_eq!(slot.duration_ms.median, Some(20_000), "{slot:?}");
}

#[tokio::test]
async fn a_slot_cut_by_its_ttl_is_a_timeout_history_record() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 60).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    h.clock.advance(Duration::from_secs(90));
    h.poke().await;
    let mut alex = h.local_hub("alex").await;
    let all = history_of(&mut alex, Some(RunKind::Slot)).await;
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].1, JobState::Timeout);
}

#[tokio::test]
async fn a_hook_that_asks_is_told_its_place_and_the_holders_and_one_that_does_not_is_not() {
    let h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let mut asking = h.local_hub("alex").await;
    added(&mut asking, "a", 3600).await;
    asking
        .send(&HubToBroker::SlotAcquire(SlotAcquire {
            name: "a".into(),
            progress: true,
            job: None,
        }))
        .await;
    let told = match asking.hub().await {
        BrokerToHub::SlotWaiting(w) => w,
        other => panic!("expected slot_waiting, got {other:?}"),
    };
    assert_eq!((told.position, told.of), (1, 1), "{told:?}");
    assert!(
        told.holders
            .iter()
            .any(|t| t.starts_with("job of agent, running")),
        "{told:?}"
    );
    assert!(told.reason.is_some(), "{told:?}");
    let mut quiet = h.local_hub("alex").await;
    added(&mut quiet, "b", 3600).await;
    quiet.send(&acquire("b")).await;
    assert!(quiet.sync().await.is_empty());
    end_j1(&r).await;
    loop {
        match asking.hub().await {
            BrokerToHub::SlotWaiting(_) => continue,
            BrokerToHub::SlotGranted(g) => {
                assert_eq!(g.name, "a");
                break;
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[tokio::test]
async fn adding_a_registration_again_without_a_label_keeps_its_label() {
    let h = Harness::start(CI_FIRST);
    let (r, _agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "a", 3600).await;
    added_labelled(&mut alex, "b", "ci").await;
    added(&mut alex, "b", 3600).await;
    alex.send(&acquire("a")).await;
    assert!(alex.sync().await.is_empty());
    let mut second = h.local_hub("alex").await;
    second.send(&acquire("b")).await;
    assert!(second.sync().await.is_empty());
    end_j1(&r).await;
    assert_eq!(granted(&mut second).await.name, "b");
    alex.quiet().await;
}

#[tokio::test]
async fn the_label_of_a_registration_is_set_and_cleared_by_a_command() {
    let h = Harness::start(CI_FIRST);
    let (r, _agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "a", 3600).await;
    added(&mut alex, "b", 3600).await;
    labelled(&mut alex, "b", Some("ci")).await;
    labelled(&mut alex, "b", None).await;
    labelled(&mut alex, "b", Some("ci")).await;
    alex.send(&acquire("a")).await;
    assert!(alex.sync().await.is_empty());
    let mut second = h.local_hub("alex").await;
    second.send(&acquire("b")).await;
    assert!(second.sync().await.is_empty());
    labelled(&mut alex, "b", None).await;
    end_j1(&r).await;
    assert_eq!(granted(&mut alex).await.name, "a");
    second.quiet().await;
}

#[tokio::test]
async fn labelling_an_unknown_runner_is_refused() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    let e = refused(
        &mut alex,
        &HubToBroker::UnmanagedLabel(UnmanagedLabel {
            name: "nobody".into(),
            label: Some("ci".into()),
        }),
    )
    .await;
    assert_eq!(e.code, ProtocolErrorCode::Malformed);
}

#[tokio::test]
async fn closing_the_connection_of_a_waiting_slot_removes_it() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    let mut hook = h.local_hub("alex").await;
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Waiting);
    hook.close().await;
    until_log(&h.log, "the waiting slot is dropped", || {
        h.log.records().iter().any(|r| r.message == DROPPED)
    })
    .await;
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn release_frees_the_pool_and_an_unheld_release_answers_held_false() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    agent.send(&order("j1", req(512, 1, 600))).await;
    assert!(agent.accepted().await.waiting.is_some());
    assert!(released(&mut hook, "ci").await);
    assert_eq!(r.assign().await.job, JobId("j1".into()));
    assert!(!released(&mut hook, "ci").await);
    assert!(!released(&mut hook, "nobody").await);
    assert!(h.store.reserves().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_held_slot_lapses_after_its_ttl_on_the_manual_clock() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 60).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    agent.send(&order("j1", req(512, 1, 600))).await;
    assert!(agent.accepted().await.waiting.is_some());
    for _ in 0..3 {
        h.clock.advance(Duration::from_secs(21));
        h.heartbeat(&r, "r1").await;
    }
    h.poke().await;
    assert_eq!(r.assign().await.job, JobId("j1".into()));
    assert!(h.store.reserves().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_held_slot_survives_a_broker_restart_until_its_ttl() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    h.clock.advance(Duration::from_secs(10));
    let again = h.restart().await;
    let mut alex = again.local_hub("alex").await;
    let (info, u) = unmanaged_of(&mut alex, "ci").await.expect("registered");
    assert_eq!(u.state, UnmanagedState::Held);
    assert_eq!(info.busy, Some(true));
    let (_, pools) = listing(&mut alex).await;
    assert_eq!(pools[0].mem_free_mb, 0);
    again.clock.advance(Duration::from_secs(3600));
    let later = again.restart().await;
    let mut alex = later.local_hub("alex").await;
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn acquire_again_for_a_held_name_restarts_the_ttl() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 60).await;
    hook.send(&acquire("ci")).await;
    assert_eq!(
        granted(&mut hook).await.expires_at,
        Timestamp(START).plus_secs(60)
    );
    h.clock.advance(Duration::from_secs(40));
    hook.send(&acquire("ci")).await;
    let again = Timestamp(START).plus_secs(100);
    assert_eq!(granted(&mut hook).await.expires_at, again);
    let rows = h.store.reserves().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].expires_at, again);
}

async fn two_waiting_hooks(h: &Harness) -> (Conn, Conn) {
    let mut first = h.local_hub("alex").await;
    added(&mut first, "ci", 3600).await;
    first.send(&acquire("ci")).await;
    assert!(first.sync().await.is_empty());
    h.clock.advance(Duration::from_secs(10));
    let mut second = h.local_hub("alex").await;
    second.send(&acquire("ci")).await;
    assert!(second.sync().await.is_empty());
    (first, second)
}

async fn waiting_since(c: &mut Conn) -> Vec<Timestamp> {
    status_of(c.read(ReadRequest::Status(StatusFilter::default())).await)
        .waiting_slots
        .iter()
        .map(|w| w.waiting_since)
        .collect()
}

#[tokio::test]
async fn every_waiting_request_of_a_name_is_answered_by_the_one_grant() {
    let h = Harness::start("");
    let (r, mut agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    assert!(first.sync().await.is_empty(), "the first keeps waiting");
    assert_eq!(waiting_since(&mut agent).await, [Timestamp(START)]);
    end_j1(&r).await;
    let one = granted(&mut first).await;
    let other = granted(&mut second).await;
    assert_eq!(one, other);
    assert_eq!(one.expires_at, Timestamp(START).plus_secs(10 + 3600));
    assert_eq!(h.store.reserves().await.unwrap().len(), 1);
    assert!(waiting_since(&mut agent).await.is_empty());
    assert!(first.sync().await.is_empty(), "one reply only");
    assert!(second.sync().await.is_empty(), "one reply only");
}

#[tokio::test]
async fn every_waiting_request_of_a_name_is_told_what_it_waits_for() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    let ask = HubToBroker::SlotAcquire(SlotAcquire {
        name: "ci".into(),
        progress: true,
        job: None,
    });
    let mut first = h.local_slot("alex").await;
    first.send(&ask).await;
    let BrokerToHub::SlotWaiting(told) = first.hub().await else {
        panic!("the first hook is told its place")
    };
    assert_eq!((told.position, told.of, told.waited_s), (1, 1, 0));
    h.clock.advance(Duration::from_secs(10));
    let mut second = h.local_slot("alex").await;
    second.send(&ask).await;
    let BrokerToHub::SlotWaiting(told) = second.hub().await else {
        panic!("the second hook is told its place")
    };
    assert_eq!((told.position, told.of, told.waited_s), (1, 1, 0));
}

#[tokio::test]
async fn a_request_withdrawn_on_its_connection_leaves_the_others_waiting() {
    let h = Harness::start("");
    let (r, mut agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    assert!(!released(&mut first, "ci").await);
    assert!(second.sync().await.is_empty(), "the second keeps waiting");
    let own = Timestamp(START).plus_secs(10);
    assert_eq!(waiting_since(&mut agent).await, [own]);
    end_j1(&r).await;
    assert_eq!(granted(&mut second).await.name, "ci");
    assert!(first.sync().await.is_empty());
}

#[tokio::test]
async fn a_closed_connection_drops_only_its_own_waiting_request() {
    let h = Harness::start("");
    let (r, mut agent) = busy_runner(&h).await;
    let (first, mut second) = two_waiting_hooks(&h).await;
    first.close().await;
    until_log(&h.log, "the waiting slot is dropped", || {
        h.log.records().iter().any(|r| r.message == DROPPED)
    })
    .await;
    assert!(second.sync().await.is_empty(), "the second keeps waiting");
    let own = Timestamp(START).plus_secs(10);
    assert_eq!(waiting_since(&mut agent).await, [own]);
    end_j1(&r).await;
    assert_eq!(granted(&mut second).await.name, "ci");
}

#[tokio::test]
async fn a_release_from_another_connection_ends_every_waiting_request() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    let mut completed = h.local_slot("alex").await;
    assert!(!released(&mut completed, "ci").await);
    for hook in [&mut first, &mut second] {
        let d = denied(hook).await;
        assert!(d.message.contains("released") && d.released, "{d:?}");
    }
    assert_eq!(state_of(&mut first, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn removing_the_registration_denies_every_waiting_request() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&remove("ci")).await;
    assert!(matches!(alex.hub().await, BrokerToHub::UnmanagedDone(_)));
    for hook in [&mut first, &mut second] {
        let d = denied(hook).await;
        assert!(d.message.contains("was removed") && !d.released, "{d:?}");
    }
}

#[tokio::test]
async fn a_failed_grant_denies_every_waiting_request_of_the_name() {
    let h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    FaultyStore::set(&h.faults.fail_reserve);
    end_j1(&r).await;
    for hook in [&mut first, &mut second] {
        let d = denied(hook).await;
        assert!(
            d.message.contains("could not record the grant") && !d.released,
            "{d:?}"
        );
    }
    FaultyStore::clear(&h.faults.fail_reserve);
    assert_eq!(state_of(&mut first, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn a_late_withdrawal_keeps_the_slot_that_another_request_was_granted() {
    let h = Harness::start("");
    let (r, mut agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    end_j1(&r).await;
    granted(&mut first).await;
    granted(&mut second).await;
    assert!(!released(&mut first, "ci").await);
    assert_eq!(state_of(&mut agent, "ci").await, UnmanagedState::Held);
    assert!(released(&mut second, "ci").await);
    assert_eq!(state_of(&mut agent, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn a_repeated_late_withdrawal_keeps_the_slot_of_the_other_request() {
    let h = Harness::start("");
    let (r, mut agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    end_j1(&r).await;
    granted(&mut first).await;
    granted(&mut second).await;
    for _ in 0..2 {
        assert!(!released(&mut first, "ci").await);
        assert_eq!(state_of(&mut agent, "ci").await, UnmanagedState::Held);
    }
    assert!(released(&mut second, "ci").await);
    assert_eq!(state_of(&mut agent, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn a_withdrawn_request_that_acquires_again_holds_the_slot_again() {
    let h = Harness::start("");
    let (r, mut agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    end_j1(&r).await;
    granted(&mut first).await;
    granted(&mut second).await;
    assert!(!released(&mut first, "ci").await);
    first.send(&acquire("ci")).await;
    granted(&mut first).await;
    assert!(!released(&mut second, "ci").await);
    assert_eq!(state_of(&mut agent, "ci").await, UnmanagedState::Held);
    assert!(released(&mut first, "ci").await);
    assert_eq!(state_of(&mut agent, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn a_late_withdrawal_keeps_the_slot_that_a_later_acquire_renewed() {
    let h = Harness::start("");
    let mut first = h.local_hub("alex").await;
    added(&mut first, "ci", 3600).await;
    first.send(&acquire("ci")).await;
    granted(&mut first).await;
    let mut later = h.local_slot("alex").await;
    later.send(&acquire("ci")).await;
    granted(&mut later).await;
    assert!(!released(&mut first, "ci").await);
    assert_eq!(state_of(&mut first, "ci").await, UnmanagedState::Held);
    assert!(released(&mut later, "ci").await);
    assert_eq!(state_of(&mut first, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn a_withdrawal_after_a_restart_keeps_the_slot_that_was_held_before_it() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    let h = h.restart().await;
    let mut late = h.local_hub("alex").await;
    late.send(&acquire("ci")).await;
    granted(&mut late).await;
    assert!(!released(&mut late, "ci").await);
    assert_eq!(state_of(&mut late, "ci").await, UnmanagedState::Held);
    let mut completed = h.local_slot("alex").await;
    assert!(released(&mut completed, "ci").await);
}

#[tokio::test]
async fn a_job_that_ends_after_a_restart_releases_the_slot_it_held_before_it() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire_for("old")).await;
    granted(&mut hook).await;
    let h = h.restart().await;
    let mut completed = h.local_slot("alex").await;
    assert!(released_for(&mut completed, "old").await);
}

async fn waits_of_two_jobs(h: &Harness) -> (Conn, Conn) {
    let mut old = h.local_hub("alex").await;
    added(&mut old, "ci", 3600).await;
    old.send(&acquire_for("old")).await;
    assert!(old.sync().await.is_empty());
    let mut new = h.local_hub("alex").await;
    new.send(&acquire_for("new")).await;
    assert!(new.sync().await.is_empty());
    (old, new)
}

#[tokio::test]
async fn the_end_of_one_job_leaves_the_waiting_request_of_another() {
    let h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let (mut old, mut new) = waits_of_two_jobs(&h).await;
    let mut completed = h.local_slot("alex").await;
    assert!(!released_for(&mut completed, "old").await);
    assert!(denied(&mut old).await.released);
    assert!(new.sync().await.is_empty(), "the other job keeps waiting");
    end_j1(&r).await;
    assert_eq!(granted(&mut new).await.name, "ci");
}

#[tokio::test]
async fn the_end_of_one_job_keeps_the_slot_that_another_was_granted_too() {
    let h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let (mut old, mut new) = waits_of_two_jobs(&h).await;
    end_j1(&r).await;
    granted(&mut old).await;
    granted(&mut new).await;
    let mut completed = h.local_slot("alex").await;
    for _ in 0..2 {
        assert!(!released_for(&mut completed, "old").await);
        assert_eq!(state_of(&mut new, "ci").await, UnmanagedState::Held);
    }
    assert!(released_for(&mut completed, "new").await);
    assert_eq!(state_of(&mut new, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn the_end_of_an_unknown_job_releases_nothing_of_a_known_one() {
    let h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire_for("new")).await;
    granted(&mut hook).await;
    let mut completed = h.local_slot("alex").await;
    assert!(!released_for(&mut completed, "old").await);
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Held);
    assert!(
        released(&mut completed, "ci").await,
        "a release that names no job ends the hold"
    );
}

#[tokio::test]
async fn the_end_of_a_job_also_ends_a_request_that_names_none() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    let mut completed = h.local_slot("alex").await;
    assert!(!released_for(&mut completed, "old").await);
    for hook in [&mut first, &mut second] {
        assert!(denied(hook).await.released);
    }
}

#[tokio::test]
async fn a_request_withdrawn_from_a_shared_slot_takes_its_time_to_live_with_it() {
    let h = Harness::start("");
    let mut old = h.local_hub("alex").await;
    added(&mut old, "ci", 3600).await;
    old.send(&acquire_for("old")).await;
    granted(&mut old).await;
    h.clock.advance(Duration::from_secs(100));
    let mut new = h.local_slot("alex").await;
    new.send(&acquire_for("new")).await;
    let until = Timestamp(START).plus_secs(3600);
    assert_eq!(granted(&mut new).await.expires_at, until.plus_secs(100));
    assert!(!released_for(&mut new, "new").await);
    assert_eq!(h.store.reserves().await.unwrap()[0].expires_at, until);
}

#[tokio::test]
async fn the_end_of_the_next_job_frees_the_slot_of_a_job_that_never_released_it() {
    let h = Harness::start("");
    let mut killed = h.local_hub("alex").await;
    added(&mut killed, "ci", 3600).await;
    killed.send(&acquire_for("killed")).await;
    granted(&mut killed).await;
    let mut next = h.local_hub("alex").await;
    next.send(&acquire_for("next")).await;
    granted(&mut next).await;
    let mut completed = h.local_slot("alex").await;
    assert!(released_for(&mut completed, "next").await);
    assert_eq!(state_of(&mut next, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn the_end_of_a_job_ends_the_waiting_request_of_an_older_one() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let (mut old, mut new) = waits_of_two_jobs(&h).await;
    let mut completed = h.local_slot("alex").await;
    assert!(!released_for(&mut completed, "new").await);
    for hook in [&mut old, &mut new] {
        assert!(denied(hook).await.released);
    }
}

async fn slot_shared_by_two_jobs(h: &Harness) -> (Conn, Conn) {
    let (r, _agent) = busy_runner(h).await;
    let (mut old, mut new) = waits_of_two_jobs(h).await;
    end_j1(&r).await;
    granted(&mut old).await;
    granted(&mut new).await;
    (old, new)
}

async fn only_the_newer_job_ends_the_hold(h: &Harness, new: &mut Conn) {
    let mut completed = h.local_slot("alex").await;
    assert!(!released_for(&mut completed, "old").await);
    assert_eq!(state_of(new, "ci").await, UnmanagedState::Held);
    assert!(released_for(&mut completed, "new").await);
    let holds = history_of(new, Some(RunKind::Slot)).await;
    assert_eq!(holds.len(), 1, "one record of one hold: {holds:?}");
}

#[tokio::test]
async fn a_failed_release_keeps_whom_the_slot_was_granted_to() {
    let h = Harness::start("");
    let (_old, mut new) = slot_shared_by_two_jobs(&h).await;
    let mut completed = h.local_hub("alex").await;
    FaultyStore::set(&h.faults.fail_reserve);
    completed
        .send(&HubToBroker::SlotRelease(SlotRelease {
            name: "ci".into(),
            job: Some("new".into()),
        }))
        .await;
    assert!(denied(&mut completed)
        .await
        .message
        .contains("the slot stays held"));
    FaultyStore::clear(&h.faults.fail_reserve);
    only_the_newer_job_ends_the_hold(&h, &mut new).await;
}

#[tokio::test]
async fn a_failed_remove_keeps_whom_the_slot_was_granted_to() {
    let h = Harness::start("");
    let (_old, mut new) = slot_shared_by_two_jobs(&h).await;
    let mut alex = h.local_hub("alex").await;
    FaultyStore::set(&h.faults.fail_reserve);
    refused(&mut alex, &remove("ci")).await;
    FaultyStore::clear(&h.faults.fail_reserve);
    only_the_newer_job_ends_the_hold(&h, &mut new).await;
}

#[tokio::test]
async fn an_older_job_that_asks_again_stays_older() {
    let h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let (old, mut new) = waits_of_two_jobs(&h).await;
    old.close().await;
    until_log(&h.log, "the waiting slot is dropped", || {
        h.log.records().iter().any(|r| r.message == DROPPED)
    })
    .await;
    let mut again = h.local_hub("alex").await;
    again.send(&acquire_for("old")).await;
    assert!(again.sync().await.is_empty());
    let mut completed = h.local_slot("alex").await;
    assert!(!released_for(&mut completed, "old").await);
    assert!(denied(&mut again).await.released);
    assert!(new.sync().await.is_empty(), "the newer job keeps waiting");
    end_j1(&r).await;
    assert_eq!(granted(&mut new).await.name, "ci");
}

#[tokio::test]
async fn the_end_of_a_job_leaves_a_later_request_that_names_none() {
    let h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let mut old = h.local_hub("alex").await;
    added(&mut old, "ci", 3600).await;
    old.send(&acquire_for("old")).await;
    assert!(old.sync().await.is_empty());
    let mut later = h.local_hub("alex").await;
    later.send(&acquire("ci")).await;
    assert!(later.sync().await.is_empty());
    let mut completed = h.local_slot("alex").await;
    assert!(!released_for(&mut completed, "old").await);
    assert!(denied(&mut old).await.released);
    assert!(later.sync().await.is_empty(), "the later one keeps waiting");
    end_j1(&r).await;
    assert_eq!(granted(&mut later).await.name, "ci");
}

#[tokio::test]
async fn a_hook_that_reconnected_and_gives_up_leaves_nothing_of_its_job() {
    let h = Harness::start("");
    let mut first = h.local_hub("alex").await;
    added(&mut first, "ci", 3600).await;
    first.send(&acquire_for("new")).await;
    granted(&mut first).await;
    let mut again = h.local_slot("alex").await;
    again.send(&acquire_for("new")).await;
    granted(&mut again).await;
    assert!(released_for(&mut again, "new").await);
    assert_eq!(state_of(&mut first, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn the_release_of_a_finished_job_ends_a_slot_granted_to_several_requests() {
    let h = Harness::start("");
    let (r, mut agent) = busy_runner(&h).await;
    let (mut first, mut second) = two_waiting_hooks(&h).await;
    end_j1(&r).await;
    granted(&mut first).await;
    granted(&mut second).await;
    let mut completed = h.local_slot("alex").await;
    assert!(released(&mut completed, "ci").await);
    assert_eq!(state_of(&mut agent, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn remove_answers_with_the_stored_directory() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    alex.send(&remove("ci")).await;
    match alex.hub().await {
        BrokerToHub::UnmanagedDone(d) => {
            assert_eq!(d.name, "ci");
            assert_eq!(d.dir.as_deref(), Some("/opt/actions-runner"));
        }
        other => panic!("expected unmanaged_done, got {other:?}"),
    }
}

#[tokio::test]
async fn remove_drops_waiting_and_held_slots() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    let mut hook = h.local_slot("alex").await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    agent.send(&order("j1", req(512, 1, 600))).await;
    assert!(agent.accepted().await.waiting.is_some());
    alex.send(&remove("ci")).await;
    assert!(matches!(alex.hub().await, BrokerToHub::UnmanagedDone(_)));
    assert_eq!(r.assign().await.job, JobId("j1".into()));
    assert!(unmanaged_of(&mut alex, "ci").await.is_none());
    assert!(h.store.reserves().await.unwrap().is_empty());
    assert!(h.store.unmanaged().await.unwrap().is_empty());
    added(&mut alex, "ci", 3600).await;
    let mut waiting = h.local_hub("alex").await;
    waiting.send(&acquire("ci")).await;
    assert!(waiting.sync().await.is_empty());
    alex.send(&remove("ci")).await;
    assert!(matches!(alex.hub().await, BrokerToHub::UnmanagedDone(_)));
    assert!(matches!(
        waiting.hub().await,
        BrokerToHub::SlotDenied(SlotDenied { .. })
    ));
    assert!(unmanaged_of(&mut alex, "ci").await.is_none());
    refused(&mut alex, &remove("ci")).await;
}

#[tokio::test]
async fn hooks_seen_is_recorded_on_acquire_and_release() {
    let h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    h.clock.advance(Duration::from_secs(5));
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    let (_, u) = unmanaged_of(&mut hook, "ci").await.expect("registered");
    assert_eq!(u.hooks_seen_at, Some(Timestamp(START).plus_secs(5)));
    assert_eq!(u.last_hook.as_deref(), Some("acquire"));
    h.clock.advance(Duration::from_secs(5));
    assert!(released(&mut hook, "ci").await);
    let (_, u) = unmanaged_of(&mut hook, "ci").await.expect("registered");
    assert_eq!(u.hooks_seen_at, Some(Timestamp(START).plus_secs(10)));
    assert_eq!(u.last_hook.as_deref(), Some("release"));
    let rows = h.store.unmanaged().await.unwrap();
    assert_eq!(rows[0].last_hook.as_deref(), Some("release"));
}

#[tokio::test]
async fn a_joined_hub_cannot_take_a_slot_or_register() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 60).await;
    let mut member = h.member_hub("laptop", "agent", "10.0.0.20").await;
    for msg in [acquire("ci"), release("ci"), add("other", 60), remove("ci")] {
        let e = refused(&mut member, &msg).await;
        assert_eq!(e.code, ProtocolErrorCode::Unauthorized, "{msg:?}");
    }
    let rows = h.store.unmanaged().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "ci");
}

#[tokio::test]
async fn fits_list_a_virtual_runner_as_not_suitable_and_explain_leaves_it_out() {
    let h = Harness::start("");
    let (_r, mut agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    agent.send(&order("j2", req(512, 1, 600))).await;
    assert!(agent.accepted().await.waiting.is_some());
    let ReadReply::Explain { text, fits, .. } = agent.read(explain_of("j2")).await else {
        panic!("explain")
    };
    let fits = fits.expect("fits of a queued order");
    let ci = fits.iter().find(|f| f.runner == "ci").expect("listed");
    assert!(!ci.fits);
    assert!(ci.reasons.iter().any(|r| r.contains("slot")), "{ci:?}");
    assert!(
        !text.contains("ci: the runner takes only the slot"),
        "{text}"
    );
    assert!(!text.contains("runners that do not suit it: ci"), "{text}");
}

#[tokio::test]
async fn a_release_of_a_waiting_name_answers_the_waiting_connection() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    let mut hook = h.local_hub("alex").await;
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    assert!(!released(&mut alex, "ci").await);
    assert!(denied(&mut hook).await.message.contains("released"));
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn add_takes_over_an_old_reservation_of_the_same_name() {
    let h = legacy(&Harness::start(""), partial("ci"), 3600).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    assert!(h.store.reserves().await.unwrap().is_empty());
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Unknown);
    let (_, pools) = listing(&mut alex).await;
    assert_eq!(pools[0].mem_free_mb, 16384);
}

#[tokio::test]
async fn acquire_leaves_a_plain_reservation_of_the_name_alone_and_waits_for_it() {
    let h = Harness::start("");
    added(&mut h.local_hub("alex").await, "ci", 3600).await;
    let h = legacy(&h, partial("ci"), 30).await;
    let mut hook = h.local_hub("alex").await;
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    let rows = h.store.reserves().await.unwrap();
    assert_eq!((rows[0].mem_mb, rows[0].slot), (1000, false));
    h.clock.advance(Duration::from_secs(30));
    h.poke().await;
    assert_eq!(
        granted(&mut hook).await.expires_at,
        Timestamp(START).plus_secs(30 + 3600)
    );
    let rows = h.store.reserves().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].mem_mb, rows[0].cpu, rows[0].slot),
        (16384, 8, true)
    );
}

#[tokio::test]
async fn a_failed_renewal_denies_and_keeps_the_old_expiry() {
    let h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 60).await;
    hook.send(&acquire("ci")).await;
    let first = granted(&mut hook).await.expires_at;
    h.clock.advance(Duration::from_secs(10));
    FaultyStore::set(&h.faults.fail_reserve);
    hook.send(&acquire("ci")).await;
    assert!(denied(&mut hook).await.message.contains("storage failed"));
    FaultyStore::clear(&h.faults.fail_reserve);
    let (_, pools) = listing(&mut hook).await;
    assert_eq!(pools[0].reserves[0].expires_at, first);
    assert_eq!(h.store.reserves().await.unwrap()[0].expires_at, first);
}

#[tokio::test]
async fn a_failed_release_denies_and_the_slot_stays_held() {
    let h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    FaultyStore::set(&h.faults.fail_reserve);
    hook.send(&release("ci")).await;
    assert!(denied(&mut hook).await.message.contains("storage failed"));
    FaultyStore::clear(&h.faults.fail_reserve);
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Held);
    assert_eq!(h.store.reserves().await.unwrap().len(), 1);
    assert!(released(&mut hook, "ci").await);
}

#[tokio::test]
async fn a_failed_remove_answers_an_error_and_keeps_the_registration() {
    let h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    FaultyStore::set(&h.faults.fail_reserve);
    let e = refused(&mut hook, &remove("ci")).await;
    assert_eq!(e.code, ProtocolErrorCode::Unavailable);
    FaultyStore::clear(&h.faults.fail_reserve);
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Held);
    assert_eq!(h.store.reserves().await.unwrap().len(), 1);
    FaultyStore::set(&h.faults.fail_unmanaged);
    let e = refused(&mut hook, &remove("ci")).await;
    assert_eq!(e.code, ProtocolErrorCode::Unavailable);
    assert!(
        e.message.contains("released but the registration remains"),
        "{}",
        e.message
    );
    FaultyStore::clear(&h.faults.fail_unmanaged);
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Idle);
    assert_eq!(h.store.unmanaged().await.unwrap().len(), 1);
    assert!(h.store.reserves().await.unwrap().is_empty());
    let (_, pools) = listing(&mut hook).await;
    assert!(pools[0].reserves.is_empty());
}

#[tokio::test]
async fn a_runner_cannot_take_the_name_of_an_unmanaged_runner() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    let key = h.seed("ci", MachineKind::Runner, "").await;
    let mut joined = h.dial(member_peer(&key, "10.0.0.7")).await;
    let mut local = h.connect_local("alex").await;
    for conn in [&mut joined, &mut local] {
        conn.send(&hello("ci", Some(linux()))).await;
        match conn.hub().await {
            BrokerToHub::Error(e) => {
                assert_eq!(e.code, ProtocolErrorCode::NameTaken);
                assert!(e.message.contains("unmanaged runner"), "{}", e.message);
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn on_one_connection_a_later_request_answers_the_wait_it_replaces() {
    let h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    assert!(!released(&mut hook, "ci").await);
    hook.quiet().await;
}

#[tokio::test]
async fn release_leaves_a_partial_reservation_of_the_name_alone() {
    let h = Harness::start("");
    added(&mut h.local_hub("alex").await, "ci", 3600).await;
    let h = legacy(&h, partial("ci"), 3600).await;
    let mut hook = h.local_hub("alex").await;
    assert!(!released(&mut hook, "ci").await);
    let rows = h.store.reserves().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].mem_mb, 1000);
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn a_failed_add_says_what_was_done() {
    let h = legacy(&Harness::start(""), partial("ci"), 3600).await;
    let mut alex = h.local_hub("alex").await;
    FaultyStore::set(&h.faults.fail_unmanaged);
    let e = refused(&mut alex, &add("ci", 3600)).await;
    assert!(e.message.contains("nothing changed"), "{}", e.message);
    FaultyStore::clear(&h.faults.fail_unmanaged);
    assert!(unmanaged_of(&mut alex, "ci").await.is_none());
    assert!(h.store.unmanaged().await.unwrap().is_empty());
    assert_eq!(h.store.reserves().await.unwrap().len(), 1);
    FaultyStore::set(&h.faults.fail_reserve);
    let e = refused(&mut alex, &add("ci", 3600)).await;
    assert_eq!(e.code, ProtocolErrorCode::Unavailable);
    assert!(
        e.message
            .contains("is registered, but its old reservation could not be removed"),
        "{}",
        e.message
    );
    FaultyStore::clear(&h.faults.fail_reserve);
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Unknown);
    assert_eq!(h.store.unmanaged().await.unwrap().len(), 1);
    assert_eq!(h.store.reserves().await.unwrap().len(), 1);
    let (_, pools) = listing(&mut alex).await;
    assert_eq!(pools[0].reserves.len(), 1);
}

#[tokio::test]
async fn a_held_slot_is_released_after_the_pool_was_resized() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    h.handle
        .reload_policy(&format!("[pool]\nmem_mb = 8192\ncpu = 4\n{USERS}"))
        .await
        .unwrap();
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    agent.send(&order("j1", req(512, 1, 600))).await;
    assert!(agent.accepted().await.waiting.is_some());
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Held);
    assert!(released(&mut hook, "ci").await);
    assert_eq!(r.assign().await.job, JobId("j1".into()));
    assert!(h.store.reserves().await.unwrap().is_empty());
}

#[tokio::test]
async fn adding_a_registration_again_keeps_its_held_slot() {
    let h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    added(&mut hook, "ci", 7200).await;
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Held);
    assert!(h.store.reserves().await.unwrap()[0].slot);
}

#[tokio::test]
async fn a_held_slot_holds_the_pool_grown_by_a_reload() {
    let h = Harness::start("");
    let _r = h
        .member_runner("r1", "10.0.0.7", caps(&["linux"], 32768, 16))
        .await;
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    h.handle
        .reload_policy(&format!("[pool]\nmem_mb = 32768\ncpu = 16\n{USERS}"))
        .await
        .unwrap();
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    agent.send(&order("j1", req(4096, 2, 600))).await;
    assert!(agent.accepted().await.waiting.is_some());
    let (_, pools) = listing(&mut hook).await;
    assert_eq!((pools[0].mem_free_mb, pools[0].cpu_free), (0, 0));
}

#[tokio::test]
async fn a_failed_remove_without_a_held_slot_says_only_that_the_registration_remains() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    FaultyStore::set(&h.faults.fail_unmanaged);
    let e = refused(&mut alex, &remove("ci")).await;
    FaultyStore::clear(&h.faults.fail_unmanaged);
    assert_eq!(e.code, ProtocolErrorCode::Unavailable);
    assert!(
        e.message.contains("the registration of ci remains"),
        "{}",
        e.message
    );
    assert!(!e.message.contains("released"), "{}", e.message);
    assert!(unmanaged_of(&mut alex, "ci").await.is_some());
}

#[tokio::test]
async fn a_slot_only_connection_does_not_take_over_the_hub_routing() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    alex.send(&order("j1", req(512, 1, 600))).await;
    assert_eq!(alex.accepted().await.waiting, None);
    assert_eq!(r.assign().await.job, JobId("j1".into()));
    let mut hook = h.local_slot("alex").await;
    hook.send(&acquire("ci")).await;
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Waiting);
    r.send(&started("j1", 1)).await;
    assert_eq!(alex.started_notice().await.job, JobId("j1".into()));
    hook.quiet().await;
    hook.close().await;
    until_log(&h.log, "the waiting slot is dropped", || {
        h.log.records().iter().any(|r| r.message == DROPPED)
    })
    .await;
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Idle);
    r.send(&result("j1", 2, JobState::Passed, 0)).await;
    let res = loop {
        if let BrokerToHub::JobResult(x) = alex.hub().await {
            break x;
        }
    };
    assert_eq!(res.job, JobId("j1".into()));
    assert_eq!(res.state, JobState::Passed);
}

#[tokio::test]
async fn a_slot_only_connection_cannot_place_orders() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hook = h.local_slot("alex").await;
    let e = refused(&mut hook, &order("j1", req(512, 1, 600))).await;
    assert_eq!(e.code, ProtocolErrorCode::Unauthorized);
    assert!(h.job_row("local:alex", "j1").await.is_none());
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    assert_eq!(granted(&mut hook).await.name, "ci");
    assert!(released(&mut hook, "ci").await);
}

#[tokio::test]
async fn a_slot_only_hello_of_an_unlisted_user_is_refused() {
    let h = Harness::start("");
    let mut c = h.connect_local("mallory").await;
    c.send(&slot_hello("mallory")).await;
    match c.hub().await {
        BrokerToHub::Error(e) => assert_eq!(e.code, ProtocolErrorCode::Unauthorized),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_slot_only_hello_from_a_joined_hub_is_refused() {
    let h = Harness::start("");
    let key = h.seed("laptop", MachineKind::Hub, "agent").await;
    let mut c = h.dial(member_peer(&key, "10.0.0.20")).await;
    c.send(&slot_hello("laptop")).await;
    match c.hub().await {
        BrokerToHub::Error(e) => assert_eq!(e.code, ProtocolErrorCode::Unauthorized),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(c.closed().await);
}

fn held(name: &str, mem_mb: u64, cpu: u32) -> ReserveRow {
    ReserveRow {
        mem_mb,
        cpu,
        ..partial(name)
    }
}

#[tokio::test]
async fn a_legacy_reservation_row_holds_its_memory_until_it_lapses() {
    let h = legacy(&Harness::start(""), held("ci-runner-1", 12000, 4), 60).await;
    let mut r = h
        .member_runner("r1", "10.0.0.7", caps(&["linux"], 16384, 8))
        .await;
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    agent.send(&order("big", req(6000, 1, 600))).await;
    assert!(
        agent.accepted().await.waiting.is_some(),
        "12000 of 16384 MB are held"
    );
    for _ in 0..3 {
        h.clock.advance(Duration::from_secs(21));
        h.heartbeat(&r, "r1").await;
    }
    h.poke().await;
    assert_eq!(r.assign().await.job, JobId("big".into()));
    assert!(h.store.reserves().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_legacy_reservation_row_shows_in_the_pool_with_its_held_tags() {
    let mut row = held("ci-runner-1", 4096, 2);
    row.tags = vec!["android".into()];
    let h = legacy(&Harness::start(""), row, 3600).await;
    let _r = h
        .member_runner("r1", "10.0.0.7", caps(&["linux"], 16384, 8))
        .await;
    let mut alex = h.local_hub("alex").await;
    let (_, pools) = listing(&mut alex).await;
    let pool = &pools[0];
    assert_eq!(pool.mem_free_mb, 16384 - 4096);
    assert_eq!(pool.cpu_free, 8 - 2);
    assert_eq!(pool.reserves.len(), 1);
    assert_eq!(pool.reserves[0].name, "ci-runner-1");
    assert!(pool
        .held_tags
        .iter()
        .any(|t| t.tag == "android" && t.job == JobId("reserve:ci-runner-1".into())));
}

#[tokio::test]
async fn a_lapsed_legacy_reservation_row_is_dropped_at_start() {
    let h = Harness::start("");
    let h = legacy(&h, held("old", 1000, 1), 30).await;
    h.clock.advance(Duration::from_secs(60));
    let again = h.restart().await;
    again.poke().await;
    assert!(again.store.reserves().await.unwrap().is_empty());
}

fn changed(h: &mut Harness) -> Vec<String> {
    let mut names = Vec::new();
    while let Ok(e) = h.events.try_recv() {
        if let QueueEvent::RunnerChanged { name } = e.event {
            names.push(name);
        }
    }
    names
}

#[tokio::test]
async fn adding_and_removing_a_registration_announce_a_runner_change() {
    let mut h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    alex.sync().await;
    assert_eq!(changed(&mut h), ["ci"]);
    alex.send(&remove("ci")).await;
    assert!(matches!(alex.hub().await, BrokerToHub::UnmanagedDone(_)));
    alex.sync().await;
    assert_eq!(changed(&mut h), ["ci"]);
}

#[tokio::test]
async fn a_waiting_a_granted_and_a_released_slot_each_announce_a_runner_change() {
    let mut h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.sync().await;
    changed(&mut h);
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    assert_eq!(changed(&mut h), ["ci"], "the slot starts waiting");
    end_j1(&r).await;
    granted(&mut hook).await;
    hook.sync().await;
    assert_eq!(changed(&mut h), ["ci"], "the slot is granted");
    assert!(released(&mut hook, "ci").await);
    hook.sync().await;
    assert_eq!(changed(&mut h), ["ci"], "the slot is released");
}

#[tokio::test]
async fn the_lapse_of_a_held_slot_announces_a_runner_change() {
    let mut h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 30).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    hook.sync().await;
    changed(&mut h);
    h.clock.advance(Duration::from_secs(30));
    h.poke().await;
    hook.sync().await;
    assert_eq!(changed(&mut h), ["ci"]);
}

#[tokio::test]
async fn a_waiting_slot_dropped_with_its_connection_announces_a_runner_change() {
    let mut h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    let mut hook = h.local_hub("alex").await;
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    changed(&mut h);
    hook.close().await;
    until_log(&h.log, "the waiting slot is dropped", || {
        h.log.records().iter().any(|r| r.message == DROPPED)
    })
    .await;
    alex.sync().await;
    assert_eq!(changed(&mut h), ["ci"]);
}

#[tokio::test]
async fn removing_a_registration_with_a_waiting_slot_announces_one_runner_change() {
    let mut h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    let mut hook = h.local_hub("alex").await;
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    changed(&mut h);
    alex.send(&remove("ci")).await;
    assert!(matches!(alex.hub().await, BrokerToHub::UnmanagedDone(_)));
    alex.sync().await;
    assert_eq!(changed(&mut h), ["ci"]);
}

#[tokio::test]
async fn an_exclusive_tag_of_a_legacy_reservation_row_keeps_orders_with_that_tag_waiting() {
    let mut row = held("ci-runner-1", 1024, 1);
    row.exclusive = vec!["android-emulator".into()];
    let h = legacy(&Harness::start(""), row, 60).await;
    let mut tagged = caps(&["linux"], 16384, 8);
    tagged.tags.insert("android-emulator".into());
    let mut r = h.member_runner("r1", "10.0.0.7", tagged).await;
    let mut agent = h.member_hub("laptop", "agent", "10.0.0.20").await;
    let mut needs = req(512, 1, 600);
    needs.tags.insert("android-emulator".into());
    agent.send(&order("emu", needs)).await;
    assert!(agent.accepted().await.waiting.is_some());
    r.quiet().await;
    for _ in 0..3 {
        h.clock.advance(Duration::from_secs(21));
        h.heartbeat(&r, "r1").await;
    }
    h.poke().await;
    assert_eq!(r.assign().await.job, JobId("emu".into()));
}

#[tokio::test]
async fn registering_an_existing_name_again_announces_a_runner_change() {
    let mut h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    alex.sync().await;
    changed(&mut h);
    added(&mut alex, "ci", 7200).await;
    alex.sync().await;
    assert_eq!(changed(&mut h), ["ci"]);
}

#[tokio::test]
async fn releasing_a_waiting_slot_announces_a_runner_change_when_the_wait_ends() {
    let mut h = Harness::start("");
    let (_r, _agent) = busy_runner(&h).await;
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    changed(&mut h);
    assert!(!released(&mut hook, "ci").await);
    hook.sync().await;
    assert_eq!(changed(&mut h), ["ci"]);
}

#[tokio::test]
async fn a_store_failure_that_leaves_the_state_unchanged_announces_nothing() {
    let mut h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    FaultyStore::set(&h.faults.fail_unmanaged);
    refused(&mut hook, &add("ci", 3600)).await;
    hook.sync().await;
    assert!(changed(&mut h).is_empty(), "a failed add");
    FaultyStore::clear(&h.faults.fail_unmanaged);
    added(&mut hook, "ci", 3600).await;
    hook.sync().await;
    changed(&mut h);
    FaultyStore::set(&h.faults.fail_unmanaged);
    refused(&mut hook, &remove("ci")).await;
    hook.sync().await;
    FaultyStore::clear(&h.faults.fail_unmanaged);
    assert!(changed(&mut h).is_empty(), "a failed remove");
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    hook.sync().await;
    changed(&mut h);
    FaultyStore::set(&h.faults.fail_reserve);
    hook.send(&release("ci")).await;
    denied(&mut hook).await;
    hook.sync().await;
    FaultyStore::clear(&h.faults.fail_reserve);
    assert!(changed(&mut h).is_empty(), "a failed release");
}

#[tokio::test]
async fn a_failed_grant_denies_the_waiting_hook_and_announces_the_change() {
    let mut h = Harness::start("");
    let (r, _agent) = busy_runner(&h).await;
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    added(&mut hook, "ci2", 3600).await;
    let mut second = h.local_hub("alex").await;
    hook.send(&acquire("ci")).await;
    assert!(hook.sync().await.is_empty());
    second.send(&acquire("ci2")).await;
    assert!(second.sync().await.is_empty());
    changed(&mut h);
    FaultyStore::set(&h.faults.fail_reserve);
    end_j1(&r).await;
    for (name, conn) in [("ci", &mut hook), ("ci2", &mut second)] {
        let d = denied(conn).await;
        assert_eq!(d.name, name);
        assert!(
            d.message.contains("could not record the grant"),
            "{}",
            d.message
        );
        assert!(conn.sync().await.is_empty(), "{name}: one reply only");
    }
    FaultyStore::clear(&h.faults.fail_reserve);
    assert!(!changed(&mut h).is_empty());
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn the_lapse_of_an_old_reservation_row_announces_nothing() {
    let h = Harness::start("");
    added(&mut h.local_hub("alex").await, "ci", 3600).await;
    let mut h = legacy(&h, partial("ci"), 30).await;
    let mut hook = h.local_hub("alex").await;
    hook.sync().await;
    changed(&mut h);
    h.clock.advance(Duration::from_secs(30));
    h.poke().await;
    hook.sync().await;
    assert!(h.store.reserves().await.unwrap().is_empty());
    assert!(changed(&mut h).is_empty());
}

#[tokio::test]
async fn a_lapsed_slot_announces_its_change_also_when_the_store_drop_fails() {
    let mut h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 30).await;
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    hook.sync().await;
    changed(&mut h);
    FaultyStore::set(&h.faults.fail_reserve);
    FaultyStore::set(&h.faults.hold_drop);
    h.clock.advance(Duration::from_secs(30));
    let faults = h.faults.clone();
    let mut seen = h.events.resubscribe();
    let probe = async {
        tokio::time::timeout(Duration::from_secs(5), faults.drop_entered.notified())
            .await
            .expect("the store drop is attempted");
        assert!(
            matches!(
                seen.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            ),
            "the event is published only after the drop was attempted"
        );
        FaultyStore::clear(&faults.hold_drop);
        faults.drop_release.notify_one();
        let event = tokio::time::timeout(Duration::from_secs(5), seen.recv())
            .await
            .expect("the change is announced")
            .unwrap();
        assert!(matches!(event.event, QueueEvent::RunnerChanged { ref name } if name == "ci"));
    };
    tokio::join!(h.poke(), probe);
    hook.sync().await;
    FaultyStore::clear(&h.faults.fail_reserve);
    assert!(h
        .log
        .records()
        .iter()
        .any(|r| r.message == "storage failed: lapsed reservation stays in broker.db"));
    assert_eq!(changed(&mut h), ["ci"]);
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Idle);
}

#[tokio::test]
async fn a_grant_that_cannot_be_recorded_denies_the_waiting_hook() {
    let h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    FaultyStore::set(&h.faults.fail_reserve);
    hook.send(&acquire("ci")).await;
    let d = denied(&mut hook).await;
    assert!(
        d.message.contains("could not record the grant"),
        "{}",
        d.message
    );
    FaultyStore::clear(&h.faults.fail_reserve);
    assert_eq!(state_of(&mut hook, "ci").await, UnmanagedState::Idle);
    assert!(h.store.reserves().await.unwrap().is_empty());
    hook.send(&acquire("ci")).await;
    assert_eq!(granted(&mut hook).await.name, "ci");
}

#[tokio::test]
async fn re_adding_with_another_directory_is_refused_and_the_same_one_keeps_the_hook_record() {
    let h = Harness::start("");
    let mut hook = h.local_hub("alex").await;
    added(&mut hook, "ci", 3600).await;
    h.clock.advance(Duration::from_secs(5));
    hook.send(&acquire("ci")).await;
    granted(&mut hook).await;
    let other = HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "ci".into(),
        kind: UnmanagedKind::Actions,
        dir: Some("/opt/other-runner".into()),
        ttl_s: 3600,
        label: None,
        freeze: None,
    });
    let e = refused(&mut hook, &other).await;
    assert_eq!(e.code, ProtocolErrorCode::NameTaken);
    assert!(
        e.message.contains("/opt/actions-runner") && e.message.contains("unmanaged remove ci"),
        "{}",
        e.message
    );
    assert_eq!(
        h.store.unmanaged().await.unwrap()[0].dir.as_deref(),
        Some("/opt/actions-runner")
    );
    added(&mut hook, "ci", 7200).await;
    let (_, u) = unmanaged_of(&mut hook, "ci").await.expect("registered");
    assert_eq!(u.hooks_seen_at, Some(Timestamp(START).plus_secs(5)));
    assert_eq!(u.last_hook.as_deref(), Some("acquire"));
}

#[tokio::test]
async fn a_waiting_order_names_the_slot_that_holds_the_pool() {
    let h = Harness::start("");
    let (_r, _hook, mut agent) = held_with_a_waiting_order(&h, 21600).await;
    h.clock.advance(Duration::from_secs(20));
    let ReadReply::Explain { detail, text, .. } = agent.read(explain_of("j2")).await else {
        panic!("explain")
    };
    assert!(
        text.starts_with("waits for the slot of ci (held 20 s): "),
        "{text}"
    );
    let detail = detail.expect("a capacity wait has a detail");
    let slot = detail
        .blocking
        .iter()
        .find(|b| b.slot.is_some())
        .expect("the slot is among the blockers");
    assert_eq!(slot.slot.as_deref(), Some("ci"));
    assert_eq!((slot.elapsed_s, slot.timeout_s), (20, 21600));
    let view = status_of(
        agent
            .read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    let waiting = view.queue[0].detail.as_ref().expect("detail in status");
    assert_eq!(
        waiting.slot_wait().as_deref(),
        Some("waits for the slot of ci (held 20 s)")
    );
}

#[tokio::test]
async fn a_held_slot_is_a_running_row() {
    let h = Harness::start("");
    let (_r, mut hook, mut agent) = held_with_a_waiting_order(&h, 3600).await;
    h.clock.advance(Duration::from_secs(20));
    let view = status_of(
        agent
            .read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(
        view.slots,
        vec![HeldSlot {
            runner: "ci".into(),
            held_since: Timestamp(START),
            held_s: 20,
            ttl_s: 3600,
            client_label: None,
            priority: Some(0),
        }]
    );
    let filtered = StatusFilter {
        label: Some("nobody".into()),
        ..StatusFilter::default()
    };
    let view = status_of(agent.read(ReadRequest::Status(filtered)).await);
    assert!(view.slots.is_empty(), "{view:?}");
    assert!(released(&mut hook, "ci").await);
    let view = status_of(
        agent
            .read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert!(view.slots.is_empty(), "{view:?}");
}

#[tokio::test]
async fn the_bound_does_not_present_the_slot_ttl_as_the_hold() {
    let h = Harness::start("");
    let (_r, _hook, mut agent) = held_with_a_waiting_order(&h, 21600).await;
    let ReadReply::Explain { text, .. } = agent.read(explain_of("j2")).await else {
        panic!("explain")
    };
    assert!(!text.contains("no later than"), "{text}");
    assert!(
        text.contains("up to 6 h 0 min by the slot TTL, a ceiling and not a forecast"),
        "{text}"
    );
}

#[tokio::test]
async fn the_bound_with_a_slot_and_an_order_ahead_names_both_parts() {
    let h = Harness::start("");
    let (_r, _hook, mut agent) = held_with_a_waiting_order(&h, 3600).await;
    agent.send(&order("j3", req(512, 1, 900))).await;
    assert!(agent.accepted().await.waiting.is_some());
    let ReadReply::Explain { text, detail, .. } = agent.read(explain_of("j3")).await else {
        panic!("explain")
    };
    let detail = detail.expect("a capacity wait has a detail");
    assert_eq!(detail.bound_s, 3600 + 600, "{detail:?}");
    assert!(
        detail
            .blocking
            .iter()
            .any(|b| b.job == JobId("j2".into()) && !b.running && b.slot.is_none()),
        "{detail:?}"
    );
    assert!(
        text.contains("up to 1 h 10 min: 1 h 0 min of the remaining slot TTL plus 10 min of the timeouts of the jobs ahead, a ceiling and not a forecast"),
        "{text}"
    );
    assert!(!text.contains("by the slot TTL"), "{text}");
}

#[tokio::test]
async fn a_waiting_slot_is_a_waiting_row_with_what_it_waits_for() {
    let h = Harness::start("");
    let (r, mut agent) = busy_runner(&h).await;
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 3600).await;
    hook.send(&acquire("ci")).await;
    let mut alex = h.local_hub("alex").await;
    assert_eq!(state_of(&mut alex, "ci").await, UnmanagedState::Waiting);
    h.clock.advance(Duration::from_secs(30));
    let view = status_of(
        agent
            .read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert!(view.slots.is_empty(), "{view:?}");
    let [waiting] = view.waiting_slots.as_slice() else {
        panic!("one waiting slot: {view:?}")
    };
    assert_eq!(waiting.runner, "ci");
    assert_eq!(waiting.waiting_since, Timestamp(START));
    assert_eq!(waiting.waiting_s, 30);
    assert!(waiting.wait_reason.is_some(), "{waiting:?}");
    assert!(waiting.wait_code.is_some(), "{waiting:?}");
    let filtered = StatusFilter {
        label: Some("agent-1".into()),
        ..StatusFilter::default()
    };
    let view = status_of(agent.read(ReadRequest::Status(filtered)).await);
    assert!(view.waiting_slots.is_empty(), "{view:?}");
    hook.quiet().await;
    end_j1(&r).await;
    granted(&mut hook).await;
    let view = status_of(
        agent
            .read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert!(view.waiting_slots.is_empty(), "{view:?}");
    assert_eq!(view.slots.len(), 1, "{view:?}");
}

#[tokio::test]
async fn a_filtered_status_keeps_the_slot_that_blocks_a_matching_order() {
    let h = Harness::start("");
    let (_r, _hook, mut agent) = held_with_a_waiting_order(&h, 3600).await;
    let blocked = StatusFilter {
        label: Some("agent-1".into()),
        ..StatusFilter::default()
    };
    let view = status_of(agent.read(ReadRequest::Status(blocked)).await);
    assert_eq!(view.queue.len(), 1, "{view:?}");
    assert_eq!(
        view.slots
            .iter()
            .map(|s| s.runner.as_str())
            .collect::<Vec<_>>(),
        vec!["ci"],
        "{view:?}"
    );
    let unrelated = StatusFilter {
        label: Some("nobody".into()),
        ..StatusFilter::default()
    };
    let view = status_of(agent.read(ReadRequest::Status(unrelated)).await);
    assert!(view.queue.is_empty(), "{view:?}");
    assert!(view.slots.is_empty(), "{view:?}");
}

#[tokio::test]
async fn a_released_slot_counts_the_whole_pool() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "u1", 3600).await;
    hook.send(&acquire("u1")).await;
    granted(&mut hook).await;
    h.clock.advance(Duration::from_secs(20));
    assert!(released(&mut hook, "u1").await);
    let mut alex = h.local_hub("alex").await;
    let ReadReply::Load(view) = alex.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    let row = view.runners.iter().find(|r| r.runner == "u1").expect("u1");
    assert_eq!(row.load.mem_mb_ms, 16384 * 20_000);
    assert_eq!(row.load.cpu_ms, 8 * 20_000);
}

#[tokio::test]
async fn the_verdict_for_an_unmanaged_registration_says_so() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    added(&mut alex, "ci", 3600).await;
    let request = ReadRequest::Fits {
        needs: JobNeeds {
            requirements: req(512, 1, 60),
            args: Default::default(),
            bound_args: Vec::new(),
            zones_default: false,
            ran_with: None,
        },
    };
    let ReadReply::Fits { fits } = alex.read(request).await else {
        panic!("expected fits");
    };
    let mut flags: Vec<(&str, bool)> = fits
        .iter()
        .map(|f| (f.runner.as_str(), f.unmanaged))
        .collect();
    flags.sort();
    assert_eq!(flags, vec![("ci", true), ("r1", false)]);
}

async fn paused(c: &mut Conn) -> Vec<(String, String)> {
    match c.hub().await {
        BrokerToHub::Paused(set) => set
            .runners
            .into_iter()
            .map(|r| {
                assert_eq!(r.kind, UnmanagedKind::Actions);
                (r.name, r.dir)
            })
            .collect(),
        other => panic!("expected paused, got {other:?}"),
    }
}

fn of(names: &[&str]) -> Vec<(String, String)> {
    names
        .iter()
        .map(|n| (n.to_string(), "/opt/actions-runner".to_string()))
        .collect()
}

async fn watcher(h: &Harness) -> Conn {
    let c = h.local_slot("alex").await;
    c.send(&HubToBroker::WatchPaused).await;
    c
}

#[tokio::test]
async fn while_a_slot_is_held_the_runners_that_neither_hold_nor_wait_are_paused() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    for name in ["a", "b", "c"] {
        added(&mut hook, name, 3600).await;
    }
    hook.send(&HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "nowhere".into(),
        kind: UnmanagedKind::Actions,
        dir: None,
        ttl_s: 3600,
        label: None,
        freeze: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::UnmanagedDone(_)));
    let mut w = watcher(&h).await;
    assert_eq!(paused(&mut w).await, of(&[]));

    hook.send(&acquire("a")).await;
    granted(&mut hook).await;
    assert_eq!(paused(&mut w).await, of(&["b", "c"]));

    let second = h.local_slot("alex").await;
    second.send(&acquire("b")).await;
    assert_eq!(paused(&mut w).await, of(&["c"]));

    assert!(released(&mut hook, "a").await);
    assert_eq!(
        paused(&mut w).await,
        of(&["a", "c"]),
        "the slot goes to b without a moment in which nobody is paused"
    );
    let mut end = h.local_slot("alex").await;
    assert!(released(&mut end, "b").await);
    assert_eq!(paused(&mut w).await, of(&[]));
}

#[tokio::test]
async fn a_lapsed_slot_pauses_nobody() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "a", 20).await;
    added(&mut hook, "b", 20).await;
    hook.send(&acquire("a")).await;
    granted(&mut hook).await;
    let mut w = watcher(&h).await;
    assert_eq!(paused(&mut w).await, of(&["b"]));
    h.clock.advance(Duration::from_secs(20));
    assert_eq!(paused(&mut w).await, of(&[]));
}

#[tokio::test]
async fn a_registration_joins_and_leaves_the_paused_runners() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "a", 3600).await;
    hook.send(&acquire("a")).await;
    granted(&mut hook).await;
    let mut w = watcher(&h).await;
    assert_eq!(paused(&mut w).await, of(&[]));
    added(&mut hook, "b", 3600).await;
    assert_eq!(paused(&mut w).await, of(&["b"]));
    hook.send(&remove("b")).await;
    assert_eq!(paused(&mut w).await, of(&[]));
    assert!(matches!(hook.hub().await, BrokerToHub::UnmanagedDone(_)));
    added(&mut hook, "c", 3600).await;
    assert_eq!(paused(&mut w).await, of(&["c"]));
    hook.send(&remove("a")).await;
    assert_eq!(
        paused(&mut w).await,
        of(&[]),
        "the removal of the holder ends its slot"
    );
}

#[tokio::test]
async fn a_slot_that_outlived_a_restart_of_the_broker_still_pauses() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "a", 3600).await;
    added(&mut hook, "b", 3600).await;
    hook.send(&acquire("a")).await;
    granted(&mut hook).await;
    let again = h.restart().await;
    let mut w = watcher(&again).await;
    assert_eq!(paused(&mut w).await, of(&["b"]));
}

#[tokio::test]
async fn an_order_and_a_reservation_that_is_no_slot_pause_nobody() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "a", 3600).await;
    let (_r, _agent) = busy_runner(&h).await;
    let h = legacy(&h, partial("other"), 3600).await;
    let mut w = watcher(&h).await;
    assert_eq!(paused(&mut w).await, of(&[]));
}

#[tokio::test]
async fn the_paused_runners_are_told_to_local_clients_only() {
    let h = Harness::start("");
    let mut hub = h.local_hub("alex").await;
    hub.send(&HubToBroker::WatchPaused).await;
    assert_eq!(paused(&mut hub).await, of(&[]));
    let mut far = h.member_hub("laptop", "agent", "10.0.0.20").await;
    let e = refused(&mut far, &HubToBroker::WatchPaused).await;
    assert_eq!(e.code, ProtocolErrorCode::Unauthorized, "{e:?}");
}

async fn added_with(c: &mut Conn, name: &str, freeze: Option<FreezeMode>) {
    let mut msg = add(name, 3600);
    if let HubToBroker::UnmanagedAdd(a) = &mut msg {
        a.freeze = freeze;
    }
    c.send(&msg).await;
    assert!(matches!(c.hub().await, BrokerToHub::UnmanagedDone(_)));
}

async fn freezable(c: &mut Conn) -> Vec<String> {
    match c.hub().await {
        BrokerToHub::Paused(set) => set.freezable.into_iter().map(|r| r.name).collect(),
        other => panic!("expected paused, got {other:?}"),
    }
}

async fn reports(c: &mut Conn, runners: &[(&str, bool)]) {
    c.send(&HubToBroker::Freezing(Freezing {
        runners: runners
            .iter()
            .map(|(name, frozen)| Freezable {
                name: name.to_string(),
                frozen: *frozen,
            })
            .collect(),
    }))
    .await;
    listing(c).await;
}

async fn freeze_of(c: &mut Conn, name: &str) -> FreezeState {
    let info = unmanaged_of(c, name).await.expect("registered").1;
    info.freeze.expect("this broker says it")
}

#[tokio::test]
async fn a_runner_that_may_not_be_frozen_is_neither_paused_nor_freezable() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "a", 3600).await;
    added_with(&mut hook, "b", Some(FreezeMode::Off)).await;
    added_with(&mut hook, "c", Some(FreezeMode::Container)).await;
    added_with(&mut hook, "d", Some(FreezeMode::On)).await;
    hook.send(&acquire("a")).await;
    granted(&mut hook).await;
    let mut w = watcher(&h).await;
    assert_eq!(paused(&mut w).await, of(&["d"]));
    added_with(&mut hook, "b", None).await;
    added_with(&mut hook, "b", Some(FreezeMode::On)).await;
    assert_eq!(paused(&mut w).await, of(&["b", "d"]));
    let mut again = watcher(&h).await;
    assert_eq!(freezable(&mut again).await, ["a", "b", "d"]);
    let h = h.restart().await;
    let mut w = watcher(&h).await;
    assert_eq!(freezable(&mut w).await, ["a", "b", "d"]);
}

#[tokio::test]
async fn the_freezable_runners_are_told_while_no_slot_is_held() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    let mut w = watcher(&h).await;
    assert!(freezable(&mut w).await.is_empty());
    added(&mut hook, "a", 3600).await;
    assert_eq!(freezable(&mut w).await, ["a"]);
    hook.send(&remove("a")).await;
    assert!(freezable(&mut w).await.is_empty());
}

#[tokio::test]
async fn the_listing_says_how_each_runner_is_kept_from_taking_work() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    for name in ["a", "b"] {
        added(&mut hook, name, 3600).await;
    }
    added_with(&mut hook, "off", Some(FreezeMode::Off)).await;
    added_with(&mut hook, "docker", Some(FreezeMode::Container)).await;
    hook.send(&HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "nowhere".into(),
        kind: UnmanagedKind::Actions,
        dir: None,
        ttl_s: 3600,
        label: None,
        freeze: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::UnmanagedDone(_)));
    assert_eq!(freeze_of(&mut hook, "a").await, FreezeState::NoHelper);
    assert_eq!(freeze_of(&mut hook, "off").await, FreezeState::Off);
    assert_eq!(freeze_of(&mut hook, "docker").await, FreezeState::Container);
    assert_eq!(
        freeze_of(&mut hook, "nowhere").await,
        FreezeState::NoDirectory
    );
    let mut w = watcher(&h).await;
    freezable(&mut w).await;
    assert_eq!(
        freeze_of(&mut hook, "a").await,
        FreezeState::NoHelper,
        "a client that only watches freezes nobody"
    );
    reports(&mut w, &[("a", false)]).await;
    assert_eq!(freeze_of(&mut hook, "a").await, FreezeState::Ready);
    assert_eq!(freeze_of(&mut hook, "b").await, FreezeState::NotFound);
    reports(&mut w, &[("a", true)]).await;
    assert_eq!(freeze_of(&mut hook, "a").await, FreezeState::Frozen);
    reports(&mut w, &[("a", false)]).await;
    assert_eq!(freeze_of(&mut hook, "a").await, FreezeState::Ready);
}

#[tokio::test]
async fn a_runner_frozen_when_its_client_went_away_is_left_frozen_until_someone_says_it_runs() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    for name in ["a", "b", "c"] {
        added(&mut hook, name, 3600).await;
    }
    let mut w = watcher(&h).await;
    freezable(&mut w).await;
    reports(&mut w, &[("a", true), ("b", true), ("c", false)]).await;
    w.close().await;
    until_log(&h.log, "the frozen runners are noted", || {
        h.log.records().iter().any(|r| r.message == LEFT_FROZEN)
    })
    .await;
    let mut other = watcher(&h).await;
    freezable(&mut other).await;
    assert_eq!(freeze_of(&mut hook, "a").await, FreezeState::LeftFrozen);
    assert_eq!(freeze_of(&mut hook, "c").await, FreezeState::NoHelper);
    reports(&mut other, &[]).await;
    assert_eq!(
        freeze_of(&mut hook, "a").await,
        FreezeState::LeftFrozen,
        "a client that does not see it says nothing about it"
    );
    reports(&mut other, &[("a", false)]).await;
    assert_eq!(freeze_of(&mut hook, "a").await, FreezeState::Ready);
    hook.send(&acquire("b")).await;
    granted(&mut hook).await;
    assert!(released(&mut hook, "b").await);
    assert_eq!(
        freeze_of(&mut hook, "b").await,
        FreezeState::NotFound,
        "a runner that starts a job runs"
    );
}

#[tokio::test]
async fn a_change_of_what_is_frozen_is_an_event_of_the_runner() {
    let h = Harness::start("");
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "a", 3600).await;
    let mut w = watcher(&h).await;
    freezable(&mut w).await;
    let mut seen = h.local_hub("alex").await;
    let watching = seen
        .read(ReadRequest::Subscribe {
            topics: vec![Topic::Runners],
        })
        .await;
    assert!(matches!(watching, ReadReply::Subscribed { .. }));
    reports(&mut w, &[("a", true)]).await;
    let BrokerToHub::Event(e) = seen.hub().await else {
        panic!("not an event");
    };
    assert_eq!(e.event, QueueEvent::RunnerChanged { name: "a".into() });
}

#[tokio::test]
async fn what_is_frozen_is_taken_from_local_clients_only() {
    let h = Harness::start("");
    let mut far = h.member_hub("laptop", "agent", "10.0.0.20").await;
    let e = refused(&mut far, &HubToBroker::Freezing(Freezing::default())).await;
    assert_eq!(e.code, ProtocolErrorCode::Unauthorized, "{e:?}");
}

#[tokio::test]
async fn the_runners_a_hub_is_told_of_do_not_include_unmanaged_registrations() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hook = h.local_slot("alex").await;
    added(&mut hook, "ci", 600).await;
    let mut hub = h.member_hub("laptop", "agent", "10.0.0.20").await;
    hub.send(&HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
        req: 1,
        probe: Some(spec_of(order("probe", req(1_000_000, 1, 60)))),
        load_window_s: None,
        more_windows_s: Vec::new(),
    }))
    .await;
    let reply = loop {
        if let BrokerToHub::CapabilitiesReply(reply) = hub.hub().await {
            break reply;
        }
    };
    let names: Vec<&str> = reply.runners.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["r1"]);
    let refusal = reply.refusal.map(|r| r.detail).unwrap_or_default();
    assert!(!refusal.contains("ci:"), "{refusal}");
}

fn spec_of(msg: HubToBroker) -> Box<OrderSpec> {
    let HubToBroker::Order(o) = msg else {
        panic!("an order")
    };
    o.spec
}
