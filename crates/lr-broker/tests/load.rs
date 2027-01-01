use lr_abstractions::{JobKey, JobRecord, JobRow, JobSpecRow, SourceKind};
use lr_broker::load::{compute_load, count_rejected, read_is_cut};
use lr_core::{JobId, JobState, Requirements, Timestamp};
use lr_proto::{FitCount, LoadFilter, LoadView};
use std::collections::BTreeMap;

const SINCE: u64 = 10_000_000;
const NOW: u64 = 20_000_000;
const MIN: u64 = 60_000;

fn filter() -> LoadFilter {
    LoadFilter {
        since: Some(Timestamp(SINCE)),
        ..LoadFilter::default()
    }
}

fn run(
    client: &str,
    job: &str,
    runner: Option<&str>,
    queued: u64,
    start: Option<u64>,
    end: Option<u64>,
) -> JobRecord {
    JobRecord {
        job: JobRow {
            key: JobKey {
                client: client.into(),
                job: JobId(job.into()),
            },
            project: "p".into(),
            source: SourceKind::Session,
            label: "agent".into(),
            note: None,
            cwd: "/w".into(),
            profile: "test".into(),
            platform: Some("linux".into()),
            runner: runner.map(str::to_string),
            client_machine: "m".into(),
            client_label: format!("label-{client}"),
            os_user: "u".into(),
            secrets: Vec::new(),
            queued_at: Timestamp(queued),
            started_at: start.map(Timestamp),
            finished_at: end.map(Timestamp),
            state: if end.is_some() {
                JobState::Passed
            } else if start.is_some() {
                JobState::Running
            } else {
                JobState::Cancelled
            },
            exit_code: None,
            cancelled_by: None,
            cancel_reason: None,
            peak_mem_mb: None,
            peak_disk_mb: None,
            cpu_held: None,
            zone: None,
            priority: None,
            rule: None,
            runner_os: None,
            ran_with: None,
        },
        steps: Vec::new(),
        spec: JobSpecRow {
            resolved_json: "{}".into(),
        },
        github: None,
        log: None,
    }
}

fn with_req(mut rec: JobRecord, mem: u64, cpu: u64, timeout: u64) -> JobRecord {
    rec.spec.resolved_json =
        format!(r#"{{"requirements":{{"mem_mb":{mem},"cpu":{cpu},"timeout_s":{timeout}}}}}"#);
    rec
}

fn caps(list: &[(&str, u64, u32)]) -> BTreeMap<String, (u64, u32)> {
    list.iter()
        .map(|(n, m, c)| (n.to_string(), (*m, *c)))
        .collect()
}

fn load(jobs: &[JobRecord], capacity: &BTreeMap<String, (u64, u32)>) -> LoadView {
    compute_load(
        jobs,
        &filter(),
        Timestamp(NOW),
        capacity,
        false,
        &mut |_| Vec::new(),
    )
}

#[test]
fn busy_time_is_the_overlap_of_a_run_with_the_period() {
    let before = run(
        "c",
        "a",
        Some("r1"),
        SINCE - 40 * MIN,
        Some(SINCE - 30 * MIN),
        Some(SINCE + 10 * MIN),
    );
    let inside = run(
        "c",
        "b",
        Some("r1"),
        SINCE + 20 * MIN,
        Some(SINCE + 30 * MIN),
        Some(SINCE + 50 * MIN),
    );
    let going = run(
        "c",
        "c",
        Some("r1"),
        NOW - 10 * MIN,
        Some(NOW - 5 * MIN),
        None,
    );
    let v = load(&[before, inside, going], &BTreeMap::new());
    assert_eq!(v.since, Timestamp(SINCE));
    assert_eq!(v.now, Timestamp(NOW));
    assert_eq!(v.all.runs, 2);
    assert_eq!(v.all.busy_ms, (10 + 20 + 5) * MIN);
    assert_eq!(v.runners[0].load.busy_ms, (10 + 20 + 5) * MIN);
    assert_eq!(v.runners[0].load.runs, 2);
}

#[test]
fn a_run_that_started_before_the_period_alone_has_no_runs_but_has_busy_time() {
    let before = run(
        "c",
        "a",
        Some("r1"),
        SINCE - 40 * MIN,
        Some(SINCE - 30 * MIN),
        Some(SINCE + 10 * MIN),
    );
    let v = load(&[before], &BTreeMap::new());
    assert_eq!(v.all.runs, 0);
    assert_eq!(v.all.busy_ms, 10 * MIN);
    assert!(v.all.run_ms.is_empty());
    assert!(v.all.wait_ms.is_empty());
}

#[test]
fn a_run_that_never_started_counts_nowhere() {
    let cancelled = run("c", "a", None, SINCE + MIN, None, Some(SINCE + 2 * MIN));
    let rejected = run("c", "b", None, SINCE + 3 * MIN, None, Some(SINCE + 3 * MIN));
    let v = load(&[cancelled, rejected], &BTreeMap::new());
    assert_eq!(v.all, Default::default());
    assert!(v.runners.is_empty());
    assert!(v.clients.is_empty());
}

#[test]
fn wait_is_in_all_and_in_the_client_row_and_never_in_a_runner_row() {
    let a = run(
        "c",
        "a",
        Some("r1"),
        SINCE + MIN,
        Some(SINCE + 4 * MIN),
        Some(SINCE + 9 * MIN),
    );
    let v = load(&[a], &caps(&[("r1", 8192, 4)]));
    assert_eq!(v.all.wait_ms.summary().unwrap().max, 3 * MIN);
    assert_eq!(v.clients[0].load.wait_ms.summary().unwrap().max, 3 * MIN);
    assert_eq!(v.all.run_ms.summary().unwrap().max, 5 * MIN);
    assert!(v.runners[0].load.wait_ms.is_empty());
    assert_eq!(v.runners[0].load.run_ms.summary().unwrap().max, 5 * MIN);
}

#[test]
fn requested_resources_come_from_the_stored_requirements_and_an_unreadable_spec_is_skipped() {
    let good = with_req(
        run(
            "c",
            "a",
            Some("r1"),
            SINCE,
            Some(SINCE + MIN),
            Some(SINCE + 2 * MIN),
        ),
        2048,
        3,
        600,
    );
    let mut broken = run(
        "c",
        "b",
        Some("r1"),
        SINCE,
        Some(SINCE + MIN),
        Some(SINCE + 2 * MIN),
    );
    broken.spec.resolved_json = "{".into();
    let v = load(&[good, broken], &BTreeMap::new());
    assert_eq!(v.all.runs, 2);
    let mem = v.all.req_mem_mb.summary().unwrap();
    assert_eq!((mem.count, mem.max), (1, 2048));
    assert_eq!(v.all.req_cpu.summary().unwrap().max, 3);
    assert_eq!(v.all.req_timeout_s.summary().unwrap().max, 600);
    assert_eq!(v.all.run_ms.summary().unwrap().count, 2);
}

#[test]
fn mem_and_cpu_time_are_the_request_times_the_overlap() {
    let a = with_req(
        run(
            "c",
            "a",
            Some("r1"),
            SINCE - MIN,
            Some(SINCE - 5 * MIN),
            Some(SINCE + 5 * MIN),
        ),
        1000,
        2,
        60,
    );
    let b = run("c", "b", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN));
    let v = load(&[a, b], &BTreeMap::new());
    assert_eq!(v.all.busy_ms, 6 * MIN);
    assert_eq!(v.all.mem_mb_ms, 1000 * 5 * MIN);
    assert_eq!(v.all.cpu_ms, 2 * 5 * MIN);
}

#[test]
fn peak_against_request_is_a_percent_of_the_request() {
    let mut a = with_req(
        run("c", "a", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN)),
        2000,
        1,
        60,
    );
    a.job.peak_mem_mb = Some(500);
    let mut zero = with_req(
        run("c", "b", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN)),
        0,
        1,
        60,
    );
    zero.job.peak_mem_mb = Some(500);
    let mut unknown = run("c", "c", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN));
    unknown.job.peak_mem_mb = Some(700);
    let v = load(&[a, zero, unknown], &BTreeMap::new());
    assert_eq!(v.all.peak_mem_mb.summary().unwrap().count, 3);
    let pct = v.all.peak_vs_req_pct.summary().unwrap();
    assert_eq!((pct.count, pct.min, pct.max), (1, 25, 25));
}

#[test]
fn a_runner_without_runs_is_listed_and_a_removed_runner_has_zero_capacity() {
    let a = run(
        "c",
        "a",
        Some("gone"),
        SINCE,
        Some(SINCE),
        Some(SINCE + MIN),
    );
    let v = load(&[a], &caps(&[("idle", 4096, 2)]));
    let names: Vec<(&str, u64, u32, u64)> = v
        .runners
        .iter()
        .map(|r| (r.runner.as_str(), r.mem_mb, r.cpu, r.load.runs))
        .collect();
    assert_eq!(names, vec![("gone", 0, 0, 1), ("idle", 4096, 2, 0)]);
}

#[test]
fn clients_are_rows_with_their_labels() {
    let a = run("c1", "a", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN));
    let b = run("c2", "b", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN));
    let c = run("c2", "c", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN));
    let v = load(&[a, b, c], &BTreeMap::new());
    let rows: Vec<(&str, &str, u64)> = v
        .clients
        .iter()
        .map(|c| (c.client.as_str(), c.label.as_str(), c.load.runs))
        .collect();
    assert_eq!(rows, vec![("c1", "label-c1", 1), ("c2", "label-c2", 2)]);
    assert_eq!(v.all.runs, 3);
}

#[test]
fn a_lost_run_of_the_period_is_counted() {
    let mut a = run("c", "a", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN));
    a.job.state = JobState::Lost;
    let v = load(&[a], &BTreeMap::new());
    assert_eq!((v.all.runs, v.all.lost), (1, 1));
}

#[test]
fn the_default_window_is_a_day_before_now() {
    let now = 200_000_000;
    let none = &mut |_: &Requirements| Vec::<String>::new();
    let all = LoadFilter::default();
    let v = compute_load(&[], &all, Timestamp(now), &BTreeMap::new(), false, none);
    assert_eq!(v.since, Timestamp(now - 86_400_000));
}

#[test]
fn the_scan_limit_marks_the_answer_truncated() {
    let none = &mut |_: &Requirements| Vec::<String>::new();
    let v = compute_load(&[], &filter(), Timestamp(NOW), &BTreeMap::new(), true, none);
    assert!(v.truncated);
    assert!(!load(&[], &BTreeMap::new()).truncated);
}

fn with_spec(mut rec: JobRecord, mem: u64) -> JobRecord {
    rec.spec.resolved_json = format!(
        r#"{{"requirements":{{"platform":null,"timeout_s":60,"mem_mb":{mem},"cpu":1,"disk_mb":0,
        "programs":[],"tags":[],"exclusive":[],"services":[],"secrets":[],"cache":[]}}}}"#
    );
    rec
}

fn judged(jobs: &[JobRecord], capacity: &BTreeMap<String, (u64, u32)>) -> (LoadView, Vec<u64>) {
    let mut asked = Vec::new();
    let mut judge = |req: &Requirements| {
        asked.push(req.mem_mb);
        match req.mem_mb {
            1 => vec!["r1".to_string()],
            2 => vec!["r1".to_string(), "r2".to_string()],
            _ => Vec::new(),
        }
    };
    let v = compute_load(jobs, &filter(), Timestamp(NOW), capacity, false, &mut judge);
    (v, asked)
}

fn fits_of(v: &LoadView) -> Vec<(&str, Option<FitCount>)> {
    v.runners
        .iter()
        .map(|r| (r.runner.as_str(), r.fits))
        .collect()
}

fn count(only_here: u64, any: u64) -> Option<FitCount> {
    Some(FitCount { only_here, any })
}

#[test]
fn a_run_that_fits_one_runner_counts_for_only_here_of_that_runner() {
    let a = with_spec(
        run("c", "a", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN)),
        1,
    );
    let b = with_spec(
        run("c", "b", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN)),
        1,
    );
    let (v, asked) = judged(&[a, b], &caps(&[("r1", 8192, 4), ("r2", 8192, 4)]));
    assert_eq!(fits_of(&v), vec![("r1", count(2, 0)), ("r2", count(0, 0))]);
    assert_eq!(
        asked,
        vec![1],
        "the verdict is computed once per distinct requirements"
    );
}

#[test]
fn a_run_that_fits_two_runners_counts_as_any_for_both() {
    let a = with_spec(
        run("c", "a", Some("r2"), SINCE, Some(SINCE), Some(SINCE + MIN)),
        2,
    );
    let one = with_spec(
        run("c", "b", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN)),
        1,
    );
    let (v, asked) = judged(&[a, one], &caps(&[("r1", 8192, 4), ("r2", 8192, 4)]));
    assert_eq!(fits_of(&v), vec![("r1", count(1, 1)), ("r2", count(0, 1))]);
    assert_eq!(asked, vec![2, 1]);
}

#[test]
fn a_run_with_an_unreadable_spec_counts_for_neither() {
    let mut broken = run("c", "a", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN));
    broken.spec.resolved_json = "{".into();
    let bare = with_req(
        run("c", "b", Some("r1"), SINCE, Some(SINCE), Some(SINCE + MIN)),
        1,
        1,
        60,
    );
    let before = with_spec(
        run(
            "c",
            "c",
            Some("r1"),
            SINCE - 9 * MIN,
            Some(SINCE - 5 * MIN),
            Some(SINCE + MIN),
        ),
        1,
    );
    let (v, asked) = judged(&[broken, bare, before], &caps(&[("r1", 8192, 4)]));
    assert_eq!(fits_of(&v), vec![("r1", count(0, 0))]);
    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(v.all.runs, 2);
}

fn refused(client: &str, job: &str, queued: u64, reason: &str) -> JobRecord {
    let mut rec = run(client, job, None, queued, None, None);
    rec.job.cancel_reason = Some(reason.into());
    rec.job.cancelled_by = Some("broker".into());
    rec
}

#[test]
fn rejected_orders_are_counted_by_reason_with_one_example_and_their_clients() {
    let rows = [
        refused(
            "c2",
            "a",
            SINCE + MIN,
            "rejected_pool_memory: needs 9 MB, the pool has 4 MB",
        ),
        refused(
            "c1",
            "b",
            SINCE + 2 * MIN,
            "rejected_pool_memory: needs 7 MB, the pool has 4 MB",
        ),
        refused(
            "c1",
            "c",
            SINCE + 3 * MIN,
            "rejected_pool_memory: needs 8 MB, the pool has 4 MB",
        ),
        refused(
            "c1",
            "d",
            SINCE + 4 * MIN,
            "rejected_no_matching_runner: no runner has tag gpu",
        ),
        refused(
            "c1",
            "e",
            SINCE - MIN,
            "rejected_pool_memory: queued before the period",
        ),
        refused("c1", "f", SINCE + MIN, "moved: not a rejection"),
    ];
    let counted = count_rejected(&rows, Timestamp(SINCE));
    let shown: Vec<(&str, u64, &str, Vec<&str>)> = counted
        .iter()
        .map(|r| {
            let who = r.clients.iter().map(String::as_str).collect();
            (r.code.as_str(), r.orders, r.example.as_str(), who)
        })
        .collect();
    assert_eq!(
        shown,
        vec![
            (
                "rejected_pool_memory",
                3,
                "needs 9 MB, the pool has 4 MB",
                vec!["label-c1", "label-c2"]
            ),
            (
                "rejected_no_matching_runner",
                1,
                "no runner has tag gpu",
                vec!["label-c1"]
            ),
        ]
    );
}

#[test]
fn a_rejected_order_is_in_no_other_figure() {
    let rows = [
        refused("c", "a", SINCE + MIN, "rejected_pool_memory: too big"),
        refused(
            "c",
            "b",
            SINCE + 2 * MIN,
            "rejected_no_matching_runner: none",
        ),
    ];
    let v = load(&rows, &caps(&[("r1", 8192, 4)]));
    assert_eq!(v.all, Default::default());
    assert_eq!(v.runners[0].load, Default::default());
    assert!(v.clients.is_empty());
    assert_eq!(
        v.rejected, None,
        "compute_load leaves the refusals to the engine"
    );
    assert_eq!(count_rejected(&rows, Timestamp(SINCE)).len(), 2);
}

#[test]
fn a_read_that_fills_its_limit_is_cut() {
    assert!(!read_is_cut(9, 10));
    assert!(read_is_cut(10, 10));
}
