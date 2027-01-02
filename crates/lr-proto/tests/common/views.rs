#![allow(dead_code)]

use super::*;

pub fn read_requests() -> Vec<ReadRequest> {
    vec![
        ReadRequest::Status(StatusFilter {
            project: Some("p".into()),
            source: Some(WireSource::Github),
            label: Some("l".into()),
            limit: Some(10),
            cursor: Some("c1".into()),
            recent: Some(RecentFilter {
                count: Some(10),
                since: Some(Timestamp(7)),
            }),
        }),
        ReadRequest::History(HistoryFilter {
            client: Some("k".into()),
            project: None,
            source: Some(WireSource::Session),
            label: None,
            profile: Some("build".into()),
            state: Some(JobState::Failed),
            platform: None,
            runner: Some("r-1".into()),
            since: Some(Timestamp(5)),
            ran_since: Some(Timestamp(6)),
            ran_until: Some(Timestamp(7)),
            active_only: true,
            limit: Some(20),
            cursor: Some("c2".into()),
            offset: Some(40),
            mine: true,
            kind: Some(RunKind::Slot),
            moved: Some(false),
            search: Some(Box::new(HistorySelect {
                broker: "office".into(),
                text: Some("nightly".into()),
                project: Some("app".into()),
                source: Some("session".into()),
                label: Some("agent".into()),
                runner: Some("office:".into()),
                zone: Some("lan".into()),
                result: Some("passed".into()),
                since: Some(Timestamp(8)),
            })),
            jobs: Some(vec![job(1)]),
        }),
        ReadRequest::HistoryShow {
            job: job(1),
            client: Some("local:bob".into()),
        },
        ReadRequest::Explain {
            job: job(1),
            client: None,
        },
        ReadRequest::Log {
            job: job(1),
            step: Some("build".into()),
            tail: Some(50),
            follow: true,
            client: None,
            small_frames: true,
        },
        ReadRequest::Stats(StatsFilter {
            client: None,
            project: Some("p".into()),
            profile: None,
            since: None,
        }),
        ReadRequest::Load(LoadFilter {
            client: Some("c".into()),
            runner: Some("r".into()),
            since: Some(lr_core::Timestamp(3)),
        }),
        ReadRequest::Runners,
        ReadRequest::Measurement {
            queue: true,
            unit: true,
            cancel: false,
        },
        ReadRequest::Subscribe {
            topics: vec![Topic::Queue, Topic::Runners],
        },
        ReadRequest::Unsubscribe { sub: 4 },
        ReadRequest::Unfollow { req: 9 },
        ReadRequest::Fits {
            needs: lr_proto::JobNeeds {
                requirements: requirements(),
                args: [("ref".to_string(), "main".to_string())].into(),
                bound_args: Vec::new(),
                zones_default: false,
                ran_with: None,
            },
        },
    ]
}

pub fn read_replies() -> Vec<ReadReply> {
    vec![
        ReadReply::Status(Box::new(StatusView {
            slots: Vec::new(),
            waiting_slots: Vec::new(),
            running: vec![RunningView {
                summary: summary(),
                steps: vec![step_view()],
                last_lines: vec!["line".into()],
                last_output_ago_ms: None,
                requested: None,
                needs: None,
            }],
            queue: vec![QueueItem {
                summary: summary(),
                position: 1,
                wait_reason: Some("runner busy".into()),
                wait_code: None,
                priority: None,
                requested: None,
                detail: None,
                needs: None,
            }],
            recent: vec![JobSummary {
                zone: None,
                priority: None,
                rule: None,
                state: JobState::Cancelled,
                cancelled_by: Some("upgrade".into()),
                ..summary()
            }],
            pool: PoolLoad {
                used_mem_mb: 1,
                total_mem_mb: 2,
                used_cpu: 3,
                total_cpu: 4,
            },
            next: Some("q2".into()),
            queue_total: None,
        })),
        ReadReply::History {
            jobs: vec![summary()],
            next: None,
            total: None,
            moved: None,
            selected: false,
        },
        ReadReply::Job(Box::new(JobDetail {
            runner_os: None,
            summary: summary(),
            note: Some("n".into()),
            cwd: Some("/w".into()),
            os_user: Some("alex".into()),
            source: Some(WireSource::Github),
            github_run_url: Some("https://example/run/1".into()),
            steps: vec![step_view()],
            secrets: vec!["registry_auth".into()],
            cancelled_by: Some("dashboard:alex".into()),
            wait_reason: None,
            cancel_text: None,
            needs: None,
        })),
        ReadReply::Explain {
            job: job(1),
            text: "waits for rule 2".into(),
            detail: Some(Box::new(lr_proto::WaitDetail {
                blocking: vec![lr_proto::BlockingJob {
                    slot: None,
                    job: job(2),
                    label: Some("claude:x".into()),
                    profile: Some("rust-unit".into()),
                    running: true,
                    elapsed_s: 180,
                    timeout_s: 1800,
                }],
                unnamed: 1,
                bound_s: 3000,
                typical_s: None,
            })),
            fits: Some(vec![lr_proto::RunnerFit {
                runner: "r1".into(),
                fits: false,
                reasons: vec!["adb not found".into()],
                state: RunnerLiveness::Offline,
                unmanaged: false,
                speed_milli: None,
                timeout_s: None,
                cpu: None,
            }]),
            wait: Some(Box::new(lr_proto::WaitParts {
                reason: "the runner is busy".into(),
                labels: vec!["work".into()],
                ..Default::default()
            })),
        },
        ReadReply::Fits {
            fits: vec![lr_proto::RunnerFit {
                runner: "r2".into(),
                fits: true,
                reasons: Vec::new(),
                state: RunnerLiveness::Online,
                unmanaged: false,
                speed_milli: None,
                timeout_s: None,
                cpu: None,
            }],
        },
        ReadReply::Stats(stats()),
        ReadReply::Load(Box::new(LoadView {
            own_only: None,
            others: None,
            now: lr_core::Timestamp(9),
            since: lr_core::Timestamp(1),
            truncated: true,
            all: RunLoad::default(),
            runners: vec![RunnerLoad {
                runner: "r".into(),
                mem_mb: 8192,
                cpu: 4,
                load: RunLoad::default(),
                fits: Some(lr_proto::FitCount {
                    only_here: 1,
                    any: 2,
                }),
            }],
            clients: vec![ClientLoad {
                client: "c".into(),
                label: "l".into(),
                load: RunLoad::default(),
            }],
            rejected: None,
            pool: None,
        })),
        ReadReply::Runners {
            runners: vec![runner_info()],
            pools: vec![],
        },
        ReadReply::Measurement(MeasurementState {
            pending: true,
            waiting: vec!["r-1".into()],
            unit_waiting: true,
            cancelled: false,
            skipped: vec![SkippedRunner {
                name: "r-2".into(),
                older: true,
            }],
        }),
        ReadReply::Subscribed { sub: 4 },
        ReadReply::Unsubscribed { sub: 4 },
        ReadReply::NotFound {
            what: "job-9".into(),
        },
        ReadReply::Denied {
            reason: "not the owner".into(),
        },
        ReadReply::Failed {
            message: "boom".into(),
        },
    ]
}

pub fn events() -> Vec<QueueEvent> {
    vec![
        QueueEvent::JobQueued {
            job: Box::new(summary()),
        },
        QueueEvent::JobStarted {
            job: job(1),
            runner: "r-1".into(),
        },
        QueueEvent::StepChanged {
            job: job(1),
            step: step_view(),
        },
        QueueEvent::JobFinished {
            job: job(1),
            state: JobState::Lost,
            reason: Some(ReasonCode::RunnerLost),
        },
        QueueEvent::RunnerOnline { name: "r-1".into() },
        QueueEvent::RunnerOffline { name: "r-1".into() },
        QueueEvent::RunnerChanged { name: "r-1".into() },
        QueueEvent::ServiceChanged {
            runner: "r-1".into(),
            service: service_report(),
        },
    ]
}
