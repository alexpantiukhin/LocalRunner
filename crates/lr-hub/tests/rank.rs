mod common;

use common::broker::{FakeBroker, Script};
use common::*;
use lr_core::{QueueEntry, Ranked, Zone};
use lr_hub::{parse_hub_policy, BrokerCandidate, BrokerRanker, BrokersPolicy, Hub, PolicyRanker};
use std::sync::{Arc, Mutex};

struct ByNameDesc;

impl BrokerRanker for ByNameDesc {
    fn zone_groups(
        &self,
        _policy: &BrokersPolicy,
        _entry: &QueueEntry,
        brokers: &[(String, Zone)],
    ) -> Vec<Vec<String>> {
        vec![brokers.iter().map(|(n, _)| n.clone()).collect()]
    }

    fn rank(
        &self,
        _policy: &BrokersPolicy,
        _entry: &QueueEntry,
        mut fitting: Vec<BrokerCandidate>,
    ) -> Vec<Ranked<BrokerCandidate>> {
        fitting.sort_by(|a, b| b.name.cmp(&a.name));
        fitting
            .into_iter()
            .map(|candidate| Ranked {
                candidate,
                reason: "name, descending".into(),
            })
            .collect()
    }
}

struct Inventing;

impl BrokerRanker for Inventing {
    fn zone_groups(
        &self,
        policy: &BrokersPolicy,
        entry: &QueueEntry,
        brokers: &[(String, Zone)],
    ) -> Vec<Vec<String>> {
        let mut groups = PolicyRanker.zone_groups(policy, entry, brokers);
        for g in &mut groups {
            g.insert(0, "ghost".into());
        }
        groups
    }

    fn rank(
        &self,
        policy: &BrokersPolicy,
        entry: &QueueEntry,
        fitting: Vec<BrokerCandidate>,
    ) -> Vec<Ranked<BrokerCandidate>> {
        let mut ranked = PolicyRanker.rank(policy, entry, fitting);
        if let Some(mut ghost) = ranked.first().cloned() {
            ghost.candidate.name = "ghost".into();
            ranked.insert(0, ghost);
        }
        ranked
    }
}

#[derive(Default)]
struct Recording {
    seen: Mutex<Vec<String>>,
}

impl BrokerRanker for Recording {
    fn zone_groups(
        &self,
        policy: &BrokersPolicy,
        entry: &QueueEntry,
        brokers: &[(String, Zone)],
    ) -> Vec<Vec<String>> {
        let mut seen = self.seen.lock().unwrap();
        seen.extend(brokers.iter().map(|(n, _)| n.clone()));
        PolicyRanker.zone_groups(policy, entry, brokers)
    }

    fn rank(
        &self,
        policy: &BrokersPolicy,
        entry: &QueueEntry,
        fitting: Vec<BrokerCandidate>,
    ) -> Vec<Ranked<BrokerCandidate>> {
        PolicyRanker.rank(policy, entry, fitting)
    }
}

async fn wait_connected(brokers: &[&FakeBroker]) {
    for b in brokers {
        until(b, "broker connected", || b.resumed()).await;
    }
    settle().await;
}

#[tokio::test]
async fn another_ranker_replaces_the_choice_without_routing_changes() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let lan_a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let lan_b = rig.broker("lan-b", Zone::Lan, Script::linux(Zone::Lan));
    let hub = Hub::new(rig.deps()).with_ranker(Arc::new(ByNameDesc));
    tokio::spawn(hub.run());
    wait_connected(&[&lan_a, &lan_b]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan_b, "order placed", || lan_b.orders().len() == 1).await;
    settle().await;
    assert!(lan_a.orders().is_empty());
}

#[tokio::test]
async fn a_ranker_never_sees_a_broker_outside_the_order_zones() {
    let mut rig = Rig::new();
    rig.join("far").await;
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    let local = rig.local_broker(Script::local_runner());
    let ranker = Arc::new(Recording::default());
    let hub = Hub::new(rig.deps()).with_ranker(ranker.clone());
    tokio::spawn(hub.run());
    wait_connected(&[&far, &local]).await;
    rig.cli().await.submit(submit("local-only", None)).await;
    until(&local, "order placed", || local.orders().len() == 1).await;
    let mut seen = ranker.seen.lock().unwrap().clone();
    seen.dedup();
    assert_eq!(seen, ["local"]);
}

#[tokio::test]
async fn a_broker_name_a_ranker_invents_is_ignored() {
    let mut rig = Rig::new();
    rig.join("lan-a").await;
    let lan_a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let hub = Hub::new(rig.deps()).with_ranker(Arc::new(Inventing));
    tokio::spawn(hub.run());
    wait_connected(&[&lan_a]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    until(&lan_a, "order placed", || lan_a.orders().len() == 1).await;
}

async fn lan_pair(policy: &str, lan_b: Script) -> (Rig, FakeBroker, FakeBroker) {
    let mut rig = Rig::new();
    rig.policy = parse_hub_policy(policy).unwrap();
    rig.join("lan-a").await;
    rig.join("lan-b").await;
    let a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let b = rig.broker("lan-b", Zone::Lan, lan_b);
    rig.start();
    wait_connected(&[&a, &b]).await;
    rig.cli()
        .await
        .submit(submit("remote", Some("linux")))
        .await;
    (rig, a, b)
}

#[tokio::test]
async fn two_rules_route_the_same_order_differently() {
    let by_label = r#"
[[brokers.rule]]
when = { submitter_label = "agent" }
order = ["lan-b"]
"#;
    let (_rig, a, b) = lan_pair(by_label, Script::linux(Zone::Lan)).await;
    until_any(&[&a, &b], "order placed", || {
        a.orders().len() + b.orders().len() == 1
    })
    .await;
    assert_eq!((a.orders().len(), b.orders().len()), (0, 1));

    let by_project = format!(
        r#"
[[brokers.rule]]
when = {{ project = "acme/app" }}
order = ["lan-a"]
{by_label}"#
    );
    let (_rig, a, b) = lan_pair(&by_project, Script::linux(Zone::Lan)).await;
    until_any(&[&a, &b], "order placed", || {
        a.orders().len() + b.orders().len() == 1
    })
    .await;
    assert_eq!((a.orders().len(), b.orders().len()), (1, 0));
}

#[tokio::test]
async fn the_stages_of_a_rule_replace_the_default_ones() {
    let policy = r#"
[[brokers.rule]]
when = { profile = "remote" }
stage = [{ by = "resources", prefer = "largest", measure = "runners" }]
"#;
    let mut two = Script::linux(Zone::Lan);
    let mut second = two.runners[0].clone();
    second.name = "r2".into();
    two.runners.push(second);
    let (_rig, a, b) = lan_pair(policy, two).await;
    until_any(&[&a, &b], "order placed", || {
        a.orders().len() + b.orders().len() == 1
    })
    .await;
    assert_eq!((a.orders().len(), b.orders().len()), (0, 1));
}

#[tokio::test]
async fn without_a_zone_stage_the_broker_order_beats_the_zone() {
    let mut rig = Rig::new();
    rig.policy =
        parse_hub_policy("[brokers]\norder = [\"far\", \"lan-a\"]\nstage = []").unwrap();
    rig.join("lan-a").await;
    rig.join("far").await;
    let lan_a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    wait_connected(&[&lan_a, &far, &local]).await;
    let all = [&lan_a, &far, &local];
    let placed = || all.map(|b| b.orders().len());
    let cli = rig.cli().await;
    cli.submit(submit("remote", Some("linux"))).await;
    until_any(&all, "order placed", || placed().iter().sum::<usize>() == 1).await;
    assert_eq!(placed(), [0, 1, 0]);
    cli.submit(submit("local-only", None)).await;
    until_any(&all, "order placed", || placed().iter().sum::<usize>() == 2).await;
    assert_eq!(placed(), [0, 1, 1]);
}

#[tokio::test]
async fn a_zone_rule_sends_one_profile_remote_first() {
    let mut rig = Rig::new();
    rig.policy = parse_hub_policy(
        r#"
[[brokers.rule]]
when = { profile = "remote" }
stage = [{ by = "zone", order = ["remote", "lan", "local"] }]
"#,
    )
    .unwrap();
    rig.join("lan-a").await;
    rig.join("far").await;
    let lan_a = rig.broker("lan-a", Zone::Lan, Script::linux(Zone::Lan));
    let far = rig.broker("far", Zone::Remote, Script::linux(Zone::Remote));
    rig.start();
    wait_connected(&[&lan_a, &far]).await;
    let all = [&lan_a, &far];
    let placed = || all.map(|b| b.orders().len());
    let cli = rig.cli().await;
    cli.submit(submit("remote", Some("linux"))).await;
    until_any(&all, "order placed", || placed().iter().sum::<usize>() == 1).await;
    assert_eq!(placed(), [0, 1]);
    cli.submit(submit("zoned", None)).await;
    until_any(&all, "order placed", || placed().iter().sum::<usize>() == 2).await;
    assert_eq!(placed(), [1, 1]);
}
