//! The load report of the hub: the load views of the brokers merged into rows.

use crate::commands::view::{problem, read};
use crate::dashboard_reads::{Desk, Got};
use crate::ipc_client::IpcClient;
use futures_util::future::join_all;
use lr_abstractions::LoadQuery;
use lr_core::{Dist, Timestamp};
use lr_proto::{
    fill_bp, BrokerStatus, GroupReport, LoadFilter, LoadReport, LoadView, ReadReply, ReadRequest,
    RejectedCount, RunLoad,
};
use std::collections::BTreeMap;
use tokio::time::Instant;

#[derive(Default)]
struct Acc {
    runners: u64,
    mem_mb: u64,
    cpu: u32,
    runs: u64,
    lost: u64,
    busy_ms: u64,
    mem_mb_ms: u64,
    cpu_ms: u64,
    mem_capacity: u128,
    cpu_capacity: u128,
    wait_ms: Dist,
    run_ms: Dist,
    req_mem_mb: Dist,
    req_cpu: Dist,
    req_timeout_s: Dist,
    peak_mem_mb: Dist,
    peak_vs_req_pct: Dist,
}

impl Acc {
    fn add_load(&mut self, load: &RunLoad) {
        self.runs = self.runs.saturating_add(load.runs);
        self.lost = self.lost.saturating_add(load.lost);
        self.busy_ms = self.busy_ms.saturating_add(load.busy_ms);
        self.mem_mb_ms = self.mem_mb_ms.saturating_add(load.mem_mb_ms);
        self.cpu_ms = self.cpu_ms.saturating_add(load.cpu_ms);
        self.run_ms.merge(&load.run_ms);
        self.req_mem_mb.merge(&load.req_mem_mb);
        self.req_cpu.merge(&load.req_cpu);
        self.req_timeout_s.merge(&load.req_timeout_s);
        self.peak_mem_mb.merge(&load.peak_mem_mb);
        self.peak_vs_req_pct.merge(&load.peak_vs_req_pct);
    }

    fn add_runner(&mut self, mem_mb: u64, cpu: u32, period_ms: u64, load: &RunLoad) {
        self.add_load(load);
        if mem_mb == 0 && cpu == 0 {
            self.mem_mb_ms = self.mem_mb_ms.saturating_sub(load.mem_mb_ms);
            self.cpu_ms = self.cpu_ms.saturating_sub(load.cpu_ms);
            return;
        }
        self.runners += 1;
        self.mem_mb = self.mem_mb.saturating_add(mem_mb);
        self.cpu = self.cpu.saturating_add(cpu);
        self.mem_capacity += u128::from(mem_mb) * u128::from(period_ms);
        self.cpu_capacity += u128::from(cpu) * u128::from(period_ms);
    }

    fn report(self, name: String, broker: Option<String>, with_wait: bool) -> GroupReport {
        GroupReport {
            name,
            key: None,
            broker,
            runners: self.runners,
            mem_mb: self.mem_mb,
            cpu: self.cpu,
            runs: self.runs,
            lost: self.lost,
            busy_ms: self.busy_ms,
            mem_fill_bp: fill_bp(u128::from(self.mem_mb_ms), self.mem_capacity),
            cpu_fill_bp: fill_bp(u128::from(self.cpu_ms), self.cpu_capacity),
            wait_ms: if with_wait {
                self.wait_ms.summary()
            } else {
                None
            },
            run_ms: self.run_ms.summary(),
            req_mem_mb: self.req_mem_mb.summary(),
            req_cpu: self.req_cpu.summary(),
            req_timeout_s: self.req_timeout_s.summary(),
            peak_mem_mb: self.peak_mem_mb.summary(),
            peak_vs_req_pct: self.peak_vs_req_pct.summary(),
            only_here: None,
            any: None,
        }
    }
}

fn merge_rejected(into: &mut Vec<RejectedCount>, from: &[RejectedCount]) {
    for r in from {
        match into.iter_mut().find(|x| x.code == r.code) {
            Some(row) => {
                row.orders = row.orders.saturating_add(r.orders);
                for who in &r.clients {
                    if !row.clients.contains(who) {
                        row.clients.push(who.clone());
                    }
                }
                row.clients.sort();
            }
            None => into.push(r.clone()),
        }
    }
}

/// Merges the load views of the brokers into rows per broker, runner and client, and one wait
/// distribution of the hub. Broker and runner rows carry no wait; `without_load` names the
/// brokers that could not answer.
pub fn load_report(
    per_broker: Vec<(String, LoadView)>,
    without_load: Vec<String>,
    taken_at: Timestamp,
) -> LoadReport {
    let mut brokers = Vec::new();
    let mut runners = Vec::new();
    let mut clients: BTreeMap<String, (String, Acc)> = BTreeMap::new();
    let mut wait = Dist::default();
    let mut truncated = false;
    let mut rejected: Option<Vec<RejectedCount>> = None;
    let mut since: Option<Timestamp> = None;
    for (name, view) in per_broker {
        truncated |= view.truncated;
        since = Some(since.map_or(view.since, |s| s.min(view.since)));
        let period_ms = view.now.0.saturating_sub(view.since.0);
        wait.merge(&view.all.wait_ms);
        if let Some(list) = &view.rejected {
            merge_rejected(rejected.get_or_insert_with(Vec::new), list);
        }
        let mut group = Acc::default();
        for r in &view.runners {
            group.add_runner(r.mem_mb, r.cpu, period_ms, &r.load);
            let mut row = Acc::default();
            row.add_runner(r.mem_mb, r.cpu, period_ms, &r.load);
            runners.push(GroupReport {
                only_here: r.fits.map(|f| f.only_here),
                any: r.fits.map(|f| f.any),
                ..row.report(r.runner.clone(), Some(name.clone()), false)
            });
        }
        let figures = view.broker_figures();
        let mut row = group.report(name, None, false);
        row.busy_ms = figures.busy_ms;
        row.runs = figures.runs;
        row.mem_fill_bp = figures.mem_fill_bp;
        row.cpu_fill_bp = figures.cpu_fill_bp;
        if let Some(pool) = view.pool {
            row.mem_mb = pool.mem_mb;
            row.cpu = pool.cpu;
        }
        brokers.push(row);
        for c in &view.clients {
            let entry = clients.entry(c.client.clone()).or_insert_with(|| {
                let shown = if c.label.is_empty() {
                    &c.client
                } else {
                    &c.label
                };
                (shown.clone(), Acc::default())
            });
            entry.1.add_load(&c.load);
            entry.1.wait_ms.merge(&c.load.wait_ms);
        }
    }
    LoadReport {
        taken_at,
        since: since.unwrap_or(taken_at),
        truncated,
        brokers,
        runners,
        clients: clients
            .into_iter()
            .map(|(key, (name, acc))| GroupReport {
                key: Some(key),
                ..acc.report(name, None, true)
            })
            .collect(),
        wait_ms: wait.summary(),
        without_load,
        pending: Vec::new(),
        stale: Vec::new(),
        rejected: rejected.map(|mut rows| {
            rows.sort_by(|a, b| b.orders.cmp(&a.orders).then_with(|| a.code.cmp(&b.code)));
            rows
        }),
    }
}

fn now() -> Timestamp {
    crate::commands::timefmt::now()
}

/// The load of `broker` for `filter`. With a runner filter the rows of other runners are dropped,
/// since a broker lists every runner.
pub(crate) async fn read_load(
    client: &IpcClient,
    broker: &str,
    filter: LoadFilter,
) -> Result<LoadView, String> {
    let only = filter.runner.clone();
    match read(client, broker, ReadRequest::Load(filter)).await? {
        ReadReply::Load(mut view) => {
            if let Some(only) = only {
                view.runners.retain(|r| r.runner == only);
            }
            Ok(*view)
        }
        other => Err(problem(broker, &other)),
    }
}

/// The load of `brokers` (only `query.broker` when set) of the last `query.period_s` seconds, as
/// far as they answer by `by`. A broker that does not know the request or fails, and one that is
/// not available, goes to `without_load`; one whose answer is still awaited goes to `pending`, and
/// to `stale` too when the report has the figures of its older answer.
pub(crate) async fn build_load(
    desk: &Desk,
    brokers: Vec<BrokerStatus>,
    query: &LoadQuery,
    by: Instant,
) -> LoadReport {
    let taken_at = now();
    let window = query.period_s.saturating_mul(1000);
    let filter = LoadFilter {
        client: query.client.clone(),
        runner: query.runner.clone(),
        since: Some(Timestamp(taken_at.0.saturating_sub(window))),
    };
    let only = query.broker.as_deref();
    let asked = brokers
        .into_iter()
        .filter(|b| only.is_none_or(|only| only == b.name));
    let answers = join_all(asked.map(|b| {
        let filter = filter.clone();
        async move {
            let got = match b.available {
                true => Some(desk.load(&b.name, query, filter, by).await),
                false => None,
            };
            (b.name, got)
        }
    }))
    .await;
    let (mut views, mut without_load) = (Vec::new(), Vec::new());
    let (mut pending, mut stale) = (Vec::new(), Vec::new());
    for (name, got) in answers {
        match got {
            Some(Got {
                value,
                missing: Some(m),
                ..
            }) if m.running => {
                if let Some(view) = value {
                    stale.push(name.clone());
                    views.push((name.clone(), LoadView::clone(&view)));
                }
                pending.push(name);
            }
            Some(Got {
                value: Some(view),
                missing: None,
                ..
            }) => views.push((name, LoadView::clone(&view))),
            _ => without_load.push(name),
        }
    }
    LoadReport {
        pending,
        stale,
        ..load_report(views, without_load, taken_at)
    }
}
