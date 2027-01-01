#![allow(dead_code)]

use lr_core::{
    Accept, Capabilities, ClientView, Condition, Declared, Endpoint, Free, JobId, MachineRef,
    Order, PoolLimits, QueueEntry, Requirements, Rule, RulePolicy, RunnerView, RunningJob, Site,
    Timestamp, Zone,
};
use std::collections::{BTreeMap, BTreeSet};

pub const MIN: u64 = 60_000;

pub fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

pub fn req(mem_mb: u64, cpu: u32, timeout_s: u64) -> Requirements {
    Requirements {
        platform: Some("linux".into()),
        timeout_s,
        mem_mb,
        cpu,
        disk_mb: 0,
        programs: Vec::new(),
        tags: BTreeSet::new(),
        exclusive: BTreeSet::new(),
        services: Vec::new(),
        secrets: BTreeSet::new(),
        cache: Vec::new(),
        zones: None,
        commands: BTreeSet::new(),
        variant_gate: Default::default(),
        variant_programs: Vec::new(),
        exclusive_dir: None,
        env: Default::default(),
        hub_values: Vec::new(),
        scaling: None,
    }
}

pub fn pool(mem_mb: u64, cpu: u32) -> PoolLimits {
    PoolLimits {
        mem_mb,
        cpu,
        exclusive_tags: BTreeSet::new(),
    }
}

pub const CI_PRIORITY: i64 = 100;

pub fn policy(mem_mb: u64, cpu: u32) -> RulePolicy {
    let mut p = RulePolicy::with_pool(pool(mem_mb, cpu));
    p.rules.push(Rule {
        name: Some("ci-first".into()),
        when: Condition {
            client_label: Some("ci".into()),
            ..Condition::default()
        },
        priority: Some(CI_PRIORITY),
        ..Rule::default()
    });
    p
}

pub fn idle(policy: &RulePolicy) -> Free {
    Free {
        mem_mb: policy.pool.mem_mb,
        cpu: policy.pool.cpu,
    }
}

pub fn declared_mem(entry: &QueueEntry) -> impl Fn(&RunnerView) -> u64 {
    let mem_mb = entry.order.requirements.mem_mb;
    move |_| mem_mb
}

pub fn client(label: &str) -> ClientView {
    ClientView {
        key: format!("key-{label}"),
        label: label.into(),
        machine_id: "m-client".into(),
        endpoint: Endpoint::Addr("192.168.1.50".parse().unwrap()),
    }
}

pub fn entry_with(
    job: &str,
    label: &str,
    enqueued_ms: u64,
    requirements: Requirements,
) -> QueueEntry {
    QueueEntry {
        order: Order {
            job: JobId(job.into()),
            requirements,
            enqueued_at: Timestamp(enqueued_ms),
            declared: Declared::default(),
            wanted_priority: None,
            avoid: Default::default(),
            runner_stages: Vec::new(),
        },
        client: client(label),
        accepted_at: Timestamp(enqueued_ms),
    }
}

pub fn entry(job: &str, label: &str, enqueued_ms: u64) -> QueueEntry {
    entry_with(job, label, enqueued_ms, req(1024, 1, 600))
}

pub fn caps() -> Capabilities {
    Capabilities {
        core_score: None,
        bench: None,
        platforms: set(&["linux"]),
        mem_mb: 16384,
        cpu: 8,
        disk_mb: 100_000,
        programs: BTreeSet::new(),
        tags: BTreeSet::new(),
        max_job_timeout_s: None,
        services: BTreeMap::new(),
        zone: Zone::Remote,
        machine: None,
        program_versions: Default::default(),
        accept: Accept::default(),
        commands: BTreeSet::new(),
        secrets: None,
        job_env: None,
    }
}

pub fn runner_at(name: &str, addr: &str) -> RunnerView {
    RunnerView {
        name: name.into(),
        caps: caps(),
        endpoint: Endpoint::Addr(addr.parse().unwrap()),
        online: true,
        draining: false,
        load: None,
        slots_only: false,
    }
}

pub fn runner(name: &str) -> RunnerView {
    runner_at(name, "192.168.1.20")
}

pub fn slots_only_runner(name: &str) -> RunnerView {
    RunnerView {
        slots_only: true,
        ..runner(name)
    }
}

pub fn slot_entry(name: &str, requirements: Requirements) -> QueueEntry {
    entry_with(
        &format!("{}{name}", lr_core::SLOT_PREFIX),
        "ci",
        0,
        requirements,
    )
}

pub fn ipc_runner(name: &str, os_user: &str) -> RunnerView {
    RunnerView {
        name: name.into(),
        caps: Capabilities {
            core_score: None,
            bench: None,
            machine: Some(MachineRef(os_user.into())),
            ..caps()
        },
        endpoint: Endpoint::Ipc {
            os_user: os_user.into(),
        },
        online: true,
        draining: false,
        load: None,
        slots_only: false,
    }
}

pub fn running(entry: QueueEntry, runner: &str, started_ms: u64) -> RunningJob {
    RunningJob {
        entry,
        runner: runner.into(),
        zone: None,
        started_at: Timestamp(started_ms),
    }
}

pub fn site() -> Site {
    let mut networks = BTreeMap::new();
    networks.insert(
        "home".to_string(),
        vec![
            "192.168.1.0/24".parse().unwrap(),
            "127.0.0.1/32".parse().unwrap(),
        ],
    );
    networks.insert("office".to_string(), vec!["10.1.0.0/16".parse().unwrap()]);
    Site {
        broker_addrs: vec!["192.168.1.10".parse().unwrap()],
        networks,
        shared: Vec::new(),
    }
}

pub fn job(id: &str) -> JobId {
    JobId(id.into())
}

pub const SEC: u64 = 1_000;

pub fn plan(
    p: &RulePolicy,
    queue: &[QueueEntry],
    runners: &[RunnerView],
    run: &[RunningJob],
    now: u64,
) -> lr_core::Plan {
    let served = lr_core::ServeLog::default();
    let state = lr_core::QueueState {
        queue,
        runners,
        running: run,
        served: &served,
    };
    lr_core::pick_next(p, &site(), &state, Timestamp(now))
}

pub fn started(p: &lr_core::Plan) -> Vec<(String, String)> {
    p.assignments
        .iter()
        .map(|a| (a.job.0.clone(), a.runner.clone()))
        .collect()
}

pub fn wait_of<'a>(p: &'a lr_core::Plan, id: &str) -> Option<&'a lr_core::Wait> {
    p.waiting.iter().find(|(j, _)| j.0 == id).map(|(_, w)| w)
}

pub fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}
