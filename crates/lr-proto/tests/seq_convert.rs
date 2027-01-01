mod common;

use common::*;
use lr_core::{Accept, Capabilities, ServiceStatus, Zone};
use lr_proto::*;
use std::collections::{BTreeMap, BTreeSet};

fn all_seqs_runner() -> Vec<(String, u64)> {
    runner_to_broker()
        .iter()
        .filter_map(|m| m.sequence().map(|(j, s)| (j.0.clone(), s)))
        .collect()
}

#[test]
fn seq_bearing_messages_expose_job_and_seq() {
    assert_eq!(all_seqs_runner().len(), 4);
    let to_runner: Vec<_> = broker_to_runner()
        .iter()
        .filter_map(|m| m.sequence().map(|(_, s)| s))
        .collect();
    assert_eq!(to_runner, vec![1, 2]);
    let hub: Vec<_> = hub_to_broker()
        .iter()
        .filter_map(|m| m.sequence().map(|(_, s)| s))
        .collect();
    assert_eq!(hub, vec![1, 2]);
    let from_broker: Vec<_> = broker_to_hub()
        .iter()
        .filter_map(|m| m.sequence().map(|(_, s)| s))
        .collect();
    assert_eq!(from_broker, vec![1, 2, 3, 4, 5, 6]);
}

#[test]
fn control_and_reply_messages_carry_no_seq() {
    assert!(RunnerToBroker::Heartbeat { load: None }
        .sequence()
        .is_none());
    assert!(RunnerToBroker::Resume(resume()).sequence().is_none());
    assert!(RunnerToBroker::Ack(ack(3)).sequence().is_none());
    assert!(BrokerToHub::Accepted(Accepted {
        job: job(1),
        order_seq: 1,
        waiting: None,
        timeout_trimmed_to: None
    })
    .sequence()
    .is_none());
    assert!(HubToBroker::Read(ReadCall {
        req: 1,
        request: ReadRequest::Runners
    })
    .sequence()
    .is_none());
}

#[test]
fn dedup_key_is_client_job_seq_and_repeat_is_equal() {
    let a = RunnerToBroker::Chunk(chunk(5));
    let k1 = DedupKey::of("client-a", &a).unwrap();
    let k2 = DedupKey::of("client-a", &a.clone()).unwrap();
    assert_eq!(k1, k2);
    assert_ne!(
        k1,
        DedupKey::of("client-b", &a).unwrap(),
        "another client key"
    );
    assert_ne!(
        k1,
        DedupKey::of("client-a", &RunnerToBroker::Chunk(chunk(6))).unwrap(),
        "another seq"
    );
    let other_job = RunnerToBroker::Started(started(2, 5));
    assert_ne!(
        k1,
        DedupKey::of("client-a", &other_job).unwrap(),
        "another job"
    );
}

#[test]
fn seq_is_counted_per_direction_so_equal_numbers_do_not_collide() {
    let from_hub = DedupKey::of(
        "c",
        &HubToBroker::Cancel(HubCancel {
            job: job(1),
            seq: 2,
            by: Box::new(identity()),
            force: false,
            code: ReasonCode::CancelledByUser,
            reason: None,
            client: None,
        }),
    )
    .unwrap();
    let to_hub = DedupKey::of(
        "c",
        &BrokerToHub::CancelAck(CancelAck {
            job: job(1),
            seq: 2,
            cancel_seq: 2,
            outcome: CancelOutcome::Applied,
            denial: None,
        }),
    )
    .unwrap();
    assert_ne!(from_hub, to_hub);
    assert_eq!(from_hub.direction, Direction::HubToBroker);
    assert_eq!(to_hub.direction, Direction::BrokerToHub);
}

#[test]
fn messages_without_seq_have_no_dedup_key() {
    assert!(DedupKey::of("c", &RunnerToBroker::Heartbeat { load: None }).is_none());
}

#[test]
fn capabilities_convert_without_loss() {
    let caps = Capabilities {
        core_score: None,
        bench: None,
        platforms: set(["linux".to_string()]),
        mem_mb: 8192,
        cpu: 4,
        disk_mb: 100,
        programs: set(["git".to_string()]),
        tags: set(["t".to_string()]),
        max_job_timeout_s: Some(3600),
        services: BTreeMap::from([
            ("a".to_string(), ServiceStatus::Available),
            ("b".to_string(), ServiceStatus::Unavailable),
        ]),
        zone: Zone::Lan,
        machine: Some(lr_core::MachineRef("m".into())),
        program_versions: Default::default(),
        accept: Accept {
            min_mem_mb: Some(4096),
            min_free_disk_mb: None,
        },
        commands: set(["build".to_string()]),
        secrets: None,
        job_env: None,
    };
    let wire = WireCapabilities::from(&caps);
    assert_eq!(wire.accept_min_mem_mb, Some(4096));
    assert_eq!(wire.services["b"], WireServiceStatus::Unavailable);
    let json = serde_json::to_vec(&wire).unwrap();
    let back: WireCapabilities = serde_json::from_slice(&json).unwrap();
    assert_eq!(back.into_capabilities(Zone::Lan), caps);
}

#[test]
fn capabilities_carry_program_versions_and_read_without_them() {
    let mut wire = caps();
    let old = serde_json::to_value(&wire).unwrap();
    assert!(old.get("program_versions").is_none());
    let read: WireCapabilities = serde_json::from_value(old).unwrap();
    assert!(read.program_versions.is_empty());
    wire.program_versions = BTreeMap::from([("git".into(), vec!["2.45.1".into(), "2.9".into()])]);
    let json = serde_json::to_vec(&wire).unwrap();
    let back: WireCapabilities = serde_json::from_slice(&json).unwrap();
    assert_eq!(
        back.into_capabilities(Zone::Lan).program_versions,
        wire.program_versions
    );
}

#[test]
fn zone_is_not_trusted_from_the_wire() {
    let v = serde_json::to_value(caps()).unwrap();
    assert!(v.get("zone").is_none());
    assert_eq!(caps().into_capabilities(Zone::Remote).zone, Zone::Remote);
}

#[test]
fn cache_figures_ride_in_capabilities_for_the_runners_page() {
    let c = caps();
    assert_eq!(c.cache_max_mb, Some(40_000));
    assert_eq!(c.max_job_timeout_s, Some(3600));
}

fn set<T: Ord>(items: impl IntoIterator<Item = T>) -> BTreeSet<T> {
    items.into_iter().collect()
}

#[test]
fn denied_cancel_ack_outside_the_outbox_has_seq_zero_and_no_dedup_key() {
    let denied = br#"{"type":"cancel_ack","job":"j1","seq":0,"cancel_seq":2,"outcome":"denied","denial":"unknown job"}"#;
    let msg = lr_proto::decode::<BrokerToHub>(denied).unwrap();
    let BrokerToHub::CancelAck(a) = &msg else {
        panic!("{msg:?}");
    };
    assert_eq!(
        (a.seq, a.cancel_seq, a.outcome),
        (0, 2, CancelOutcome::Denied)
    );
    assert!(lr_proto::Sequenced::sequence(&msg).is_none());
    assert!(DedupKey::of("c", &msg).is_none());
    let applied = br#"{"type":"cancel_ack","job":"j1","seq":0,"cancel_seq":2,"outcome":"applied","denial":null}"#;
    assert!(lr_proto::decode::<BrokerToHub>(applied).is_err());
}
