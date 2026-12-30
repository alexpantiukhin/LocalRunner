//! The load of the plan: busy time, wait, run time and declared resources of the stored runs.

use lr_abstractions::JobRecord;
use lr_core::{JobState, Requirements, Timestamp};
use lr_proto::{ClientLoad, FitCount, LoadFilter, LoadView, RejectedCount, RunLoad, RunnerLoad};
use std::collections::{BTreeMap, HashMap};

const DAY_MS: u64 = 86_400_000;

/// Start of the window of `filter`: its `since`, or a day before `now`.
pub fn window_start(filter: &LoadFilter, now: Timestamp) -> Timestamp {
    filter
        .since
        .unwrap_or(Timestamp(now.0.saturating_sub(DAY_MS)))
}

fn requirements_of(rec: &JobRecord) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(&rec.spec.resolved_json)
        .ok()?
        .get("requirements")
        .cloned()
}

fn requested(raw: Option<&serde_json::Value>, key: &str) -> Option<u64> {
    raw?.get(key)?.as_u64()
}

fn overlap_ms(start: Timestamp, end: Timestamp, since: Timestamp, now: Timestamp) -> u64 {
    let from = start.0.max(since.0);
    let to = end.0.min(now.0);
    to.saturating_sub(from)
}

struct Run {
    busy_ms: u64,
    counted: bool,
    lost: bool,
    wait_ms: u64,
    run_ms: Option<u64>,
    req_mem: Option<u64>,
    req_cpu: Option<u64>,
    req_timeout: Option<u64>,
    peak_mem: Option<u64>,
}

fn run_of(
    rec: &JobRecord,
    raw: Option<&serde_json::Value>,
    since: Timestamp,
    now: Timestamp,
) -> Option<Run> {
    let job = &rec.job;
    let start = job.started_at?;
    let end = job.finished_at.unwrap_or(now);
    let req_mem = requested(raw, "mem_mb");
    Some(Run {
        busy_ms: overlap_ms(start, end, since, now),
        counted: start >= since,
        lost: job.state == JobState::Lost,
        wait_ms: start.millis_since(job.queued_at),
        run_ms: job.finished_at.map(|f| f.millis_since(start)),
        req_mem,
        req_cpu: requested(raw, "cpu"),
        req_timeout: requested(raw, "timeout_s"),
        peak_mem: job.peak_mem_mb,
    })
}

fn add(load: &mut RunLoad, run: &Run, with_wait: bool) {
    load.busy_ms = load.busy_ms.saturating_add(run.busy_ms);
    load.mem_mb_ms = load
        .mem_mb_ms
        .saturating_add(run.req_mem.unwrap_or(0).saturating_mul(run.busy_ms));
    load.cpu_ms = load
        .cpu_ms
        .saturating_add(run.req_cpu.unwrap_or(0).saturating_mul(run.busy_ms));
    if !run.counted {
        return;
    }
    load.runs += 1;
    load.lost += u64::from(run.lost);
    if with_wait {
        load.wait_ms.record(run.wait_ms);
    }
    if let Some(ms) = run.run_ms {
        load.run_ms.record(ms);
    }
    if let Some(v) = run.req_mem {
        load.req_mem_mb.record(v);
    }
    if let Some(v) = run.req_cpu {
        load.req_cpu.record(v);
    }
    if let Some(v) = run.req_timeout {
        load.req_timeout_s.record(v);
    }
    if let Some(v) = run.peak_mem {
        load.peak_mem_mb.record(v);
        if let Some(req) = run.req_mem.filter(|r| *r > 0) {
            load.peak_vs_req_pct.record(v.saturating_mul(100) / req);
        }
    }
}

/// Whether a read that returned `read` rows under `limit` was cut by the limit.
pub fn read_is_cut(read: usize, limit: usize) -> bool {
    read >= limit
}

/// The orders of `rows` that the broker refused at intake (cancelled, never started, a
/// `rejected_*` reason) and were queued from `since` on, counted by reason, the most refused
/// first. They are in no figure of `compute_load`.
pub fn count_rejected(rows: &[JobRecord], since: Timestamp) -> Vec<RejectedCount> {
    let mut by_code: BTreeMap<String, RejectedCount> = BTreeMap::new();
    for rec in rows {
        let job = &rec.job;
        if job.state != JobState::Cancelled || job.started_at.is_some() || job.queued_at < since {
            continue;
        }
        let Some(text) = job.cancel_reason.as_deref() else {
            continue;
        };
        if !crate::api::reason_of(Some(text)).is_some_and(|code| code.is_rejection()) {
            continue;
        }
        let (code, example) = text.split_once(": ").unwrap_or((text, ""));
        let row = by_code
            .entry(code.to_string())
            .or_insert_with(|| RejectedCount {
                code: code.to_string(),
                orders: 0,
                example: example.to_string(),
                clients: Vec::new(),
            });
        row.orders += 1;
        let who = if job.client_label.is_empty() {
            &job.key.client
        } else {
            &job.client_label
        };
        if !row.clients.contains(who) {
            row.clients.push(who.clone());
        }
    }
    let mut rows: Vec<RejectedCount> = by_code.into_values().collect();
    for row in &mut rows {
        row.clients.sort();
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.orders));
    rows
}

type Verdicts = HashMap<String, Option<Vec<String>>>;

fn fitting_of<'a>(
    raw: Option<&serde_json::Value>,
    seen: &'a mut Verdicts,
    fitting: &mut dyn FnMut(&Requirements) -> Vec<String>,
) -> Option<&'a Vec<String>> {
    let raw = raw?;
    seen.entry(raw.to_string())
        .or_insert_with(|| {
            serde_json::from_value::<Requirements>(raw.clone())
                .ok()
                .map(|req| fitting(&req))
        })
        .as_ref()
}

fn tally(fits: &mut BTreeMap<String, FitCount>, runners: &[String]) {
    match runners {
        [] => {}
        [only] => fits.entry(only.clone()).or_default().only_here += 1,
        many => {
            for name in many {
                fits.entry(name.clone()).or_default().any += 1;
            }
        }
    }
}

/// The load of `jobs` in the window of `filter`; `capacity` holds memory (MB) and cores per runner.
/// `fitting` names the runners that fit stored requirements now; it is asked once per distinct
/// requirements of the runs of the window, and a run whose requirements cannot be read counts
/// for no runner.
pub fn compute_load(
    jobs: &[JobRecord],
    filter: &LoadFilter,
    now: Timestamp,
    capacity: &BTreeMap<String, (u64, u32)>,
    truncated: bool,
    fitting: &mut dyn FnMut(&Requirements) -> Vec<String>,
) -> LoadView {
    let since = window_start(filter, now);
    let mut all = RunLoad::default();
    let mut runners: BTreeMap<String, RunLoad> = capacity
        .keys()
        .map(|name| (name.clone(), RunLoad::default()))
        .collect();
    let mut clients: BTreeMap<String, (String, RunLoad)> = BTreeMap::new();
    let mut fits: BTreeMap<String, FitCount> = BTreeMap::new();
    let mut seen = Verdicts::new();
    for rec in jobs {
        let raw = requirements_of(rec);
        let Some(run) = run_of(rec, raw.as_ref(), since, now) else {
            continue;
        };
        add(&mut all, &run, true);
        if run.counted {
            if let Some(names) = fitting_of(raw.as_ref(), &mut seen, fitting) {
                tally(&mut fits, names);
            }
        }
        if let Some(name) = &rec.job.runner {
            add(runners.entry(name.clone()).or_default(), &run, false);
        }
        let row = clients
            .entry(rec.job.key.client.clone())
            .or_insert_with(|| (rec.job.client_label.clone(), RunLoad::default()));
        add(&mut row.1, &run, true);
    }
    LoadView {
        rejected: None,
        pool: None,
        own_only: None,
        others: None,
        now,
        since,
        truncated,
        all,
        runners: runners
            .into_iter()
            .map(|(runner, load)| {
                let (mem_mb, cpu) = capacity.get(&runner).copied().unwrap_or((0, 0));
                let fit = fits.get(&runner).copied().unwrap_or_default();
                RunnerLoad {
                    fits: Some(fit),
                    runner,
                    mem_mb,
                    cpu,
                    load,
                }
            })
            .collect(),
        clients: clients
            .into_iter()
            .map(|(client, (label, load))| ClientLoad {
                client,
                label,
                load,
            })
            .collect(),
    }
}
