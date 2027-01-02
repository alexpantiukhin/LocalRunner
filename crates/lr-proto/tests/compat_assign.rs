mod common;

use common::*;
use lr_core::Requirements;
use lr_proto::*;
use serde_json::Value;

fn without(mut v: Value, keys: &[&str]) -> Value {
    for k in keys {
        v.as_object_mut().unwrap().remove(*k);
    }
    v
}

#[test]
fn assignment_of_an_older_broker_has_no_named_commands_and_no_shared_cache() {
    let new = serde_json::to_value(assign_spec()).unwrap();
    assert!(new.get("named_commands").is_none(), "{new}");
    assert!(new.get("cache_client").is_none(), "{new}");
    let old = without(new, &["named_commands", "cache_client"]);
    let spec: AssignSpec = serde_json::from_value(old).unwrap();
    assert!(!spec.named_commands);
    assert_eq!(spec.cache_client, None);
    let shared = AssignSpec {
        named_commands: true,
        cache_client: Some(SHARED_CACHE_CLIENT.into()),
        ..assign_spec()
    };
    let v = serde_json::to_value(&shared).unwrap();
    assert_eq!(v["named_commands"], true);
    assert_eq!(v["cache_client"], "shared:project");
    assert_eq!(serde_json::from_value::<AssignSpec>(v).unwrap(), shared);
}

#[test]
fn capabilities_and_requirements_of_older_senders_have_no_command_names() {
    let new = serde_json::to_value(caps()).unwrap();
    assert!(new.get("commands").is_none(), "{new}");
    let old: WireCapabilities = serde_json::from_value(without(new, &["commands"])).unwrap();
    assert!(old.commands.is_empty());
    let req = serde_json::to_value(requirements()).unwrap();
    assert!(req.get("commands").is_none(), "{req}");
    let old: Requirements = serde_json::from_value(without(req, &["commands"])).unwrap();
    assert!(old.commands.is_empty());
    let named = WireCapabilities {
        bench: None,
        commands: ["build".to_string()].into(),
        ..caps()
    };
    let v = serde_json::to_value(&named).unwrap();
    assert_eq!(v["commands"], serde_json::json!(["build"]));
    let back: WireCapabilities = serde_json::from_value(v).unwrap();
    assert_eq!(back, named);
}

#[test]
fn assignment_and_runner_status_without_the_job_names_of_an_older_peer_parse() {
    let new = serde_json::to_value(assign_spec()).unwrap();
    assert!(new.get("profile").is_none(), "{new}");
    assert!(new.get("client_label").is_none(), "{new}");
    let old: AssignSpec = serde_json::from_value(new).unwrap();
    assert_eq!((old.profile, old.client_label), (None, None));
    let named = AssignSpec {
        profile: Some("build".into()),
        client_label: Some("ci".into()),
        ..assign_spec()
    };
    let v = serde_json::to_value(&named).unwrap();
    assert_eq!(v["profile"], "build");
    assert_eq!(v["client_label"], "ci");
    assert_eq!(serde_json::from_value::<AssignSpec>(v).unwrap(), named);
    let link: ControlReply =
        serde_json::from_str(r#"{"type":"link","connected":true,"running_job":"j1"}"#).unwrap();
    let ControlReply::Link {
        running_profile,
        running_client_label,
        running_since,
        ..
    } = link
    else {
        panic!("not a link reply")
    };
    assert_eq!(
        (running_profile, running_client_label, running_since),
        (None, None, None)
    );
}

#[test]
fn capabilities_and_runner_rows_of_older_senders_have_no_speed() {
    let new = serde_json::to_value(caps()).unwrap();
    assert!(new.get("bench").is_none(), "{new}");
    let measuring = WireCapabilities {
        bench: Some(1),
        ..caps()
    };
    let v = serde_json::to_value(&measuring).unwrap();
    assert_eq!(v["bench"], 1);
    let old: WireCapabilities = serde_json::from_value(without(v, &["bench"])).unwrap();
    assert_eq!(old.bench, None);
    let row = serde_json::to_value(runner_info()).unwrap();
    assert!(row.get("speed_milli").is_none() && row.get("speed_manual").is_none());
    let old: RunnerInfo = serde_json::from_value(row).unwrap();
    assert_eq!((old.speed_milli, old.speed_manual), (None, false));
    assert!(!old.other_machine);
    let away = RunnerInfo {
        other_machine: true,
        ..runner_info()
    };
    let v = serde_json::to_value(&away).unwrap();
    assert_eq!(v["other_machine"], true);
    assert_eq!(serde_json::from_value::<RunnerInfo>(v).unwrap(), away);
}

#[test]
fn a_welcome_a_fit_and_job_needs_of_older_brokers_have_no_speed_formulas() {
    let welcome: Welcome = serde_json::from_value(serde_json::json!({
        "version": PROTOCOL_VERSION,
        "zone": null,
        "heartbeat_s": 15,
        "broker_lost_kill_s": null
    }))
    .unwrap();
    assert!(!welcome.speed_formulas);
    let fit: RunnerFit = serde_json::from_value(serde_json::json!({
        "runner": "r1",
        "fits": true,
        "state": "online"
    }))
    .unwrap();
    assert_eq!(
        (fit.speed_milli, fit.timeout_s, fit.cpu),
        (None, None, None)
    );
}

#[test]
fn the_messages_of_a_measurement_are_harmless_to_older_peers() {
    let ask = serde_json::to_value(BrokerToRunner::Measure { attempt: None }).unwrap();
    assert_eq!(ask, serde_json::json!({"type": "measure"}));
    let request: ReadRequest =
        serde_json::from_value(serde_json::json!({"type": "a_newer_request"})).unwrap();
    assert_eq!(request, ReadRequest::Unknown);
    let old: ReadReply =
        serde_json::from_value(serde_json::json!({"type": "a_newer_reply"})).unwrap();
    assert_eq!(old, ReadReply::Unknown);
    let asked = serde_json::to_value(ReadRequest::Measurement {
        queue: false,
        unit: false,
        cancel: false,
    })
    .unwrap();
    assert_eq!(asked, serde_json::json!({"type": "measurement"}));
    let scores = BrokerToHub::SpeedScores(SpeedScores {
        scores: vec![SpeedScore {
            runner: None,
            score: 7,
            bench: 1,
        }],
    });
    assert_eq!(
        serde_json::to_value(scores).unwrap(),
        serde_json::json!({"type": "speed_scores", "scores": [{"score": 7, "bench": 1}]})
    );
}
