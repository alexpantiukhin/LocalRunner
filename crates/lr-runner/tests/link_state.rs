mod common;

use common::*;
use lr_abstractions::fakes::{JobScript, StepScript};
use lr_abstractions::Clock;
use lr_core::{JobId, Timestamp};
use lr_runner::RunningInfo;
use std::time::Duration;

const SEC: Duration = Duration::from_secs(1);

#[tokio::test]
async fn a_runner_that_never_met_the_broker_is_not_connected_since_its_start() {
    let rig = Rig::new();
    rig.net.set_reachable(BROKER, false);
    let (control, _h) = rig.start();
    rig.advance(40 * SEC).await;
    assert_eq!(control.link(), (false, Some(Timestamp(START))));
}

#[tokio::test]
async fn a_welcomed_runner_is_connected() {
    let rig = Rig::new();
    let (control, _h) = rig.start();
    let _b = Broker::accept(&rig).await;
    rig.settle().await;
    assert_eq!(control.link(), (true, None));
}

#[tokio::test]
async fn after_the_broker_goes_away_the_break_starts_at_the_loss() {
    let rig = Rig::new();
    let (control, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.settle().await;
    rig.advance(10 * SEC).await;
    rig.net.set_reachable(BROKER, false);
    let lost = rig.clock.now();
    b.t.close().await;
    rig.settle().await;
    assert_eq!(control.link(), (false, Some(lost)));
    rig.advance(90 * SEC).await;
    assert_eq!(control.link(), (false, Some(lost)));
}

#[tokio::test]
async fn the_running_job_is_reported_with_its_profile_label_and_start() {
    let rig = Rig::new();
    rig.files.mkdir(std::path::Path::new("/w/tree"));
    rig.script("job-1", JobScript::new(vec![StepScript::new(60 * SEC, 0)]));
    let (control, _h) = rig.start();
    let b = Broker::accept(&rig).await;
    rig.settle().await;
    assert_eq!(control.running(), None);
    rig.advance(5 * SEC).await;
    let started = rig.clock.now();
    let spec = lr_proto::AssignSpec {
        profile: Some("build".into()),
        client_label: Some("ci".into()),
        ..worktree_spec("/w/tree", vec![step("b", "make", 600)], 600)
    };
    b.assign("job-1", 1, spec).await;
    b.until(|m| matches!(m, lr_proto::RunnerToBroker::Started(_)))
        .await;
    rig.advance(10 * SEC).await;
    assert_eq!(
        control.running(),
        Some(RunningInfo {
            job: JobId("job-1".into()),
            profile: Some("build".into()),
            client_label: Some("ci".into()),
            since: started,
        })
    );
}
