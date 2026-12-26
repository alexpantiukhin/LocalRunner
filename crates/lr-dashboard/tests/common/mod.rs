#![allow(dead_code)]

pub mod http;
pub mod node;

use lr_abstractions::fakes::FakeDataSource;
use lr_core::{JobId, JobState, StepState, Timestamp, Zone};
use lr_proto::{
    BrokerStatus, DashboardEvent, DashboardJob, DashboardList, DashboardSnapshot, JobDetail,
    JobSummary, RunnerFit, StepView, WireSource,
};

pub const XSS: &str = "<script>alert(1)</script>\"'&";

pub type Source = FakeDataSource<DashboardSnapshot, DashboardEvent, RunnerFit>;

fn job(
    id: &str,
    list: DashboardList,
    state: JobState,
    project: &str,
    source: WireSource,
    label: &str,
) -> DashboardJob {
    DashboardJob {
        slot: None,
        waiting_slot: None,
        broker: Some("home".into()),
        list,
        position: (list == DashboardList::Queued).then_some(1),
        detail: JobDetail {
            runner_os: None,
            summary: JobSummary {
                zone: None,
                priority: None,
                rule: None,
                job: JobId(id.into()),
                client_label: "alex@laptop".into(),
                state,
                platform: Some("windows".into()),
                runner: (state == JobState::Running).then(|| "box-1".into()),
                queued_at: Timestamp(1_700_000_000_000),
                started_at: None,
                finished_at: None,
                exit_code: None,
                reason: None,
                project: Some(project.into()),
                label: Some(label.into()),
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
            },
            note: Some(XSS.into()),
            cwd: Some("D:/work/alpha".into()),
            os_user: Some("alex".into()),
            source: Some(source),
            github_run_url: None,
            steps: vec![StepView {
                ord: 0,
                name: "build".into(),
                state: StepState::Queued,
                exit_code: None,
                started_at: None,
                finished_at: None,
                timeout_s: 600,
            }],
            secrets: vec![],
            cancelled_by: None,
            wait_reason: (state == JobState::Queued).then(|| "runner busy".into()),
            cancel_text: None,
            needs: None,
        },
        last_lines: if state == JobState::Running {
            vec!["tail secret line".to_string()]
        } else {
            Vec::new()
        },
        stale: false,
        wait_code: None,
        priority: None,
        requested: None,
        needs: Vec::new(),
        ending: None,
        moved_from: Vec::new(),
    }
}

/// A snapshot with a running job, a queued job and a queued job whose project and label are
/// hostile markup.
pub fn snapshot() -> DashboardSnapshot {
    DashboardSnapshot {
        taken_at: Timestamp(1_700_000_100_000),
        brokers: vec![BrokerStatus {
            name: "home".into(),
            zone: Some(Zone::Lan),
            available: true,
            outbox: 0,
            since: None,
            version: None,
        }],
        jobs: vec![
            job(
                "j-run",
                DashboardList::Running,
                JobState::Running,
                "beta",
                WireSource::Session,
                "cli",
            ),
            job(
                "j-queued",
                DashboardList::Queued,
                JobState::Queued,
                "alpha",
                WireSource::Github,
                "agent-1",
            ),
            job(
                "j-xss",
                DashboardList::Queued,
                JobState::Queued,
                XSS,
                WireSource::Session,
                XSS,
            ),
        ],
        runners: vec![],
        history_silent: Vec::new(),
        queue_silent: Vec::new(),
        runner_cards: vec![],
        history_page: None,
        queue_count: None,
    }
}

pub fn source() -> std::sync::Arc<Source> {
    std::sync::Arc::new(FakeDataSource::new(snapshot()))
}
