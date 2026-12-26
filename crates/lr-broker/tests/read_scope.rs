mod common;

use common::harness::*;
use lr_abstractions::store_contract::fixtures::intake;
use lr_abstractions::{BrokerStore, JobRecord, JobRow, SourceKind};
use lr_core::{JobId, JobState, MachineRef, Timestamp};
use lr_proto::*;

async fn running(h: &Harness) -> (Conn, Conn) {
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.local_hub("alex").await;
    hub.send(&order("j1", req(512, 1, 60))).await;
    hub.accepted().await;
    r.assign().await;
    r.send(&started("j1", 1)).await;
    hub.started_notice().await;
    (r, hub)
}

async fn log_reply(c: &mut Conn, step: Option<&str>, follow: bool) -> Result<String, ReadReply> {
    c.send(&HubToBroker::Read(ReadCall {
        req: 77,
        request: ReadRequest::Log {
            job: JobId("j1".into()),
            step: step.map(str::to_string),
            tail: None,
            follow,
            client: None,
            small_frames: false,
        },
    }))
    .await;
    let mut text = String::new();
    loop {
        match c.hub().await {
            BrokerToHub::LogChunk(l) if l.req == 77 => {
                text.push_str(&l.text);
                if l.end {
                    return Ok(text);
                }
            }
            BrokerToHub::ReadReply(a) if a.req == 77 => return Err(a.reply),
            _ => {}
        }
    }
}

#[tokio::test]
async fn log_step_filter_returns_only_that_step() {
    let h = Harness::start("");
    let (mut r, mut hub) = running(&h).await;
    r.send(&chunk("j1", 2, "=== step build | project=o/r ===\nb1\n"))
        .await;
    r.send(&chunk("j1", 3, "b2\n=== step test ===\nt1\n")).await;
    r.send(&chunk("j1", 4, "=== step test cancelled at 5 ===\n"))
        .await;
    r.acked(4).await;
    hub.sync().await;
    assert_eq!(
        log_reply(&mut hub, Some("build"), false).await.unwrap(),
        "=== step build | project=o/r ===\nb1\nb2\n"
    );
    assert_eq!(
        log_reply(&mut hub, Some("test"), false).await.unwrap(),
        "=== step test ===\nt1\n=== step test cancelled at 5 ===\n"
    );
    assert_eq!(log_reply(&mut hub, Some("nope"), false).await.unwrap(), "");
}

#[tokio::test]
async fn status_reads_only_the_tail_of_a_running_log() {
    let h = Harness::start("");
    let (mut r, mut hub) = running(&h).await;
    r.send(&chunk("j1", 2, "one\ntwo\n")).await;
    r.acked(2).await;
    let ReadReply::Status(s) = hub.read(ReadRequest::Status(StatusFilter::default())).await else {
        panic!("status");
    };
    assert_eq!(s.running[0].last_lines, vec!["one", "two"]);
    assert_eq!(h.faults.reads(), 0);
}

#[tokio::test]
async fn lookups_scan_a_bounded_number_of_records_and_the_history_none() {
    let h = Harness::start("");
    let (_r, mut hub) = running(&h).await;
    let before = h.faults.seen_filters().len();
    hub.read(ReadRequest::History(HistoryFilter::default()))
        .await;
    assert_eq!(h.faults.seen_filters().len(), before);
    let mut bob = h.local_hub("bob").await;
    bob.read(ReadRequest::HistoryShow {
        job: JobId("j1".into()),
        client: None,
    })
    .await;
    let filters = h.faults.seen_filters();
    assert!(!filters.is_empty());
    assert!(filters.iter().all(|f| f.limit.is_some()), "{filters:?}");
}

#[tokio::test]
async fn local_runner_machine_is_hidden_from_other_clients() {
    let h = Harness::start("");
    let _mine = h.local_runner("alex", "lr", linux()).await;
    let machine_seen = |runners: &[RunnerInfo]| runners[0].caps.machine.clone();
    for (user, expected) in [
        ("bob", None),
        ("alex", Some(MachineRef("local:alex".into()))),
        ("root", Some(MachineRef("local:alex".into()))),
    ] {
        let mut c = h.local_hub(user).await;
        let ReadReply::Runners { runners, .. } = c.read(ReadRequest::Runners).await else {
            panic!("runners");
        };
        assert_eq!(machine_seen(&runners), expected, "{user}");
        c.send(&HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
            req: 5,
            probe: None,
            load_window_s: None,
            more_windows_s: Vec::new(),
        }))
        .await;
        let caps = loop {
            if let BrokerToHub::CapabilitiesReply(r) = c.hub().await {
                break r;
            }
        };
        assert_eq!(caps.runners[0].caps.machine, expected, "{user}");
    }
}

#[tokio::test]
async fn show_needs_the_client_when_two_clients_use_one_job_id() {
    let h = Harness::start("");
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut alex = h.local_hub("alex").await;
    let mut bob = h.local_hub("bob").await;
    for (c, later_ms) in [(&mut alex, 0), (&mut bob, 5)] {
        h.clock.advance(std::time::Duration::from_millis(later_ms));
        c.send(&order("j1", req(512, 1, 60))).await;
        c.accepted().await;
        let a = r.assign().await;
        r.send(&started("j1", 1)).await;
        r.send(&result("j1", 2, JobState::Passed, 0)).await;
        r.acked(2).await;
        assert_eq!(a.job, JobId("j1".into()));
    }
    let mut root = h.local_hub("root").await;
    let show = |client: Option<&str>| ReadRequest::HistoryShow {
        job: JobId("j1".into()),
        client: client.map(str::to_string),
    };
    assert!(
        matches!(root.read(show(None)).await, ReadReply::NotFound { what } if what.contains("local:bob"))
    );
    match root.read(show(Some("local:bob"))).await {
        ReadReply::Job(d) => assert_eq!(d.summary.queued_at, lr_core::Timestamp(START + 5)),
        other => panic!("expected the run, got {other:?}"),
    }
}

fn history_ids(reply: ReadReply) -> Vec<String> {
    match reply {
        ReadReply::History { jobs, .. } => jobs.into_iter().map(|j| j.job.0).collect(),
        other => panic!("expected history, got {other:?}"),
    }
}

#[tokio::test]
async fn history_mine_shows_only_the_askers_runs_whatever_the_visibility() {
    let h = Harness::start("[visibility]\nothers_orders = \"full\"\n");
    let (_r, _alex) = running(&h).await;
    let mut bob = h.local_hub("bob").await;
    bob.send(&order("b1", req(512, 1, 60))).await;
    bob.accepted().await;
    let all = history_ids(
        bob.read(ReadRequest::History(HistoryFilter::default()))
            .await,
    );
    assert!(all.contains(&"j1".to_string()) && all.contains(&"b1".to_string()));
    let mine = HistoryFilter {
        mine: true,
        ..HistoryFilter::default()
    };
    assert_eq!(
        history_ids(bob.read(ReadRequest::History(mine)).await),
        ["b1"]
    );
    let mine_over_client = HistoryFilter {
        mine: true,
        client: Some("local:alex".into()),
        ..HistoryFilter::default()
    };
    assert_eq!(
        history_ids(bob.read(ReadRequest::History(mine_over_client)).await),
        ["b1"],
        "mine wins over a named client"
    );
}

#[tokio::test]
async fn a_cursor_at_the_top_of_the_range_ends_the_listing() {
    let h = Harness::start("");
    let (_r, mut alex) = running(&h).await;
    alex.send(&order("j2", req(512, 1, 60))).await;
    alex.accepted().await;
    let reply = alex
        .read(ReadRequest::Status(StatusFilter {
            limit: Some(5),
            cursor: Some(u64::MAX.to_string()),
            ..StatusFilter::default()
        }))
        .await;
    match reply {
        ReadReply::Status(s) => assert!(s.queue.is_empty() && s.next.is_none(), "{s:?}"),
        other => panic!("expected status, got {other:?}"),
    }
    let after = alex
        .read(ReadRequest::Status(StatusFilter::default()))
        .await;
    assert!(
        matches!(after, ReadReply::Status(_)),
        "the engine keeps running"
    );
}

async fn ended(h: &Harness, job: &str, finished: u64, change: impl FnOnce(&mut JobRow)) {
    let i = intake("local:alex", job, "unit", Timestamp(START));
    let mut row = i.job;
    row.state = JobState::Passed;
    row.finished_at = Some(Timestamp(START + finished));
    change(&mut row);
    let run = JobRecord {
        job: row,
        steps: i.steps,
        spec: i.spec,
        github: i.github,
        log: None,
    };
    h.store.record_slot_run(run).await.unwrap();
}

fn searched(search: HistorySelect) -> HistoryFilter {
    HistoryFilter {
        search: Some(Box::new(HistorySelect {
            broker: "office".into(),
            ..search
        })),
        ..HistoryFilter::default()
    }
}

async fn found(c: &mut Conn, filter: HistoryFilter) -> (Vec<String>, Option<u64>) {
    match c.read(ReadRequest::History(filter)).await {
        ReadReply::History {
            jobs,
            total,
            selected,
            ..
        } => {
            assert!(selected, "the broker says that it searched");
            (jobs.into_iter().map(|j| j.job.0).collect(), total)
        }
        other => panic!("expected history, got {other:?}"),
    }
}

fn wanted(set: impl FnOnce(&mut HistorySelect)) -> HistoryFilter {
    let mut search = HistorySelect::default();
    set(&mut search);
    searched(search)
}

#[tokio::test]
async fn the_history_search_selects_by_every_filter_of_the_page() {
    let h = Harness::start("");
    let (_r, mut alex) = running(&h).await;
    ended(&h, "z1", 9, |r| r.zone = Some("local".into())).await;
    ended(&h, "r1", 8, |r| r.runner = Some("local:Box".into())).await;
    ended(&h, "p1", 7, |r| r.project = "acme/App".into()).await;
    ended(&h, "l1", 6, |r| r.label = "Nightly-7".into()).await;
    ended(&h, "g1", 5, |r| r.source = SourceKind::Github).await;
    ended(&h, "n1", 4, |r| r.note = Some("Проверка Сборки".into())).await;
    ended(&h, "x1", 3, |r| {
        r.state = JobState::Cancelled;
        r.cancel_reason = Some("rejected_pool_memory: needs 9 GB".into());
    })
    .await;
    ended(&h, "m1", 2, |r| {
        r.state = JobState::Cancelled;
        r.cancel_reason = Some("moved".into());
    })
    .await;
    ended(&h, "old", 1, |r| r.queued_at = Timestamp(START - 5_000)).await;
    let text = |t: &str| {
        let t = t.to_string();
        wanted(|s| s.text = Some(t))
    };
    for (filter, want) in [
        (wanted(|s| s.zone = Some("local".into())), vec!["z1"]),
        (wanted(|s| s.runner = Some("office:b".into())), vec!["r1"]),
        (wanted(|s| s.runner = Some("local:b".into())), vec![]),
        (wanted(|s| s.project = Some("ACME".into())), vec!["p1"]),
        (wanted(|s| s.label = Some("nightly".into())), vec!["l1"]),
        (wanted(|s| s.source = Some("github".into())), vec!["g1"]),
        (wanted(|s| s.result = Some("rejected".into())), vec!["x1"]),
        (wanted(|s| s.result = Some("moved".into())), vec!["m1"]),
        (wanted(|s| s.result = Some("cancelled".into())), vec![]),
        (wanted(|s| s.result = Some("of a newer hub".into())), vec![]),
        (text("проверка сборки"), vec!["n1"]),
        (text("NEEDS 9 gb"), vec!["x1"]),
        (text("office:box"), vec!["r1"]),
        (
            wanted(|s| s.since = Some(Timestamp(START))),
            vec!["z1", "r1", "p1", "l1", "g1", "n1", "x1", "m1"],
        ),
        (
            wanted(|_| {}),
            vec!["z1", "r1", "p1", "l1", "g1", "n1", "x1", "m1", "old"],
        ),
    ] {
        let asked = format!("{:?}", filter.search);
        let total = want.len() as u64;
        let (ids, counted) = found(&mut alex, filter).await;
        assert_eq!(ids, want, "{asked}");
        assert_eq!(counted, Some(total), "{asked}");
    }
}

#[tokio::test]
async fn a_history_page_counts_every_match_and_loads_only_its_own_runs() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    for i in 0..10_050u64 {
        ended(&h, &format!("j{i:05}"), i, |r| {
            r.zone = Some(if i % 2 == 0 { "local" } else { "lan" }.into());
        })
        .await;
    }
    let page = HistoryFilter {
        limit: Some(3),
        offset: Some(5_000),
        ..wanted(|s| s.zone = Some("local".into()))
    };
    h.faults.loaded.lock().unwrap().clear();
    let shown = ["j00048", "j00046", "j00044"];
    let (ids, total) = found(&mut alex, page.clone()).await;
    assert_eq!(ids, shown);
    assert_eq!(total, Some(5_025), "matches past the page are counted");
    assert_eq!(*h.faults.loaded.lock().unwrap(), shown);
    let ReadReply::Details {
        jobs,
        total,
        selected,
        ..
    } = alex.read(ReadRequest::HistoryDetails(page)).await
    else {
        panic!("details")
    };
    let ids: Vec<&str> = jobs.iter().map(|d| d.summary.job.0.as_str()).collect();
    assert_eq!((ids, total, selected), (shown.to_vec(), Some(5_025), true));
    assert_eq!(jobs[0].steps.len(), 2, "the rows of the page are whole");
    let ReadReply::History {
        total, selected, ..
    } = alex
        .read(ReadRequest::History(HistoryFilter::default()))
        .await
    else {
        panic!("history")
    };
    assert_eq!((total, selected), (Some(10_050), false));
}

#[tokio::test]
async fn the_history_search_does_not_find_what_the_reader_may_not_see() {
    let h = Harness::start("");
    let mut bob = h.local_hub("bob").await;
    ended(&h, "j1", 1, |r| {
        r.project = "secret/app".into();
        r.label = "hidden".into();
        r.note = Some("private".into());
        r.zone = Some("lan".into());
        r.state = JobState::Cancelled;
        r.cancel_reason = Some("rejected_pool_memory: too big".into());
    })
    .await;
    for hidden in [
        wanted(|s| s.project = Some("secret".into())),
        wanted(|s| s.label = Some("hidden".into())),
        wanted(|s| s.source = Some("session".into())),
        wanted(|s| s.text = Some("private".into())),
        wanted(|s| s.text = Some("/work".into())),
        wanted(|s| s.text = Some("unit".into())),
        wanted(|s| s.text = Some("too big".into())),
    ] {
        let asked = format!("{:?}", hidden.search);
        assert_eq!(found(&mut bob, hidden).await, (vec![], Some(0)), "{asked}");
    }
    for seen in [
        wanted(|s| s.zone = Some("lan".into())),
        wanted(|s| s.result = Some("rejected".into())),
        wanted(|s| s.text = Some("j1".into())),
    ] {
        assert_eq!(found(&mut bob, seen).await, (vec!["j1".into()], Some(1)));
    }
}

#[tokio::test]
async fn the_history_gives_the_runs_of_a_list_of_jobs() {
    let h = Harness::start("");
    let mut alex = h.local_hub("alex").await;
    for (i, job) in ["a", "b", "c"].iter().enumerate() {
        ended(&h, job, i as u64, |_| {}).await;
    }
    let listed = HistoryFilter {
        jobs: Some(vec![
            JobId("c".into()),
            JobId("a".into()),
            JobId("q".into()),
        ]),
        ..HistoryFilter::default()
    };
    assert_eq!(
        found(&mut alex, listed).await,
        (vec!["c".to_string(), "a".to_string()], Some(2))
    );
}
