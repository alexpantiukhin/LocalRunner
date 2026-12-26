//! Contract cases of [`BrokerStore`]: history queries, statistics and retention.

use super::fixtures::{at, intake};
use crate::store::{
    BrokerStore, Ending, JobFilter, JobKey, JobRecord, JobRow, PruneLimits, StatsQuery, StepUpdate,
    Transition,
};
use lr_core::{JobState, StepState, Timestamp};

const DAY_MS: u64 = 86_400_000;

async fn finished(
    store: &dyn BrokerStore,
    client: &str,
    job: &str,
    profile: &str,
    times: (u64, u64, u64),
    end: JobState,
) -> JobKey {
    let i = intake(client, job, profile, at(times.0));
    let key = i.job.key.clone();
    store.accept(i).await.unwrap();
    store.grant(&key, "r1").await.unwrap();
    store
        .transition(&key, Transition::to(JobState::Running, at(times.1)))
        .await
        .unwrap();
    store
        .update_step(
            &key,
            StepUpdate {
                ord: 0,
                state: if end == JobState::Passed {
                    StepState::Passed
                } else {
                    StepState::Failed
                },
                exit_code: Some(0),
                started_at: Some(at(times.1)),
                finished_at: Some(at(times.2)),
            },
        )
        .await
        .unwrap();
    if end == JobState::Cancelled {
        store
            .transition(&key, Transition::to(JobState::Cancelling, at(times.2)))
            .await
            .unwrap();
    }
    store
        .transition(&key, Transition::to(end, at(times.2)))
        .await
        .unwrap();
    key
}

/// History lists runs newest first, filtered by every set field and capped by `limit`.
pub async fn history_is_newest_first_filtered_and_limited(store: &dyn BrokerStore) {
    finished(store, "c1", "a", "check", (1, 2, 3), JobState::Passed).await;
    finished(store, "c2", "b", "check", (5, 6, 7), JobState::Failed).await;
    store
        .accept(intake("c1", "c", "lint", at(9)))
        .await
        .unwrap();
    let all = store.jobs(&JobFilter::default()).await.unwrap();
    let ids: Vec<&str> = all.iter().map(|r| r.job.key.job.0.as_str()).collect();
    assert_eq!(ids, vec!["c", "b", "a"]);
    let mine = JobFilter {
        client: Some("c1".into()),
        ..JobFilter::default()
    };
    assert_eq!(store.jobs(&mine).await.unwrap().len(), 2);
    let failed = JobFilter {
        state: Some(JobState::Failed),
        ..JobFilter::default()
    };
    assert_eq!(store.jobs(&failed).await.unwrap()[0].job.key.job.0, "b");
    let since = JobFilter {
        since: Some(at(5)),
        profile: Some("check".into()),
        ..JobFilter::default()
    };
    assert_eq!(store.jobs(&since).await.unwrap().len(), 1);
    let active = JobFilter {
        active_only: true,
        ..JobFilter::default()
    };
    assert_eq!(store.jobs(&active).await.unwrap()[0].job.key.job.0, "c");
    let limited = JobFilter {
        limit: Some(1),
        ..JobFilter::default()
    };
    assert_eq!(store.jobs(&limited).await.unwrap().len(), 1);
}

/// Ordered by finish time, the newest finished run comes first even when it was queued long
/// before the others, so a `limit` keeps it; runs not finished come after, newest queued first.
pub async fn history_by_finish_time_keeps_a_late_finish_under_the_limit(store: &dyn BrokerStore) {
    finished(store, "c1", "old", "check", (1, 2, 90), JobState::Passed).await;
    finished(store, "c2", "b", "check", (10, 11, 20), JobState::Failed).await;
    finished(store, "c1", "c", "check", (30, 31, 40), JobState::Passed).await;
    finished(store, "c2", "d", "check", (50, 51, 40), JobState::Passed).await;
    store
        .accept(intake("c1", "z", "lint", at(60)))
        .await
        .unwrap();
    store
        .accept(intake("c1", "a", "lint", at(70)))
        .await
        .unwrap();
    let by_finish = JobFilter {
        by_finish: true,
        ..JobFilter::default()
    };
    let all = store.jobs(&by_finish).await.unwrap();
    let ids: Vec<&str> = all.iter().map(|r| r.job.key.job.0.as_str()).collect();
    assert_eq!(ids, vec!["old", "d", "c", "b", "a", "z"]);
    for (limit, want) in [
        (1, vec!["old"]),
        (4, vec!["old", "d", "c", "b"]),
        (5, vec!["old", "d", "c", "b", "a"]),
    ] {
        let page = JobFilter {
            limit: Some(limit),
            ..by_finish.clone()
        };
        let kept = store.jobs(&page).await.unwrap();
        let ids: Vec<&str> = kept.iter().map(|r| r.job.key.job.0.as_str()).collect();
        assert_eq!(ids, want, "limit {limit}");
    }
}

/// Ordered by end, a run without a finish time stands where its queue time puts it among the
/// others, also at the edges of a page.
pub async fn history_by_end_puts_a_run_without_a_finish_time_by_its_queue_time(
    store: &dyn BrokerStore,
) {
    finished(store, "c1", "old", "check", (1, 2, 90), JobState::Passed).await;
    finished(store, "c2", "b", "check", (10, 11, 20), JobState::Failed).await;
    finished(store, "c1", "c", "check", (30, 31, 40), JobState::Passed).await;
    finished(store, "c2", "d", "check", (50, 51, 40), JobState::Passed).await;
    for (id, queued) in [("z", 60), ("a", 70), ("m", 15)] {
        let order = intake("c1", id, "lint", at(queued));
        store.accept(order).await.unwrap();
    }
    let want = ["old", "a", "z", "d", "c", "b", "m"];
    for (offset, limit) in [
        (0, None),
        (0, Some(1)),
        (0, Some(2)),
        (1, Some(3)),
        (2, None),
    ] {
        let page = JobFilter {
            by_end: true,
            offset,
            limit,
            ..JobFilter::default()
        };
        let rows = store.job_rows(&page).await.unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.key.job.0.as_str()).collect();
        let cut = limit.map_or(want.len(), |l| offset + l);
        assert_eq!(ids, want[offset..cut], "{offset} {limit:?}");
    }
}

/// The rows alone are the rows of the runs the same filter gives, in the same order, also for a
/// list of job ids: the runs of every client with one of them.
pub async fn rows_are_those_of_the_runs_in_the_same_order(store: &dyn BrokerStore) {
    finished(store, "c1", "a", "check", (1, 2, 90), JobState::Passed).await;
    finished(store, "c2", "b", "check", (10, 11, 20), JobState::Failed).await;
    finished(store, "c2", "a", "lint", (30, 31, 40), JobState::Passed).await;
    store
        .accept(intake("c1", "z", "lint", at(60)))
        .await
        .unwrap();
    let ids = |ids: &[&str]| {
        Some(
            ids.iter()
                .map(|id| lr_core::JobId(id.to_string()))
                .collect(),
        )
    };
    for (jobs, want) in [
        (None, vec!["c1/a", "c2/a", "c2/b", "c1/z"]),
        (ids(&["a", "z", "unknown"]), vec!["c1/a", "c2/a", "c1/z"]),
        (ids(&[]), vec![]),
    ] {
        let filter = JobFilter {
            by_finish: true,
            jobs,
            ..JobFilter::default()
        };
        let rows = store.job_rows(&filter).await.unwrap();
        let named: Vec<String> = rows
            .iter()
            .map(|r| format!("{}/{}", r.key.client, r.key.job))
            .collect();
        assert_eq!(named, want);
        let whole = store.jobs(&filter).await.unwrap();
        let whole: Vec<_> = whole.into_iter().map(|r| r.job).collect();
        assert_eq!(rows, whole);
    }
    let limited = JobFilter {
        by_finish: true,
        limit: Some(2),
        ..JobFilter::default()
    };
    assert_eq!(store.job_rows(&limited).await.unwrap().len(), 2);
}

fn mixed_run(i: u64) -> JobRecord {
    let ends = [
        (JobState::Passed, None),
        (JobState::Failed, Some("moved")),
        (JobState::Cancelled, Some("moved: to vps")),
        (JobState::Cancelled, Some("moved_on: by hand")),
        (JobState::Cancelled, Some("rejected_quota: too many")),
        (JobState::Cancelled, Some("rejected_")),
        (JobState::Cancelled, Some("rejected_: nothing")),
        (JobState::Failed, Some("rejected_quota")),
        (JobState::Timeout, Some("moved")),
        (JobState::Cancelled, None),
        (JobState::Running, Some("moved")),
        (JobState::Queued, None),
    ];
    let n = i as usize;
    let id = match i % 5 {
        0 => format!("box (slot @{i})"),
        _ => format!("j{}", i / 2),
    };
    let made = intake(["c1", "c2", "c3"][n % 3], &id, "check", at(i * 7 % 11));
    let (state, reason) = ends[n * 5 % ends.len()];
    let job = JobRow {
        state,
        cancel_reason: reason.map(str::to_string),
        finished_at: state.is_final().then(|| at(20 + i * 5 % 9)),
        zone: [Some("lan"), Some("local"), None][n / 2 % 3].map(str::to_string),
        ..made.job
    };
    JobRecord {
        job,
        steps: made.steps,
        spec: made.spec,
        github: made.github,
        log: None,
    }
}

/// A page is the part of the ordered selection that `offset` and `limit` name, across the end of
/// the finished runs too, and its counts are those of the whole selection.
pub async fn a_page_is_cut_and_counted_from_what_the_filter_selects(store: &dyn BrokerStore) {
    for i in 0..60 {
        store.record_slot_run(mixed_run(i)).await.unwrap();
    }
    let base = JobFilter::default;
    let endings = [
        Ending::Moved,
        Ending::Rejected,
        Ending::In(JobState::Failed),
        Ending::In(JobState::Cancelled),
        Ending::In(JobState::Timeout),
    ];
    let mut filters = vec![
        base(),
        JobFilter {
            final_only: true,
            ..base()
        },
        JobFilter {
            active_only: true,
            ..base()
        },
        JobFilter {
            readable: Some("c2".into()),
            ..base()
        },
        JobFilter {
            readable: Some("c2".into()),
            client: Some("c1".into()),
            ..base()
        },
        JobFilter {
            slots: Some(true),
            ..base()
        },
        JobFilter {
            slots: Some(false),
            ..base()
        },
        JobFilter {
            moved: Some(true),
            ..base()
        },
        JobFilter {
            moved: Some(false),
            ..base()
        },
        JobFilter {
            zone: Some("lan".into()),
            ..base()
        },
        JobFilter {
            ended_since: Some(at(24)),
            ..base()
        },
        JobFilter {
            ended_since: Some(at(3)),
            final_only: true,
            moved: Some(false),
            ..base()
        },
    ];
    filters.extend(endings.map(|e| JobFilter {
        ending: Some(e),
        ..base()
    }));
    for filter in filters.iter().flat_map(|f| {
        [(false, false), (true, false), (false, true)].map(|(by_finish, by_end)| JobFilter {
            by_finish,
            by_end,
            ..f.clone()
        })
    }) {
        let every = JobFilter {
            by_finish: filter.by_finish,
            by_end: filter.by_end,
            ..base()
        };
        let mut want = store.job_rows(&every).await.unwrap();
        assert_eq!(want.len(), 60);
        want.retain(|row| filter.matches(row));
        let moved = want.iter().filter(|row| row.is_moved()).count();
        for (offset, limit) in [
            (0, None),
            (0, Some(4)),
            (3, Some(4)),
            (3, None),
            (want.len().saturating_sub(8), Some(5)),
            (48, Some(7)),
            (0, Some(0)),
            (usize::MAX, Some(usize::MAX)),
        ] {
            let page = JobFilter {
                offset,
                limit,
                ..filter.clone()
            };
            let got = store.job_page(&page).await.unwrap();
            let rows = want.iter().skip(offset).take(limit.unwrap_or(usize::MAX));
            let rows: Vec<JobRow> = rows.cloned().collect();
            assert_eq!(got.rows, rows, "{page:?}");
            assert_eq!(store.job_rows(&page).await.unwrap(), rows, "{page:?}");
            assert_eq!(
                (got.total, got.moved),
                (want.len() as u64, moved as u64),
                "{page:?}"
            );
        }
    }
}

/// The window filters keep the runs that were running at some moment of it: started at or before
/// its end and not finished before its start; a run still going overlaps, an order that never
/// started does not.
pub async fn run_window_keeps_runs_that_overlap_it(store: &dyn BrokerStore) {
    finished(store, "c1", "a", "check", (1, 10, 20), JobState::Passed).await;
    finished(store, "c1", "b", "check", (2, 30, 40), JobState::Passed).await;
    finished(store, "c2", "c", "check", (3, 15, 50), JobState::Failed).await;
    let d = intake("c1", "d", "check", at(4));
    let key = d.job.key.clone();
    store.accept(d).await.unwrap();
    store.grant(&key, "r1").await.unwrap();
    store
        .transition(&key, Transition::to(JobState::Running, at(60)))
        .await
        .unwrap();
    store
        .accept(intake("c1", "z", "check", at(5)))
        .await
        .unwrap();
    let ids = |rows: Vec<crate::store::JobRecord>| {
        let mut ids: Vec<String> = rows.into_iter().map(|r| r.job.key.job.0).collect();
        ids.sort();
        ids
    };
    let window = |since: Option<u64>, until: Option<u64>| JobFilter {
        ran_since: since.map(at),
        ran_until: until.map(at),
        ..JobFilter::default()
    };
    let both = store.jobs(&window(Some(25), Some(35))).await.unwrap();
    assert_eq!(ids(both), ["b", "c"]);
    let from = store.jobs(&window(Some(45), None)).await.unwrap();
    assert_eq!(ids(from), ["c", "d"], "a run still going overlaps");
    let to = store.jobs(&window(None, Some(12))).await.unwrap();
    assert_eq!(ids(to), ["a"]);
    let edge = store.jobs(&window(Some(20), Some(30))).await.unwrap();
    assert_eq!(ids(edge), ["a", "b", "c"], "both ends are inclusive");
    let none = store.jobs(&window(Some(61), Some(5))).await.unwrap();
    assert!(none.is_empty());
}

/// Statistics count final runs per profile and client with median and p95 of wait and
/// duration; runs still active are not counted.
pub async fn stats_count_final_runs_with_median_and_p95(store: &dyn BrokerStore) {
    finished(store, "c1", "a", "check", (0, 10, 20), JobState::Passed).await;
    finished(store, "c1", "b", "check", (0, 20, 50), JobState::Passed).await;
    finished(store, "c2", "c", "check", (0, 30, 130), JobState::Failed).await;
    store
        .accept(intake("c1", "d", "check", at(0)))
        .await
        .unwrap();
    let stats = store.stats(&StatsQuery::default()).await.unwrap();
    assert_eq!(stats.profiles.len(), 1);
    let p = &stats.profiles[0];
    assert_eq!((p.runs, p.passed, p.failed), (3, 2, 1));
    assert_eq!(p.wait_ms.median, Some(20_000));
    assert_eq!(p.wait_ms.p95, Some(30_000));
    assert_eq!(p.duration_ms.median, Some(30_000));
    assert_eq!(p.duration_ms.p95, Some(100_000));
    assert_eq!(p.steps[0].name, "build");
    assert_eq!((p.steps[0].runs, p.steps[0].passed), (3, 2));
    assert_eq!(stats.clients.len(), 2);
    assert_eq!(stats.clients[0].client, "c1");
    assert_eq!(stats.clients[0].busy_ms, 40_000);
    let mine = StatsQuery {
        client: Some("c2".into()),
        ..StatsQuery::default()
    };
    assert_eq!(store.stats(&mine).await.unwrap().profiles[0].runs, 1);
}

/// Stats report the `mem_mb` the latest run of a profile declared next to the median and the
/// greatest peak the runs really used; a run without a peak is not a sample.
pub async fn stats_report_declared_and_real_memory(store: &dyn BrokerStore) {
    for (job, declared, queued, peak) in [
        ("a", 4096, 0, Some(3000)),
        ("b", 4096, 10, Some(9000)),
        ("c", 8192, 20, Some(5000)),
        ("d", 8192, 30, None),
    ] {
        let mut i = intake("c1", job, "heavy", at(queued));
        i.spec.resolved_json = format!(r#"{{"requirements":{{"mem_mb":{declared}}}}}"#);
        let key = i.job.key.clone();
        store.accept(i).await.unwrap();
        store.grant(&key, "r1").await.unwrap();
        store
            .transition(&key, Transition::to(JobState::Running, at(queued + 1)))
            .await
            .unwrap();
        let mut end = Transition::to(JobState::Passed, at(queued + 5));
        end.peak_mem_mb = peak;
        store.transition(&key, end).await.unwrap();
    }
    let stats = store.stats(&StatsQuery::default()).await.unwrap();
    let m = stats.profiles[0].mem;
    assert_eq!(m.declared_mb, Some(8192));
    assert_eq!(m.measured, 3);
    assert_eq!(m.median_mb, Some(5000));
    assert_eq!(m.max_mb, Some(9000));
}

/// Stats count timed out, cancelled and lost runs of a profile apart from passed and failed.
pub async fn stats_count_timeouts_cancels_and_losses(store: &dyn BrokerStore) {
    finished(store, "c1", "a", "check", (0, 10, 20), JobState::Passed).await;
    finished(store, "c1", "b", "check", (0, 10, 70), JobState::Timeout).await;
    finished(store, "c1", "c", "check", (0, 10, 30), JobState::Timeout).await;
    finished(store, "c2", "d", "check", (0, 10, 15), JobState::Cancelled).await;
    finished(store, "c2", "e", "check", (0, 10, 40), JobState::Lost).await;
    let stats = store.stats(&StatsQuery::default()).await.unwrap();
    let p = &stats.profiles[0];
    assert_eq!(
        (p.runs, p.passed, p.failed, p.timeouts, p.cancelled, p.lost),
        (5, 1, 0, 2, 1, 1)
    );
    assert_eq!(stats.clients[0].busy_ms, 90_000);
    assert_eq!(stats.clients[1].busy_ms, 35_000);
}

async fn with_log(store: &dyn BrokerStore, key: &JobKey, bytes: usize) {
    store
        .append_log(key, &vec![b'x'; bytes], at(1), u64::MAX)
        .await
        .unwrap();
}

fn limits(now: Timestamp) -> PruneLimits {
    PruneLimits {
        now,
        log_max_age_ms: 30 * DAY_MS,
        log_max_bytes: 1_000_000,
        row_max_age_ms: 365 * DAY_MS,
    }
}

/// Rows past their age go with their logs; logs past theirs go alone.
pub async fn prune_removes_rows_and_logs_by_age(store: &dyn BrokerStore) {
    let old = finished(store, "c1", "old", "p", (0, 1, 2), JobState::Passed).await;
    with_log(store, &old, 10).await;
    let mid_finish = 300 * 86_400;
    let mid = finished(
        store,
        "c1",
        "mid",
        "p",
        (0, 1, mid_finish),
        JobState::Passed,
    )
    .await;
    with_log(store, &mid, 20).await;
    let now = Timestamp(at(2).0 + 366 * DAY_MS);
    let report = store.prune(limits(now)).await.unwrap();
    assert_eq!(report.rows_removed, 1);
    assert_eq!(report.logs_removed, 2);
    assert_eq!(report.bytes_freed, 30);
    assert!(store.job(&old).await.unwrap().is_none());
    let kept = store.job(&mid).await.unwrap().expect("row kept");
    assert!(kept.log.is_none());
    assert!(store.read_log(&mid).await.unwrap().is_empty());
}

/// Over the total log size, logs of the oldest finished runs go first.
pub async fn prune_by_total_log_size_removes_oldest_first(store: &dyn BrokerStore) {
    let a = finished(store, "c1", "a", "p", (0, 1, 2), JobState::Passed).await;
    let b = finished(store, "c1", "b", "p", (0, 1, 3), JobState::Passed).await;
    let c = finished(store, "c1", "c", "p", (0, 1, 4), JobState::Passed).await;
    for key in [&a, &b, &c] {
        with_log(store, key, 400_000).await;
    }
    let report = store.prune(limits(at(10))).await.unwrap();
    assert_eq!(report.logs_removed, 1);
    assert!(store.job(&a).await.unwrap().unwrap().log.is_none());
    assert!(store.job(&b).await.unwrap().unwrap().log.is_some());
    assert_eq!(report.rows_removed, 0);
}

/// Pruning never touches a run that is not final, however old or big.
pub async fn prune_never_touches_active_runs(store: &dyn BrokerStore) {
    let i = intake("c1", "live", "p", at(0));
    let key = i.job.key.clone();
    store.accept(i).await.unwrap();
    store.grant(&key, "r1").await.unwrap();
    store
        .transition(&key, Transition::to(JobState::Running, at(1)))
        .await
        .unwrap();
    with_log(store, &key, 2_000_000).await;
    let now = Timestamp(at(0).0 + 400 * DAY_MS);
    let report = store.prune(limits(now)).await.unwrap();
    assert_eq!(report.logs_removed, 0);
    assert_eq!(report.rows_removed, 0);
    assert_eq!(store.read_log(&key).await.unwrap().len(), 2_000_000);
}

/// The oldest start is none on an empty store and the smallest start of the stored runs after.
pub async fn oldest_run_start_is_the_first_start(store: &dyn BrokerStore) {
    assert_eq!(store.oldest_run_start().await.unwrap(), None);
    store
        .accept(intake("c1", "waiting", "lint", at(1)))
        .await
        .unwrap();
    assert_eq!(store.oldest_run_start().await.unwrap(), None);
    finished(store, "c1", "late", "check", (2, 7, 8), JobState::Passed).await;
    finished(store, "c2", "early", "check", (3, 5, 9), JobState::Failed).await;
    assert_eq!(store.oldest_run_start().await.unwrap(), Some(at(5)));
}
