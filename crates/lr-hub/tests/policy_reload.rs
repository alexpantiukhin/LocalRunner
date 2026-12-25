mod common;

use common::broker::Script;
use common::*;
use lr_core::{Measure, Prefer, ResourceStage, RunnerStage, Zone};
use lr_hub::{parse_hub_policy, Hub, ReloadPolicy};
use lr_proto::{CliReply, CliRequest, HubToBroker, ProtocolErrorCode};
use std::sync::{Arc, Mutex};

fn reloader(file: &Arc<Mutex<String>>) -> ReloadPolicy {
    let file = file.clone();
    Arc::new(move || {
        let text = file.lock().unwrap().clone();
        parse_hub_policy(&text).map_err(|e| e.to_string())
    })
}

#[tokio::test]
async fn a_changed_brokers_order_applies_to_the_next_order() {
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
    for name in ["lan-a", "lan-b"] {
        rig.join(name).await;
    }
    let a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    let file = Arc::new(Mutex::new(
        "[brokers]\norder = [\"lan-b\", \"lan-a\"]\n".to_string(),
    ));
    let hub = Hub::new(rig.deps()).with_policy_reload(reloader(&file));
    tokio::spawn(hub.run());
    for x in [&a, &b] {
        until(x, "broker connected", || x.resumed()).await;
    }
    settle().await;
    let cli = rig.cli().await;
    cli.submit(submit("remote", Some("linux"))).await;
    until(&a, "first order placed", || a.orders().len() == 1).await;
    cli.send(CliRequest::PolicyReload).await;
    assert_eq!(cli.reply().await, CliReply::Reloaded);
    cli.submit(submit("remote", Some("linux"))).await;
    until(&b, "second order placed", || b.orders().len() == 1).await;
    assert_eq!(a.orders().len(), 1, "the order before the reload stays");
}

#[tokio::test]
async fn an_invalid_hub_policy_keeps_the_old_one() {
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
    for name in ["lan-a", "lan-b"] {
        rig.join(name).await;
    }
    let a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    let file = Arc::new(Mutex::new("[brokers]\nstrategy = \"nope\"\n".to_string()));
    let hub = Hub::new(rig.deps()).with_policy_reload(reloader(&file));
    tokio::spawn(hub.run());
    for x in [&a, &b] {
        until(x, "broker connected", || x.resumed()).await;
    }
    settle().await;
    let cli = rig.cli().await;
    cli.send(CliRequest::PolicyReload).await;
    match cli.reply().await {
        CliReply::Error(e) => {
            assert_eq!(e.code, ProtocolErrorCode::Malformed);
            assert!(e.message.contains("strategy"), "{}", e.message);
        }
        other => panic!("{other:?}"),
    }
    cli.submit(submit("remote", Some("linux"))).await;
    until(&a, "order placed", || a.orders().len() == 1).await;
    assert!(b.orders().is_empty(), "the old order [lan-a, lan-b] stays");
}

#[tokio::test]
async fn a_hub_without_a_reloader_refuses_reload() {
    let mut rig = Rig::new();
    tokio::spawn(Hub::new(rig.deps()).run());
    settle().await;
    let cli = rig.cli().await;
    cli.send(CliRequest::PolicyReload).await;
    assert!(matches!(
        cli.reply().await,
        CliReply::Error(e) if e.code == ProtocolErrorCode::Unavailable
    ));
}

#[tokio::test]
async fn a_broker_joined_while_the_hub_runs_is_connected_by_the_reload() {
    let mut rig = Rig::new();
    rig.policy.brokers.order = vec!["lan-a".into(), "lan-b".into()];
    rig.join("lan-a").await;
    let a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    let file = Arc::new(Mutex::new(
        "[brokers]\norder = [\"lan-a\", \"lan-b\"]\n".to_string(),
    ));
    tokio::spawn(
        Hub::new(rig.deps())
            .with_policy_reload(reloader(&file))
            .run(),
    );
    until(&a, "first broker connected", || a.resumed()).await;
    settle().await;
    assert!(!b.resumed(), "the hub does not know the second broker yet");
    rig.join("lan-b").await;
    let cli = rig.cli().await;
    cli.send(CliRequest::PolicyReload).await;
    assert_eq!(cli.reply().await, CliReply::Reloaded);
    until(&b, "the joined broker connected without a restart", || {
        b.resumed()
    })
    .await;
}

#[tokio::test]
async fn an_order_that_waited_over_a_reload_is_sent_with_the_new_stages() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    let a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    a.set(|s| s.answer_queries = false);
    let old = r#"[{ by = "resources", prefer = "largest", measure = "cpu" }]"#;
    let new = r#"[{ by = "resources", prefer = "smallest", measure = "memory" }]"#;
    rig.policy = staged(old);
    let file = Arc::new(Mutex::new(format!("[brokers]\nstage = {old}\n")));
    let hub = Hub::new(rig.deps()).with_policy_reload(reloader(&file));
    tokio::spawn(hub.run());
    until(&a, "broker connected", || a.resumed()).await;
    settle().await;
    let cli = rig.cli().await;
    cli.submit(submit("remote", Some("linux"))).await;
    until(&a, "asked", || a.queries() == 1).await;
    let stage = |prefer, measure| {
        vec![RunnerStage::Resources(ResourceStage {
            prefer,
            measure,
            step: None,
        })]
    };
    let probed: Vec<_> = a
        .received()
        .into_iter()
        .filter_map(|m| match m {
            HubToBroker::CapabilitiesQuery(q) => Some(q.probe?.runner_stages),
            _ => None,
        })
        .collect();
    assert_eq!(probed, [stage(Prefer::Largest, Measure::Cpu)]);
    *file.lock().unwrap() = format!("[brokers]\nstage = {new}\n");
    cli.send(CliRequest::PolicyReload).await;
    assert_eq!(cli.reply().await, CliReply::Reloaded);
    a.set(|s| s.answer_queries = true);
    rig.leap(30).await;
    until(&a, "order placed", || a.orders().len() == 1).await;
    assert_eq!(
        a.orders()[0].spec.runner_stages,
        stage(Prefer::Smallest, Measure::Memory)
    );
}
