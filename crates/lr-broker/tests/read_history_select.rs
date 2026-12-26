mod common;

use common::harness::*;
use lr_abstractions::store_contract::fixtures::intake;
use lr_abstractions::{BrokerStore, JobFilter, JobRecord, JobRow, SourceKind};
use lr_broker::api::{access, mask_summary, record_summary, wire_source, Viewer};
use lr_broker::policy::OthersOrders;
use lr_core::{JobId, JobState, Timestamp};
use lr_proto::*;
use std::cmp::Reverse;
use std::sync::atomic::Ordering;

const CLIENTS: [&str; 3] = ["local:alex", "local:bob", "local:carol"];
const VIEWERS: [(&str, bool); 3] = [("alex", false), ("bob", false), ("root", true)];
const VISIBILITY: [(&str, OthersOrders); 3] = [
    ("none", OthersOrders::Hidden),
    ("summary", OthersOrders::Summary),
    ("full", OthersOrders::Full),
];
const ENDS: [(JobState, Option<&str>); 13] = [
    (JobState::Passed, None),
    (JobState::Failed, None),
    (JobState::Failed, Some("moved")),
    (JobState::Cancelled, Some("moved: to vps")),
    (JobState::Cancelled, Some("moved_on: by hand")),
    (
        JobState::Cancelled,
        Some("rejected_pool_memory: needs 9 GB"),
    ),
    (JobState::Cancelled, Some("rejected_")),
    (JobState::Cancelled, Some("rejected_: nothing")),
    (JobState::Cancelled, Some("cancelled_by_user: stop")),
    (JobState::Timeout, None),
    (JobState::Lost, Some("runner_lost")),
    (JobState::Running, None),
    (JobState::Queued, None),
];

fn unfinished(i: u64) -> bool {
    i % 8 == 6
}

fn run(i: u64) -> JobRecord {
    let n = i as usize;
    let id = match i % 11 {
        3 => format!("box (slot @{i})"),
        _ => format!("j{:03}", i / 2),
    };
    let made = intake(
        CLIENTS[n % 3],
        &id,
        ["unit", "lint"][n / 2 % 2],
        Timestamp(match unfinished(i) {
            true => START + 200_500 + i * 7 % 13 * 1_000,
            false => START + i * 37 % 101 * 1_000,
        }),
    );
    let (state, reason) = ENDS[n * 5 % ENDS.len()];
    let queued = made.job.queued_at;
    let row = JobRow {
        project: ["acme/app", "acme/Web"][n / 3 % 2].into(),
        label: ["Nightly", "agent"][n / 5 % 2].into(),
        source: [SourceKind::Session, SourceKind::Github][n / 4 % 2],
        note: i.is_multiple_of(4).then(|| "Проверка".to_string()),
        runner: [Some("local:Box"), Some("r1"), None][n / 7 % 3].map(str::to_string),
        platform: [Some("linux"), None][n / 6 % 2].map(str::to_string),
        zone: [Some("lan"), Some("local"), Some("elsewhere"), None][n / 3 % 4].map(str::to_string),
        state,
        cancel_reason: reason.map(str::to_string),
        started_at: (state != JobState::Queued).then(|| queued.plus_secs(5)),
        finished_at: (state.is_final() && !unfinished(i))
            .then(|| Timestamp(START + 200_000 + i * 7 % 13 * 1_000)),
        ..made.job
    };
    JobRecord {
        job: row,
        steps: made.steps,
        spec: made.spec,
        github: made.github,
        log: None,
    }
}

async fn fill(h: &Harness, runs: u64) -> Vec<JobRecord> {
    let all: Vec<JobRecord> = (0..runs).map(run).collect();
    for rec in &all {
        h.store.record_slot_run(rec.clone()).await.unwrap();
    }
    all
}

fn moved(s: &JobSummary) -> bool {
    s.state.is_final() && s.reason == Some(ReasonCode::Moved)
}

fn seen(
    rec: &JobRecord,
    viewer: &Viewer,
    others: OthersOrders,
) -> Option<(JobSummary, Option<WireSource>, Option<String>)> {
    let a = access(viewer, &rec.job.key.client, others);
    let s = mask_summary(record_summary(rec), a)?;
    let source = a.sees_fields().then(|| wire_source(rec.job.source));
    let refusal = rec
        .job
        .cancel_reason
        .as_deref()
        .filter(|_| a.sees_fields() && matches!(s.reason, Some(ReasonCode::Rejected(_))));
    let refusal = refusal.and_then(|r| r.split_once(": ")).map(|(_, t)| t);
    let refusal = refusal.map(str::to_string);
    Some((s, source, refusal))
}

fn same(want: &Option<String>, have: &Option<String>) -> bool {
    want.is_none() || want == have
}

fn expected_history(
    all: &[JobRecord],
    viewer: &Viewer,
    others: OthersOrders,
    f: &HistoryFilter,
) -> ReadReply {
    let client = match f.mine {
        true => Some(viewer.key.clone()),
        false => f.client.clone(),
    };
    let columns = JobFilter {
        client,
        state: f.state,
        platform: f.platform.clone(),
        runner: f.runner.clone(),
        jobs: f.jobs.clone(),
        since: f.since,
        ran_since: f.ran_since,
        ran_until: f.ran_until,
        active_only: f.active_only,
        ..JobFilter::default()
    };
    let mut runs: Vec<&JobRecord> = all.iter().filter(|r| columns.matches(&r.job)).collect();
    runs.sort_by_key(|r| {
        let (end, key) = (r.job.finished_at, &r.job.key);
        let at = end.unwrap_or(r.job.queued_at);
        (
            end.is_none(),
            Reverse((at, key.job.clone(), key.client.clone())),
        )
    });
    let found: Vec<JobSummary> = runs
        .into_iter()
        .filter(|r| f.kind.is_none_or(|k| RunKind::of(&r.job.key.job) == k))
        .filter_map(|r| {
            let (s, source, refusal) = seen(r, viewer, others)?;
            let searched = f.search.as_ref().is_none_or(|search| {
                search.matches(&SearchedRun {
                    summary: &s,
                    source,
                    cwd: s.cwd.as_deref(),
                    note: s.note.as_deref(),
                    wait_reason: refusal.as_deref(),
                })
            });
            let wanted = searched
                && f.moved.is_none_or(|w| w == moved(&s))
                && same(&f.project, &s.project)
                && same(&f.label, &s.label)
                && same(&f.profile, &s.profile)
                && (f.source.is_none() || f.source == source);
            wanted.then_some(s)
        })
        .collect();
    let cursor = f.cursor.as_deref().and_then(|c| c.parse().ok());
    let start = f.offset.or(cursor).unwrap_or(0) as usize;
    let end = start.saturating_add(f.effective_limit() as usize);
    ReadReply::History {
        next: (end < found.len()).then(|| end.to_string()),
        total: Some(found.len() as u64),
        moved: Some(found.iter().filter(|s| moved(s)).count() as u64),
        selected: f.search.is_some() || f.jobs.is_some(),
        jobs: found
            .into_iter()
            .skip(start)
            .take(f.effective_limit() as usize)
            .collect(),
    }
}

fn searches() -> Vec<HistorySelect> {
    let some = |t: &str| Some(t.to_string());
    let mut all = vec![
        HistorySelect::default(),
        HistorySelect {
            since: Some(Timestamp(START + 50_000)),
            ..HistorySelect::default()
        },
        HistorySelect {
            zone: some("lan"),
            result: some("rejected"),
            source: some("session"),
            ..HistorySelect::default()
        },
    ];
    for zone in ["lan", "local", "remote", "elsewhere"] {
        all.push(HistorySelect {
            zone: some(zone),
            ..HistorySelect::default()
        });
    }
    for source in ["session", "github", "elsewhere"] {
        all.push(HistorySelect {
            source: some(source),
            ..HistorySelect::default()
        });
    }
    for result in [
        "passed",
        "failed",
        "timeout",
        "cancelled",
        "rejected",
        "moved",
        "lost",
        "running",
        "of a newer hub",
    ] {
        all.push(HistorySelect {
            result: some(result),
            ..HistorySelect::default()
        });
    }
    for text in ["проверка", "NEEDS 9", "office:box", "web", ""] {
        all.push(HistorySelect {
            text: some(text),
            ..HistorySelect::default()
        });
    }
    all.push(HistorySelect {
        project: some("WEB"),
        ..HistorySelect::default()
    });
    all.push(HistorySelect {
        project: some(""),
        ..HistorySelect::default()
    });
    all.push(HistorySelect {
        label: some("night"),
        ..HistorySelect::default()
    });
    all.push(HistorySelect {
        runner: some("office:b"),
        ..HistorySelect::default()
    });
    all.iter_mut().for_each(|s| s.broker = "office".into());
    all
}

fn filters() -> Vec<HistoryFilter> {
    let some = |t: &str| Some(t.to_string());
    let base = HistoryFilter::default;
    let mut all = vec![
        base(),
        HistoryFilter {
            mine: true,
            ..base()
        },
        HistoryFilter {
            active_only: true,
            ..base()
        },
        HistoryFilter {
            client: some("local:alex"),
            ..base()
        },
        HistoryFilter {
            client: some("local:alex"),
            project: some("acme/app"),
            ..base()
        },
        HistoryFilter {
            mine: true,
            client: some("local:carol"),
            ..base()
        },
        HistoryFilter {
            project: some("acme/app"),
            ..base()
        },
        HistoryFilter {
            label: some("Nightly"),
            ..base()
        },
        HistoryFilter {
            profile: some("lint"),
            ..base()
        },
        HistoryFilter {
            source: Some(WireSource::Github),
            ..base()
        },
        HistoryFilter {
            source: Some(WireSource::Session),
            moved: Some(false),
            ..base()
        },
        HistoryFilter {
            state: Some(JobState::Cancelled),
            ..base()
        },
        HistoryFilter {
            platform: some("linux"),
            ..base()
        },
        HistoryFilter {
            runner: some("local:Box"),
            ..base()
        },
        HistoryFilter {
            kind: Some(RunKind::Slot),
            ..base()
        },
        HistoryFilter {
            kind: Some(RunKind::Order),
            ..base()
        },
        HistoryFilter {
            moved: Some(true),
            ..base()
        },
        HistoryFilter {
            moved: Some(false),
            ..base()
        },
        HistoryFilter {
            since: Some(Timestamp(START + 40_000)),
            ..base()
        },
        HistoryFilter {
            ran_since: Some(Timestamp(START + 205_000)),
            ..base()
        },
        HistoryFilter {
            ran_until: Some(Timestamp(START + 30_000)),
            ..base()
        },
        HistoryFilter {
            jobs: Some(vec![
                JobId("j004".into()),
                JobId("j020".into()),
                JobId("q".into()),
            ]),
            ..base()
        },
    ];
    for search in searches() {
        let since = search.zone.is_some().then_some(Timestamp(START + 20_000));
        all.push(HistoryFilter {
            search: Some(Box::new(search)),
            since,
            ..base()
        });
    }
    all
}

fn pages(f: &HistoryFilter) -> Vec<HistoryFilter> {
    let page = |limit: Option<u64>, offset: Option<u64>, cursor: Option<&str>| HistoryFilter {
        limit,
        offset,
        cursor: cursor.map(str::to_string),
        ..f.clone()
    };
    let first = vec![page(None, None, None), page(Some(3), Some(2), None)];
    if *f != HistoryFilter::default() {
        return first;
    }
    vec![
        page(None, None, None),
        page(Some(3), None, None),
        page(Some(3), None, Some("4")),
        page(Some(3), Some(2), Some("4")),
        page(Some(7), Some(45), None),
        page(Some(7), Some(54), None),
        page(Some(3), None, Some("no number")),
        page(Some(3), Some(u64::MAX), None),
    ]
}

#[tokio::test]
async fn history_gives_what_the_filters_select_of_what_the_reader_sees() {
    for (word, others) in VISIBILITY {
        let h = Harness::start(&format!("[visibility]\nothers_orders = \"{word}\"\n"));
        let all = fill(&h, 60).await;
        for (user, owner) in VIEWERS {
            let mut conn = h.local_hub(user).await;
            let viewer = Viewer {
                key: format!("local:{user}"),
                owner,
            };
            for f in filters().iter().flat_map(pages) {
                let want = expected_history(&all, &viewer, others, &f);
                let got = conn.read(ReadRequest::History(f.clone())).await;
                assert_eq!(got, want, "{word} {user} {f:?}");
            }
        }
    }
}

#[tokio::test]
async fn recent_gives_the_last_ended_of_what_the_reader_sees() {
    let some = |t: &str| Some(t.to_string());
    let base = StatusFilter::default;
    let lists = [
        base(),
        StatusFilter {
            project: some("acme/app"),
            ..base()
        },
        StatusFilter {
            label: some("Nightly"),
            ..base()
        },
        StatusFilter {
            source: Some(WireSource::Github),
            ..base()
        },
    ];
    let ends = [
        None,
        Some(RecentFilter::default()),
        Some(RecentFilter {
            count: Some(3),
            since: None,
        }),
        Some(RecentFilter {
            count: None,
            since: Some(Timestamp(START + 207_000)),
        }),
        Some(RecentFilter {
            count: Some(4),
            since: Some(Timestamp(START + 211_000)),
        }),
    ];
    for (word, others) in VISIBILITY {
        let h = Harness::start(&format!("[visibility]\nothers_orders = \"{word}\"\n"));
        let mut all = fill(&h, 60).await;
        all.retain(|r| r.job.state.is_final());
        all.sort_by_key(|r| Reverse((r.job.ended_at(), r.job.key.job.clone())));
        for (user, owner) in VIEWERS {
            let mut conn = h.local_hub(user).await;
            let viewer = Viewer {
                key: format!("local:{user}"),
                owner,
            };
            for (list, recent) in lists.iter().flat_map(|l| ends.map(|e| (l, e))) {
                let f = StatusFilter {
                    limit: Some(9),
                    recent,
                    ..list.clone()
                };
                let count = recent.map_or(9, |r| r.effective_count(9)) as usize;
                let since = recent.and_then(|r| r.since);
                let want: Vec<JobSummary> = all
                    .iter()
                    .filter(|r| since.is_none_or(|s| r.job.ended_at() >= s))
                    .filter_map(|r| seen(r, &viewer, others))
                    .filter(|(s, source, _)| {
                        same(&f.project, &s.project)
                            && same(&f.label, &s.label)
                            && (f.source.is_none() || f.source == *source)
                    })
                    .map(|(s, _, _)| s)
                    .take(count)
                    .collect();
                let reply = conn.read(ReadRequest::Status(f.clone())).await;
                let ReadReply::Status(got) = reply else {
                    panic!("expected status, got {reply:?}")
                };
                assert_eq!(got.recent, want, "{word} {user} {f:?}");
            }
        }
    }
}

#[tokio::test]
async fn a_small_read_costs_the_store_the_runs_it_shows_however_long_the_history_is() {
    let some = |t: &str| Some(t.to_string());
    let history = |f: HistoryFilter| {
        ReadRequest::History(HistoryFilter {
            limit: Some(3),
            ..f
        })
    };
    let status = |f: StatusFilter| {
        ReadRequest::Status(StatusFilter {
            limit: Some(3),
            ..f
        })
    };
    let base = HistoryFilter::default;
    let asks = [
        ("history", history(base()), 3),
        (
            "history of a runner",
            history(HistoryFilter {
                runner: some("local:Box"),
                ..base()
            }),
            3,
        ),
        (
            "history of a project",
            history(HistoryFilter {
                project: some("acme/app"),
                moved: Some(false),
                ..base()
            }),
            3,
        ),
        (
            "history of slots",
            history(HistoryFilter {
                kind: Some(RunKind::Slot),
                ..base()
            }),
            3,
        ),
        (
            "a search by exact values",
            history(HistoryFilter {
                search: Some(Box::new(HistorySelect {
                    result: some("cancelled"),
                    zone: some("lan"),
                    source: some("session"),
                    ..HistorySelect::default()
                })),
                ..base()
            }),
            3,
        ),
        ("status", status(StatusFilter::default()), 3),
        (
            "status of a label",
            status(StatusFilter {
                label: some("agent"),
                ..StatusFilter::default()
            }),
            3,
        ),
        (
            "status with recent",
            status(StatusFilter {
                recent: Some(RecentFilter {
                    count: Some(2),
                    since: None,
                }),
                ..StatusFilter::default()
            }),
            2,
        ),
        (
            "a run of another client",
            ReadRequest::HistoryShow {
                job: JobId("j010".into()),
                client: None,
            },
            2,
        ),
    ];
    for runs in [400, 800] {
        let h = Harness::start("[visibility]\nothers_orders = \"summary\"\n");
        fill(&h, runs).await;
        for (what, ask, shown) in &asks {
            let mut conn = match *what {
                "a run of another client" => h.local_hub("bob").await,
                _ => h.local_hub("alex").await,
            };
            h.faults.given.store(0, Ordering::SeqCst);
            conn.read(ask.clone()).await;
            let given = h.faults.given.load(Ordering::SeqCst);
            assert_eq!(given, *shown, "{what} of {runs} runs");
        }
    }
}
