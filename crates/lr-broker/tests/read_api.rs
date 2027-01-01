mod common;

use common::harness::*;
use lr_abstractions::Clock;
use lr_broker::BusEvent;
use lr_core::{JobId, JobState, Zone};
use lr_proto::*;

async fn pool_with_jobs(h: &Harness) -> (Conn, Conn) {
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(1024, 2, 60))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    r.send(&chunk("j1", 2, "secret output\n")).await;
    r.acked(2).await;
    alex.send(&order("j2", req(512, 1, 60))).await;
    alex.accepted().await;
    alex.sync().await;
    (r, alex)
}

fn status(reply: ReadReply) -> StatusView {
    match reply {
        ReadReply::Status(s) => *s,
        other => panic!("expected status, got {other:?}"),
    }
}

fn history(reply: ReadReply) -> Vec<JobSummary> {
    match reply {
        ReadReply::History { jobs, .. } => jobs,
        other => panic!("expected history, got {other:?}"),
    }
}

async fn log_of(c: &mut Conn, job: &str) -> Result<String, ReadReply> {
    c.send(&HubToBroker::Read(ReadCall {
        req: 900,
        request: ReadRequest::Log {
            job: JobId(job.into()),
            step: None,
            tail: None,
            follow: false,
            client: None,
            small_frames: false,
        },
    }))
    .await;
    let mut text = String::new();
    loop {
        match c.hub().await {
            BrokerToHub::LogChunk(l) if l.req == 900 => {
                text.push_str(&l.text);
                if l.end {
                    return Ok(text);
                }
            }
            BrokerToHub::ReadReply(a) if a.req == 900 => return Err(a.reply),
            _ => continue,
        }
    }
}

fn show(job: &str) -> ReadRequest {
    ReadRequest::HistoryShow {
        job: JobId(job.into()),
        client: None,
    }
}

#[tokio::test]
async fn read_api_hides_others_orders_per_visibility() {
    let h = Harness::start("[visibility]\nothers_orders = \"none\"\n");
    let (_r, _alex) = pool_with_jobs(&h).await;
    let mut bob = h.local_hub("bob").await;
    let s = status(bob.read(ReadRequest::Status(StatusFilter::default())).await);
    assert!(s.running.is_empty() && s.queue.is_empty());
    assert_eq!(s.pool.used_cpu, 2);
    assert_eq!(s.pool.used_mem_mb, 1024);
    assert!(history(
        bob.read(ReadRequest::History(HistoryFilter::default()))
            .await
    )
    .is_empty());
    assert!(matches!(
        bob.read(show("j1")).await,
        ReadReply::NotFound { .. }
    ));

    let h = Harness::start("");
    let (_r, _alex) = pool_with_jobs(&h).await;
    let mut bob = h.local_hub("bob").await;
    let s = status(bob.read(ReadRequest::Status(StatusFilter::default())).await);
    let run = &s.running[0];
    assert_eq!(run.summary.job, JobId("j1".into()));
    assert_eq!(run.summary.state, JobState::Running);
    assert_eq!(run.summary.runner.as_deref(), Some("r1"));
    assert_eq!(run.summary.platform.as_deref(), Some("linux"));
    assert_eq!(run.summary.started_at, Some(lr_core::Timestamp(START)));
    assert_eq!(run.summary.project, None);
    assert_eq!(run.summary.label, None);
    assert_eq!(run.summary.profile, None);
    assert_eq!(run.summary.source, None);
    assert_eq!((&run.summary.note, &run.summary.cwd), (&None, &None));
    assert!(run.steps.is_empty() && run.last_lines.is_empty());
    assert_eq!(s.queue[0].wait_reason, None);
    let hist = history(
        bob.read(ReadRequest::History(HistoryFilter::default()))
            .await,
    );
    assert_eq!(hist.len(), 2);
    assert!(hist
        .iter()
        .all(|j| j.project.is_none() && j.label.is_none()));
    let ReadReply::Job(d) = bob.read(show("j1")).await else {
        panic!("summary shows the run")
    };
    assert_eq!((d.note.as_ref(), d.cwd.as_ref()), (None, None));
    assert_eq!(d.os_user, None);
    assert!(d.steps.is_empty());
    assert!(matches!(
        log_of(&mut bob, "j1").await,
        Err(ReadReply::Denied { .. })
    ));

    let h = Harness::start("[visibility]\nothers_orders = \"full\"\n");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    let mut bob = h.local_hub("bob").await;
    let s = status(bob.read(ReadRequest::Status(StatusFilter::default())).await);
    assert_eq!(s.running[0].summary.project.as_deref(), Some("owner/repo"));
    assert_eq!(s.running[0].summary.label.as_deref(), Some("agent-1"));
    assert_eq!(s.running[0].summary.source, Some(WireSource::Session));
    assert!(history(
        bob.read(ReadRequest::History(HistoryFilter::default()))
            .await
    )
    .iter()
    .all(|j| j.source == Some(WireSource::Session)));
    assert!(s.running[0].last_lines.is_empty());
    let ReadReply::Job(d) = bob.read(show("j1")).await else {
        panic!("full shows the run")
    };
    assert_eq!(d.note.as_deref(), Some("why"));
    assert_eq!(d.cwd.as_deref(), Some("/work/repo"));
    assert!(matches!(
        log_of(&mut bob, "j1").await,
        Err(ReadReply::Denied { .. })
    ));
    assert_eq!(log_of(&mut alex, "j1").await.unwrap(), "secret output\n");
}

#[tokio::test]
async fn broker_owner_sees_everything_including_logs() {
    let h = Harness::start("[visibility]\nothers_orders = \"none\"\n");
    let (_r, _alex) = pool_with_jobs(&h).await;
    let mut root = h.local_hub("root").await;
    let s = status(
        root.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(s.running[0].summary.project.as_deref(), Some("owner/repo"));
    assert_eq!(s.running[0].last_lines, vec!["secret output".to_string()]);
    assert_eq!(s.queue.len(), 1);
    assert_eq!(log_of(&mut root, "j1").await.unwrap(), "secret output\n");
}

#[tokio::test]
async fn own_runs_are_shown_in_full() {
    let h = Harness::start("[visibility]\nothers_orders = \"none\"\n");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(s.running[0].summary.profile.as_deref(), Some("unit"));
    assert_eq!(s.running[0].summary.note.as_deref(), Some("why"));
    assert_eq!(s.running[0].summary.cwd.as_deref(), Some("/work/repo"));
    assert_eq!(s.queue[0].summary.cwd.as_deref(), Some("/work/repo"));
    let hist = history(
        alex.read(ReadRequest::History(HistoryFilter::default()))
            .await,
    );
    assert!(hist.iter().all(|j| j.note.as_deref() == Some("why")));
    assert_eq!(s.running[0].steps.len(), 1);
    assert_eq!(s.queue[0].position, 1);
    assert_eq!(
        s.queue[0].wait_reason.as_deref(),
        Some("the runner is busy")
    );
    let ReadReply::Job(d) = alex.read(show("j1")).await else {
        panic!("own run")
    };
    assert_eq!(d.os_user.as_deref(), Some("alex"));
    assert_eq!(d.steps[0].name, "build");
}

#[tokio::test]
async fn filter_on_a_hidden_field_never_matches_others_runs() {
    let h = Harness::start("");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    let mut bob = h.local_hub("bob").await;
    let by_project = HistoryFilter {
        project: Some("owner/repo".into()),
        ..HistoryFilter::default()
    };
    assert!(history(bob.read(ReadRequest::History(by_project.clone())).await).is_empty());
    assert_eq!(
        history(alex.read(ReadRequest::History(by_project)).await).len(),
        2
    );
}

#[tokio::test]
async fn status_shows_pool_load_and_queue_positions() {
    let h = Harness::start("");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    alex.send(&order_at("j3", req(512, 1, 60), START + 5)).await;
    alex.accepted().await;
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(
        (
            s.pool.used_cpu,
            s.pool.total_cpu,
            s.pool.used_mem_mb,
            s.pool.total_mem_mb
        ),
        (2, 8, 1024, 16384)
    );
    let ids: Vec<(String, u32)> = s
        .queue
        .iter()
        .map(|q| (q.summary.job.0.clone(), q.position))
        .collect();
    assert_eq!(ids, vec![("j2".into(), 1), ("j3".into(), 2)]);
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter {
            limit: Some(1),
            ..StatusFilter::default()
        }))
        .await,
    );
    assert_eq!(s.queue.len(), 1);
    let next = s.next.expect("more queue");
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter {
            limit: Some(1),
            cursor: Some(next),
            ..StatusFilter::default()
        }))
        .await,
    );
    assert_eq!(s.queue[0].summary.job, JobId("j3".into()));
    assert_eq!(s.next, None);
}

#[tokio::test]
async fn finished_runs_appear_in_recent_and_history() {
    let h = Harness::start("");
    let (mut r, mut alex) = pool_with_jobs(&h).await;
    r.send(&result("j1", 3, JobState::Passed, 0)).await;
    r.assign().await;
    alex.sync().await;
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(s.recent[0].job, JobId("j1".into()));
    assert_eq!(s.recent[0].state, JobState::Passed);
    let hist = history(
        alex.read(ReadRequest::History(HistoryFilter {
            state: Some(JobState::Passed),
            ..HistoryFilter::default()
        }))
        .await,
    );
    assert_eq!(hist.len(), 1);
}

#[tokio::test]
async fn explain_names_the_rule_that_holds_the_order() {
    let h = Harness::start(
        "[[rule]]\nname = \"ci-reserve\"\nwhen = { client_label = \"ci\" }\n\
         reserve = { cpu = 6, mem_mb = 1024 }\n",
    );
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let _r2 = h
        .member_runner("r2", "10.0.0.8", caps(&["linux"], 8000, 8))
        .await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    r1.assign().await;
    alex.send(&order("j2", req(512, 2, 60))).await;
    let waiting = alex.accepted().await.waiting.unwrap();
    assert!(waiting.contains("ci-reserve"), "{waiting}");
    let ReadReply::Explain { job, text, .. } = alex
        .read(ReadRequest::Explain {
            job: JobId("j2".into()),
            client: None,
        })
        .await
    else {
        panic!("explain")
    };
    assert_eq!(job, JobId("j2".into()));
    assert!(text.contains("ci-reserve"), "{text}");
}

#[tokio::test]
async fn labels_show_to_the_owner_and_are_masked_for_others() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order_labelled(
        "j1",
        req(1024, 2, 60),
        &["release", "work"],
    ))
    .await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    alex.send(&order_labelled("j2", req(512, 1, 60), &["work"]))
        .await;
    alex.accepted().await;
    alex.sync().await;
    let mine = status(
        alex.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(mine.running[0].summary.labels, vec!["release", "work"]);
    assert_eq!(mine.queue[0].summary.labels, vec!["work"]);
    let ReadReply::Explain { text, .. } = alex
        .read(ReadRequest::Explain {
            job: JobId("j2".into()),
            client: None,
        })
        .await
    else {
        panic!("explain")
    };
    assert!(text.contains("work"), "{text}");
    let mut bob = h.local_hub("bob").await;
    let theirs = status(bob.read(ReadRequest::Status(StatusFilter::default())).await);
    assert!(theirs.running[0].summary.labels.is_empty());
    assert!(theirs.queue[0].summary.labels.is_empty());
}

#[tokio::test]
async fn stats_of_a_client_cover_only_its_own_runs() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut bob = h.local_hub("bob").await;
    for (hub, job) in [(&mut alex, "a1"), (&mut bob, "b1")] {
        hub.send(&order(job, req(512, 1, 60))).await;
        hub.accepted().await;
        r.assign().await;
        r.send(&started(job, 1)).await;
        r.send(&result(job, 2, JobState::Passed, 0)).await;
        r.acked(2).await;
        hub.sync().await;
    }
    let ReadReply::Stats(mine) = bob.read(ReadRequest::Stats(StatsFilter::default())).await else {
        panic!("stats")
    };
    let clients: Vec<&str> = mine.clients.iter().map(|c| c.client.as_str()).collect();
    assert_eq!(clients, vec!["local:bob"]);
    let mut root = h.local_hub("root").await;
    let ReadReply::Stats(all) = root.read(ReadRequest::Stats(StatsFilter::default())).await else {
        panic!("stats")
    };
    assert_eq!(all.clients.len(), 2);
    assert_eq!(all.profiles[0].runs, 2);
}

async fn finished_runs(h: &Harness, r: &mut Conn, who: &mut [(&mut Conn, &str)]) {
    for (hub, job) in who.iter_mut() {
        hub.send(&order(job, req(512, 1, 60))).await;
        hub.accepted().await;
        r.assign().await;
        r.send(&started(job, 1)).await;
        while !matches!(hub.hub().await, BrokerToHub::Started(_)) {}
        h.clock.advance(std::time::Duration::from_secs(3));
        r.send(&result(job, 2, JobState::Passed, 0)).await;
        r.acked(2).await;
        hub.sync().await;
    }
}

#[tokio::test]
async fn load_is_answered_with_the_clock_of_the_broker() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    finished_runs(&h, &mut r, &mut [(&mut alex, "a1")]).await;
    h.clock.advance(std::time::Duration::from_secs(2));
    let ReadReply::Load(v) = alex.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    assert_eq!(v.now, h.clock.now());
    assert_eq!(v.since, lr_core::Timestamp(v.now.0 - 86_400_000));
    assert!(!v.truncated);
    assert_eq!(v.all.runs, 1);
    assert_eq!(v.all.busy_ms, 3_000);
    assert_eq!(v.runners.len(), 1);
    assert_eq!(v.runners[0].runner, "r1");
    assert_eq!((v.runners[0].mem_mb, v.runners[0].cpu), (16384, 8));
    assert_eq!(v.runners[0].load.runs, 1);
    assert!(v.runners[0].load.wait_ms.is_empty());
    assert!(!v.all.wait_ms.is_empty());
    let alone = lr_proto::FitCount {
        only_here: 1,
        any: 0,
    };
    assert_eq!(
        v.runners[0].fits,
        Some(alone),
        "the one runner is the only one that fits"
    );
}

#[tokio::test]
async fn the_fit_counts_of_load_are_judged_for_the_client_that_asks() {
    let h = Harness::start("");
    let mut mine = h.local_runner("alex", "r-alex", linux()).await;
    let mut bobs = h.local_runner("bob", "r-bob", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut bob = h.local_hub("bob").await;
    let mut local = req(512, 1, 60);
    local.zones = Some([Zone::Local].into_iter().collect());
    for (hub, r, job) in [(&mut alex, &mut mine, "a1"), (&mut bob, &mut bobs, "b1")] {
        hub.send(&order(job, local.clone())).await;
        hub.accepted().await;
        r.assign().await;
        r.send(&started(job, 1)).await;
        while !matches!(hub.hub().await, BrokerToHub::Started(_)) {}
        h.clock.advance(std::time::Duration::from_secs(3));
        r.send(&result(job, 2, JobState::Passed, 0)).await;
        r.acked(2).await;
        hub.sync().await;
    }
    let mut root = h.local_hub("root").await;
    let fits = |v: &LoadView| -> Vec<(String, u64, u64)> {
        v.runners
            .iter()
            .map(|r| {
                let f = r.fits.expect("a new broker counts the fits");
                (r.runner.clone(), f.only_here, f.any)
            })
            .collect()
    };
    let ReadReply::Load(of_alex) = alex.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    assert_eq!(of_alex.all.runs, 1, "a client sees only its own runs");
    assert_eq!(
        fits(&of_alex),
        vec![("local:r-alex".into(), 1, 0), ("local:r-bob".into(), 0, 0)],
        "for alex only the runner of alex is local"
    );
    let ReadReply::Load(of_bob) = bob.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    assert_eq!(of_bob.all.runs, 1);
    assert_eq!(
        fits(&of_bob),
        vec![("local:r-alex".into(), 0, 0), ("local:r-bob".into(), 1, 0)]
    );
    let ReadReply::Load(of_root) = root.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    assert_eq!(of_root.all.runs, 2, "the owner sees every run");
    assert_eq!(
        fits(&of_root),
        vec![("local:r-alex".into(), 0, 0), ("local:r-bob".into(), 0, 0)],
        "for the owner neither runner is local, so the local-only runs fit no runner"
    );
}

#[tokio::test]
async fn load_counts_the_refused_orders_of_the_viewer_and_no_run_for_them() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut bob = h.local_hub("bob").await;
    finished_runs(&h, &mut r, &mut [(&mut alex, "a1")]).await;
    for (hub, job) in [(&mut alex, "a2"), (&mut bob, "b1")] {
        hub.send(&order(job, req(10_000_000, 1, 60))).await;
        assert_eq!(hub.rejected().await.code.as_str(), "rejected_pool_memory");
    }
    let ReadReply::Load(mine) = alex.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    let rejected = mine.rejected.expect("a new broker counts the refusals");
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].code, "rejected_pool_memory");
    assert_eq!(rejected[0].orders, 1, "alex sees only its own refusal");
    assert!(rejected[0].example.contains("10000000 MB"), "{rejected:?}");
    assert_eq!(mine.all.runs, 1, "a refused order is not a run");
    assert_eq!(mine.all.busy_ms, 3_000);
    assert!(mine.clients.iter().all(|c| c.load.runs == 1));
    let mut root = h.local_hub("root").await;
    let ReadReply::Load(all) = root.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    assert_eq!(all.rejected.expect("counted")[0].orders, 2);
    assert_eq!(all.all.runs, 1);
}

#[tokio::test]
async fn load_with_a_runner_filter_answers_the_runs_and_no_refusal_count() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    finished_runs(&h, &mut r, &mut [(&mut alex, "a1")]).await;
    alex.send(&order("a2", req(10_000_000, 1, 60))).await;
    assert_eq!(alex.rejected().await.code.as_str(), "rejected_pool_memory");
    let only = LoadFilter {
        runner: Some("r1".into()),
        ..LoadFilter::default()
    };
    let ReadReply::Load(v) = alex.read(ReadRequest::Load(only)).await else {
        panic!("load")
    };
    assert_eq!(v.all.runs, 1);
    assert_eq!(v.rejected, None, "a refusal belongs to no runner");
    let ReadReply::Load(all) = alex.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    assert_eq!(all.rejected.expect("counted")[0].orders, 1);
}

#[tokio::test]
async fn load_of_a_client_covers_only_its_own_runs() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut bob = h.local_hub("bob").await;
    finished_runs(&h, &mut r, &mut [(&mut alex, "a1"), (&mut bob, "b1")]).await;
    let ReadReply::Load(mine) = bob.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    let clients: Vec<&str> = mine.clients.iter().map(|c| c.client.as_str()).collect();
    assert_eq!(clients, vec!["local:bob"]);
    assert_eq!(mine.all.runs, 1);
    let mut root = h.local_hub("root").await;
    let ReadReply::Load(all) = root.read(ReadRequest::Load(LoadFilter::default())).await else {
        panic!("load")
    };
    assert_eq!(all.clients.len(), 2);
    assert_eq!(all.all.runs, 2);
    let only = LoadFilter {
        client: Some("local:alex".into()),
        ..LoadFilter::default()
    };
    let ReadReply::Load(one) = root.read(ReadRequest::Load(only)).await else {
        panic!("load")
    };
    assert_eq!(one.all.runs, 1);
}

#[tokio::test]
async fn runners_lists_registered_runners_with_load() {
    let h = Harness::start("");
    let mut gpu = caps(&["linux"], 16384, 8);
    gpu.tags.insert("gpu".into());
    let mut r = h.member_runner("r1", "10.0.0.7", gpu).await;
    let off = h.member_runner("r2", "10.0.0.8", linux()).await;
    off.close().await;
    let mut alex = h.local_hub("alex").await;
    alex.until_runner("r2", false).await;
    let mut want = req(1024, 2, 60);
    want.tags.insert("gpu".into());
    alex.send(&order("j1", want)).await;
    alex.accepted().await;
    r.assign().await;
    let ReadReply::Runners { runners, .. } = alex.read(ReadRequest::Runners).await else {
        panic!("runners")
    };
    let r1 = runners.iter().find(|x| x.name == "r1").unwrap();
    assert!(r1.online);
    assert!(r1.caps.tags.contains("gpu"));
    assert_eq!((r1.free_mem_mb, r1.free_cpu), (16384 - 1024, 6));
    assert_eq!(r1.held_tags[0].tag, "gpu");
    assert_eq!(r1.held_tags[0].job, JobId("j1".into()));
    assert!(!runners.iter().find(|x| x.name == "r2").unwrap().online);
}

#[tokio::test]
async fn capabilities_query_reports_runner_zones_relative_to_the_hub() {
    let h = Harness::start("[networks]\nhome = [\"10.0.0.0/24\"]\n");
    let _lan = h.member_runner("r-lan", "10.0.0.7", linux()).await;
    let _far = h.member_runner("r-far", "172.16.0.9", linux()).await;
    let mut hub = h.member_hub("hub1", "", "10.0.0.5").await;
    hub.send(&HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
        req: 4,
        probe: None,
        load_window_s: None,
        more_windows_s: Vec::new(),
    }))
    .await;
    let reply = loop {
        if let BrokerToHub::CapabilitiesReply(c) = hub.hub().await {
            break c;
        }
    };
    assert_eq!(reply.req, 4);
    assert_eq!(reply.zone, Zone::Lan);
    let zone = |n: &str| reply.runners.iter().find(|r| r.name == n).unwrap().zone;
    assert_eq!(zone("r-lan"), Zone::Lan);
    assert_eq!(zone("r-far"), Zone::Remote);
    assert!(reply.runners.iter().all(|r| r.online));
}

#[tokio::test]
async fn subscription_delivers_events_filtered_by_visibility() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut bob = h.local_hub("bob").await;
    let topics = || ReadRequest::Subscribe {
        topics: vec![Topic::Queue],
    };
    let ReadReply::Subscribed { sub } = bob.read(topics()).await else {
        panic!("subscribed")
    };
    alex.read(topics()).await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    let mine = loop {
        if let BrokerToHub::Event(e) = alex.hub().await {
            break e;
        }
    };
    let QueueEvent::JobQueued { job } = mine.event else {
        panic!("queued first")
    };
    assert_eq!(job.project.as_deref(), Some("owner/repo"));
    let theirs = loop {
        if let BrokerToHub::Event(e) = bob.hub().await {
            break e;
        }
    };
    assert_eq!(theirs.sub, sub);
    let QueueEvent::JobQueued { job } = theirs.event else {
        panic!("queued first")
    };
    assert_eq!(job.project, None);
    assert_eq!(
        bob.read(ReadRequest::Unsubscribe { sub }).await,
        ReadReply::Unsubscribed { sub }
    );
    alex.send(&order("j2", req(512, 1, 60))).await;
    alex.accepted().await;
    assert!(bob
        .sync()
        .await
        .iter()
        .all(|m| !matches!(m, BrokerToHub::Event(_))));
}

#[tokio::test]
async fn subscription_hides_others_events_at_visibility_none() {
    let h = Harness::start("[visibility]\nothers_orders = \"none\"\n");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut bob = h.local_hub("bob").await;
    bob.read(ReadRequest::Subscribe {
        topics: vec![Topic::Queue, Topic::Runners],
    })
    .await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    let got = bob.sync().await;
    assert!(
        got.iter().all(|m| !matches!(m, BrokerToHub::Event(_))),
        "{got:?}"
    );
}

#[tokio::test]
async fn bus_publishes_the_job_lifecycle() {
    let mut h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    r.send(&result("j1", 2, JobState::Passed, 0)).await;
    alex.sync().await;
    let mut kinds = Vec::new();
    while let Ok(BusEvent { client, event }) = h.events.try_recv() {
        match event {
            QueueEvent::JobQueued { .. } => kinds.push("queued"),
            QueueEvent::JobStarted { .. } => kinds.push("started"),
            QueueEvent::JobFinished { state, .. } => {
                assert_eq!(state, JobState::Passed);
                kinds.push("finished")
            }
            _ => continue,
        }
        assert_eq!(client.as_deref(), Some("local:alex"));
    }
    assert_eq!(kinds, vec!["queued", "started", "finished"]);
}

#[tokio::test]
async fn unknown_read_request_gets_unknown_reply() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    alex.send_raw("{\"type\":\"read\",\"req\":1,\"request\":{\"type\":\"future_thing\"}}")
        .await;
    let BrokerToHub::ReadReply(a) = alex.hub().await else {
        panic!("reply")
    };
    assert_eq!(a.reply, ReadReply::Unknown);
}

fn explain_text(reply: ReadReply) -> String {
    match reply {
        ReadReply::Explain { text, .. } => text,
        other => panic!("expected explain, got {other:?}"),
    }
}

fn explain_of(job: &str) -> ReadRequest {
    ReadRequest::Explain {
        job: JobId(job.into()),
        client: None,
    }
}

async fn pass_time_heard(h: &Harness, r: &mut Conn, alex: &mut Conn, steps: u64) {
    for _ in 0..steps {
        h.clock.advance(std::time::Duration::from_secs(20));
        r.send(&RunnerToBroker::Heartbeat { load: None }).await;
        alex.sync().await;
    }
}

#[tokio::test]
async fn explain_of_a_granted_order_says_how_long_it_waits_and_when_the_runner_answered() {
    let h = Harness::start("[grace]\nstart_s = 600\n");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    r.assign().await;
    pass_time_heard(&h, &mut r, &mut alex, 5).await;
    h.clock.advance(std::time::Duration::from_secs(20));
    let text = explain_text(alex.read(explain_of("j1")).await);
    assert!(text.contains("assigned to runner r1"), "{text}");
    assert!(text.contains("waiting to start for 2 min"), "{text}");
    assert!(text.contains("the runner answered 20 s ago"), "{text}");
    assert!(
        !text.contains("stale") && !text.contains("offline"),
        "{text}"
    );
    assert!(
        text.contains("the order goes back to the queue in 8 min if the runner has not started it"),
        "{text}"
    );
}

#[tokio::test]
async fn explain_of_a_granted_order_names_a_draining_runner() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&RunnerToBroker::Drain {
        reason: Some(DrainReason::Upgrade),
    })
    .await;
    alex.sync().await;
    let text = explain_text(alex.read(explain_of("j1")).await);
    assert!(
        text.contains("the runner is draining for an upgrade and takes no new job"),
        "{text}"
    );
}

#[tokio::test]
async fn explain_of_a_cancelled_order_the_runner_has_not_released_says_so() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    r.assign().await;
    alex.send(&cancel("j1", 2)).await;
    alex.sync().await;
    let text = explain_text(alex.read(explain_of("j1")).await);
    assert!(
        text.contains("cancelled by") && text.contains("the runner has not released it"),
        "{text}"
    );
}

#[tokio::test]
async fn explain_names_the_job_that_holds_the_only_slot() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    alex.send(&order("j2", req(512, 1, 60))).await;
    assert_eq!(
        alex.accepted().await.waiting.as_deref(),
        Some("the runner is busy")
    );
    pass_time_heard(&h, &mut r, &mut alex, 9).await;
    let text = explain_text(alex.read(explain_of("j2")).await);
    assert!(
        text.contains("the runner is busy with order j1 (profile "),
        "{text}"
    );
    assert!(text.contains("3 min of 1 min"), "{text}");
    assert!(text.contains("; no later than "), "{text}");
}

#[tokio::test]
async fn explain_gives_the_structured_detail_and_the_upper_bound_of_the_wait() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 600))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    alex.send(&order("j2", req(512, 1, 300))).await;
    alex.accepted().await;
    alex.send(&order("j3", req(512, 1, 120))).await;
    alex.accepted().await;
    pass_time_heard(&h, &mut r, &mut alex, 9).await;
    let ReadReply::Explain { detail, .. } = alex.read(explain_of("j3")).await else {
        panic!("explain")
    };
    let detail = detail.expect("a job that waits for the runner has a detail");
    let running: Vec<_> = detail.blocking.iter().filter(|b| b.running).collect();
    assert_eq!(running.len(), 1, "{detail:?}");
    assert_eq!(running[0].job.0, "j1");
    assert_eq!(running[0].timeout_s, 600);
    assert!(running[0].elapsed_s >= 180, "{detail:?}");
    assert_eq!(
        detail.bound_s,
        (600 - running[0].elapsed_s) + 300,
        "the rest of j1 plus the whole timeout of j2 ahead, not the own timeout of j3"
    );
    assert_eq!(detail.unnamed, 0);
    let mut line = None;
    let ReadReply::Status(status) = alex
        .read(ReadRequest::Status(StatusFilter::default()))
        .await
    else {
        panic!("status")
    };
    for q in &status.queue {
        if q.summary.job.0 == "j3" {
            line = q.detail.clone();
            assert!(q.requested.is_some());
        }
    }
    assert_eq!(line, Some(*detail));
    assert!(status.running[0].requested.is_some());
}

#[tokio::test]
async fn explain_gives_the_parts_of_a_wait_apart_from_the_text() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 600))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    alex.send(&order_labelled("j2", req(512, 1, 300), &["work"]))
        .await;
    alex.accepted().await;
    let ReadReply::Explain { wait, text, .. } = alex.read(explain_of("j2")).await else {
        panic!("explain")
    };
    let wait = wait.expect("a waiting order has the parts of its wait");
    assert!(
        text.starts_with(&format!("waits: {} with order j1", wait.reason)),
        "{text}"
    );
    assert!(!wait.reason.contains("order j1"), "{wait:?}");
    assert_eq!(wait.labels, vec!["work"]);
    assert!(wait.priority.is_some(), "{wait:?}");
    assert_eq!(wait.routing, None);
    let ReadReply::Explain { wait, .. } = alex.read(explain_of("j1")).await else {
        panic!("explain")
    };
    assert_eq!(wait, None, "a running order has no wait");
}

#[tokio::test]
async fn the_bound_sums_foreign_jobs_a_client_may_not_see_without_naming_them() {
    let h = Harness::start("[visibility]\nothers_orders = \"none\"\n");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut ci = h.member_hub("ci-box", "ci", "10.0.0.20").await;
    alex.send(&order("j1", req(512, 1, 600))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    ci.send(&order("c1", req(512, 1, 120))).await;
    ci.accepted().await;
    let ReadReply::Explain { detail, text, .. } = ci.read(explain_of("c1")).await else {
        panic!("explain")
    };
    let detail = detail.expect("detail");
    assert!(detail.blocking.is_empty(), "{detail:?}");
    assert_eq!(detail.unnamed, 1);
    assert!(detail.bound_s > 0 && detail.bound_s <= 600, "{detail:?}");
    assert!(!text.contains("j1"), "{text}");
}

#[tokio::test]
async fn explain_says_nothing_of_a_foreign_holder_a_client_may_not_see() {
    let h = Harness::start("[visibility]\nothers_orders = \"none\"\n");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut ci = h.member_hub("ci-box", "ci", "10.0.0.20").await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    ci.send(&order("c1", req(512, 1, 60))).await;
    ci.accepted().await;
    alex.send(&order("j2", req(512, 1, 60))).await;
    alex.accepted().await;
    let seen_by_ci = explain_text(ci.read(explain_of("c1")).await);
    let seen_by_ci = seen_by_ci
        .split("; priority:")
        .next()
        .unwrap_or_default()
        .split("; no later than")
        .next()
        .unwrap_or_default()
        .to_string();
    assert!(seen_by_ci.contains("the runner is busy"), "{seen_by_ci}");
    assert!(!seen_by_ci.contains("j1"), "{seen_by_ci}");
    assert!(!seen_by_ci.contains("order"), "{seen_by_ci}");
    assert!(
        !seen_by_ci.contains('(') && !seen_by_ci.contains("min"),
        "the age of the hidden job leaks: {seen_by_ci}"
    );
    let seen_by_owner = explain_text(alex.read(explain_of("j2")).await);
    assert!(
        seen_by_owner.contains("the runner is busy with order j1 ("),
        "{seen_by_owner}"
    );
}

const ALEX: &str = "local:alex";
const TEN_S: std::time::Duration = std::time::Duration::from_secs(10);
const MIN: u64 = 60_000;

fn bash_needed() -> lr_core::Requirements {
    let mut want = req(512, 1, 60);
    want.programs.push(lr_core::Program {
        name: "bash".into(),
        check: None,
    });
    want
}

fn sender_gone(job: &str, seq: u64) -> HubToBroker {
    let HubToBroker::Cancel(mut c) = cancel(job, seq) else {
        unreachable!()
    };
    c.code = ReasonCode::SenderGone;
    c.reason = None;
    HubToBroker::Cancel(c)
}

async fn cancel_acked(c: &mut Conn) {
    loop {
        if let BrokerToHub::CancelAck(_) = c.hub().await {
            return;
        }
    }
}

fn recent_of(s: &StatusView) -> Vec<(&str, JobState, Option<ReasonCode>, Option<&str>)> {
    s.recent
        .iter()
        .map(|j| {
            (
                j.job.0.as_str(),
                j.state,
                j.reason.clone(),
                j.cancelled_by.as_deref(),
            )
        })
        .collect()
}

#[tokio::test]
async fn recent_lists_cancelled_withdrawn_and_rejected_orders_with_actor_and_reason() {
    let h = Harness::start("");
    let (r, mut alex) = pool_with_jobs(&h).await;
    alex.send(&order("j3", req(512, 1, 60))).await;
    alex.accepted().await;
    h.clock.advance(TEN_S);
    alex.send(&sender_gone("j3", 2)).await;
    cancel_acked(&mut alex).await;
    h.clock.advance(TEN_S);
    alex.send(&cancel("j2", 2)).await;
    cancel_acked(&mut alex).await;
    h.clock.advance(TEN_S);
    alex.send(&order("j4", bash_needed())).await;
    let refused = alex.rejected().await;
    assert!(refused.detail.contains("bash"), "{}", refused.detail);
    h.clock.advance(TEN_S);
    r.send(&result("j1", 3, JobState::Passed, 0)).await;
    h.until_state(ALEX, "j1", JobState::Passed).await;
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    assert_eq!(
        recent_of(&s),
        vec![
            ("j1", JobState::Passed, None, None),
            (
                "j4",
                JobState::Cancelled,
                Some(ReasonCode::Rejected(RejectReason::NoMatchingRunner)),
                Some("broker")
            ),
            (
                "j2",
                JobState::Cancelled,
                Some(ReasonCode::CancelledByUser),
                Some("agent-1")
            ),
            (
                "j3",
                JobState::Cancelled,
                Some(ReasonCode::SenderGone),
                Some("agent-1")
            ),
        ],
        "newest end first, each with its reason and who ended it"
    );
    let mut bob = h.local_hub("bob").await;
    let theirs = status(bob.read(ReadRequest::Status(StatusFilter::default())).await);
    assert_eq!(theirs.recent.len(), 4);
    assert!(
        theirs.recent.iter().all(|j| j.cancelled_by.is_none()),
        "the canceller is hidden at summary visibility"
    );
}

#[tokio::test]
async fn history_offset_skips_runs_and_the_answer_counts_them_all() {
    let h = Harness::start("");
    let (r, mut alex) = pool_with_jobs(&h).await;
    alex.send(&order("j3", req(512, 1, 60))).await;
    alex.accepted().await;
    h.clock.advance(TEN_S);
    alex.send(&cancel("j2", 2)).await;
    cancel_acked(&mut alex).await;
    h.clock.advance(TEN_S);
    r.send(&result("j1", 3, JobState::Passed, 0)).await;
    h.until_state(ALEX, "j1", JobState::Passed).await;
    let page = |limit: u64, offset: Option<u64>| {
        ReadRequest::History(HistoryFilter {
            limit: Some(limit),
            offset,
            ..HistoryFilter::default()
        })
    };
    let ReadReply::History {
        jobs, next, total, ..
    } = alex.read(page(1, Some(1))).await
    else {
        panic!("history")
    };
    let ids: Vec<&str> = jobs.iter().map(|j| j.job.0.as_str()).collect();
    assert_eq!(ids, ["j2"], "the second most recently finished");
    assert_eq!((next.as_deref(), total), (Some("2"), Some(3)));
    let ReadReply::History {
        jobs, next, total, ..
    } = alex.read(page(2, Some(2))).await
    else {
        panic!("history")
    };
    let ids: Vec<&str> = jobs.iter().map(|j| j.job.0.as_str()).collect();
    assert_eq!(ids, ["j3"]);
    assert_eq!((next, total), (None, Some(3)));
    let ReadReply::History { jobs, total, .. } = alex.read(page(5, Some(50))).await else {
        panic!("history")
    };
    assert!(jobs.is_empty(), "past the end");
    assert_eq!(total, Some(3));
    let ReadReply::Details { jobs, total, .. } = alex
        .read(ReadRequest::HistoryDetails(HistoryFilter {
            limit: Some(1),
            offset: Some(2),
            ..HistoryFilter::default()
        }))
        .await
    else {
        panic!("details")
    };
    assert_eq!(jobs.len(), 1);
    assert_eq!(total, Some(3));
}

#[tokio::test]
async fn status_counts_the_whole_queue_whatever_the_size_of_the_list() {
    let h = Harness::start("");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    alex.send(&order("j3", req(512, 1, 60))).await;
    alex.accepted().await;
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter {
            limit: Some(1),
            ..StatusFilter::default()
        }))
        .await,
    );
    assert_eq!(s.queue.len(), 1);
    assert!(s.next.is_some(), "the list was cut");
    assert_eq!(s.queue_total, Some(2), "j2 and j3 wait");
}

#[tokio::test]
async fn history_window_keeps_the_runs_that_were_running_in_it() {
    let h = Harness::start("");
    let (r, mut alex) = pool_with_jobs(&h).await;
    let ids =
        |jobs: Vec<JobSummary>| -> Vec<String> { jobs.into_iter().map(|j| j.job.0).collect() };
    let at = |ms: u64| Some(lr_core::Timestamp(START + ms));
    let window = |since: Option<u64>, until: Option<u64>| {
        ReadRequest::History(HistoryFilter {
            ran_since: since.and_then(at),
            ran_until: until.and_then(at),
            ..HistoryFilter::default()
        })
    };
    assert_eq!(
        ids(history(alex.read(window(Some(5_000), None)).await)),
        ["j1"],
        "a run still going overlaps; an order that never started does not"
    );
    h.clock.advance(TEN_S);
    r.send(&result("j1", 3, JobState::Passed, 0)).await;
    h.until_state(ALEX, "j1", JobState::Passed).await;
    assert_eq!(
        ids(history(alex.read(window(Some(5_000), Some(8_000))).await)),
        ["j1"]
    );
    assert!(history(alex.read(window(Some(60_000), None)).await).is_empty());
    let before = ReadRequest::History(HistoryFilter {
        ran_until: Some(lr_core::Timestamp(START - 1)),
        ..HistoryFilter::default()
    });
    assert!(
        history(alex.read(before).await).is_empty(),
        "nothing had started before the window ended"
    );
}

#[tokio::test]
async fn history_lists_the_most_recently_finished_first_and_a_limit_keeps_them() {
    let h = Harness::start("");
    let (r, mut alex) = pool_with_jobs(&h).await;
    alex.send(&order("j3", req(512, 1, 60))).await;
    alex.accepted().await;
    h.clock.advance(TEN_S);
    alex.send(&cancel("j2", 2)).await;
    cancel_acked(&mut alex).await;
    h.clock.advance(TEN_S);
    r.send(&result("j1", 3, JobState::Passed, 0)).await;
    h.until_state(ALEX, "j1", JobState::Passed).await;
    let ids =
        |jobs: Vec<JobSummary>| -> Vec<String> { jobs.into_iter().map(|j| j.job.0).collect() };
    let ask = |limit: Option<u64>| {
        ReadRequest::History(HistoryFilter {
            limit,
            ..HistoryFilter::default()
        })
    };
    assert_eq!(
        ids(history(alex.read(ask(None)).await)),
        ["j1", "j2", "j3"],
        "the run that finished last comes first, an unfinished one last"
    );
    assert_eq!(ids(history(alex.read(ask(Some(1))).await)), ["j1"]);
    assert_eq!(ids(history(alex.read(ask(Some(2))).await)), ["j1", "j2"]);
    let details = alex
        .read(ReadRequest::HistoryDetails(HistoryFilter {
            limit: Some(2),
            ..HistoryFilter::default()
        }))
        .await;
    match details {
        ReadReply::Details { jobs, .. } => {
            let ids: Vec<&str> = jobs.iter().map(|d| d.summary.job.0.as_str()).collect();
            assert_eq!(ids, ["j1", "j2"]);
        }
        other => panic!("expected details, got {other:?}"),
    }
}

#[tokio::test]
async fn recent_honours_a_count_and_a_duration() {
    let h = Harness::start("");
    for (i, job) in ["a1", "a2", "a3"].iter().enumerate() {
        if i > 0 {
            h.clock.advance(std::time::Duration::from_millis(10 * MIN));
        }
        let mut alex = h.local_hub("alex").await;
        alex.send(&order(job, req(512, 1, 60))).await;
        alex.rejected().await;
    }
    h.clock.advance(std::time::Duration::from_millis(5 * MIN));
    let mut alex = h.local_hub("alex").await;
    let ask = |count: Option<u64>, since: Option<u64>| {
        ReadRequest::Status(StatusFilter {
            recent: Some(RecentFilter {
                count,
                since: since.map(|m| lr_core::Timestamp(START + m * MIN)),
            }),
            ..StatusFilter::default()
        })
    };
    let ids = |s: StatusView| -> Vec<String> { s.recent.into_iter().map(|j| j.job.0).collect() };
    assert_eq!(
        ids(status(alex.read(ask(Some(2), None)).await)),
        ["a3", "a2"]
    );
    assert_eq!(ids(status(alex.read(ask(None, Some(15))).await)), ["a3"]);
    assert_eq!(
        ids(status(alex.read(ask(None, Some(5))).await)),
        ["a3", "a2"]
    );
    assert_eq!(ids(status(alex.read(ask(Some(1), Some(0))).await)), ["a3"]);
    assert_eq!(
        ids(status(alex.read(ask(None, None)).await)),
        ["a3", "a2", "a1"]
    );
}

#[tokio::test]
async fn explain_answers_for_a_rejected_order_and_names_the_unmet_requirement() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j9", bash_needed())).await;
    alex.rejected().await;
    let text = explain_text(alex.read(explain_of("j9")).await);
    assert!(text.contains("rejected at intake"), "{text}");
    assert!(text.contains("rejected_no_matching_runner"), "{text}");
    assert!(text.contains("r1: bash not found"), "{text}");
    assert!(text.contains("by: broker"), "{text}");
    match alex.read(explain_of("never-sent")).await {
        ReadReply::NotFound { what } => assert_eq!(what, "job never-sent"),
        other => panic!("expected not found, got {other:?}"),
    }
}

#[tokio::test]
async fn explain_of_a_cancelled_order_names_who_cancelled_it_and_why() {
    let h = Harness::start("");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    alex.send(&cancel("j2", 2)).await;
    cancel_acked(&mut alex).await;
    let text = explain_text(alex.read(explain_of("j2")).await);
    assert!(text.contains("cancelled"), "{text}");
    assert!(text.contains("cancelled_by_user"), "{text}");
    assert!(text.contains("by: agent-1"), "{text}");
    assert!(text.contains("stop"), "{text}");
}

async fn runners_and_pools(c: &mut Conn) -> (Vec<RunnerInfo>, Vec<PoolInfo>) {
    match c.read(ReadRequest::Runners).await {
        ReadReply::Runners { runners, pools } => (runners, pools),
        other => panic!("runners, got {other:?}"),
    }
}

fn gpu_runner() -> WireCapabilities {
    let mut c = linux();
    c.tags.insert("gpu".into());
    c
}

fn mac_runner() -> WireCapabilities {
    caps(&["mac"], 16384, 8)
}

#[tokio::test]
async fn two_runners_of_one_pool_are_grouped_with_one_shared_budget() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", gpu_runner()).await;
    let _r2 = h.member_runner("r2", "10.0.0.8", mac_runner()).await;
    let mut alex = h.local_hub("alex").await;
    let mut want = req(1024, 2, 60);
    want.tags.insert("gpu".into());
    alex.send(&order("j1", want)).await;
    alex.accepted().await;
    r1.assign().await;
    let (runners, pools) = runners_and_pools(&mut alex).await;
    assert_eq!(pools.len(), 1, "{pools:?}");
    let pool = &pools[0];
    assert_eq!(pool.name, "default");
    assert_eq!((pool.mem_total_mb, pool.mem_free_mb), (16384, 16384 - 1024));
    assert_eq!((pool.cpu_total, pool.cpu_free), (8, 6));
    assert_eq!(pool.runners, ["r1".to_string(), "r2".to_string()]);
    assert_eq!(pool.held_tags.len(), 1);
    assert_eq!(pool.held_tags[0].tag, "gpu");
    assert_eq!(pool.held_tags[0].job, JobId("j1".into()));
    assert!(runners.iter().all(|r| r.pool.as_deref() == Some("default")));
    let (r1, r2) = (
        runners.iter().find(|r| r.name == "r1").unwrap(),
        runners.iter().find(|r| r.name == "r2").unwrap(),
    );
    assert_eq!((r1.busy, r2.busy), (Some(true), Some(false)));
    assert_eq!(
        (r1.can_start_now, r2.can_start_now),
        (Some(false), Some(true))
    );
    assert_eq!(r1.free_mem_mb, pool.mem_free_mb);
}

#[tokio::test]
async fn an_idle_runner_cannot_start_a_job_when_the_pool_is_full() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let _r2 = h.member_runner("r2", "10.0.0.8", mac_runner()).await;
    let mut alex = h.local_hub("alex").await;
    let (before, _) = runners_and_pools(&mut alex).await;
    let idle = before.iter().find(|r| r.name == "r2").unwrap();
    assert_eq!((idle.busy, idle.can_start_now), (Some(false), Some(true)));
    alex.send(&order("j1", req(1024, 8, 60))).await;
    alex.accepted().await;
    r1.assign().await;
    let (after, pools) = runners_and_pools(&mut alex).await;
    let idle = after.iter().find(|r| r.name == "r2").unwrap();
    assert_eq!(idle.busy, Some(false));
    assert_eq!(idle.can_start_now, Some(false));
    assert_eq!(pools[0].cpu_free, 0);
}

#[tokio::test]
async fn foreign_jobs_are_summarised_for_a_viewer_with_summary_visibility() {
    for (others, shown) in [("summary", false), ("none", false), ("full", true)] {
        let h = Harness::start(&format!("[visibility]\nothers_orders = \"{others}\"\n"));
        let mut r1 = h.member_runner("r1", "10.0.0.7", gpu_runner()).await;
        let mut alex = h.local_hub("alex").await;
        let mut bob = h.local_hub("bob").await;
        let mut want = req(1024, 2, 60);
        want.tags.insert("gpu".into());
        alex.send(&order("j1", want)).await;
        alex.accepted().await;
        r1.assign().await;
        let (bobs_runners, seen_by_bob) = runners_and_pools(&mut bob).await;
        let on_runner = &bobs_runners[0].held_tags;
        assert_eq!(on_runner.len(), 1, "{others}");
        assert_eq!(on_runner[0].tag, "gpu", "{others}");
        assert_eq!(!on_runner[0].job.0.is_empty(), shown, "{others}");
        let pool = &seen_by_bob[0];
        assert_eq!(
            (pool.mem_free_mb, pool.cpu_free),
            (16384 - 1024, 6),
            "{others}"
        );
        assert_eq!(pool.held_tags.len(), 1, "{others}");
        assert_eq!(pool.held_tags[0].tag, "gpu", "{others}");
        let id = &pool.held_tags[0].job;
        assert_eq!(!id.0.is_empty(), shown, "{others}: {id:?}");
        let (alexs_runners, seen_by_alex) = runners_and_pools(&mut alex).await;
        assert_eq!(seen_by_alex[0].held_tags[0].job, JobId("j1".into()));
        assert_eq!(
            alexs_runners[0].held_tags[0].job,
            JobId("j1".into()),
            "{others}"
        );
    }
}

#[tokio::test]
async fn an_unknown_canceller_is_absent_not_empty() {
    let h = Harness::start("");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    let HubToBroker::Cancel(mut c) = cancel("j2", 2) else {
        unreachable!()
    };
    c.by.label = String::new();
    alex.send(&HubToBroker::Cancel(c)).await;
    cancel_acked(&mut alex).await;
    let row = h.until_state(ALEX, "j2", JobState::Cancelled).await;
    assert_eq!(row.job.cancelled_by, None, "an empty actor was stored");
    let runs = history(
        alex.read(ReadRequest::History(HistoryFilter::default()))
            .await,
    );
    let j2 = runs.iter().find(|s| s.job.0 == "j2").unwrap();
    assert_eq!(j2.cancelled_by, None);
    let text = explain_text(alex.read(explain_of("j2")).await);
    assert!(!text.contains("by:"), "{text}");
}

#[tokio::test]
async fn explain_of_a_running_job_names_the_zone_of_its_runner() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    alex.sync().await;
    let ReadReply::Explain { text, .. } = alex
        .read(ReadRequest::Explain {
            job: JobId("j1".into()),
            client: None,
        })
        .await
    else {
        panic!("explain")
    };
    assert!(
        text.starts_with("running on runner r1 (zone ") && text.ends_with(')'),
        "{text}"
    );
}

#[tokio::test]
async fn explain_of_a_waiting_order_says_why_the_other_runners_do_not_take_it() {
    let h = Harness::start("");
    let mut r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let _r2 = h
        .member_runner("r2", "10.0.0.8", caps(&["linux"], 256, 2))
        .await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(512, 1, 60))).await;
    alex.accepted().await;
    r1.assign().await;
    r1.send(&started("j1", 1)).await;
    alex.send(&order("j2", req(512, 1, 60))).await;
    alex.accepted().await;
    let text = explain_text(alex.read(explain_of("j2")).await);
    assert!(
        text.contains("r2: needs 512 MB, the runner has 256"),
        "{text}"
    );
    assert!(!text.contains("r1: needs"), "{text}");
}

#[tokio::test]
async fn a_reader_without_access_gets_no_needs() {
    let h = Harness::start("");
    let (_r, _alex) = pool_with_jobs(&h).await;
    let mut bob = h.local_hub("bob").await;
    let s = status(bob.read(ReadRequest::Status(StatusFilter::default())).await);
    assert!(s.running[0].needs.is_none() && s.queue[0].needs.is_none());
    let ReadReply::Job(d) = bob.read(show("j1")).await else {
        panic!("summary shows the run")
    };
    assert!(d.needs.is_none());
}

#[tokio::test]
async fn the_owner_gets_needs_with_programs() {
    let h = Harness::start("");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    let s = status(
        alex.read(ReadRequest::Status(StatusFilter::default()))
            .await,
    );
    let running = s.running[0].needs.as_ref().expect("running needs");
    assert_eq!(
        (running.requirements.mem_mb, running.requirements.cpu),
        (1024, 2)
    );
    let queued = s.queue[0].needs.as_ref().expect("queued needs");
    assert_eq!(queued.requirements.mem_mb, 512);
    let ReadReply::Job(d) = alex.read(show("j1")).await else {
        panic!("own run")
    };
    assert_eq!(d.needs.as_ref(), Some(running));
    alex.send(&order("j9", bash_needed())).await;
    alex.rejected().await;
    let ReadReply::Job(refused) = alex.read(show("j9")).await else {
        panic!("own refused order")
    };
    let wanted = refused
        .needs
        .expect("a finished order keeps what it needed");
    assert_eq!(wanted.requirements.programs[0].name, "bash");
}

fn with_programs(mut c: WireCapabilities, programs: &[&str]) -> WireCapabilities {
    c.programs = programs.iter().map(|p| p.to_string()).collect();
    c
}

fn emulator_needed() -> lr_core::Requirements {
    let mut want = req(512, 1, 60);
    want.programs.push(lr_core::Program {
        name: "android-emulator".into(),
        check: None,
    });
    want
}

fn fits_of(reply: ReadReply) -> Option<Vec<RunnerFit>> {
    match reply {
        ReadReply::Explain { fits, .. } => fits,
        other => panic!("expected explain, got {other:?}"),
    }
}

fn fit(runner: &str, reasons: &[&str], state: RunnerLiveness) -> RunnerFit {
    RunnerFit {
        runner: runner.into(),
        fits: reasons.is_empty(),
        reasons: reasons.iter().map(|r| r.to_string()).collect(),
        state,
        unmanaged: false,
        speed_milli: None,
        timeout_s: None,
        cpu: None,
    }
}

async fn one_fits_of_three(h: &Harness) -> (Vec<Conn>, Conn) {
    let mut r1 = h
        .member_runner(
            "r1",
            "10.0.0.7",
            with_programs(linux(), &["android-emulator"]),
        )
        .await;
    let r2 = h.member_runner("r2", "10.0.0.8", linux()).await;
    let small = with_programs(caps(&["linux"], 256, 2), &["android-emulator"]);
    let r3 = h.member_runner("r3", "10.0.0.9", small).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", emulator_needed())).await;
    alex.accepted().await;
    r1.assign().await;
    r1.send(&started("j1", 1)).await;
    alex.send(&order("j2", emulator_needed())).await;
    alex.accepted().await;
    alex.sync().await;
    (vec![r1, r2, r3], alex)
}

fn fits_query(requirements: lr_core::Requirements) -> ReadRequest {
    ReadRequest::Fits {
        needs: JobNeeds {
            requirements,
            args: Default::default(),
            bound_args: Vec::new(),
            zones_default: false,
            ran_with: None,
        },
    }
}

fn fits_answer(reply: ReadReply) -> Vec<RunnerFit> {
    match reply {
        ReadReply::Fits { fits } => fits,
        other => panic!("expected fits, got {other:?}"),
    }
}

#[tokio::test]
async fn explain_lists_fitting_and_not_fitting_runners_with_reasons() {
    let h = Harness::start("");
    let (_runners, mut alex) = one_fits_of_three(&h).await;
    let fits = fits_of(alex.read(explain_of("j2")).await).expect("the owner gets fits");
    assert_eq!(
        fits,
        vec![
            fit("r1", &[], RunnerLiveness::Online),
            fit(
                "r2",
                &["android-emulator not found"],
                RunnerLiveness::Online
            ),
            fit(
                "r3",
                &["needs 512 MB, the runner has 256"],
                RunnerLiveness::Online
            ),
        ]
    );
    let running = fits_of(alex.read(explain_of("j1")).await).expect("a running job has fits");
    assert_eq!(running, fits);
}

#[tokio::test]
async fn the_explain_text_for_not_fitting_runners_is_unchanged() {
    let h = Harness::start("");
    let (_runners, mut alex) = one_fits_of_three(&h).await;
    let text = explain_text(alex.read(explain_of("j2")).await);
    assert!(
        text.contains(
            "; runners that do not suit it: r2: android-emulator not found; \
             r3: needs 512 MB, the runner has 256; priority: "
        ),
        "{text}"
    );
}

#[tokio::test]
async fn an_offline_runner_that_fits_is_listed_as_fits_with_state_offline() {
    let h = Harness::start("");
    let r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    let _r2 = h
        .member_runner("r2", "10.0.0.8", caps(&["linux"], 256, 2))
        .await;
    r1.close().await;
    let mut alex = h.local_hub("alex").await;
    alex.until_runner("r1", false).await;
    let fits = fits_answer(alex.read(fits_query(req(512, 1, 60))).await);
    assert_eq!(
        fits,
        vec![
            fit("r1", &[], RunnerLiveness::Offline),
            fit(
                "r2",
                &["needs 512 MB, the runner has 256"],
                RunnerLiveness::Online
            ),
        ]
    );
}

#[tokio::test]
async fn a_runner_offline_for_more_than_seven_days_is_left_out() {
    let h = Harness::start("");
    let r1 = h.member_runner("r1", "10.0.0.7", linux()).await;
    r1.close().await;
    let mut watcher = h.local_hub("root").await;
    watcher.until_runner("r1", false).await;
    watcher.close().await;
    h.clock
        .advance(std::time::Duration::from_secs(LONG_OFFLINE_S + 60));
    let _r2 = h.member_runner("r2", "10.0.0.8", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let ReadReply::Runners { runners, .. } = alex.read(ReadRequest::Runners).await else {
        panic!("runners")
    };
    assert!(runners.iter().any(|r| r.name == "r1" && r.long_offline()));
    let fits = fits_answer(alex.read(fits_query(req(512, 1, 60))).await);
    assert_eq!(fits, vec![fit("r2", &[], RunnerLiveness::Online)]);
}

#[tokio::test]
async fn a_reader_without_access_gets_no_fits() {
    let h = Harness::start("");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    assert!(fits_of(alex.read(explain_of("j2")).await).is_some());
    let mut bob = h.local_hub("bob").await;
    let reply = bob.read(explain_of("j2")).await;
    assert!(matches!(reply, ReadReply::Explain { .. }), "{reply:?}");
    assert_eq!(fits_of(reply), None);
    assert_eq!(fits_of(bob.read(explain_of("j1")).await), None);
}

async fn finished_with_bash(h: &Harness, damage: bool) -> Conn {
    let mut r1 = h
        .member_runner("r1", "10.0.0.7", with_programs(linux(), &["bash"]))
        .await;
    let _r2 = h.member_runner("r2", "10.0.0.8", linux()).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", bash_needed())).await;
    alex.accepted().await;
    r1.assign().await;
    r1.send(&started("j1", 1)).await;
    h.until_state(ALEX, "j1", JobState::Running).await;
    if damage {
        let broken = lr_abstractions::JobSpecRow {
            resolved_json: "{".into(),
        };
        let key = lr_abstractions::JobKey::new(ALEX, "j1");
        assert_eq!(
            lr_abstractions::BrokerStore::replace_spec(&*h.store, &key, broken)
                .await
                .unwrap(),
            lr_abstractions::Applied::Changed
        );
    }
    r1.send(&result("j1", 2, JobState::Passed, 0)).await;
    h.until_state(ALEX, "j1", JobState::Passed).await;
    alex
}

#[tokio::test]
async fn a_finished_job_is_judged_by_its_stored_order() {
    let h = Harness::start("");
    let mut alex = finished_with_bash(&h, false).await;
    let fits = fits_of(alex.read(explain_of("j1")).await).expect("stored order is readable");
    assert_eq!(
        fits,
        vec![
            fit("r1", &[], RunnerLiveness::Online),
            fit("r2", &["bash not found"], RunnerLiveness::Online),
        ]
    );
}

#[tokio::test]
async fn a_finished_job_with_no_readable_stored_order_has_no_fits_and_no_error() {
    let h = Harness::start("");
    let mut alex = finished_with_bash(&h, true).await;
    let reply = alex.read(explain_of("j1")).await;
    let ReadReply::Explain { text, fits, .. } = reply else {
        panic!("expected explain, got {reply:?}")
    };
    assert!(text.starts_with("finished: passed"), "{text}");
    assert_eq!(fits, None);
}

#[tokio::test]
async fn fits_request_returns_the_same_list_as_explain_for_the_same_requirements() {
    let h = Harness::start("");
    let (_runners, mut alex) = one_fits_of_three(&h).await;
    let explained = fits_of(alex.read(explain_of("j2")).await).expect("fits");
    let asked = fits_answer(alex.read(fits_query(emulator_needed())).await);
    assert_eq!(asked, explained);
    assert_eq!(asked.iter().filter(|f| f.fits).count(), 1);
}

#[tokio::test]
async fn fits_of_an_order_the_broker_would_refuse_say_so_for_every_runner() {
    let h = Harness::start("");
    let (_runners, mut alex) = one_fits_of_three(&h).await;
    let mut needs = emulator_needed();
    needs.secrets.insert("token".into());
    let fits = fits_answer(alex.read(fits_query(needs)).await);
    assert_eq!(fits.len(), 3);
    for f in &fits {
        assert!(!f.fits, "{f:?}");
        assert!(
            f.reasons[0]
                .starts_with("the broker would refuse the order: secret token is not allowed"),
            "{f:?}"
        );
    }
    let plain = fits_answer(alex.read(fits_query(emulator_needed())).await);
    assert!(
        plain[0].fits,
        "an order the broker takes keeps the verdict of the runner"
    );
}

#[tokio::test]
async fn the_run_keeps_the_system_the_runner_reported_when_it_was_assigned() {
    let h = Harness::start("");
    let mut caps = linux();
    caps.os = Some("Ubuntu 26.04 LTS".into());
    let mut r = h.member_runner("r1", "10.0.0.7", caps).await;
    let mut alex = h.local_hub("alex").await;
    alex.send(&order("j1", req(1024, 2, 60))).await;
    alex.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    let ReadReply::Job(d) = alex.read(show("j1")).await else {
        panic!("own run")
    };
    assert_eq!(d.runner_os.as_deref(), Some("Ubuntu 26.04 LTS"));
    let mut plain = h.member_runner("r2", "10.0.0.8", linux()).await;
    alex.send(&order("j2", req(1024, 2, 60))).await;
    alex.accepted().await;
    plain.assign().await;
    plain.send(&started("j2", 1)).await;
    let ReadReply::Job(d) = alex.read(show("j2")).await else {
        panic!("own run")
    };
    assert_eq!(
        d.runner_os, None,
        "a runner that reported none leaves the system unknown"
    );
}

#[tokio::test]
async fn history_show_gives_the_bound_arguments_of_the_order() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut placed = order("j1", req(512, 1, 60));
    let bound = vec![("ref".to_string(), "main".to_string())];
    if let HubToBroker::Order(o) = &mut placed {
        o.spec.bound_args = bound.clone();
    }
    alex.send(&placed).await;
    alex.accepted().await;
    let ReadReply::Job(d) = alex.read(show("j1")).await else {
        panic!("own order")
    };
    assert_eq!(d.needs.expect("own order has needs").bound_args, bound);
}

#[tokio::test]
async fn fits_of_an_order_no_runner_suits_give_each_runner_its_own_reason_only() {
    let h = Harness::start("");
    let (_runners, mut alex) = one_fits_of_three(&h).await;
    let mut needs = emulator_needed();
    needs.tags.insert("gpu".into());
    let fits = fits_answer(alex.read(fits_query(needs)).await);
    assert_eq!(fits.len(), 3);
    for f in &fits {
        assert!(!f.fits, "{f:?}");
        assert!(
            f.reasons.iter().all(|r| !r.contains("would refuse")),
            "{f:?}"
        );
        assert!(f.reasons.iter().any(|r| r.contains("gpu")), "{f:?}");
    }
}

#[tokio::test]
async fn the_record_of_a_cancelled_order_carries_the_text_of_the_user() {
    let h = Harness::start("");
    let (_r, mut alex) = pool_with_jobs(&h).await;
    alex.send(&cancel("j2", 2)).await;
    cancel_acked(&mut alex).await;
    let ReadReply::Job(shown) = alex.read(show("j2")).await else {
        panic!("the record")
    };
    assert_eq!(shown.cancel_text.as_deref(), Some("stop"));
    let ReadReply::Details { jobs, .. } = alex
        .read(ReadRequest::HistoryDetails(HistoryFilter::default()))
        .await
    else {
        panic!("details")
    };
    let j2 = jobs.iter().find(|d| d.summary.job.0 == "j2").unwrap();
    assert_eq!(j2.cancel_text.as_deref(), Some("stop"));
    let mut bob = h.local_hub("bob").await;
    let ReadReply::Job(theirs) = bob.read(show("j2")).await else {
        panic!("the record at summary visibility")
    };
    assert_eq!(theirs.summary.state, JobState::Cancelled);
    assert_eq!(theirs.cancelled_by, None);
    assert_eq!(theirs.cancel_text, None, "hidden with the canceller");
}

#[tokio::test]
async fn the_record_of_a_run_of_a_restarted_runner_carries_the_cause() {
    let h = Harness::start("");
    let (mut r, mut alex) = pool_with_jobs(&h).await;
    let detail = "the runner restarted while the job ran; cause: machine_rebooted";
    let mut ended = result("j1", 3, JobState::Failed, 0);
    if let RunnerToBroker::JobResult(m) = &mut ended {
        m.exit_code = None;
        m.reason = Some(ReasonCode::RunnerRestarted);
        m.detail = Some(detail.into());
    }
    r.send(&ended).await;
    r.assign().await;
    alex.sync().await;
    let ReadReply::Job(shown) = alex.read(show("j1")).await else {
        panic!("the record")
    };
    assert_eq!(shown.cancel_text.as_deref(), Some(detail));
    let mut bob = h.local_hub("bob").await;
    let ReadReply::Job(theirs) = bob.read(show("j1")).await else {
        panic!("the record at summary visibility")
    };
    assert_eq!(
        theirs.cancel_text, None,
        "hidden with the other order fields"
    );
}

async fn others_fixture(h: &Harness) -> (Conn, Conn, Conn) {
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut bob = h.local_hub("bob").await;
    finished_runs(h, &mut r, &mut [(&mut alex, "a1"), (&mut bob, "b1")]).await;
    let mut hook = h.local_slot("alex").await;
    hook.send(&HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "ci".into(),
        kind: UnmanagedKind::Actions,
        dir: Some("/opt/actions-runner".into()),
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
    h.clock.advance(std::time::Duration::from_secs(20));
    hook.send(&HubToBroker::SlotRelease(SlotRelease {
        name: "ci".into(),
        job: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::SlotReleased(_)));
    let root = h.local_hub("root").await;
    (alex, bob, root)
}

async fn stats_of(who: &mut Conn, filter: StatsFilter) -> StatsView {
    match who.read(ReadRequest::Stats(filter)).await {
        ReadReply::Stats(stats) => stats,
        other => panic!("expected stats, got {other:?}"),
    }
}

async fn load_of(who: &mut Conn, filter: LoadFilter) -> LoadView {
    match who.read(ReadRequest::Load(filter)).await {
        ReadReply::Load(load) => *load,
        other => panic!("expected load, got {other:?}"),
    }
}

#[tokio::test]
async fn others_are_counted_with_the_slot_unless_their_orders_are_hidden() {
    let both = Some(Others {
        runs: 2,
        busy_ms: 23_000,
    });
    for (setting, expected) in [("summary", both), ("full", both), ("none", None)] {
        let h = Harness::start(&format!("[visibility]\nothers_orders = \"{setting}\"\n"));
        let (_alex, mut bob, _root) = others_fixture(&h).await;
        let stats = stats_of(&mut bob, StatsFilter::default()).await;
        assert_eq!(stats.own_only, Some(true), "{setting}");
        assert_eq!(stats.others, expected, "{setting}");
        assert_eq!(stats.clients.len(), 1, "{setting}");
        let load = load_of(&mut bob, LoadFilter::default()).await;
        assert_eq!(load.own_only, Some(true), "{setting}");
        assert_eq!(load.others, expected, "{setting}");
        assert_eq!(load.all.runs, 1, "{setting}");
    }
}

#[tokio::test]
async fn others_of_a_filter_by_a_hidden_field_are_left_out() {
    let none = StatsFilter {
        profile: Some("no-such-profile".into()),
        ..StatsFilter::default()
    };
    let project = StatsFilter {
        project: Some("no-such-project".into()),
        ..StatsFilter::default()
    };
    for filter in [none, project] {
        let h = Harness::start("");
        let (_alex, mut bob, _root) = others_fixture(&h).await;
        let stats = stats_of(&mut bob, filter.clone()).await;
        assert_eq!(
            (stats.own_only, stats.others),
            (Some(true), None),
            "{filter:?}"
        );

        let h = Harness::start("[visibility]\nothers_orders = \"full\"\n");
        let (_alex, mut bob, _root) = others_fixture(&h).await;
        let stats = stats_of(&mut bob, filter.clone()).await;
        assert_eq!(stats.others, Some(Others::default()), "{filter:?}");
    }
}

#[tokio::test]
async fn others_are_not_marked_for_the_owner() {
    let h = Harness::start("");
    let (_alex, _bob, mut root) = others_fixture(&h).await;
    let stats = stats_of(&mut root, StatsFilter::default()).await;
    assert_eq!((stats.own_only, stats.others), (Some(false), None));
    let load = load_of(&mut root, LoadFilter::default()).await;
    assert_eq!((load.own_only, load.others), (Some(false), None));
}

async fn finished_as(
    h: &Harness,
    r: &mut Conn,
    hub: &mut Conn,
    job: &str,
    profile: &str,
    project: &str,
    secs: u64,
) {
    let mut msg = order(job, req(512, 1, 60));
    if let HubToBroker::Order(o) = &mut msg {
        o.spec.profile = profile.into();
        o.spec.identity.project = project.into();
    }
    hub.send(&msg).await;
    hub.accepted().await;
    r.assign().await;
    r.send(&started(job, 1)).await;
    while !matches!(hub.hub().await, BrokerToHub::Started(_)) {}
    h.clock.advance(std::time::Duration::from_secs(secs));
    r.send(&result(job, 2, JobState::Passed, 0)).await;
    r.acked(2).await;
    hub.sync().await;
}

#[tokio::test]
async fn others_at_full_visibility_count_only_the_runs_the_filter_matches() {
    let h = Harness::start("[visibility]\nothers_orders = \"full\"\n");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut bob = h.local_hub("bob").await;
    finished_as(&h, &mut r, &mut bob, "b1", "lint", "other/repo", 3).await;
    finished_as(&h, &mut r, &mut alex, "a1", "lint", "owner/repo", 5).await;
    finished_as(&h, &mut r, &mut alex, "a2", "unit", "other/repo", 7).await;
    finished_as(&h, &mut r, &mut alex, "a3", "unit", "owner/repo", 11).await;
    let by = |profile: Option<&str>, project: Option<&str>| StatsFilter {
        profile: profile.map(str::to_string),
        project: project.map(str::to_string),
        ..StatsFilter::default()
    };
    for (filter, runs, busy_ms) in [
        (by(None, None), 3, 23_000),
        (by(Some("lint"), None), 1, 5_000),
        (by(Some("unit"), None), 2, 18_000),
        (by(None, Some("other/repo")), 1, 7_000),
        (by(Some("lint"), Some("owner/repo")), 1, 5_000),
    ] {
        let stats = stats_of(&mut bob, filter.clone()).await;
        assert_eq!(stats.others, Some(Others { runs, busy_ms }), "{filter:?}");
    }
}

#[tokio::test]
async fn others_count_a_held_slot_only_once_it_is_released() {
    let h = Harness::start("");
    let mut bob = h.local_hub("bob").await;
    let mut hook = h.local_slot("alex").await;
    hook.send(&HubToBroker::UnmanagedAdd(UnmanagedAdd {
        name: "ci".into(),
        kind: UnmanagedKind::Actions,
        dir: Some("/opt/actions-runner".into()),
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
    h.clock.advance(std::time::Duration::from_secs(20));
    let mut root = h.local_hub("root").await;
    let owner = load_of(&mut root, LoadFilter::default()).await;
    assert_eq!((owner.all.runs, owner.all.busy_ms), (0, 0));
    let load = load_of(&mut bob, LoadFilter::default()).await;
    assert_eq!(load.others, Some(Others::default()));
    let stats = stats_of(&mut bob, StatsFilter::default()).await;
    assert_eq!(stats.others, Some(Others::default()));
    hook.send(&HubToBroker::SlotRelease(SlotRelease {
        name: "ci".into(),
        job: None,
    }))
    .await;
    assert!(matches!(hook.hub().await, BrokerToHub::SlotReleased(_)));
    let held = Some(Others {
        runs: 1,
        busy_ms: 20_000,
    });
    let load = load_of(&mut bob, LoadFilter::default()).await;
    assert_eq!(load.others, held);
    let stats = stats_of(&mut bob, StatsFilter::default()).await;
    assert_eq!(stats.others, held);
}

#[tokio::test]
async fn a_client_is_told_which_of_the_named_secrets_its_label_may_use_and_no_more() {
    let h = Harness::start(
        "[[local_user]]\nname = \"carol\"\nlabel = \"dev\"\n[[secrets.allow]]\nlabel = \"dev\"\nnames = [\"mine\", \"unasked\"]\n",
    );
    let mut carol = h.local_hub("carol").await;
    let reply = carol
        .read(ReadRequest::SecretAccess {
            names: ["mine".to_string(), "theirs".to_string()].into(),
        })
        .await;
    assert_eq!(
        reply,
        ReadReply::SecretAccess {
            label: "dev".into(),
            allowed: ["mine".to_string()].into(),
        }
    );
}
