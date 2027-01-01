mod common;

use common::harness::*;
use lr_abstractions::MachineKind;
use lr_core::{JobState, StepSpec, Zone};
use lr_proto::*;
use std::collections::{BTreeMap, BTreeSet};

const NETWORK: &str = "[networks]\nhome = [\"10.0.0.0/24\"]\n";
const POLICY: &str =
    "[networks]\nhome = [\"10.0.0.0/24\"]\n\n[[shared]]\nmembers = [\"dev\", \"docker-1\"]\n";

fn step(command: &str) -> StepSpec {
    StepSpec {
        name: "run".into(),
        command: command.into(),
        timeout_s: 60,
        mem_mb: None,
        cpu: None,
        tags: None,
        secrets: Vec::new(),
        continue_on_failure: false,
        requires_env: Vec::new(),
    }
}

fn zoned_order(job: &str, zones: &[Zone]) -> HubToBroker {
    let mut requirements = req(1024, 1, 60);
    requirements.zones = Some(zones.iter().copied().collect());
    let mut msg = order(job, requirements);
    if let HubToBroker::Order(o) = &mut msg {
        o.spec.steps = vec![step("common")];
        o.spec.zone_steps = BTreeMap::from([
            (Zone::Shared, vec![step("shared")]),
            (Zone::Lan, vec![step("lan")]),
        ]);
    }
    msg
}

#[tokio::test]
async fn a_runner_named_with_the_client_in_one_shared_block_gets_the_shared_steps() {
    let h = Harness::start(POLICY);
    let mut runner = h.member_runner("docker-1", "10.0.0.9", linux()).await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    hub.send(&zoned_order("a", &[Zone::Shared, Zone::Lan]))
        .await;
    hub.accepted().await;
    let assign = runner.assign().await;
    assert_eq!(assign.spec.steps, vec![step("shared")]);
    assert!(matches!(assign.spec.code, WireCode::WorkTree { .. }));
}

#[tokio::test]
async fn a_runner_outside_every_block_but_in_the_network_gets_the_lan_steps() {
    let h = Harness::start(POLICY);
    let mut runner = h.member_runner("other", "10.0.0.8", linux()).await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    hub.send(&zoned_order("a", &[Zone::Shared, Zone::Lan]))
        .await;
    hub.accepted().await;
    let assign = runner.assign().await;
    assert_eq!(assign.spec.steps, vec![step("lan")]);
    assert_eq!(assign.spec.code, WireCode::Own);
}

#[tokio::test]
async fn an_order_that_allows_only_the_shared_zone_does_not_go_to_a_lan_runner() {
    let h = Harness::start(POLICY);
    let mut runner = h.member_runner("other", "10.0.0.8", linux()).await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    hub.send(&zoned_order("a", &[Zone::Shared])).await;
    let refused = hub.rejected().await;
    assert!(
        refused.detail.contains("zone"),
        "the refusal names the zone: {}",
        refused.detail
    );
    runner.quiet().await;
}

#[tokio::test]
async fn a_client_label_outside_the_block_does_not_make_the_zone_shared() {
    let h = Harness::start(POLICY);
    let mut runner = h.member_runner("docker-1", "10.0.0.9", linux()).await;
    let mut hub = h.member_hub("hub", "stranger", "10.0.0.5").await;
    hub.send(&zoned_order("a", &[Zone::Shared, Zone::Lan]))
        .await;
    hub.accepted().await;
    let assign = runner.assign().await;
    assert_eq!(assign.spec.steps, vec![step("lan")]);
}

#[tokio::test]
async fn an_order_that_allows_a_zone_without_steps_is_refused_at_intake() {
    let h = Harness::start(POLICY);
    let mut runner = h.member_runner("other", "10.0.0.8", linux()).await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    hub.send(&zoned_order("a", &[Zone::Remote])).await;
    let refused = hub.rejected().await;
    assert!(
        refused.detail.contains("remote"),
        "the refusal names the zone: {}",
        refused.detail
    );
    runner.quiet().await;
}

async fn hub_with_zone(h: &Harness, name: &str, label: &str, addr: &str) -> (Conn, Option<Zone>) {
    let key = h.seed(name, MachineKind::Hub, label).await;
    let mut c = h.dial(member_peer(&key, addr)).await;
    c.send(&hello(name, None)).await;
    let zone = c.welcome().await.zone;
    (c, zone)
}

#[tokio::test]
async fn reload_applies_networks_to_new_connections() {
    let h = Harness::start("");
    let mut runner = h.member_runner("other", "10.0.0.8", linux()).await;
    let (mut before, zone) = hub_with_zone(&h, "hub-a", "dev", "10.0.0.5").await;
    assert_eq!(zone, Some(Zone::Remote));
    h.handle
        .reload_policy(&policy(NETWORK))
        .await
        .expect("reload applies");
    let (mut after, zone) = hub_with_zone(&h, "hub-b", "ops", "10.0.0.6").await;
    assert_eq!(
        zone,
        Some(Zone::Lan),
        "a new connection gets the new network"
    );
    after.send(&zoned_order("a", &[Zone::Lan])).await;
    after.accepted().await;
    assert_eq!(runner.assign().await.spec.steps, vec![step("lan")]);
    let msgs = before.sync().await;
    assert!(
        !msgs.iter().any(|m| matches!(m, BrokerToHub::Welcome(_))),
        "an established connection keeps the zone of its hello: {msgs:?}"
    );
}

#[tokio::test]
async fn reload_applies_shared_to_new_orders() {
    let h = Harness::start(NETWORK);
    let mut runner = h.member_runner("docker-1", "10.0.0.9", linux()).await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    hub.send(&zoned_order("before", &[Zone::Shared, Zone::Lan]))
        .await;
    hub.accepted().await;
    assert_eq!(runner.assign().await.spec.steps, vec![step("lan")]);
    runner.send(&started("before", 1)).await;
    hub.started_notice().await;
    h.handle
        .reload_policy(&policy(POLICY))
        .await
        .expect("reload applies");
    hub.send(&zoned_order("after", &[Zone::Shared, Zone::Lan]))
        .await;
    hub.accepted().await;
    runner.send(&result("before", 2, JobState::Passed, 0)).await;
    let done = h.until_state("hub", "before", JobState::Passed).await;
    assert_eq!(done.job.cancel_reason, None, "the running job is untouched");
    let a = runner.assign().await;
    assert_eq!(
        (a.job.0.as_str(), a.spec.steps),
        ("after", vec![step("shared")]),
        "the order after the reload sees the new shared set"
    );
}

fn variant(name: &str, os: &[&str], command: &str) -> OrderVariant {
    OrderVariant {
        name: name.into(),
        when: lr_core::VariantWhen {
            platforms: os.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        },
        programs: None,
        steps: vec![step(command)],
    }
}

fn variant_order(job: &str, variants: Vec<OrderVariant>) -> HubToBroker {
    let mut msg = zoned_order(job, &[Zone::Shared, Zone::Lan]);
    if let HubToBroker::Order(o) = &mut msg {
        o.spec.variants = variants;
    }
    msg
}

#[tokio::test]
async fn the_first_variant_whose_filter_the_runner_matches_gives_the_steps() {
    let h = Harness::start(POLICY);
    let mut runner = h.member_runner("other", "10.0.0.8", linux()).await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    let variants = vec![
        variant("mac", &["macos"], "mac-steps"),
        variant("lin", &["linux"], "linux-steps"),
        variant("any", &[], "any-steps"),
    ];
    hub.send(&variant_order("a", variants)).await;
    hub.accepted().await;
    let assign = runner.assign().await;
    assert_eq!(assign.spec.steps, vec![step("linux-steps")]);
}

#[tokio::test]
async fn a_variant_is_chosen_by_the_program_version_the_runner_declares() {
    let h = Harness::start(POLICY);
    let caps = WireCapabilities {
        core_score: None,
        bench: None,
        programs: BTreeSet::from(["tool".to_string()]),
        program_versions: BTreeMap::from([("tool".to_string(), vec!["0.5.0".to_string()])]),
        ..linux()
    };
    let mut runner = h.member_runner("other", "10.0.0.8", caps).await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    let by_program = |name: &str, wanted: &str| {
        let mut v = variant(name, &[], name);
        v.when.programs = vec![wanted.to_string()];
        v
    };
    hub.send(&variant_order(
        "a",
        vec![by_program("new", "tool@0.6"), by_program("old", "tool@0.5")],
    ))
    .await;
    hub.accepted().await;
    let assign = runner.assign().await;
    assert_eq!(assign.spec.steps, vec![step("old")]);
}

#[tokio::test]
async fn without_a_matching_variant_the_steps_of_the_zone_are_kept() {
    let h = Harness::start(POLICY);
    let mut runner = h.member_runner("other", "10.0.0.8", linux()).await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    hub.send(&variant_order(
        "a",
        vec![variant("mac", &["macos"], "mac-steps")],
    ))
    .await;
    hub.accepted().await;
    let assign = runner.assign().await;
    assert_eq!(assign.spec.steps, vec![step("lan")]);
}

fn program(name: &str) -> lr_core::Program {
    lr_core::Program {
        name: name.into(),
        check: None,
    }
}

fn order_with_own_programs(job: &str) -> HubToBroker {
    let mut own = variant("lin", &["linux"], "linux-steps");
    own.programs = Some(vec![program("tool@0.6")]);
    let mut msg = variant_order(job, vec![own.clone()]);
    if let HubToBroker::Order(o) = &mut msg {
        o.spec.requirements.programs = vec![program("git")];
        o.spec.requirements.variant_programs = vec![lr_core::VariantPrograms {
            when: own.when,
            programs: own.programs,
        }];
    }
    msg
}

fn linux_with(programs: &[&str]) -> WireCapabilities {
    WireCapabilities {
        core_score: None,
        bench: None,
        programs: programs.iter().map(|p| p.to_string()).collect(),
        program_versions: BTreeMap::from([("tool".to_string(), vec!["0.6.1".to_string()])]),
        ..linux()
    }
}

#[tokio::test]
async fn an_assignment_carries_the_programs_of_the_variant_the_runner_matches() {
    let h = Harness::start(POLICY);
    let mut runner = h
        .member_runner("other", "10.0.0.8", linux_with(&["tool"]))
        .await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    hub.send(&order_with_own_programs("a")).await;
    hub.accepted().await;
    let assign = runner.assign().await;
    assert_eq!(assign.spec.steps, vec![step("linux-steps")]);
    assert_eq!(assign.spec.requirements.programs, [program("tool@0.6")]);
    assert!(assign.spec.requirements.variant_programs.is_empty());
}

#[tokio::test]
async fn a_runner_without_the_programs_of_its_variant_is_refused() {
    let h = Harness::start(POLICY);
    let mut runner = h
        .member_runner("other", "10.0.0.8", linux_with(&["git"]))
        .await;
    let mut hub = h.member_hub("hub", "dev", "10.0.0.5").await;
    hub.send(&order_with_own_programs("a")).await;
    let refused = hub.rejected().await;
    assert!(
        refused.detail.contains("tool@0.6 not found"),
        "{}",
        refused.detail
    );
    runner.quiet().await;
}

#[tokio::test]
async fn the_broker_says_that_it_knows_the_programs_of_variants() {
    let h = Harness::start(POLICY);
    let key = h.seed("hub", MachineKind::Hub, "dev").await;
    let mut c = h.dial(member_peer(&key, "10.0.0.5")).await;
    c.send(&hello("hub", None)).await;
    assert!(c.welcome().await.variant_programs);
}
