#![allow(dead_code)]

use super::*;

pub fn cli_requests() -> Vec<CliRequest> {
    vec![
        CliRequest::Submit(SubmitRequest {
            identity: identity(),
            profile: Some("build".into()),
            platform: Some("linux".into()),
            timeout_s: Some(60),
            mem_mb: None,
            cpu: None,
            args: Vec::new(),
            zones: None,
            detach: true,
            wait: false,
            intake_wait_s: None,
            dry_run: false,
            repo_only: false,
        }),
        CliRequest::Done { job: job(1) },
        CliRequest::Wait { job: job(1) },
        CliRequest::Cancel(CancelRequest {
            actor: identity(),
            target: CancelTarget::Job(job(1)),
            force: true,
            reason: Some("r".into()),
        }),
        CliRequest::Cancel(CancelRequest {
            actor: identity(),
            target: CancelTarget::Mine,
            force: false,
            reason: None,
        }),
        CliRequest::Read(CliRead {
            broker: Some("local".into()),
            request: ReadRequest::Runners,
        }),
        CliRequest::SeeProject {
            project: "o/r".into(),
            root: "/r".into(),
        },
        CliRequest::Projects,
        CliRequest::ForgetProject {
            project: "o/r".into(),
        },
        CliRequest::Brokers,
        CliRequest::Jobs {
            label: "agent".into(),
            active: true,
        },
        CliRequest::Orders,
        CliRequest::Shutdown { source: None },
        CliRequest::LoggingReload,
        CliRequest::PolicyReload,
        CliRequest::Events,
    ]
}

pub fn cli_replies() -> Vec<CliReply> {
    vec![
        CliReply::Submitted {
            job: job(1),
            warnings: vec!["warning: uncommitted changes are ignored".into()],
        },
        CliReply::Rejected {
            code: ReasonCode::Rejected(RejectReason::NoLocalBroker),
            detail: "no local broker".into(),
        },
        CliReply::DryRun {
            spec: Box::new(order_spec()),
            verdict: DryRunVerdict::Refused {
                code: ReasonCode::Rejected(RejectReason::NoMatchingRunner),
                detail: "no matching runner".into(),
            },
            runners: vec![DryRunRunner {
                broker: "local".into(),
                runner: Some("r1".into()),
                variant: None,
                fits: false,
                note: "memory".into(),
            }],
            warnings: vec!["warning: x".into()],
        },
        CliReply::Output {
            job: job(1),
            text: "t".into(),
        },
        CliReply::Exit {
            job: job(1),
            state: JobState::Passed,
            exit_code: Some(0),
            reason: None,
            cpu_held: None,
        },
        CliReply::Cancelled {
            jobs: vec![job(1), job(2)],
        },
        CliReply::Read {
            broker: "local".into(),
            reply: ReadReply::Runners {
                runners: vec![],
                pools: vec![],
            },
        },
        CliReply::Brokers {
            brokers: vec![BrokerStatus {
                name: "local".into(),
                zone: Some(Zone::Local),
                available: true,
                outbox: 2,
                since: Some(lr_core::Timestamp(5)),
                version: None,
            }],
        },
        CliReply::Jobs { jobs: vec![] },
        CliReply::Orders {
            orders: vec![HubOrder {
                broker: None,
                outbox: true,
                summary: summary(),
                log: Some("/w/temp/runner/j1.log".into()),
            }],
            truncated: true,
        },
        CliReply::LogChunk {
            broker: "local".into(),
            text: "line\n".into(),
            end: false,
        },
        CliReply::Stopping,
        CliReply::Reloaded,
        CliReply::Watching,
        CliReply::Seen,
        CliReply::Forgotten,
        CliReply::Projects {
            projects: vec![lr_core::SeenProject {
                project: "o/r".into(),
                root: "/r".into(),
                seen_at: lr_core::Timestamp(5),
            }],
        },
        CliReply::Event(DashboardEvent {
            broker: "local".into(),
            event: QueueEvent::JobStarted {
                job: lr_core::JobId("j-1".into()),
                runner: "r1".into(),
            },
        }),
        CliReply::Error(protocol_error()),
    ]
}

pub fn admin_requests() -> Vec<AdminRequest> {
    vec![
        AdminRequest::PolicyReload,
        AdminRequest::PolicyCheck,
        AdminRequest::LoggingReload,
        AdminRequest::BrokerAdd {
            name: Some("ci".into()),
            label: Some("agent".into()),
            runners: Some(3),
            address: None,
        },
        AdminRequest::RunnerRemove { name: "r-1".into() },
        AdminRequest::ClientRemove { name: "ci".into() },
        AdminRequest::RunnerList,
        AdminRequest::ClientList,
        AdminRequest::Shutdown { source: None },
    ]
}

pub fn admin_replies() -> Vec<AdminReply> {
    vec![
        AdminReply::Ok {
            warnings: vec!["rule 2 shadowed".into()],
        },
        AdminReply::Policy {
            path: "/var/lib/al-localrunner/policy.toml".into(),
            warnings: vec!["rule 2 shadowed".into()],
            rules: vec!["rule 1: when everyone".into()],
        },
        AdminReply::JoinCode {
            address: "host:7000".into(),
            code: "tok".into(),
            fingerprint: "ab:cd".into(),
            expires_at: Timestamp(5),
        },
        AdminReply::Names {
            names: vec!["a".into()],
            labels: vec!["dev".into()],
            secrets: vec![vec!["token".into()]],
        },
        AdminReply::Failed {
            message: "denied".into(),
        },
    ]
}

pub fn controls() -> Vec<RunnerControl> {
    vec![
        RunnerControl::Down {
            mode: DownMode::Drain,
            reason: None,
            source: None,
        },
        RunnerControl::Down {
            mode: DownMode::Drain,
            reason: Some(lr_proto::DrainReason::Upgrade),
            source: None,
        },
        RunnerControl::Down {
            mode: DownMode::Cancel,
            reason: None,
            source: None,
        },
        RunnerControl::LoggingReload,
        RunnerControl::Reload,
        RunnerControl::DropOutbox { job: "j1".into() },
        RunnerControl::CleanCache {
            older_than_days: Some(7),
            dry_run: true,
        },
        RunnerControl::CleanCache {
            older_than_days: None,
            dry_run: false,
        },
        RunnerControl::Environment,
        RunnerControl::Status,
    ]
}

pub fn control_replies() -> Vec<ControlReply> {
    vec![
        ControlReply::Ok,
        ControlReply::Failed {
            message: "x".into(),
        },
        ControlReply::Reloaded {
            restart_required: vec!["allow_elevated".into()],
        },
        ControlReply::Dropped { closed: 3 },
        ControlReply::Variables {
            names: vec!["PATH".into()],
        },
        ControlReply::Cleaned {
            entries: 2,
            bytes: 1024,
        },
        ControlReply::Link {
            connected: false,
            since: Some(lr_core::Timestamp(7)),
            config_hash: None,
            running_job: None,
            running_profile: None,
            running_client_label: None,
            running_since: None,
            version: None,
            secrets: Default::default(),
        },
        ControlReply::Link {
            connected: true,
            since: None,
            config_hash: Some("ab".repeat(32)),
            running_job: Some("j1".into()),
            running_profile: None,
            running_client_label: None,
            running_since: None,
            version: Some("0.35.0".into()),
            secrets: [(
                "t".to_string(),
                lr_proto::WireSecret {
                    source: "env".into(),
                    set: false,
                    checked_at: Some(1),
                },
            )]
            .into(),
        },
    ]
}
