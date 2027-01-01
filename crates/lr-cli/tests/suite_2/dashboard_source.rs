use crate::common::TempDir;
use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{DataError, Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::history_cmd::is_moved;
use lr_cli::commands::snapshot_cmd::{log_targets, readable_logs, SNAPSHOT_LOG_LINES};
use lr_cli::dashboard::{build_snapshot, detail_of, fits_of, keep_last_known, log_copy};
use lr_cli::ipc_client::IpcClient;
use lr_core::{Endpoint, JobId, JobState, Timestamp, Zone};
use lr_obs::Redactor;
use lr_proto::{
    BrokerStatus, CliReply, CliRequest, DashboardList, DashboardSnapshot, HubOrder, IpcChannel,
    IpcOpenReply, JobSummary, PoolLoad, QueueItem, ReadReply, ReadRequest, ReasonCode,
    RejectReason, RunningView, StatusFilter, StatusView, PROTOCOL_VERSION,
};
use std::sync::{Arc, Mutex};

type Answer = Box<dyn Fn(&CliRequest) -> CliReply + Send>;

async fn fake_hub(answer: Answer) -> (IpcClient, Arc<Mutex<Vec<CliRequest>>>) {
    let peer = |user: &str| Peer {
        endpoint: Endpoint::Ipc {
            os_user: user.into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer("alex"), peer("alex"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let reply = answer(&req);
            log.lock().unwrap().push(req);
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    let client = IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel");
    (client, seen)
}

fn summary(job: &str, state: JobState) -> JobSummary {
    JobSummary {
        zone: None,
        priority: None,
        rule: None,
        job: JobId(job.into()),
        client_label: "laptop".into(),
        state,
        platform: Some("linux".into()),
        runner: None,
        queued_at: Timestamp(1_700_000_000_000),
        started_at: None,
        finished_at: None,
        exit_code: None,
        reason: None,
        project: Some("acme/app".into()),
        label: Some("agent".into()),
        profile: Some("unit".into()),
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

fn broker(name: &str, available: bool) -> BrokerStatus {
    BrokerStatus {
        name: name.into(),
        zone: Some(Zone::Lan),
        available,
        outbox: 0,
        since: None,
        version: None,
    }
}

fn status(name: &str) -> StatusView {
    StatusView {
        slots: Vec::new(),
        waiting_slots: Vec::new(),
        running: vec![RunningView {
            summary: summary(&format!("run-{name}"), JobState::Running),
            steps: Vec::new(),
            last_lines: vec![format!("{name} api_token=hunter2hunter2")],
            last_output_ago_ms: None,
            requested: None,
            needs: None,
        }],
        queue: vec![QueueItem {
            summary: summary(&format!("wait-{name}"), JobState::Queued),
            position: 1,
            wait_reason: Some(format!("runner of {name} busy")),
            wait_code: None,
            priority: None,
            requested: None,
            detail: None,
            needs: None,
        }],
        recent: Vec::new(),
        pool: PoolLoad {
            used_mem_mb: 512,
            total_mem_mb: 4096,
            used_cpu: 1,
            total_cpu: 4,
        },
        next: None,
        queue_total: None,
    }
}

fn hub_order(job: &str, broker: Option<&str>, outbox: bool, log: Option<String>) -> HubOrder {
    HubOrder {
        broker: broker.map(str::to_string),
        outbox,
        summary: summary(job, JobState::Queued),
        log,
    }
}

fn hub(
    up: &'static [&'static str],
    down: &'static [&'static str],
    orders: Vec<HubOrder>,
) -> Answer {
    Box::new(move |req| match req {
        CliRequest::Brokers => CliReply::Brokers {
            brokers: up
                .iter()
                .map(|b| broker(b, true))
                .chain(down.iter().map(|b| broker(b, false)))
                .collect(),
        },
        CliRequest::Orders => CliReply::Orders {
            orders: orders.clone(),
            truncated: false,
        },
        CliRequest::Read(r) => {
            let name = r.broker.clone().unwrap();
            if let ReadRequest::Log { job, .. } = &r.request {
                if job.0 == format!("run-{name}") {
                    return CliReply::LogChunk {
                        broker: name.clone(),
                        text: format!("{name} step\napi_token=hunter2hunter2\n"),
                        end: true,
                    };
                }
                if job.0 == format!("done-{name}") {
                    return CliReply::Read {
                        broker: name,
                        reply: ReadReply::Denied {
                            reason: "not yours".into(),
                        },
                    };
                }
            }
            let reply = match &r.request {
                ReadRequest::Status(_) => ReadReply::Status(Box::new(status(&name))),
                ReadRequest::History(_) => ReadReply::History {
                    jobs: vec![
                        JobSummary {
                            zone: None,
                            priority: None,
                            rule: None,
                            reason: Some(ReasonCode::SenderGone),
                            ..summary(&format!("done-{name}"), JobState::Cancelled)
                        },
                        summary(&format!("still-{name}"), JobState::Running),
                    ],
                    next: None,
                    total: None,
                    moved: None,
                    selected: false,
                },
                ReadRequest::Runners => ReadReply::Runners {
                    runners: vec![serde_json::from_value(serde_json::json!({
                        "name": format!("r-{name}"), "online": true, "last_seen": null,
                        "caps": {"platforms": ["linux"], "mem_mb": 2048, "cpu": 2, "disk_mb": 1024,
                            "programs": [], "tags": [], "services": {}},
                        "free_mem_mb": 1024, "free_cpu": 1, "held_tags": [], "services": [],
                        "unmet": ["adb not found"]
                    }))
                    .unwrap()],
                    pools: vec![],
                },
                ReadRequest::Stats(_) => panic!("the dashboard asks no statistics"),
                _ => ReadReply::NotFound { what: name.clone() },
            };
            CliReply::Read {
                broker: name,
                reply,
            }
        }
        other => panic!("unexpected request {other:?}"),
    })
}

fn rows(snap: &DashboardSnapshot) -> Vec<(String, Option<String>, DashboardList, bool)> {
    let mut rows: Vec<_> = snap
        .jobs
        .iter()
        .map(|j| {
            (
                j.detail.summary.job.0.clone(),
                j.broker.clone(),
                j.list,
                j.stale,
            )
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

fn row(
    job: &str,
    broker: Option<&str>,
    list: DashboardList,
    stale: bool,
) -> (String, Option<String>, DashboardList, bool) {
    (job.into(), broker.map(str::to_string), list, stale)
}

#[tokio::test]
async fn snapshot_collects_queue_runners_and_history_from_every_broker() {
    let orders = vec![hub_order("out-1", None, true, None)];
    let (client, seen) = fake_hub(hub(&["home", "office"], &[], orders)).await;
    let redactor = Redactor::new(&[]);
    let snap = build_snapshot(&client, &StatusFilter::default(), true, &redactor)
        .await
        .unwrap();
    use DashboardList::*;
    assert_eq!(
        rows(&snap),
        [
            row("done-home", Some("home"), History, false),
            row("done-office", Some("office"), History, false),
            row("out-1", None, Outbox, false),
            row("run-home", Some("home"), Running, false),
            row("run-office", Some("office"), Running, false),
            row("wait-home", Some("home"), Queued, false),
            row("wait-office", Some("office"), Queued, false),
        ],
        "a history row that is not final is left out"
    );
    let waiting = snap
        .jobs
        .iter()
        .find(|j| j.detail.summary.job.0 == "wait-office")
        .unwrap();
    let home = snap
        .jobs
        .iter()
        .find(|j| j.detail.summary.job.0 == "wait-home")
        .unwrap();
    assert_eq!(
        (home.position, waiting.position),
        (Some(1), Some(2)),
        "the queue is one sequence over all brokers, not one per broker"
    );
    assert_eq!(
        waiting.detail.wait_reason.as_deref(),
        Some("runner of office busy")
    );
    let done = snap
        .jobs
        .iter()
        .find(|j| j.detail.summary.job.0 == "done-home")
        .unwrap();
    assert_eq!(done.detail.summary.reason, Some(ReasonCode::SenderGone));
    let json = serde_json::to_value(&snap).unwrap();
    let text = json.to_string();
    assert!(text.contains("\"sender_gone\""), "{text}");
    assert!(text.contains("\"runner of office busy\""), "{text}");
    let running = snap
        .jobs
        .iter()
        .find(|j| j.detail.summary.job.0 == "run-home")
        .unwrap();
    assert_eq!(running.last_lines, ["home api_token=hunter2hunter2"]);
    let pools: Vec<(&str, u64)> = snap
        .runners
        .iter()
        .map(|r| (r.broker.as_str(), r.pool.total_mem_mb))
        .collect();
    assert_eq!(pools, [("home", 4096), ("office", 4096)]);
    let cards: Vec<(&str, &str)> = snap
        .runner_cards
        .iter()
        .map(|c| (c.broker.as_str(), c.runner.as_str()))
        .collect();
    assert_eq!(cards, [("home", "r-home"), ("office", "r-office")]);
    assert_eq!(
        snap.runner_cards[0].rows,
        lr_cli::runner_rows::runner_rows(&snap.runners[0].runners[0], &[]),
        "the card of the dashboard is the card of the CLI"
    );
    let limits: Vec<Option<u64>> = seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|r| match r {
            CliRequest::Read(r) => match &r.request {
                ReadRequest::History(h) if h.runner.is_none() => Some(h.limit),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        limits,
        [Some(100), Some(100)],
        "up to 100 finished per broker"
    );
}

fn pages(inner: Answer, total: Option<u64>, queue_total: Option<u32>) -> Answer {
    Box::new(move |req| {
        let CliRequest::Read(r) = req else {
            return inner(req);
        };
        let name = r.broker.clone().unwrap();
        let reply = match &r.request {
            ReadRequest::History(f) => {
                let offset = f.offset.unwrap_or(0);
                let end = total.map_or(offset + 1, |t| t.min(offset + f.effective_limit()));
                ReadReply::History {
                    jobs: (offset..end)
                        .map(|i| summary(&format!("page-{name}-{i}"), JobState::Passed))
                        .collect(),
                    next: None,
                    total,
                    moved: total.map(|_| 0),
                    selected: false,
                }
            }
            ReadRequest::Status(_) => ReadReply::Status(Box::new(StatusView {
                queue_total,
                ..status(&name)
            })),
            _ => return inner(req),
        };
        CliReply::Read {
            broker: name,
            reply,
        }
    })
}

fn history_requests(seen: &Arc<Mutex<Vec<CliRequest>>>) -> Vec<(Option<u64>, Option<u64>)> {
    seen.lock()
        .unwrap()
        .iter()
        .filter_map(|r| match r {
            CliRequest::Read(r) => match &r.request {
                ReadRequest::History(h) if h.runner.is_none() => Some((h.offset, h.limit)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_history_page_asks_every_broker_for_the_offset_and_adds_the_totals_up() {
    use lr_abstractions::HistoryWindow;
    use lr_cli::dashboard::build_snapshot_page;
    use lr_proto::{GridCount, HistoryPage};
    let answer = pages(
        hub(&["home", "office"], &[], Vec::new()),
        Some(250),
        Some(80),
    );
    let (client, seen) = fake_hub(answer).await;
    let window = HistoryWindow {
        offset: 100,
        limit: Some(50),
        ..Default::default()
    };
    let snap = build_snapshot_page(
        &client,
        &StatusFilter::default(),
        Some(window),
        &Redactor::new(&[]),
    )
    .await
    .unwrap();
    assert_eq!(
        history_requests(&seen),
        [(None, Some(150)), (None, Some(150))],
        "every broker is read from its newest run up to the end of the page"
    );
    assert_eq!(
        history_ids(&snap).len(),
        50,
        "one page of the merged history"
    );
    assert_eq!(
        snap.history_page,
        Some(HistoryPage {
            offset: 100,
            limit: 50,
            total: 500,
            approximate: false,
            partial: false
        })
    );
    assert_eq!(
        snap.queue_count,
        Some(GridCount {
            shown: 2,
            total: 160
        }),
        "one order shown of 80 on each broker"
    );
    let first = build_snapshot_page(
        &client,
        &StatusFilter::default(),
        Some(HistoryWindow::default()),
        &Redactor::new(&[]),
    )
    .await
    .unwrap();
    assert_eq!(
        history_requests(&seen)[2..],
        [(None, Some(100)), (None, Some(100))],
        "the first page asks for no offset"
    );
    assert_eq!(
        first.history_page.map(|p| (p.offset, p.limit)),
        Some((0, 100))
    );
    let huge = HistoryWindow {
        offset: 0,
        limit: Some(1_000_000),
        ..Default::default()
    };
    build_snapshot_page(
        &client,
        &StatusFilter::default(),
        Some(huge),
        &Redactor::new(&[]),
    )
    .await
    .unwrap();
    assert_eq!(
        history_requests(&seen)[4].1,
        Some(500),
        "the size is bounded"
    );
}

type Runs = fn(&str) -> Vec<JobSummary>;

fn histories(inner: Answer, runs: Runs) -> Answer {
    capped_histories(inner, runs, u64::MAX)
}

fn capped_histories(inner: Answer, runs: Runs, cap: u64) -> Answer {
    Box::new(move |req| {
        if let CliRequest::Read(r) = req {
            if let ReadRequest::History(f) = &r.request {
                let name = r.broker.clone().unwrap();
                let all: Vec<JobSummary> = runs(&name)
                    .into_iter()
                    .filter(|s| f.runner.is_none() || s.runner == f.runner)
                    .collect();
                let total = all.len() as u64;
                let moved = all.iter().filter(|s| is_moved(s)).count() as u64;
                let jobs = all
                    .into_iter()
                    .skip(f.offset.unwrap_or(0) as usize)
                    .take(f.effective_limit().min(cap) as usize)
                    .collect();
                return CliReply::Read {
                    broker: name,
                    reply: ReadReply::History {
                        jobs,
                        next: None,
                        total: Some(total),
                        moved: Some(moved),
                        selected: false,
                    },
                };
            }
        }
        inner(req)
    })
}

fn done_at(job: &str, finished: u64) -> JobSummary {
    JobSummary {
        finished_at: Some(Timestamp(finished)),
        ..summary(job, JobState::Passed)
    }
}

fn two_histories(broker: &str) -> Vec<JobSummary> {
    let (prefix, times) = match broker {
        "home" => ("h", [100, 80, 60]),
        _ => ("o", [90, 70, 50]),
    };
    times
        .iter()
        .map(|t| JobSummary {
            runner: Some(format!("r-{broker}")),
            ..done_at(&format!("{prefix}-{t}"), *t)
        })
        .collect()
}

fn card_of(snap: &DashboardSnapshot, broker: &str) -> String {
    let card = snap
        .runner_cards
        .iter()
        .find(|c| c.broker == broker)
        .unwrap();
    serde_json::to_string(&card.rows).unwrap()
}

fn history_ids(snap: &DashboardSnapshot) -> Vec<String> {
    snap.jobs
        .iter()
        .filter(|j| j.list == DashboardList::History)
        .map(|j| j.detail.summary.job.0.clone())
        .collect()
}

async fn history_page_of(
    client: &IpcClient,
    window: lr_abstractions::HistoryWindow,
) -> DashboardSnapshot {
    lr_cli::dashboard::build_snapshot_page(
        client,
        &StatusFilter::default(),
        Some(window),
        &Redactor::new(&[]),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_history_page_is_merged_across_brokers() {
    use lr_abstractions::HistoryWindow;
    use lr_proto::HistoryPage;
    let answer = histories(hub(&["home", "office"], &[], Vec::new()), two_histories);
    let (client, seen) = fake_hub(answer).await;
    let snap = history_page_of(
        &client,
        HistoryWindow {
            offset: 2,
            limit: Some(2),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(history_ids(&snap), ["h-80", "o-70"]);
    assert_eq!(
        snap.history_page,
        Some(HistoryPage {
            offset: 2,
            limit: 2,
            total: 6,
            approximate: false,
            partial: false
        })
    );
    assert_eq!(history_requests(&seen), [(None, Some(4)), (None, Some(4))]);
    let card = card_of(&snap, "office");
    assert!(
        card.contains("o-90"),
        "the runner card lists the recent runs, whatever page the history shows: {card}"
    );
}

#[tokio::test]
async fn a_history_search_looks_through_every_page() {
    use lr_abstractions::{HistorySearch, HistoryWindow};
    let answer = histories(hub(&["home"], &[], Vec::new()), |_| {
        (0..600)
            .map(|i| JobSummary {
                project: Some(if i == 500 { "beta" } else { "alpha" }.into()),
                ..done_at(&format!("x-{i}"), 1000 - i)
            })
            .collect()
    });
    let (client, seen) = fake_hub(answer).await;
    let snap = history_page_of(
        &client,
        HistoryWindow {
            offset: 0,
            limit: Some(20),
            search: HistorySearch {
                project: Some("BET".into()),
                ..Default::default()
            },
        },
    )
    .await;
    assert_eq!(history_ids(&snap), ["x-500"]);
    assert_eq!(snap.history_page.map(|p| p.total), Some(1));
    assert_eq!(
        history_requests(&seen),
        [
            (None, Some(20)),
            (Some(20), Some(500)),
            (Some(520), Some(500))
        ],
        "a broker that cannot search is read to its end"
    );
}

fn searching(inner: Answer, runs: Runs, old: &'static [&'static str]) -> Answer {
    Box::new(move |req| {
        let CliRequest::Read(r) = req else {
            return inner(req);
        };
        let ReadRequest::History(f) = &r.request else {
            return inner(req);
        };
        let name = r.broker.clone().unwrap();
        let selected = (f.search.is_some() || f.jobs.is_some()) && !old.contains(&name.as_str());
        let mut all: Vec<_> = runs(&name)
            .into_iter()
            .filter(|s| f.runner.is_none() || s.runner == f.runner)
            .filter(|s| f.project.is_none() || s.project == f.project)
            .filter(|s| f.profile.is_none() || s.profile == f.profile)
            .map(|s| detail_of(s, Vec::new(), None))
            .collect();
        if selected {
            all.retain(|d| {
                let search = f.search.as_ref();
                search.is_none_or(|s| s.broker == name && s.matches(&d.into()))
                    && f.jobs
                        .as_ref()
                        .is_none_or(|ids| ids.contains(&d.summary.job))
            });
        }
        all.sort_by_key(|d| std::cmp::Reverse(d.summary.finished_at));
        CliReply::Read {
            broker: name,
            reply: ReadReply::History {
                total: Some(all.len() as u64),
                moved: Some(all.iter().filter(|d| is_moved(&d.summary)).count() as u64),
                jobs: all
                    .into_iter()
                    .skip(f.offset.unwrap_or(0) as usize)
                    .take(f.effective_limit() as usize)
                    .map(|d| d.summary)
                    .collect(),
                next: None,
                selected,
            },
        }
    })
}

fn search_page(
    offset: u64,
    search: lr_abstractions::HistorySearch,
) -> lr_abstractions::HistoryWindow {
    lr_abstractions::HistoryWindow {
        offset,
        limit: Some(20),
        search,
    }
}

fn by_zone(zone: &str) -> lr_abstractions::HistorySearch {
    lr_abstractions::HistorySearch {
        zone: Some(zone.into()),
        ..Default::default()
    }
}

fn by_project(project: &str) -> lr_abstractions::HistorySearch {
    lr_abstractions::HistorySearch {
        project: Some(project.into()),
        ..Default::default()
    }
}

fn counted(snap: &DashboardSnapshot) -> (u64, bool) {
    let page = snap.history_page.as_ref().expect("paging");
    assert!(!page.partial, "{page:?}");
    (page.total, page.approximate)
}

fn every_other_local(broker: &str) -> Vec<JobSummary> {
    let of_home = u64::from(broker == "home");
    (0..600)
        .map(|i| JobSummary {
            zone: Some(if i % 2 == 0 { Zone::Local } else { Zone::Lan }),
            ..done_at(&format!("{broker}-{i:03}"), 100_000 - i * 2 + of_home)
        })
        .collect()
}

#[tokio::test]
async fn a_broker_that_searches_gives_a_page_and_the_whole_total_in_one_request() {
    let answer = searching(hub(&["home"], &[], Vec::new()), every_other_local, &[]);
    let (client, seen) = fake_hub(answer).await;
    let first = history_page_of(&client, search_page(0, by_zone("local"))).await;
    assert_eq!(history_ids(&first).len(), 20);
    assert_eq!(history_ids(&first)[19], "home-038");
    assert_eq!(counted(&first), (300, false));
    assert_eq!(history_requests(&seen), [(None, Some(20))]);
    let last = history_page_of(&client, search_page(280, by_zone("local"))).await;
    assert_eq!(history_ids(&last).len(), 20);
    assert_eq!(history_ids(&last)[19], "home-598");
    assert_eq!(counted(&last), (300, false));
}

#[tokio::test]
async fn a_search_over_new_and_old_brokers_counts_the_matches_of_both() {
    for old in [&[][..], &["office"], &["home", "office"]] {
        let brokers = hub(&["home", "office"], &[], Vec::new());
        let (client, _) = fake_hub(searching(brokers, every_other_local, old)).await;
        let snap = history_page_of(&client, search_page(20, by_zone("local"))).await;
        let ids = history_ids(&snap);
        assert_eq!(ids.len(), 20, "{old:?}");
        assert_eq!(ids[..2], ["home-020", "office-020"], "{old:?}");
        assert_eq!(counted(&snap), (600, false), "{old:?}");
        let none = history_page_of(&client, search_page(0, by_zone("remote"))).await;
        assert!(history_ids(&none).is_empty(), "{old:?}");
        assert_eq!(counted(&none), (0, false), "{old:?}");
    }
}

fn of_three_profiles(broker: &str) -> Vec<JobSummary> {
    let of_home = u64::from(broker == "home");
    (0..600)
        .map(|i| {
            let (project, profile) = match i % 3 {
                0 => ("acme/app", "unit"),
                1 => ("acme/app-two", "unit"),
                _ => ("acme/app", "unit-slow"),
            };
            JobSummary {
                project: Some(project.into()),
                profile: Some(profile.into()),
                ..done_at(&format!("{broker}-{i:03}"), 100_000 - i * 2 + of_home)
            }
        })
        .collect()
}

#[tokio::test]
async fn the_runs_of_one_profile_are_selected_exactly_and_paged_over_all_brokers() {
    let of = |project: &str| lr_abstractions::HistorySearch {
        exact_project: Some(project.into()),
        exact_profile: Some("unit".into()),
        ..Default::default()
    };
    for old in [&[][..], &["office"], &["home", "office"]] {
        let brokers = hub(&["home", "office"], &[], Vec::new());
        let (client, _) = fake_hub(searching(brokers, of_three_profiles, old)).await;
        let first = history_page_of(&client, search_page(0, of("acme/app"))).await;
        let ids = history_ids(&first);
        assert_eq!(ids.len(), 20, "{old:?}");
        assert_eq!(
            ids[..4],
            ["home-000", "office-000", "home-003", "office-003"],
            "{old:?}"
        );
        assert_eq!(counted(&first), (400, false), "{old:?}");
        let last = history_page_of(&client, search_page(380, of("acme/app"))).await;
        let ids = history_ids(&last);
        assert_eq!(ids.len(), 20, "{old:?}");
        assert_eq!(ids[19], "office-597", "{old:?}");
        let none = history_page_of(&client, search_page(0, of("app"))).await;
        assert!(history_ids(&none).is_empty(), "{old:?}");
        assert_eq!(counted(&none), (0, false), "{old:?}");
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FilterOf0350 {
    client: Option<String>,
    project: Option<String>,
    source: Option<lr_proto::WireSource>,
    label: Option<String>,
    profile: Option<String>,
    state: Option<JobState>,
    platform: Option<String>,
    runner: Option<String>,
    since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ran_since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ran_until: Option<Timestamp>,
    active_only: bool,
    limit: Option<u64>,
    cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offset: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    mine: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<lr_proto::RunKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved: Option<bool>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HistoryOf0350 {
    jobs: Vec<JobSummary>,
    next: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved: Option<u64>,
}

fn retyped<Old, T>(message: &T) -> T
where
    Old: serde::Serialize + serde::de::DeserializeOwned,
    T: serde::Serialize + serde::de::DeserializeOwned,
{
    let old: Old = serde_json::from_value(serde_json::to_value(message).unwrap()).unwrap();
    serde_json::from_value(serde_json::to_value(old).unwrap()).unwrap()
}

fn relayed_by_0350(brokers: Answer) -> (Answer, Arc<Mutex<Vec<CliRequest>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let hub = move |req: &CliRequest| {
        let CliRequest::Read(r) = req else {
            return brokers(req);
        };
        let ReadRequest::History(f) = &r.request else {
            return brokers(req);
        };
        let relayed = CliRequest::Read(lr_proto::CliRead {
            broker: r.broker.clone(),
            request: ReadRequest::History(retyped::<FilterOf0350, _>(f)),
        });
        let answer = brokers(&relayed);
        log.lock().unwrap().push(relayed);
        let CliReply::Read { broker, reply } = answer else {
            return answer;
        };
        let mut told = serde_json::to_value(&reply).unwrap();
        let kind = told["type"].clone();
        let old: HistoryOf0350 = serde_json::from_value(told).unwrap();
        told = serde_json::to_value(old).unwrap();
        told["type"] = kind;
        CliReply::Read {
            broker,
            reply: serde_json::from_value(told).unwrap(),
        }
    };
    (Box::new(hub), seen)
}

fn searches(seen: &Arc<Mutex<Vec<CliRequest>>>) -> usize {
    let seen = seen.lock().unwrap();
    let selecting = |r: &&CliRequest| {
        matches!(r, CliRequest::Read(r) if matches!(&r.request,
            ReadRequest::History(f) if f.search.is_some() || f.jobs.is_some()))
    };
    seen.iter().filter(selecting).count()
}

#[tokio::test]
async fn a_hub_of_0350_strips_the_search_so_no_record_of_a_broker_that_searches_is_skipped() {
    let brokers = searching(hub(&["home"], &[], Vec::new()), every_other_local, &[]);
    let (answer, relayed) = relayed_by_0350(brokers);
    let (client, asked) = fake_hub(answer).await;
    let mut listed = Vec::new();
    for offset in (0..300).step_by(20) {
        let snap = history_page_of(&client, search_page(offset, by_zone("local"))).await;
        assert_eq!(counted(&snap), (300, false), "at {offset}");
        listed.extend(history_ids(&snap));
    }
    let want: Vec<String> = (0..600)
        .step_by(2)
        .map(|i| format!("home-{i:03}"))
        .collect();
    assert_eq!(listed, want);
    assert_eq!(
        history_requests(&relayed)[..3],
        [
            (None, Some(20)),
            (Some(20), Some(500)),
            (Some(520), Some(500))
        ]
    );
    assert!(searches(&asked) > 0, "the dashboard asks for a search");
    assert_eq!(searches(&relayed), 0, "no broker is told of it");

    let brokers = searching(hub(&["a", "c"], &[], Vec::new()), split_order, &[]);
    let (answer, relayed) = relayed_by_0350(brokers);
    let (client, _) = fake_hub(answer).await;
    let snap = history_page_of(&client, search_page(0, by_zone("lan"))).await;
    assert_eq!(places(&snap), [at("c", "j1")]);
    assert_eq!(counted(&snap), (1, false));
    let gone = history_page_of(&client, search_page(0, by_project("acme"))).await;
    assert!(places(&gone).is_empty(), "its final record does not match");
    assert_eq!(counted(&gone), (0, false));
    assert_eq!(searches(&relayed), 0);
}

fn split_order(broker: &str) -> Vec<JobSummary> {
    match broker {
        "a" => vec![moved_at("j1", 10)],
        _ => vec![JobSummary {
            zone: Some(Zone::Lan),
            runner: Some("r-c".into()),
            project: None,
            finished_at: Some(Timestamp(30)),
            ..summary("j1", JobState::Failed)
        }],
    }
}

#[tokio::test]
async fn a_search_shows_an_order_split_over_brokers_by_its_final_record() {
    use lr_abstractions::HistorySearch;
    let final_row = vec![at("c", "j1")];
    let by = |set: fn(&mut HistorySearch)| {
        let mut search = HistorySearch::default();
        set(&mut search);
        search
    };
    for old in [&[][..], &["a"], &["c"], &["a", "c"]] {
        for (search, want) in [
            (by_zone("lan"), final_row.clone()),
            (by(|s| s.runner = Some("r-c".into())), final_row.clone()),
            (by(|s| s.result = Some("failed".into())), final_row.clone()),
            (by(|s| s.label = Some("agent".into())), final_row.clone()),
            (by(|s| s.result = Some("moved".into())), vec![]),
            (by_project("acme"), vec![]),
            (by(|s| s.broker = Some("a".into())), vec![]),
        ] {
            let brokers = hub(&["a", "c"], &[], Vec::new());
            let (client, _) = fake_hub(searching(brokers, split_order, old)).await;
            let snap = history_page_of(&client, search_page(0, search.clone())).await;
            assert_eq!(places(&snap), want, "{old:?} {search:?}");
            assert_eq!(
                counted(&snap),
                (want.len() as u64, false),
                "{old:?} {search:?}"
            );
            for row in history_rows(&snap) {
                let from = &row["moved_from"];
                assert_eq!(*from, serde_json::json!(["a"]), "{old:?} {search:?}");
            }
        }
    }
}

#[tokio::test]
async fn moved_records_of_a_search_neither_shift_a_page_nor_hide_that_the_total_may_fall() {
    fn runs(broker: &str) -> Vec<JobSummary> {
        match broker {
            "a" => (0..60)
                .map(|i| done_at(&format!("x-{i:02}"), 9_000 - i))
                .chain((0..5).map(|i| moved_at(&format!("m-{i}"), 8_969 - i)))
                .chain((0..5).map(|i| moved_at(&format!("n-{i}"), 100 - i)))
                .collect(),
            _ => (0..5)
                .flat_map(|i| {
                    let hidden = |job: String, at: u64| JobSummary {
                        project: None,
                        ..done_at(&job, at)
                    };
                    [
                        hidden(format!("m-{i}"), 20_000 - i),
                        hidden(format!("n-{i}"), 200 - i),
                    ]
                })
                .collect(),
        }
    }
    let brokers = hub(&["a", "c"], &[], Vec::new());
    let (client, _) = fake_hub(searching(brokers, runs, &[])).await;
    let mut listed = Vec::new();
    let mut totals = Vec::new();
    for offset in [0, 20, 40, 60] {
        let snap = history_page_of(&client, search_page(offset, by_project("acme"))).await;
        totals.push(counted(&snap));
        listed.extend(history_ids(&snap));
    }
    let want: Vec<String> = (0..60).map(|i| format!("x-{i:02}")).collect();
    assert_eq!(listed, want);
    assert_eq!(totals, [(70, true), (60, false), (60, false), (60, false)]);
}

#[tokio::test]
async fn a_search_that_finds_only_moved_records_looks_past_those_that_ended_elsewhere() {
    fn runs(broker: &str) -> Vec<JobSummary> {
        match broker {
            "a" => (0..700)
                .map(|i| moved_at(&format!("m-{i:03}"), 9_000 - i))
                .collect(),
            _ => (0..699)
                .map(|i| done_at(&format!("m-{i:03}"), 10_000 - i))
                .collect(),
        }
    }
    let brokers = hub(&["a", "c"], &[], Vec::new());
    let (client, _) = fake_hub(searching(brokers, runs, &[])).await;
    let snap = history_page_of(&client, by_result("moved")).await;
    assert_eq!(places(&snap), [at("a", "m-699")]);
    assert_eq!(counted(&snap), (1, false));
}

#[tokio::test]
async fn history_search_by_broker_zone_and_result() {
    use lr_abstractions::{HistorySearch, HistoryWindow};
    let runs: Runs = |broker| {
        let ended =
            |job: &str, zone: Zone, state: JobState, reason: Option<ReasonCode>| JobSummary {
                zone: Some(zone),
                reason,
                ..summary(&format!("{broker}-{job}"), state)
            };
        let rejected = || Some(ReasonCode::Rejected(RejectReason::ALL[0].clone()));
        vec![
            ended("wanted", Zone::Lan, JobState::Cancelled, rejected()),
            ended("near", Zone::Local, JobState::Cancelled, rejected()),
            ended("stopped", Zone::Lan, JobState::Cancelled, None),
            ended("green", Zone::Lan, JobState::Passed, None),
        ]
    };
    let search = |search: HistorySearch| HistoryWindow {
        offset: 0,
        limit: Some(20),
        search,
    };

    let (client, seen) = fake_hub(histories(hub(&["home", "office"], &[], Vec::new()), runs)).await;
    let snap = history_page_of(
        &client,
        search(HistorySearch {
            broker: Some("office".into()),
            ..Default::default()
        }),
    )
    .await;
    assert!(history_ids(&snap)
        .iter()
        .all(|id| id.starts_with("office-")));
    assert_eq!(history_ids(&snap).len(), 4);
    assert_eq!(history_requests(&seen).len(), 1, "only office is asked");

    let by_zone_and = |result: &str| {
        search(HistorySearch {
            zone: Some("lan".into()),
            result: Some(result.into()),
            broker: Some("home".into()),
            ..Default::default()
        })
    };
    let snap = history_page_of(&client, by_zone_and("rejected")).await;
    assert_eq!(history_ids(&snap), ["home-wanted"]);
    let snap = history_page_of(&client, by_zone_and("cancelled")).await;
    assert_eq!(history_ids(&snap), ["home-stopped"]);
}

#[tokio::test]
async fn a_search_by_one_broker_keeps_the_finished_runs_of_every_card() {
    use lr_abstractions::{HistorySearch, HistoryWindow};
    let answer = histories(hub(&["home", "office"], &[], Vec::new()), two_histories);
    let (client, _) = fake_hub(answer).await;
    let snap = history_page_of(
        &client,
        HistoryWindow {
            offset: 0,
            limit: Some(20),
            search: HistorySearch {
                broker: Some("office".into()),
                ..Default::default()
            },
        },
    )
    .await;
    assert_eq!(history_ids(&snap), ["o-90", "o-70", "o-50"]);
    assert!(card_of(&snap, "home").contains("h-100"));
    assert!(card_of(&snap, "office").contains("o-90"));
}

#[tokio::test]
async fn a_runner_card_lists_runs_that_lie_beyond_the_history_page() {
    use lr_abstractions::HistoryWindow;
    let answer = histories(hub(&["home"], &[], Vec::new()), |_| {
        (0..150)
            .map(|i| JobSummary {
                runner: Some(if i < 149 { "busy" } else { "r-home" }.into()),
                ..done_at(&format!("x-{i}"), 1000 - i)
            })
            .collect()
    });
    let (client, _) = fake_hub(answer).await;
    let snap = history_page_of(
        &client,
        HistoryWindow {
            limit: Some(20),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(history_ids(&snap).len(), 20);
    let card = card_of(&snap, "home");
    assert!(card.contains("x-149"), "{card}");
}

#[tokio::test]
async fn a_short_page_is_followed_while_the_broker_reports_more() {
    use lr_abstractions::HistoryWindow;
    use lr_proto::HistoryPage;
    let answer = capped_histories(hub(&["home"], &[], Vec::new()), two_histories, 2);
    let (client, seen) = fake_hub(answer).await;
    let snap = history_page_of(
        &client,
        HistoryWindow {
            limit: Some(3),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(history_ids(&snap), ["h-100", "h-80", "h-60"]);
    assert_eq!(
        snap.history_page,
        Some(HistoryPage {
            offset: 0,
            limit: 3,
            total: 3,
            approximate: false,
            partial: false
        })
    );
    assert_eq!(
        history_requests(&seen),
        [(None, Some(3)), (Some(2), Some(3))]
    );
}

#[test]
fn history_search_matches_like_the_filters_of_the_page() {
    use lr_abstractions::HistorySearch;
    use lr_cli::dashboard_history::history_matches;
    let mut run = detail_of(
        JobSummary {
            runner: Some("local:box".into()),
            ..summary("j-1", JobState::Failed)
        },
        Vec::new(),
        Some("disk was full".into()),
    );
    run.note = Some("Nightly".into());
    run.cwd = Some("/work/app".into());
    let now = Timestamp(1_700_000_060_000);
    let matched = |search: HistorySearch| history_matches(&search, "office", &run, now);
    let text = |q: &str| HistorySearch {
        text: Some(q.into()),
        ..Default::default()
    };
    for q in [
        "J-1",
        "acme",
        "agent",
        "unit",
        "/work",
        "office:box",
        "disk was",
        "nightly",
    ] {
        assert!(matched(text(q)), "{q}");
    }
    assert!(!matched(text("local:box")), "the shown name is searched");
    assert!(matched(HistorySearch {
        runner: Some("OFFICE:".into()),
        label: Some("AGE".into()),
        result: Some("failed".into()),
        period_s: Some(60),
        ..Default::default()
    }));
    for miss in [
        HistorySearch {
            period_s: Some(59),
            ..Default::default()
        },
        HistorySearch {
            source: Some("github".into()),
            ..Default::default()
        },
        HistorySearch {
            broker: Some("off".into()),
            ..Default::default()
        },
        HistorySearch {
            result: Some("passed".into()),
            ..Default::default()
        },
    ] {
        assert!(!matched(miss.clone()), "{miss:?}");
    }
}

#[tokio::test]
async fn kept_history_rows_obey_the_search_and_the_page_size() {
    use lr_abstractions::{HistorySearch, HistoryWindow};
    use lr_cli::dashboard_history::retain_history;
    let answer = histories(hub(&["home"], &[], Vec::new()), two_histories);
    let (client, _) = fake_hub(answer).await;
    let whole = history_page_of(&client, HistoryWindow::default()).await;

    let mut snap = whole.clone();
    retain_history(
        &mut snap,
        &HistoryWindow {
            search: HistorySearch {
                text: Some("h-80".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert_eq!(history_ids(&snap), ["h-80"]);
    assert_eq!(
        snap.jobs.len(),
        whole.jobs.len() - 2,
        "only history rows are dropped"
    );

    let mut snap = whole.clone();
    retain_history(
        &mut snap,
        &HistoryWindow {
            limit: Some(2),
            ..Default::default()
        },
    );
    assert_eq!(history_ids(&snap), ["h-100", "h-80"]);

    let mut snap = whole.clone();
    retain_history(&mut snap, &HistoryWindow::default());
    assert_eq!(snap, whole);
}

#[tokio::test]
async fn a_broker_that_does_not_report_totals_gives_its_first_page_and_no_paging() {
    use lr_abstractions::HistoryWindow;
    use lr_cli::dashboard::build_snapshot_page;
    let answer = pages(hub(&["old"], &[], Vec::new()), None, None);
    let (client, _) = fake_hub(answer).await;
    let first = build_snapshot_page(
        &client,
        &StatusFilter::default(),
        Some(HistoryWindow::default()),
        &Redactor::new(&[]),
    )
    .await
    .unwrap();
    assert!(first.jobs.iter().any(|j| j.list == DashboardList::History));
    assert_eq!(first.history_page, None);
    assert_eq!(first.queue_count, None);
    let later = build_snapshot_page(
        &client,
        &StatusFilter::default(),
        Some(HistoryWindow {
            offset: 100,
            limit: None,
            ..Default::default()
        }),
        &Redactor::new(&[]),
    )
    .await
    .unwrap();
    assert!(
        later.jobs.iter().all(|j| j.list != DashboardList::History),
        "an older broker ignores the offset, so its first page is not shown again as page two"
    );
    assert_eq!(later.history_page, None);
}

#[tokio::test]
async fn the_priority_of_a_queued_order_reaches_the_grid_and_an_older_broker_leaves_it_empty() {
    let with = |priority: Option<i64>| -> Answer {
        let inner = hub(&["home"], &[], Vec::new());
        Box::new(move |req| match req {
            CliRequest::Read(r) if matches!(r.request, ReadRequest::Status(_)) => {
                let name = r.broker.clone().unwrap();
                let mut view = status(&name);
                view.queue[0].priority = priority;
                view.queue[0].summary.labels = vec!["release".into()];
                CliReply::Read {
                    broker: name,
                    reply: ReadReply::Status(Box::new(view)),
                }
            }
            other => inner(other),
        })
    };
    for (sent, shown) in [(Some(50), Some(50)), (None, None)] {
        let (client, _) = fake_hub(with(sent)).await;
        let snap = build_snapshot(
            &client,
            &StatusFilter::default(),
            false,
            &Redactor::new(&[]),
        )
        .await
        .unwrap();
        let queued = snap
            .jobs
            .iter()
            .find(|j| j.list == DashboardList::Queued)
            .unwrap();
        assert_eq!(queued.priority, shown);
        assert_eq!(queued.detail.summary.labels, ["release"]);
        let json = serde_json::to_value(queued).unwrap();
        assert_eq!(json.get("priority").is_some(), shown.is_some(), "{json}");
    }
}

#[tokio::test]
async fn with_logs_a_snapshot_embeds_the_last_500_lines_it_may_read_masked() {
    let (client, seen) = fake_hub(hub(&["home"], &[], Vec::new())).await;
    let redactor = Arc::new(Redactor::new(&[]));
    let snap = build_snapshot(&client, &StatusFilter::default(), true, &redactor)
        .await
        .unwrap();
    let mut targets = log_targets(&snap);
    targets.sort();
    let home = |j: &str| ("home".to_string(), JobId(j.into()));
    assert_eq!(
        targets,
        [home("done-home"), home("run-home")],
        "running and finished jobs only, not the queue"
    );
    redactor.protect("hunter2hunter2");
    let logs = readable_logs(&client, &targets, &redactor).await;
    assert_eq!(
        logs,
        [(
            JobId("run-home".into()),
            "home step\napi_token=***\n".to_string()
        )],
        "a refused log is left out, the rest is masked"
    );
    let tails: Vec<Option<u64>> = seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|r| match r {
            CliRequest::Read(r) => match &r.request {
                ReadRequest::Log { tail, follow, .. } => {
                    assert!(!follow);
                    Some(*tail)
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(tails, [Some(SNAPSHOT_LOG_LINES); 2]);
    assert_eq!(SNAPSHOT_LOG_LINES, 500);
}

#[tokio::test]
async fn without_history_a_snapshot_asks_no_broker_for_finished_runs() {
    let (client, seen) = fake_hub(hub(&["home"], &[], Vec::new())).await;
    let snap = build_snapshot(
        &client,
        &StatusFilter::default(),
        false,
        &Redactor::new(&[]),
    )
    .await
    .unwrap();
    assert!(snap.jobs.iter().all(|j| j.list != DashboardList::History));
    assert!(!seen.lock().unwrap().iter().any(|r| matches!(
        r,
        CliRequest::Read(r) if matches!(r.request, ReadRequest::History(_))
    )));
}

#[tokio::test]
async fn stopped_broker_marks_its_data_stale_and_keeps_outbox_orders_and_log_copies() {
    let redactor = Redactor::new(&[]);
    redactor.protect("letmein1");
    let (before, _) = fake_hub(hub(&["home", "office"], &[], Vec::new())).await;
    let first = build_snapshot(&before, &StatusFilter::default(), true, &redactor)
        .await
        .unwrap();
    let tmp = TempDir::new("dash-stale");
    let copy = tmp.path().join("run-office.log");
    std::fs::write(&copy, "step one\npassword=letmein1\n").unwrap();
    let orders = vec![
        hub_order(
            "run-office",
            Some("office"),
            false,
            Some(copy.display().to_string()),
        ),
        hub_order("late-office", Some("office"), false, None),
        hub_order("out-2", Some("office"), true, None),
    ];
    let (after, _) = fake_hub(hub(&["home"], &["office"], orders)).await;
    let mut snap = build_snapshot(&after, &StatusFilter::default(), true, &redactor)
        .await
        .unwrap();
    keep_last_known(&mut snap, Some(&first));
    use DashboardList::*;
    assert_eq!(
        rows(&snap),
        [
            row("done-home", Some("home"), History, false),
            row("done-office", Some("office"), History, true),
            row("late-office", Some("office"), Queued, true),
            row("out-2", Some("office"), Outbox, false),
            row("run-home", Some("home"), Running, false),
            row("run-office", Some("office"), Running, true),
            row("wait-home", Some("home"), Queued, false),
            row("wait-office", Some("office"), Queued, true),
        ]
    );
    let kept = snap
        .jobs
        .iter()
        .find(|j| j.detail.summary.job.0 == "wait-office")
        .unwrap();
    assert_eq!(
        kept.detail.wait_reason.as_deref(),
        Some("runner of office busy"),
        "the last known card, not a thinner one"
    );
    let runners: Vec<(&str, bool)> = snap
        .runners
        .iter()
        .map(|r| (r.broker.as_str(), r.stale))
        .collect();
    assert_eq!(runners, [("home", false), ("office", true)]);
    let cards: Vec<&str> = snap
        .runner_cards
        .iter()
        .map(|c| c.runner.as_str())
        .collect();
    assert_eq!(
        cards,
        ["r-home", "r-office"],
        "the last known card of an unreachable broker is kept"
    );
    let log = log_copy(&after, &JobId("run-office".into()), &redactor)
        .await
        .unwrap();
    assert_eq!(String::from_utf8(log).unwrap(), "step one\npassword=***\n");
    let unregistered = log_copy(&after, &JobId("run-office".into()), &Redactor::new(&[]))
        .await
        .unwrap();
    assert_eq!(
        String::from_utf8(unregistered).unwrap(),
        "step one\npassword=letmein1\n"
    );
    assert_eq!(
        log_copy(&after, &JobId("late-office".into()), &redactor).await,
        Err(DataError::NotFound)
    );
}

pub fn needs_of_a_job() -> lr_proto::JobNeeds {
    lr_proto::JobNeeds {
        requirements: lr_core::Requirements {
            platform: None,
            timeout_s: 600,
            mem_mb: 1024,
            cpu: 1,
            disk_mb: 0,
            programs: Vec::new(),
            tags: Default::default(),
            exclusive: Default::default(),
            services: Vec::new(),
            secrets: Default::default(),
            cache: Vec::new(),
            zones: None,
            commands: Default::default(),
            variant_gate: Default::default(),
            variant_programs: Vec::new(),
            exclusive_dir: None,
            env: Default::default(),
            hub_values: Vec::new(),
            scaling: None,
        },
        args: Default::default(),
        bound_args: Vec::new(),
        zones_default: false,
        ran_with: None,
    }
}

fn fit_of(runner: &str, fits: bool) -> lr_proto::RunnerFit {
    lr_proto::RunnerFit {
        runner: runner.into(),
        fits,
        reasons: if fits {
            Vec::new()
        } else {
            vec!["tag gradle is not declared".into()]
        },
        state: lr_proto::RunnerLiveness::Online,
        unmanaged: false,
        speed_milli: None,
        timeout_s: None,
        cpu: None,
    }
}

#[tokio::test]
async fn the_verdict_of_a_job_covers_the_runners_of_every_broker() {
    use lr_cli::dashboard::FitRow;
    let (client, seen) = fake_hub(Box::new(move |req| match req {
        CliRequest::Brokers => CliReply::Brokers {
            brokers: vec![
                broker("down", false),
                broker("home", true),
                broker("office", true),
                broker("old", true),
            ],
        },
        CliRequest::Read(r) => {
            let name = r.broker.clone().unwrap();
            let reply = match (&r.request, name.as_str()) {
                (ReadRequest::Explain { job, .. }, "home") if job.0 == "j1" => ReadReply::Explain {
                    job: job.clone(),
                    text: "waits".into(),
                    detail: None,
                    fits: Some(vec![fit_of("r-home", true)]),
                    wait: None,
                },
                (ReadRequest::Explain { job, .. }, "old") if job.0 == "j2" => ReadReply::Explain {
                    job: job.clone(),
                    text: "waits".into(),
                    detail: None,
                    fits: None,
                    wait: None,
                },
                (ReadRequest::HistoryShow { job, .. }, "home") if job.0 == "j1" => {
                    let mut detail = detail_of_job(job.0.as_str());
                    detail.needs = Some(needs_of_a_job());
                    ReadReply::Job(Box::new(detail))
                }
                (ReadRequest::Fits { .. }, "home") => ReadReply::Fits {
                    fits: vec![fit_of("r-home", true)],
                },
                (ReadRequest::Fits { .. }, "office") => ReadReply::Fits {
                    fits: vec![fit_of("r-office", false)],
                },
                (ReadRequest::Fits { .. }, "old") => ReadReply::Unknown,
                (request, _) => ReadReply::NotFound {
                    what: format!("{request:?}"),
                },
            };
            CliReply::Read {
                broker: name,
                reply,
            }
        }
        other => panic!("unexpected request {other:?}"),
    }))
    .await;
    assert_eq!(
        fits_of(&client, &JobId("j1".into())).await,
        Ok(Some(vec![
            FitRow {
                broker: "home".into(),
                fit: fit_of("r-home", true)
            },
            FitRow {
                broker: "office".into(),
                fit: fit_of("r-office", false)
            },
        ])),
        "the runners of every reachable broker judge the requirements of the job"
    );
    assert_eq!(
        fits_of(&client, &JobId("j2".into())).await,
        Ok(None),
        "an older broker gives no verdict"
    );
    assert_eq!(
        fits_of(&client, &JobId("j3".into())).await,
        Err(DataError::NotFound)
    );
    let asked: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|r| match r {
            CliRequest::Read(r) => r.broker.clone(),
            _ => None,
        })
        .collect();
    assert!(
        !asked.contains(&"down".to_string()),
        "an unreachable broker is not asked: {asked:?}"
    );
}

fn detail_of_job(job: &str) -> lr_proto::JobDetail {
    lr_proto::JobDetail {
        runner_os: None,
        summary: summary(job, JobState::Queued),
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

#[tokio::test]
async fn the_snapshot_asks_no_stats_of_any_broker() {
    let (client, seen) = fake_hub(hub(&["home", "office"], &[], Vec::new())).await;
    let snap = build_snapshot(&client, &StatusFilter::default(), true, &Redactor::new(&[]))
        .await
        .unwrap();
    assert_eq!(snap.brokers.len(), 2);
    let stats = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| matches!(r, CliRequest::Read(r) if matches!(r.request, ReadRequest::Stats(_))))
        .count();
    assert_eq!(stats, 0);
}

fn with_slot(inner: Answer) -> Answer {
    Box::new(move |req| {
        let CliRequest::Read(r) = req else {
            return inner(req);
        };
        let name = r.broker.clone().unwrap();
        let ReadRequest::Status(_) = &r.request else {
            return inner(req);
        };
        let mut view = status(&name);
        view.queue[0].wait_code = Some("memory".into());
        view.queue[0].detail = Some(lr_proto::WaitDetail {
            blocking: vec![lr_proto::BlockingJob {
                job: JobId("ci (slot)".into()),
                label: None,
                profile: None,
                running: true,
                elapsed_s: 360,
                timeout_s: 21600,
                slot: Some("ci".into()),
            }],
            unnamed: 0,
            bound_s: 21240,
            typical_s: None,
        });
        view.slots = vec![lr_proto::HeldSlot {
            runner: "ci".into(),
            held_since: Timestamp(1_700_000_000_000),
            held_s: 360,
            ttl_s: 21600,
            client_label: None,
            priority: None,
        }];
        CliReply::Read {
            broker: name,
            reply: ReadReply::Status(Box::new(view)),
        }
    })
}

#[tokio::test]
async fn a_held_slot_is_a_running_row_and_the_waiting_order_names_it() {
    let (client, _) = fake_hub(with_slot(hub(&["home"], &[], Vec::new()))).await;
    let snap = build_snapshot(
        &client,
        &StatusFilter::default(),
        false,
        &Redactor::new(&[]),
    )
    .await
    .unwrap();
    let slot = snap
        .jobs
        .iter()
        .find(|j| j.detail.summary.job == JobId("ci (slot)".into()))
        .expect("the slot is a row");
    assert_eq!(slot.list, DashboardList::Running);
    assert_eq!(slot.detail.summary.state, JobState::Running);
    assert_eq!(slot.detail.summary.runner.as_deref(), Some("ci"));
    assert_eq!(slot.detail.summary.timeout_s, Some(21600));
    assert_eq!(slot.slot.as_ref().map(|s| s.runner.as_str()), Some("ci"));
    assert_eq!(slot.detail.summary.zone, Some(Zone::Lan));
    assert!(
        !log_targets(&snap)
            .iter()
            .any(|(_, job)| job.0 == "ci (slot)"),
        "a slot has no log"
    );
    let waiting = snap
        .jobs
        .iter()
        .find(|j| j.detail.summary.job == JobId("wait-home".into()))
        .expect("the waiting order");
    assert_eq!(waiting.detail.summary.runner, None);
    assert_eq!(waiting.detail.summary.zone, Some(Zone::Lan));
    let wait = waiting.detail.wait_reason.as_deref().unwrap();
    assert!(
        wait.starts_with("waits for the slot of ci (held 6 min): runner of home busy"),
        "{wait}"
    );
    assert!(wait.contains("by the slot TTL"), "{wait}");
}

fn with_waiting_slot(inner: Answer) -> Answer {
    Box::new(move |req| {
        let CliRequest::Read(r) = req else {
            return inner(req);
        };
        let name = r.broker.clone().unwrap();
        let ReadRequest::Status(_) = &r.request else {
            return inner(req);
        };
        let mut view = status(&name);
        view.waiting_slots = vec![lr_proto::WaitingSlot {
            runner: "ci".into(),
            waiting_since: Timestamp(1_700_000_000_000),
            waiting_s: 90,
            wait_reason: Some("needs 4096 MB, 3584 free".into()),
            wait_code: Some("memory".into()),
            client_label: None,
            priority: None,
            position: None,
        }];
        CliReply::Read {
            broker: name,
            reply: ReadReply::Status(Box::new(view)),
        }
    })
}

#[tokio::test]
async fn a_waiting_slot_is_a_queued_row_that_names_what_it_waits_for() {
    let (client, _) = fake_hub(with_waiting_slot(hub(&["home"], &[], Vec::new()))).await;
    let snap = build_snapshot(
        &client,
        &StatusFilter::default(),
        false,
        &Redactor::new(&[]),
    )
    .await
    .unwrap();
    let slot = snap
        .jobs
        .iter()
        .find(|j| j.detail.summary.job == JobId("ci (slot)".into()))
        .expect("the waiting slot is a row");
    assert_eq!(slot.list, DashboardList::Queued);
    assert_eq!(slot.detail.summary.state, JobState::Queued);
    assert_eq!(slot.detail.summary.runner.as_deref(), Some("ci"));
    assert_eq!(slot.detail.summary.queued_at, Timestamp(1_700_000_000_000));
    assert!(slot.slot.is_none());
    assert_eq!(slot.detail.summary.zone, Some(Zone::Lan));
    assert_eq!(
        slot.waiting_slot.as_ref().map(|s| s.runner.as_str()),
        Some("ci")
    );
    assert_eq!(
        slot.detail.wait_reason.as_deref(),
        Some("slot of the unmanaged runner waits: needs 4096 MB, 3584 free")
    );
    assert_eq!(slot.wait_code.as_deref(), Some("memory"));
    assert!(
        !log_targets(&snap)
            .iter()
            .any(|(_, job)| job.0 == "ci (slot)"),
        "a slot has no log"
    );
}

fn ended_as(
    job: &str,
    finished: u64,
    state: JobState,
    reason: Option<ReasonCode>,
    by: &str,
) -> JobSummary {
    JobSummary {
        finished_at: Some(Timestamp(finished)),
        reason,
        cancelled_by: Some(by.into()),
        ..summary(job, state)
    }
}

fn moved_at(job: &str, finished: u64) -> JobSummary {
    ended_as(
        job,
        finished,
        JobState::Cancelled,
        Some(ReasonCode::Moved),
        "broker",
    )
}

fn moved_twice(broker: &str) -> Vec<JobSummary> {
    match broker {
        "a" => vec![done_at("other", 90), moved_at("j1", 10)],
        "b" => vec![moved_at("j1", 20)],
        _ => vec![ended_as(
            "j1",
            30,
            JobState::Cancelled,
            Some(ReasonCode::SenderGone),
            "agent",
        )],
    }
}

fn silent_history(inner: Answer, silent: &'static str) -> Answer {
    Box::new(move |req| match req {
        CliRequest::Read(r)
            if r.broker.as_deref() == Some(silent)
                && matches!(
                    r.request,
                    ReadRequest::History(_) | ReadRequest::HistoryDetails(_)
                ) =>
        {
            CliReply::Error(lr_proto::ProtocolError {
                code: lr_proto::ProtocolErrorCode::Unavailable,
                message: "no answer in 3 s".into(),
                supported: None,
            })
        }
        other => inner(other),
    })
}

fn by_result(result: &str) -> lr_abstractions::HistoryWindow {
    lr_abstractions::HistoryWindow {
        search: lr_abstractions::HistorySearch {
            result: Some(result.into()),
            ..Default::default()
        },
        ..first_page()
    }
}

fn first_page() -> lr_abstractions::HistoryWindow {
    lr_abstractions::HistoryWindow {
        limit: Some(20),
        ..Default::default()
    }
}

fn history_rows(snap: &DashboardSnapshot) -> Vec<serde_json::Value> {
    snap.jobs
        .iter()
        .filter(|j| j.list == DashboardList::History)
        .map(|j| serde_json::to_value(j).unwrap())
        .collect()
}

fn places(snap: &DashboardSnapshot) -> Vec<(String, String)> {
    history_rows(snap)
        .iter()
        .map(|r| {
            (
                r["broker"].as_str().unwrap().to_string(),
                r["detail"]["summary"]["job"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn at(broker: &str, job: &str) -> (String, String) {
    (broker.into(), job.into())
}

#[tokio::test]
async fn an_order_moved_twice_and_then_cancelled_is_one_row_with_its_real_outcome() {
    for old in [&["a", "b", "c"][..], &["b"], &[]] {
        an_order_moved_twice_is_one_row(old).await;
    }
}

async fn an_order_moved_twice_is_one_row(old: &'static [&'static str]) {
    let answer = searching(hub(&["a", "b", "c"], &[], Vec::new()), moved_twice, old);
    let (client, _) = fake_hub(answer).await;
    for window in [first_page(), Default::default()] {
        let snap = history_page_of(&client, window).await;
        assert_eq!(places(&snap), [at("a", "other"), at("c", "j1")]);
        assert_eq!(snap.history_page.map(|p| p.total), Some(2));
        let row = &history_rows(&snap)[1];
        assert_eq!(row["moved_from"], serde_json::json!(["a", "b"]), "{row}");
        assert_eq!(
            row["ending"],
            "cancelled by the hub: the process that waited for the job ended (sender_gone)"
        );
    }
    let snap = history_page_of(&client, by_result("cancelled")).await;
    assert_eq!(places(&snap), [at("c", "j1")]);
    assert_eq!(snap.history_page.map(|p| p.total), Some(1));
    for none in ["moved", "failed"] {
        let snap = history_page_of(&client, by_result(none)).await;
        assert!(places(&snap).is_empty(), "{none}: {:?}", places(&snap));
    }
}

#[tokio::test]
async fn without_a_final_record_the_order_stays_moved_and_the_silent_broker_is_named() {
    for old in [&["a", "b", "c"][..], &["b"], &[]] {
        the_order_stays_moved_without_its_final_record(old).await;
    }
}

async fn the_order_stays_moved_without_its_final_record(old: &'static [&'static str]) {
    let inner = searching(hub(&["a", "b", "c"], &["d"], Vec::new()), moved_twice, old);
    let (client, _) = fake_hub(silent_history(inner, "c")).await;
    let snap = history_page_of(&client, first_page()).await;
    assert_eq!(
        places(&snap),
        [at("a", "other"), at("b", "j1")],
        "one row, the last broker that gave the order back"
    );
    let row = &history_rows(&snap)[1];
    assert_eq!(row["moved_from"], serde_json::json!(["a"]), "{row}");
    assert!(
        row["ending"].as_str().unwrap().starts_with("moved: "),
        "{row}"
    );
    assert_eq!(
        snap.history_page.map(|p| p.total),
        Some(2),
        "the brokers that answered are paged"
    );
    let silent = serde_json::to_value(&snap).unwrap()["history_silent"].clone();
    let names: Vec<&str> = silent
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["broker"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["d", "c"], "{silent}");
    assert!(
        silent[1]["note"].as_str().unwrap().contains("no answer"),
        "{silent}"
    );
    let moved = history_page_of(&client, by_result("moved")).await;
    assert_eq!(places(&moved), [at("b", "j1")]);
    for other in ["cancelled", "failed"] {
        let snap = history_page_of(&client, by_result(other)).await;
        assert!(places(&snap).is_empty(), "{other}: {:?}", places(&snap));
    }
}

#[tokio::test]
async fn a_search_by_a_broker_that_gave_the_order_back_looks_for_its_end_elsewhere() {
    let answer = histories(hub(&["a", "b", "c"], &[], Vec::new()), moved_twice);
    let (client, _) = fake_hub(answer).await;
    let by = |broker: &str| lr_abstractions::HistoryWindow {
        search: lr_abstractions::HistorySearch {
            broker: Some(broker.into()),
            ..Default::default()
        },
        ..first_page()
    };
    let snap = history_page_of(&client, by("a")).await;
    assert_eq!(places(&snap), [at("a", "other")]);
    assert_eq!(snap.history_page.map(|p| p.total), Some(1));
    let snap = history_page_of(&client, by("c")).await;
    assert_eq!(places(&snap), [at("c", "j1")]);
}

#[tokio::test]
async fn moved_records_do_not_shorten_a_page_or_hide_the_end_beyond_the_first_read() {
    let answer = histories(hub(&["a", "c"], &[], Vec::new()), |broker| match broker {
        "a" => (0..30)
            .map(|i| moved_at(&format!("m-{i}"), 10_000 - i))
            .chain((0..30).map(|i| done_at(&format!("x-{i}"), 5_000 - i)))
            .collect(),
        _ => (0..150)
            .map(|i| done_at(&format!("y-{i}"), 40_000 - i))
            .chain((0..30).map(|i| done_at(&format!("m-{i}"), 20_000 - i)))
            .collect(),
    });
    let (client, _) = fake_hub(answer).await;
    let page = |offset| lr_abstractions::HistoryWindow {
        offset,
        ..first_page()
    };
    let last = history_page_of(&client, page(200)).await;
    assert_eq!(places(&last).len(), 10);
    assert_eq!(last.history_page.map(|p| p.total), Some(210));
    let middle = history_page_of(&client, page(180)).await;
    assert_eq!(places(&middle).len(), 20, "a full page of real runs");
    assert!(places(&middle).iter().all(|(_, job)| job.starts_with("x-")));
    let whole = history_page_of(&client, Default::default()).await;
    assert!(
        places(&whole)
            .iter()
            .filter(|(_, job)| job.starts_with("m-"))
            .all(|(broker, _)| broker == "c"),
        "{:?}",
        places(&whole)
    );
}

#[tokio::test]
async fn the_last_known_end_of_a_moved_order_replaces_the_moved_row() {
    let before = histories(hub(&["a", "b", "c"], &[], Vec::new()), moved_twice);
    let (client, _) = fake_hub(before).await;
    let first = history_page_of(&client, first_page()).await;
    let down = histories(hub(&["a", "b"], &["c"], Vec::new()), moved_twice);
    let quiet = silent_history(
        histories(hub(&["a", "b", "c"], &[], Vec::new()), moved_twice),
        "c",
    );
    for answer in [down, quiet] {
        let (client, _) = fake_hub(answer).await;
        let mut snap = history_page_of(&client, first_page()).await;
        keep_last_known(&mut snap, Some(&first));
        assert_eq!(places(&snap), [at("a", "other"), at("c", "j1")]);
        let row = &history_rows(&snap)[1];
        assert_eq!(row["stale"], true, "{row}");
        assert_eq!(row["moved_from"], serde_json::json!(["a", "b"]), "{row}");
    }
}

#[tokio::test]
async fn an_order_moved_to_an_unreachable_broker_keeps_its_row_in_the_queue() {
    let orders = vec![hub_order("j1", Some("c"), false, None)];
    let (client, _) = fake_hub(histories(hub(&["a", "b"], &["c"], orders), moved_twice)).await;
    let snap = history_page_of(&client, first_page()).await;
    assert!(
        rows(&snap).contains(&row("j1", Some("c"), DashboardList::Queued, true)),
        "{:?}",
        rows(&snap)
    );
}

#[tokio::test]
async fn the_moves_of_an_order_are_the_brokers_that_gave_it_back_in_order_of_time() {
    use lr_cli::commands::history_cmd::{moves_of, show_lines_full};
    let inner = hub(&["a", "b", "c"], &["d"], Vec::new());
    let (client, _) = fake_hub(Box::new(move |req| match req {
        CliRequest::Read(r) if matches!(r.request, ReadRequest::HistoryShow { .. }) => {
            let name = r.broker.clone().unwrap();
            let record = match name.as_str() {
                "a" => moved_at("j1", 20),
                "b" => moved_at("j1", 10),
                _ => done_at("j1", 30),
            };
            CliReply::Read {
                broker: name,
                reply: ReadReply::Job(Box::new(detail_of(record, Vec::new(), None))),
            }
        }
        other => inner(other),
    }))
    .await;
    let job = JobId("j1".into());
    let (from, problems) = moves_of(&client, &job, "laptop").await.unwrap();
    assert_eq!(from, ["b", "a"]);
    assert_eq!(problems.len(), 1, "the unreachable broker: {problems:?}");
    let way = lr_cli::dashboard::order_moves(&client, &job, "laptop")
        .await
        .unwrap();
    assert_eq!(way.from, ["b", "a"]);
    assert!(way.partial, "a broker did not answer");
    let (none, _) = moves_of(&client, &job, "someone-else").await.unwrap();
    assert!(none.is_empty(), "{none:?}");
    let detail = detail_of(done_at("j1", 30), Vec::new(), None);
    let out = lr_cli::render::Out::plain();
    let text = show_lines_full("c", &detail, &out, None, None, &from).join("\n");
    assert!(text.contains("b -> a -> c"), "{text}");
}

fn asked_history(args: &[&str]) -> lr_proto::HistoryFilter {
    use clap::Parser;
    use lr_cli::commands::{history_cmd::history_filter, Cli, Command};
    let args = ["localrunner", "history"].iter().chain(args);
    match Cli::try_parse_from(args).expect("history").command {
        Command::History(h) => history_filter(&h.filters, Timestamp(0)),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_history_command_never_lists_a_moved_order_as_cancelled_or_failed() {
    use lr_cli::commands::history_cmd::fetch_history_counted;
    let answer = histories(hub(&["a", "b"], &[], Vec::new()), |broker| match broker {
        "a" => vec![
            moved_at("j1", 10),
            ended_as("j3", 5, JobState::Cancelled, None, "agent"),
        ],
        "b" => vec![moved_at("j1", 20)],
        _ => Vec::new(),
    });
    let (client, seen) = fake_hub(answer).await;
    for result in ["cancelled", "failed"] {
        let filter = asked_history(&["--result", result]);
        let (per, problems, total) = fetch_history_counted(&client, None, &filter).await.unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let ids: Vec<&str> = per
            .iter()
            .flat_map(|(_, jobs)| jobs.iter().map(|s| s.job.0.as_str()))
            .collect();
        assert_eq!(ids, ["j3"], "{result}: only the order that ended");
        assert_eq!(total, Some(1), "{result}");
    }
    assert!(
        seen.lock().unwrap().iter().all(|r| match r {
            CliRequest::Read(r) => match &r.request {
                ReadRequest::History(f) => f.moved == Some(false),
                _ => true,
            },
            _ => true,
        }),
        "the broker is asked to leave them out"
    );
    let all = asked_history(&[]);
    assert_eq!(all.moved, None);
    let (per, _, total) = fetch_history_counted(&client, None, &all).await.unwrap();
    assert_eq!(per.iter().map(|(_, jobs)| jobs.len()).sum::<usize>(), 3);
    assert_eq!(total, Some(3));
}

#[tokio::test]
async fn a_run_of_another_client_with_the_same_id_does_not_replace_a_moved_order() {
    let mut first = {
        let answer = histories(hub(&["a", "c"], &[], Vec::new()), |broker| match broker {
            "c" => vec![done_at("j1", 30)],
            _ => Vec::new(),
        });
        let (client, _) = fake_hub(answer).await;
        history_page_of(&client, first_page()).await
    };
    let theirs = first
        .jobs
        .iter_mut()
        .find(|j| j.list == DashboardList::History)
        .unwrap();
    theirs.detail.summary.client_label = "desktop".into();
    let mine = |broker: &str| match broker {
        "a" => vec![moved_at("j1", 10)],
        _ => Vec::new(),
    };
    let quiet = silent_history(histories(hub(&["a", "c"], &[], Vec::new()), mine), "c");
    let (client, _) = fake_hub(quiet).await;
    let mut snap = history_page_of(&client, first_page()).await;
    keep_last_known(&mut snap, Some(&first));
    assert_eq!(places(&snap), [at("a", "j1")], "a silent broker");
    let down = histories(hub(&["a"], &["c"], Vec::new()), mine);
    let (client, _) = fake_hub(down).await;
    let mut snap = history_page_of(&client, first_page()).await;
    keep_last_known(&mut snap, Some(&first));
    assert_eq!(
        places(&snap),
        [at("a", "j1"), at("c", "j1")],
        "a broker that is down: both orders are shown"
    );
}

#[tokio::test]
async fn a_total_that_may_count_moves_twice_is_marked_approximate() {
    fn runs(broker: &str) -> Vec<JobSummary> {
        match broker {
            "a" => (0..60)
                .map(|i| done_at(&format!("x-{i}"), 9_000 - i))
                .chain((0..5).map(|i| moved_at(&format!("m-{i}"), 100 - i)))
                .collect(),
            _ => (0..5)
                .map(|i| done_at(&format!("m-{i}"), 200 - i))
                .collect(),
        }
    }
    let (client, _) = fake_hub(histories(hub(&["a", "c"], &[], Vec::new()), runs)).await;
    let page = |offset| lr_abstractions::HistoryWindow {
        offset,
        ..first_page()
    };
    let first = history_page_of(&client, page(0))
        .await
        .history_page
        .unwrap();
    assert_eq!((first.total, first.approximate), (70, true));
    let last = history_page_of(&client, page(60))
        .await
        .history_page
        .unwrap();
    assert_eq!((last.total, last.approximate), (65, false), "all is read");
    let plain = histories(hub(&["a", "c"], &[], Vec::new()), |broker| {
        let mut all = runs(broker);
        all.retain(|s| !is_moved(s));
        all
    });
    let (client, _) = fake_hub(plain).await;
    let first = history_page_of(&client, page(0))
        .await
        .history_page
        .unwrap();
    assert_eq!(
        (first.total, first.approximate),
        (65, false),
        "the broker says that nothing was moved"
    );
}

fn moved_among_many(broker: &str) -> Vec<JobSummary> {
    match broker {
        "a" => (0..250)
            .map(|i| moved_at(&format!("m-{i}"), 9_000 - i))
            .chain([moved_at("j1", 10)])
            .collect(),
        "b" => vec![moved_at("j1", 20)],
        "c" => vec![
            ended_as("j1", 30, JobState::Cancelled, None, "agent"),
            done_at("j2", 25),
        ],
        _ => Vec::new(),
    }
}

fn narrowed(inner: Answer, runs: Runs) -> Answer {
    Box::new(move |req| {
        let CliRequest::Read(r) = req else {
            return inner(req);
        };
        let ReadRequest::History(f) = &r.request else {
            return inner(req);
        };
        let name = r.broker.clone().unwrap();
        let all: Vec<JobSummary> = runs(&name)
            .into_iter()
            .filter(|s| f.state.is_none_or(|w| w == s.state))
            .filter(|s| f.moved.is_none_or(|w| w == is_moved(s)))
            .collect();
        let (total, moved) = (all.len(), all.iter().filter(|s| is_moved(s)).count());
        CliReply::Read {
            broker: name,
            reply: ReadReply::History {
                jobs: all
                    .into_iter()
                    .skip(f.offset.unwrap_or(0) as usize)
                    .take(f.effective_limit() as usize)
                    .collect(),
                next: None,
                total: Some(total as u64),
                moved: Some(moved as u64),
                selected: false,
            },
        }
    })
}

#[tokio::test]
async fn the_json_of_a_result_keeps_where_the_order_came_from() {
    use clap::Parser;
    use lr_cli::commands::{history_cmd::history_json, Cli, Command};
    let answer = narrowed(hub(&["a", "b", "c"], &[], Vec::new()), moved_among_many);
    let (client, seen) = fake_hub(answer).await;
    let args = ["localrunner", "history", "--json", "--result", "cancelled"];
    let Command::History(asked) = Cli::try_parse_from(args).unwrap().command else {
        panic!("history")
    };
    let answer = history_json(&client, &asked.filters, Timestamp(0))
        .await
        .unwrap();
    let jobs = answer["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1, "{answer}");
    assert_eq!(jobs[0]["job"], "j1");
    assert_eq!(jobs[0]["broker"], "c");
    assert_eq!(jobs[0]["outcome"], "cancelled");
    assert_eq!(jobs[0]["moved_from"], "b", "the last move: {answer}");
    assert_eq!(answer["total"], 1, "{answer}");
    assert_eq!(answer["truncated"], false, "{answer}");
    let own = seen.lock().unwrap().iter().all(|r| match r {
        CliRequest::Read(r) => match &r.request {
            ReadRequest::History(f) => f.mine,
            _ => true,
        },
        _ => true,
    });
    assert!(own, "the moves are asked for the same client");
}
