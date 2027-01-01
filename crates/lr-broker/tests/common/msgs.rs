use super::harness::START;
use lr_abstractions::{Peer, PeerAccess};
use lr_core::{Endpoint, Identity, JobId, Requirements, Source, StepSpec, Timestamp};
use lr_proto::*;
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::PathBuf;

pub fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

pub fn local_peer(os_user: &str) -> Peer {
    Peer {
        endpoint: Endpoint::Ipc {
            os_user: os_user.into(),
        },
        key: None,
        access: PeerAccess::Local,
    }
}

pub fn member_peer(key: &str, addr: &str) -> Peer {
    Peer {
        endpoint: Endpoint::Addr(ip(addr)),
        key: Some(key.into()),
        access: PeerAccess::Member,
    }
}

pub fn hello(name: &str, caps: Option<WireCapabilities>) -> HubToBroker {
    HubToBroker::Hello(Hello {
        version: PROTOCOL_VERSION,
        name: name.into(),
        capabilities: caps,
        slot_only: false,
    })
}

pub fn slot_hello(name: &str) -> HubToBroker {
    HubToBroker::Hello(Hello {
        version: PROTOCOL_VERSION,
        name: name.into(),
        capabilities: None,
        slot_only: true,
    })
}

pub fn caps(platforms: &[&str], mem_mb: u64, cpu: u32) -> WireCapabilities {
    WireCapabilities {
        core_score: None,
        bench: None,
        environment: None,
        os: None,
        secrets: Default::default(),
        job_env: Default::default(),
        platforms: platforms.iter().map(|s| s.to_string()).collect(),
        mem_mb,
        cpu,
        disk_mb: 100_000,
        programs: BTreeSet::new(),
        tags: BTreeSet::new(),
        max_job_timeout_s: None,
        services: BTreeMap::new(),
        machine: None,
        accept_min_mem_mb: None,
        accept_min_free_disk_mb: None,
        cache_max_mb: None,
        cache_used_mb: None,
        cache_free_mb: None,
        service_mem_mb: Default::default(),
        commands: Default::default(),
        enforcement: None,
        version: None,
        enforce_limit: false,
        programs_missing: Default::default(),
        program_versions: Default::default(),
    }
}

pub fn linux() -> WireCapabilities {
    caps(&["linux"], 16384, 8)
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
        commands: Default::default(),
        variant_gate: Default::default(),
        variant_programs: Vec::new(),
        exclusive_dir: None,
        env: Default::default(),
        hub_values: Vec::new(),
        scaling: None,
    }
}

pub fn local_only_req() -> Requirements {
    let mut r = req(512, 1, 60);
    r.platform = None;
    r.zones = Some(BTreeSet::from([lr_core::Zone::Local]));
    r
}

pub fn identity(label: &str) -> Identity {
    Identity {
        label: label.into(),
        note: Some("why".into()),
        os_user: "alex".into(),
        host: "laptop".into(),
        sender_pid: 7,
        sender_start: Some(1),
        cwd: PathBuf::from("/work/repo"),
        worktree_root: None,
        repo_root: None,
        project: "owner/repo".into(),
        source: Source::Session,
    }
}

pub fn order_at(job: &str, requirements: Requirements, enqueued_ms: u64) -> HubToBroker {
    HubToBroker::Order(Order {
        job: JobId(job.into()),
        seq: 1,
        spec: Box::new(OrderSpec {
            profile: "unit".into(),
            requirements,
            steps: vec![StepSpec {
                name: "build".into(),
                command: "make".into(),
                timeout_s: 60,
                mem_mb: None,
                cpu: None,
                tags: None,
                secrets: Vec::new(),
                continue_on_failure: false,
                requires_env: Vec::new(),
            }],
            enqueued_at: Timestamp(enqueued_ms),
            identity: identity("agent-1"),
            code: WireCode::WorkTree {
                cwd: "/work/app".into(),
            },
            wanted_priority: None,
            overrides: ResourceOverride::default(),
            args: Vec::new(),
            bound_args: Vec::new(),
            labels: Vec::new(),
            zones_default: false,
            disk_retry: None,
            runner_stages: Vec::new(),
            zone_steps: Default::default(),
            variants: Default::default(),
        }),
    })
}

pub fn order(job: &str, requirements: Requirements) -> HubToBroker {
    order_at(job, requirements, START)
}

pub fn order_labelled(job: &str, requirements: Requirements, labels: &[&str]) -> HubToBroker {
    let mut msg = order(job, requirements);
    if let HubToBroker::Order(o) = &mut msg {
        o.spec.labels = labels.iter().map(|l| l.to_string()).collect();
    }
    msg
}

pub fn cancel(job: &str, seq: u64) -> HubToBroker {
    HubToBroker::Cancel(HubCancel {
        job: JobId(job.into()),
        seq,
        by: Box::new(identity("agent-1")),
        force: false,
        code: ReasonCode::CancelledByUser,
        reason: Some("stop".into()),
        client: None,
    })
}

pub fn started(job: &str, seq: u64) -> RunnerToBroker {
    RunnerToBroker::Started(Started {
        job: JobId(job.into()),
        seq,
    })
}

pub fn result(job: &str, seq: u64, state: lr_core::JobState, exit: i32) -> RunnerToBroker {
    RunnerToBroker::JobResult(JobResult {
        job: JobId(job.into()),
        seq,
        state,
        exit_code: Some(exit),
        reason: None,
        detail: None,
        peak_disk_mb: None,
        cpu_held: None,
        peak_mem_mb: None,
        finished_at: None,
    })
}

pub fn chunk(job: &str, seq: u64, text: &str) -> RunnerToBroker {
    RunnerToBroker::Chunk(Chunk {
        job: JobId(job.into()),
        seq,
        step: Some(0),
        text: text.into(),
    })
}
