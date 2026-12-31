mod common;

use common::broker::Script;
use common::*;
use lr_core::Zone;
use lr_proto::{CliReply, CliRequest, DryRunVerdict, ReasonCode, RejectReason};

fn dry(profile: &str) -> lr_proto::SubmitRequest {
    let mut req = submit(profile, None);
    req.dry_run = true;
    req
}

async fn wait_connected(brokers: &[&common::broker::FakeBroker]) {
    for b in brokers {
        until(b, "broker connected", || b.resumed()).await;
    }
    settle().await;
}

#[tokio::test]
async fn a_dry_run_answers_with_the_verdict_and_places_nothing() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    cli.send(CliRequest::Submit(dry("unit"))).await;
    match cli.reply().await {
        CliReply::DryRun {
            spec,
            verdict,
            runners,
            ..
        } => {
            assert_eq!(spec.profile, "unit");
            assert!(
                matches!(verdict, DryRunVerdict::Accepted { ref broker } if broker == "local"),
                "{verdict:?}"
            );
            assert!(runners.iter().any(|r| r.fits), "{runners:?}");
        }
        other => panic!("{other:?}"),
    }
    assert!(local.orders().is_empty(), "no order reaches the broker");
}

#[tokio::test]
async fn a_dry_run_names_the_refusal_the_broker_would_give() {
    let mut rig = Rig::new();
    let code = ReasonCode::Rejected(RejectReason::NoMatchingRunner);
    let local = rig.local_broker(
        Script::local_runner().refuses_the_probe(code.clone(), "the policy forbids it"),
    );
    rig.start();
    let cli = rig.cli().await;
    cli.send(CliRequest::Submit(dry("unit"))).await;
    match cli.reply().await {
        CliReply::DryRun {
            verdict, runners, ..
        } => {
            match verdict {
                DryRunVerdict::Refused { code: got, detail } => {
                    assert_eq!(got, code);
                    assert!(detail.contains("the policy forbids it"), "{detail}");
                }
                other => panic!("{other:?}"),
            }
            assert!(
                runners
                    .iter()
                    .any(|r| !r.fits && r.note.contains("would refuse")),
                "{runners:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(local.orders().is_empty());
}

#[tokio::test]
async fn a_dry_run_with_a_silent_broker_and_no_fit_elsewhere_waits() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let mut silent = Script::linux(Zone::Lan);
    silent.answer_queries = false;
    let a = rig.broker("lan-a", Zone::Lan, silent);
    let mut small = Script::linux(Zone::Lan);
    small.runners[0].caps.mem_mb = 1024;
    let b = rig.broker("lan-b", Zone::Lan, small);
    rig.start();
    wait_connected(&[&a, &b]).await;
    let cli = rig.cli().await;
    let mut req = dry("remote");
    req.platform = Some("linux".into());
    cli.send(CliRequest::Submit(req)).await;
    rig.step(30).await;
    match cli.reply().await {
        CliReply::DryRun {
            verdict, runners, ..
        } => {
            match verdict {
                DryRunVerdict::Waits { reason } => {
                    assert!(reason.contains("lan-a"), "{reason}");
                    assert!(reason.contains("no broker that answered"), "{reason}");
                    assert!(reason.contains("refuses it after"), "{reason}");
                    assert!(reason.contains("if the others stay silent"), "{reason}");
                }
                other => panic!("{other:?}"),
            }
            assert!(
                runners
                    .iter()
                    .any(|r| r.broker == "lan-b" && r.runner.is_some() && !r.fits),
                "{runners:?}"
            );
            assert!(
                runners
                    .iter()
                    .any(|r| r.broker == "lan-a" && r.runner.is_none() && r.note == "no answer"),
                "{runners:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(b.orders().is_empty());
}

#[tokio::test]
async fn a_dry_run_names_the_steps_each_fitting_runner_would_run() {
    let mut rig = Rig::new();
    let _local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    cli.send(CliRequest::Submit(dry("unit"))).await;
    match cli.reply().await {
        CliReply::DryRun { runners, .. } => {
            let fitting: Vec<_> = runners.iter().filter(|r| r.fits).collect();
            assert!(!fitting.is_empty(), "{runners:?}");
            assert!(
                fitting
                    .iter()
                    .all(|r| r.variant.as_deref() == Some("common")),
                "{runners:?}"
            );
        }
        other => panic!("{other:?}"),
    }
}
