mod common;

use common::*;
use lr_core::{JobId, Zone, MAX_FRAME_BYTES};
use lr_proto::*;
use serde_json::json;

#[test]
fn admin_types_have_a_single_source() {
    assert_eq!(ADMIN_TYPES, <AdminRequest as Message>::TYPES);
    for t in ADMIN_TYPES {
        let doc = format!(r#"{{"type":"{t}"}}"#);
        assert!(matches!(
            decode::<BrokerToHub>(doc.as_bytes()).unwrap_err(),
            DecodeError::NotOverNetwork(_)
        ));
    }
}

#[test]
fn local_only_channel_checks_raw_size_before_parsing() {
    let bytes = vec![b'{'; MAX_FRAME_BYTES + 1];
    assert!(matches!(
        decode_for_peer::<AdminRequest>(&bytes, PeerKind::Network).unwrap_err(),
        DecodeError::TooLarge { .. }
    ));
}

#[test]
fn ignored_unknown_types_come_back_as_a_value_to_log() {
    let got = receive::<HubToBroker>(br#"{"type":"future_thing"}"#, PeerKind::Network).unwrap();
    assert_eq!(got, Received::Ignored("future_thing".into()));
    let got = receive::<HubToBroker>(br#"{"type":"heartbeat"}"#, PeerKind::Network).unwrap();
    assert_eq!(got, Received::Message(HubToBroker::Heartbeat));
    assert!(receive::<HubToBroker>(b"junk", PeerKind::Network).is_err());
}

#[test]
fn unknown_nested_tags_do_not_fail_the_message() {
    let doc = br#"{"type":"read","req":1,"request":{"type":"flux_capacitor","x":1}}"#;
    let msg: HubToBroker = decode(doc).unwrap();
    assert_eq!(
        msg,
        HubToBroker::Read(ReadCall {
            req: 1,
            request: ReadRequest::Unknown
        })
    );
    let doc = br#"{"type":"read_reply","req":1,"reply":{"type":"hologram"}}"#;
    let msg: BrokerToHub = decode(doc).unwrap();
    assert!(matches!(
        msg,
        BrokerToHub::ReadReply(ReadAnswer {
            reply: ReadReply::Unknown,
            ..
        })
    ));
    let doc = br#"{"type":"event","sub":1,"event":{"type":"meteor"}}"#;
    let msg: BrokerToHub = decode(doc).unwrap();
    assert!(matches!(
        msg,
        BrokerToHub::Event(EventMsg {
            event: QueueEvent::Unknown,
            ..
        })
    ));
}

#[test]
fn unknown_enum_values_do_not_fail_the_message() {
    let doc =
        br#"{"type":"read","req":1,"request":{"type":"subscribe","topics":["queue","weather"]}}"#;
    let HubToBroker::Read(call) = decode::<HubToBroker>(doc).unwrap() else {
        panic!()
    };
    assert_eq!(
        call.request,
        ReadRequest::Subscribe {
            topics: vec![Topic::Queue, Topic::Unknown]
        }
    );
    let doc = br#"{"type":"services_report","services":[{"name":"s","state":"hibernating","mem_mb":1,"remaining_s":null}]}"#;
    let RunnerToBroker::ServicesReport(r) = decode::<RunnerToBroker>(doc).unwrap() else {
        panic!()
    };
    assert_eq!(r.services[0].state, ServiceState::Unknown);
    let doc = br#"{"type":"cancel_ack","job":"j","seq":1,"cancel_seq":1,"outcome":"teleported","denial":null}"#;
    let BrokerToHub::CancelAck(a) = decode::<BrokerToHub>(doc).unwrap() else {
        panic!()
    };
    assert_eq!(a.outcome, CancelOutcome::Unknown);
    let doc = br#"{"type":"error","code":"brand_new","message":"m","supported":null}"#;
    let RunnerToBroker::Error(e) = decode::<RunnerToBroker>(doc).unwrap() else {
        panic!()
    };
    assert_eq!(e.code, ProtocolErrorCode::Other);
}

#[test]
fn unknown_service_status_counts_as_unavailable() {
    let mut v = serde_json::to_value(caps()).unwrap();
    v["services"]["x"] = json!("on_fire");
    let wire: WireCapabilities = serde_json::from_value(v).unwrap();
    assert_eq!(wire.services["x"], WireServiceStatus::Unknown);
    let c = wire.into_capabilities(Zone::Lan);
    assert_eq!(c.services["x"], lr_core::ServiceStatus::Unavailable);
}

#[test]
fn secrets_and_job_env_names_are_optional_and_left_out_when_empty() {
    let mut v = serde_json::to_value(caps()).unwrap();
    assert!(
        v.get("secrets").is_none() && v.get("job_env").is_none(),
        "{v}"
    );
    let old: WireCapabilities = serde_json::from_value(v.clone()).unwrap();
    assert!(old.secrets.is_empty() && old.job_env.is_empty());
    v["secrets"] = json!({"registry": {"source": "env", "set": false}});
    v["job_env"] = json!(["JAVA_HOME"]);
    let wire: WireCapabilities = serde_json::from_value(v).unwrap();
    assert_eq!(wire.secrets["registry"].source, "env");
    assert!(!wire.secrets["registry"].set);
    assert!(wire.job_env.contains("JAVA_HOME"));
    let back = serde_json::to_value(&wire).unwrap();
    assert_eq!(
        back["secrets"]["registry"],
        json!({"source": "env", "set": false})
    );
}

#[test]
fn extra_fields_on_nested_enums_and_structs_are_ignored() {
    let doc = br#"{"type":"read_reply","req":1,"reply":{"type":"subscribed","sub":4,"extra":[1]},"more":1}"#;
    let msg: BrokerToHub = decode(doc).unwrap();
    assert_eq!(
        msg,
        BrokerToHub::ReadReply(ReadAnswer {
            req: 1,
            reply: ReadReply::Subscribed { sub: 4 }
        })
    );
    let doc = br#"{"type":"event","sub":1,"event":{"type":"runner_online","name":"r","since":5}}"#;
    assert!(decode::<BrokerToHub>(doc).is_ok());
}

#[test]
fn restarted_stream_starts_again_at_one_for_the_next_broker() {
    let mut stream = SeqStream::new();
    assert_eq!(stream.next_seq(), 1, "the order is seq 1");
    assert_eq!(stream.next_seq(), 2, "the cancel is seq 2");
    assert_eq!(stream.last(), 2);
    stream.restart();
    assert_eq!(stream.last(), 0);
    assert_eq!(stream.next_seq(), 1);
}

#[test]
fn restarted_stream_is_a_new_stream_for_deduplication() {
    use std::collections::HashSet;
    let order = |seq| {
        HubToBroker::Order(Order {
            job: job(1),
            seq,
            spec: Box::new(order_spec()),
        })
    };
    let mut stream = SeqStream::new();
    let mut seen_a: HashSet<DedupKey> = HashSet::new();
    let mut last_a = 0;
    for _ in 0..2 {
        let seq = stream.next_seq();
        assert_eq!(classify_seq(last_a, seq), SeqCheck::Next);
        last_a = seq;
        assert!(seen_a.insert(DedupKey::of("hub", &order(seq)).unwrap()));
    }
    assert_eq!(
        classify_seq(last_a, 2),
        SeqCheck::Repeat,
        "resend to broker A"
    );

    stream.restart();
    let seq = stream.next_seq();
    assert_eq!(seq, 1);
    let key = DedupKey::of("hub", &order(seq)).unwrap();
    let seen_b: HashSet<DedupKey> = HashSet::new();
    assert_eq!(
        classify_seq(0, seq),
        SeqCheck::Next,
        "broker B accepts seq 1"
    );
    assert!(
        !seen_b.contains(&key),
        "a pre-restart seq is no duplicate for B"
    );
    assert!(
        seen_a.contains(&key),
        "while broker A would see it as a repeat"
    );
    assert_eq!(classify_seq(last_a, seq), SeqCheck::Repeat);
}

#[test]
fn worst_case_escaped_log_chunk_fits_a_frame() {
    let l = LogChunk {
        req: u64::MAX,
        text: "\u{0}".repeat(CHUNK_TEXT_LIMIT),
        end: true,
    };
    let bytes = encode(&BrokerToHub::LogChunk(l.clone())).unwrap();
    assert!(bytes.len() <= FRAME_LIMIT, "{}", bytes.len());
    assert_eq!(
        decode::<BrokerToHub>(&bytes).unwrap(),
        BrokerToHub::LogChunk(l)
    );
}

#[test]
fn log_chunk_over_the_text_limit_is_malformed() {
    let l = LogChunk {
        req: 1,
        text: "a".repeat(CHUNK_TEXT_LIMIT + 1),
        end: false,
    };
    assert!(matches!(
        decode::<BrokerToHub>(&encode(&BrokerToHub::LogChunk(l)).unwrap()).unwrap_err(),
        DecodeError::Malformed(_)
    ));
}

#[test]
fn classify_seq_distinguishes_next_repeat_and_gap() {
    assert_eq!(classify_seq(4, 5), SeqCheck::Next);
    assert_eq!(classify_seq(4, 4), SeqCheck::Repeat);
    assert_eq!(classify_seq(4, 1), SeqCheck::Repeat);
    assert_eq!(classify_seq(4, 7), SeqCheck::Gap { expected: 5 });
}

#[test]
fn worst_case_escaped_chunk_fits_a_frame() {
    let c = Chunk {
        job: job(1),
        seq: u64::MAX,
        step: Some(u32::MAX),
        text: "\u{0}".repeat(CHUNK_TEXT_LIMIT),
    };
    let bytes = encode(&RunnerToBroker::Chunk(c.clone())).unwrap();
    assert!(bytes.len() <= FRAME_LIMIT, "{}", bytes.len());
    assert!(
        bytes.len() > CHUNK_TEXT_LIMIT * 5,
        "controls escape to six bytes"
    );
    assert_eq!(
        decode::<RunnerToBroker>(&bytes).unwrap(),
        RunnerToBroker::Chunk(c)
    );
}

#[test]
fn chunk_over_the_text_limit_is_malformed() {
    let c = chunk_of(CHUNK_TEXT_LIMIT + 1);
    assert!(matches!(
        decode::<RunnerToBroker>(&encode(&RunnerToBroker::Chunk(c.clone())).unwrap()).unwrap_err(),
        DecodeError::Malformed(_)
    ));
    assert!(matches!(
        decode::<BrokerToHub>(&encode(&BrokerToHub::Chunk(c)).unwrap()).unwrap_err(),
        DecodeError::Malformed(_)
    ));
}

fn chunk_of(len: usize) -> Chunk {
    Chunk {
        job: job(1),
        seq: 1,
        step: None,
        text: "a".repeat(len),
    }
}

#[test]
fn split_text_cuts_at_character_boundaries() {
    let text = "aé€😀".repeat(5);
    for limit in [1usize, 2, 3, 4, 5, 7, 100] {
        let parts = split_text(&text, limit);
        assert_eq!(parts.concat(), text);
        for p in &parts {
            assert!(p.len() <= limit.max(4), "{limit}: {}", p.len());
        }
    }
    assert!(split_text("", 8).is_empty());
    assert_eq!(split_text("abcdef", 4), ["abcd", "ef"]);
}

#[test]
fn read_pages_are_bounded() {
    let h = HistoryFilter {
        limit: Some(1_000_000),
        ..HistoryFilter::default()
    };
    assert_eq!(h.effective_limit(), HISTORY_LIMIT_MAX);
    assert_eq!(
        HistoryFilter::default().effective_limit(),
        HISTORY_LIMIT_DEFAULT
    );
    let h = HistoryFilter {
        limit: Some(0),
        ..HistoryFilter::default()
    };
    assert_eq!(h.effective_limit(), 1);
    let s = StatusFilter {
        limit: Some(9999),
        ..StatusFilter::default()
    };
    assert_eq!(s.effective_limit(), STATUS_LIMIT_MAX);
    assert_eq!(
        StatusFilter::default().effective_limit(),
        STATUS_LIMIT_DEFAULT
    );
}

#[test]
fn history_and_status_answers_carry_a_continuation_token() {
    let v = serde_json::to_value(&read_replies()[1]).unwrap();
    assert!(v.get("next").is_some());
    let v = serde_json::to_value(&read_replies()[0]).unwrap();
    assert_eq!(v["next"], "q2");
}

#[test]
fn cancel_answer_names_outcome_and_denial() {
    let v = serde_json::to_value(CancelAck {
        job: job(1),
        seq: 1,
        cancel_seq: 2,
        outcome: CancelOutcome::AlreadyFinal,
        denial: None,
    })
    .unwrap();
    assert_eq!(v["outcome"], "already_final");
    assert_eq!(
        serde_json::to_value(CancelOutcome::Applied).unwrap(),
        "applied"
    );
    assert_eq!(
        serde_json::to_value(CancelOutcome::Denied).unwrap(),
        "denied"
    );
}

#[test]
fn hub_cancel_carries_a_reason_code_and_text() {
    let HubToBroker::Cancel(c) = &hub_to_broker()[4] else {
        panic!()
    };
    let v = serde_json::to_value(c).unwrap();
    assert_eq!(v["code"], "sender_gone");
    assert_eq!(v["reason"], "stuck");
}

#[test]
fn join_reply_is_the_only_reply_and_carries_session_facts() {
    let v = serde_json::to_value(BrokerToRunner::Joined(joined())).unwrap();
    assert_eq!(v["zone"], "lan");
    assert_eq!(v["heartbeat_s"], 15);
    assert_eq!(v["broker_lost_kill_s"], 180);
    assert_eq!(
        serde_json::to_value(ProtocolErrorCode::NameTaken).unwrap(),
        "name_taken"
    );
}

#[test]
fn runner_zone_is_its_own() {
    let r = RunnerCaps {
        name: "r".into(),
        online: true,
        zone: Zone::Local,
        caps: caps(),
    };
    assert_eq!(r.into_capabilities().zone, Zone::Local);
    let v = serde_json::to_value(r_with(Zone::Remote)).unwrap();
    assert_eq!(v["zone"], "remote");
}

fn r_with(zone: Zone) -> RunnerCaps {
    RunnerCaps {
        name: "r".into(),
        online: true,
        zone,
        caps: caps(),
    }
}

#[test]
fn grace_change_and_capability_update_reach_the_other_side() {
    assert!(BrokerToRunner::TYPES.contains(&"settings_update"));
    assert!(RunnerToBroker::TYPES.contains(&"capabilities_update"));
    let v = serde_json::to_value(BrokerToRunner::SettingsUpdate(SettingsUpdate {
        broker_lost_kill_s: Some(30),
    }))
    .unwrap();
    assert_eq!(v["broker_lost_kill_s"], 30);
}

#[test]
fn started_notice_names_the_runner_and_the_broker_clock() {
    let v = serde_json::to_value(StartedNotice {
        job: job(1),
        seq: 1,
        runner: "r-1".into(),
        started_at: lr_core::Timestamp(5),
    })
    .unwrap();
    assert_eq!(v["runner"], "r-1");
    assert_eq!(v["started_at"], 5);
}

#[test]
fn accepted_may_say_why_it_waits() {
    let BrokerToHub::Accepted(a) = &broker_to_hub()[3] else {
        panic!()
    };
    assert_eq!(a.waiting.as_deref(), Some("runner busy"));
}

#[test]
fn resume_treats_unlisted_jobs_as_zero() {
    let r = resume();
    assert_eq!(r.last_seq(&job(1)), 7);
    assert_eq!(r.last_seq(&job(2)), 0);
    assert_eq!(r.last_seq(&job(99)), 0);
}

#[test]
fn local_channels_open_with_a_version_and_a_channel() {
    let open = IpcOpen::Hello {
        version: PROTOCOL_VERSION,
        channel: IpcChannel::Admin,
    };
    let bytes = encode(&open).unwrap();
    assert_eq!(
        decode_for_peer::<IpcOpen>(&bytes, PeerKind::Ipc).unwrap(),
        open
    );
    assert!(decode_for_peer::<IpcOpen>(&bytes, PeerKind::Network).is_err());
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["channel"], "admin");
    let reply = IpcOpenReply::Ready {
        version: PROTOCOL_VERSION,
    };
    assert_eq!(
        decode::<IpcOpenReply>(&encode(&reply).unwrap()).unwrap(),
        reply
    );
    let refused = IpcOpenReply::Refused(
        negotiate(Version { major: 7, minor: 0 })
            .unwrap_err()
            .into_error(),
    );
    assert_eq!(
        decode::<IpcOpenReply>(&encode(&refused).unwrap()).unwrap(),
        refused
    );
}

#[test]
fn cli_read_answer_names_the_broker() {
    let CliReply::Read { broker, .. } = &cli_replies()[6] else {
        panic!()
    };
    assert_eq!(broker, "local");
}

#[test]
fn resource_override_fields_are_optional_for_older_senders() {
    let CliRequest::Submit(mut submit) = cli_requests().remove(0) else {
        panic!()
    };
    let old = serde_json::to_value(&submit).unwrap();
    assert!(old.get("mem_mb").is_none() && old.get("cpu").is_none());
    let back: SubmitRequest = serde_json::from_value(old).unwrap();
    assert_eq!((back.mem_mb, back.cpu), (None, None));
    submit.mem_mb = Some(6144);
    submit.cpu = Some(4);
    let v = serde_json::to_value(&submit).unwrap();
    assert_eq!(
        (v["mem_mb"].as_u64(), v["cpu"].as_u64()),
        (Some(6144), Some(4))
    );
    assert_eq!(serde_json::from_value::<SubmitRequest>(v).unwrap(), submit);

    let mut spec = order_spec();
    let old = serde_json::to_value(&spec).unwrap();
    assert!(old.get("overrides").is_none());
    let back: OrderSpec = serde_json::from_value(old).unwrap();
    assert!(back.overrides.is_empty());
    spec.overrides = ResourceOverride {
        mem_mb: Some(6144),
        cpu: None,
    };
    let v = serde_json::to_value(&spec).unwrap();
    assert_eq!(v["overrides"], json!({ "mem_mb": 6144 }));
    assert_eq!(serde_json::from_value::<OrderSpec>(v).unwrap(), spec);
}

#[test]
fn order_labels_are_optional_both_ways() {
    let mut spec = order_spec();
    let old = serde_json::to_value(&spec).unwrap();
    assert!(old.get("labels").is_none(), "empty list not sent");
    let back: OrderSpec = serde_json::from_value(old).unwrap();
    assert!(back.labels.is_empty());
    spec.labels = vec!["release".into(), "work".into()];
    let v = serde_json::to_value(&spec).unwrap();
    assert_eq!(v["labels"], json!(["release", "work"]));
    assert_eq!(serde_json::from_value::<OrderSpec>(v).unwrap(), spec);
}

#[test]
fn service_memory_in_capabilities_is_optional_both_ways() {
    let v = serde_json::to_value(caps()).unwrap();
    assert!(v.get("service_mem_mb").is_none(), "empty map not sent");
    let old: WireCapabilities = serde_json::from_value(v.clone()).unwrap();
    assert!(old.service_mem_mb.is_empty());
    let mut new = caps();
    new.service_mem_mb.insert("db".into(), 2048);
    let back: WireCapabilities =
        serde_json::from_str(&serde_json::to_string(&new).unwrap()).unwrap();
    assert_eq!(back.service_mem_mb["db"], 2048);
}

#[test]
fn submit_and_order_args_are_optional_on_the_wire() {
    let CliRequest::Submit(mut submit) = cli_requests().remove(0) else {
        panic!()
    };
    assert!(submit.args.is_empty());
    let old = serde_json::to_value(&submit).unwrap();
    assert!(old.get("args").is_none());
    let back: SubmitRequest = serde_json::from_value(old).unwrap();
    assert!(back.args.is_empty());
    submit.args = vec![("target".into(), "a".into()), ("target".into(), "b".into())];
    let v = serde_json::to_value(&submit).unwrap();
    assert_eq!(v["args"], json!([["target", "a"], ["target", "b"]]));
    assert_eq!(serde_json::from_value::<SubmitRequest>(v).unwrap(), submit);

    let mut spec = order_spec();
    let old = serde_json::to_value(&spec).unwrap();
    assert!(old.get("args").is_none());
    assert!(serde_json::from_value::<OrderSpec>(old)
        .unwrap()
        .args
        .is_empty());
    spec.args = vec![("target".into(), "a".into())];
    let v = serde_json::to_value(&spec).unwrap();
    assert_eq!(v["args"], json!([["target", "a"]]));
    assert_eq!(serde_json::from_value::<OrderSpec>(v).unwrap(), spec);
}

#[test]
fn the_canceller_and_the_recent_filter_are_optional_both_ways() {
    let mut s = summary();
    let old = serde_json::to_value(&s).unwrap();
    assert!(
        old.get("cancelled_by").is_none(),
        "absent canceller not sent"
    );
    assert_eq!(
        serde_json::from_value::<JobSummary>(old)
            .unwrap()
            .cancelled_by,
        None
    );
    s.cancelled_by = Some("upgrade".into());
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v["cancelled_by"], "upgrade");
    assert_eq!(serde_json::from_value::<JobSummary>(v).unwrap(), s);

    let mut f = StatusFilter::default();
    let old = serde_json::to_value(&f).unwrap();
    assert!(old.get("recent").is_none());
    assert_eq!(
        serde_json::from_value::<StatusFilter>(old).unwrap().recent,
        None
    );
    f.recent = Some(RecentFilter {
        count: Some(5),
        since: None,
    });
    let v = serde_json::to_value(&f).unwrap();
    assert_eq!(v["recent"], json!({ "count": 5 }));
    assert_eq!(serde_json::from_value::<StatusFilter>(v).unwrap(), f);
    let none = RecentFilter::default();
    assert_eq!(none.effective_count(10), 10);
    let since = RecentFilter {
        count: None,
        since: Some(lr_core::Timestamp(1)),
    };
    assert_eq!(since.effective_count(10), STATUS_LIMIT_MAX);
    let big = RecentFilter {
        count: Some(1_000_000),
        since: None,
    };
    assert_eq!(big.effective_count(10), STATUS_LIMIT_MAX);
}

#[test]
fn programs_missing_is_optional_on_the_wire() {
    let mut c = caps();
    let v = serde_json::to_value(&c).unwrap();
    assert!(
        v.get("programs_missing").is_none(),
        "an empty set is not sent"
    );
    c.programs_missing = ["cargo".to_string()].into();
    let v = serde_json::to_value(&c).unwrap();
    assert_eq!(v["programs_missing"], json!(["cargo"]));
    assert_eq!(serde_json::from_value::<WireCapabilities>(v).unwrap(), c);
    let mut old = serde_json::to_value(caps()).unwrap();
    old.as_object_mut().unwrap().remove("programs_missing");
    let read: WireCapabilities = serde_json::from_value(old).unwrap();
    assert!(
        read.programs_missing.is_empty(),
        "a runner of an earlier version sends none"
    );
}

#[test]
fn a_capabilities_query_and_reply_of_an_earlier_minor_version_carry_no_start_now_fields() {
    let q: HubToBroker =
        serde_json::from_value(json!({"type": "capabilities_query", "req": 4})).unwrap();
    let HubToBroker::CapabilitiesQuery(q) = q else {
        panic!("a query")
    };
    assert_eq!(q.req, 4);
    assert!(q.probe.is_none());
    let r: BrokerToHub = serde_json::from_value(
        json!({"type": "capabilities_reply", "req": 4, "zone": "lan", "runners": []}),
    )
    .unwrap();
    let BrokerToHub::CapabilitiesReply(r) = r else {
        panic!("a reply")
    };
    assert_eq!(r.start_now, None);
    let v = serde_json::to_value(BrokerToHub::CapabilitiesReply(r)).unwrap();
    assert!(v.get("start_now").is_none());
    let v = serde_json::to_value(HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
        req: 4,
        probe: None,
        load_window_s: None,
        more_windows_s: Vec::new(),
    }))
    .unwrap();
    assert!(v.get("probe").is_none());
}

#[test]
fn a_start_now_answer_round_trips() {
    let v = serde_json::to_value(BrokerToHub::CapabilitiesReply(CapabilitiesReply {
        req: 9,
        zone: Zone::Remote,
        runners: Vec::new(),
        start_now: Some(true),
        refusal: None,
        load: None,
        more_loads: Vec::new(),
        leftover: None,
        wait: None,
    }))
    .unwrap();
    assert_eq!(v["start_now"], true);
    let back: BrokerToHub = serde_json::from_value(v).unwrap();
    assert!(matches!(
        back,
        BrokerToHub::CapabilitiesReply(CapabilitiesReply {
            start_now: Some(true),
            ..
        })
    ));
}

#[test]
fn a_refusal_in_a_capabilities_reply_round_trips_and_is_absent_from_older_brokers() {
    let v = serde_json::to_value(BrokerToHub::CapabilitiesReply(CapabilitiesReply {
        req: 9,
        zone: Zone::Remote,
        runners: Vec::new(),
        start_now: Some(false),
        refusal: Some(IntakeRefusal {
            code: ReasonCode::Rejected(RejectReason::SecretNotAllowed),
            detail: "secret x is not allowed".into(),
        }),
        load: None,
        more_loads: Vec::new(),
        leftover: None,
        wait: None,
    }))
    .unwrap();
    assert_eq!(v["refusal"]["code"], "rejected_secret_not_allowed");
    let back: BrokerToHub = serde_json::from_value(v).unwrap();
    let BrokerToHub::CapabilitiesReply(r) = back else {
        panic!("a reply")
    };
    assert_eq!(r.refusal.unwrap().detail, "secret x is not allowed");
    let old: BrokerToHub = serde_json::from_value(
        json!({"type": "capabilities_reply", "req": 4, "zone": "lan", "runners": []}),
    )
    .unwrap();
    let BrokerToHub::CapabilitiesReply(old) = old else {
        panic!("a reply")
    };
    assert_eq!(old.refusal, None);
}

#[test]
fn an_older_reader_takes_the_unmanaged_kind_as_unknown() {
    let kind = |s: &str| serde_json::from_value::<RunnerKind>(json!(s)).unwrap();
    assert_eq!(kind("unmanaged"), RunnerKind::Unmanaged);
    assert_eq!(kind("future"), RunnerKind::Unknown);
    let state = |s: &str| serde_json::from_value::<UnmanagedState>(json!(s)).unwrap();
    assert_eq!(state("held"), UnmanagedState::Held);
    assert_eq!(state("future"), UnmanagedState::Unknown);
    let unmanaged = |s: &str| serde_json::from_value::<UnmanagedKind>(json!(s)).unwrap();
    assert_eq!(unmanaged("actions"), UnmanagedKind::Actions);
    assert_eq!(unmanaged("future"), UnmanagedKind::Unknown);
}

#[test]
fn runner_info_without_unmanaged_parses() {
    let mut value = serde_json::to_value(runner_info()).unwrap();
    assert!(value.get("unmanaged").is_none());
    assert_eq!(
        serde_json::from_value::<RunnerInfo>(value.clone())
            .unwrap()
            .unmanaged,
        None
    );
    value["unmanaged"] = json!({
        "kind": "actions",
        "dir": null,
        "ttl_s": 60,
        "state": "idle",
        "held_since": null,
        "hooks_seen_at": null,
        "last_hook": null
    });
    let info: RunnerInfo = serde_json::from_value(value).unwrap();
    assert_eq!(info.unmanaged.unwrap().state, UnmanagedState::Idle);
}

#[test]
fn a_slot_denial_of_an_older_broker_is_not_a_release_and_a_plain_one_leaves_the_field_out() {
    let old = json!({ "type": "slot_denied", "name": "ci", "message": "unknown" });
    let msg = decode::<BrokerToHub>(old.to_string().as_bytes()).unwrap();
    match &msg {
        BrokerToHub::SlotDenied(d) => assert!(!d.released),
        other => panic!("expected slot_denied, got {other:?}"),
    }
    assert_eq!(serde_json::to_value(&msg).unwrap(), old);
}

#[test]
fn slot_messages_of_older_hooks_name_no_job_and_none_is_left_out() {
    for kind in ["slot_acquire", "slot_release"] {
        let old = json!({ "type": kind, "name": "ci" });
        let msg = decode::<HubToBroker>(old.to_string().as_bytes()).unwrap();
        match &msg {
            HubToBroker::SlotAcquire(a) => assert_eq!(a.job, None),
            HubToBroker::SlotRelease(r) => assert_eq!(r.job, None),
            other => panic!("expected a slot message, got {other:?}"),
        }
        assert_eq!(serde_json::to_value(&msg).unwrap(), old);
    }
}

#[test]
fn hello_without_the_field_parses() {
    let text = json!({
        "type": "hello",
        "version": serde_json::to_value(PROTOCOL_VERSION).unwrap(),
        "name": "hub",
        "capabilities": null,
    })
    .to_string();
    match decode::<HubToBroker>(text.as_bytes()).unwrap() {
        HubToBroker::Hello(h) => assert!(!h.slot_only),
        other => panic!("expected hello, got {other:?}"),
    }
}

#[test]
fn the_broker_load_is_optional_on_the_wire() {
    let q: HubToBroker =
        serde_json::from_value(json!({"type": "capabilities_query", "req": 4})).unwrap();
    let HubToBroker::CapabilitiesQuery(q) = q else {
        panic!("a query")
    };
    assert_eq!(q.load_window_s, None);
    let v = serde_json::to_value(HubToBroker::CapabilitiesQuery(q.clone())).unwrap();
    assert!(v.get("load_window_s").is_none());
    let v = serde_json::to_value(HubToBroker::CapabilitiesQuery(CapabilitiesQuery {
        load_window_s: Some(3600),
        more_windows_s: Vec::new(),
        ..q
    }))
    .unwrap();
    assert_eq!(v["load_window_s"], 3600);

    let old = json!({"type": "capabilities_reply", "req": 4, "zone": "lan", "runners": []});
    let BrokerToHub::CapabilitiesReply(mut r) = serde_json::from_value(old).unwrap() else {
        panic!("a reply")
    };
    assert_eq!(r.load, None);
    let v = serde_json::to_value(BrokerToHub::CapabilitiesReply(r.clone())).unwrap();
    assert!(v.get("load").is_none());
    r.load = Some(BrokerLoad {
        running: 2,
        own_running: vec![JobId("j1".into())],
        busy_ms: 90_000,
        runs: 3,
        fill_bp: 31,
        covered_s: 90,
    });
    let v = serde_json::to_value(BrokerToHub::CapabilitiesReply(r.clone())).unwrap();
    let BrokerToHub::CapabilitiesReply(back) = serde_json::from_value(v).unwrap() else {
        panic!("a reply")
    };
    assert_eq!(back.load, r.load);
}

#[test]
fn the_fields_of_the_balancing_stages_are_absent_from_and_ignored_by_older_peers() {
    let q: CapabilitiesQuery = serde_json::from_value(json!({"req": 1})).unwrap();
    assert!(q.more_windows_s.is_empty());
    let v = serde_json::to_value(&q).unwrap();
    assert!(v.get("more_windows_s").is_none());
    let r: CapabilitiesReply =
        serde_json::from_value(json!({"req": 1, "zone": "lan", "runners": []})).unwrap();
    assert!(r.more_loads.is_empty() && r.leftover.is_none());
    let v = serde_json::to_value(&r).unwrap();
    assert!(v.get("more_loads").is_none() && v.get("leftover").is_none());
    let mut v = serde_json::to_value(common::order_spec()).unwrap();
    assert!(v.get("runner_stages").is_none());
    v["runner_stages"] = json!([{"by": "zone", "order": ["remote", "lan", "local"]}]);
    let spec: OrderSpec = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(spec.runner_stages.len(), 1);
    assert_eq!(serde_json::to_value(&spec).unwrap(), v);
}

#[test]
fn the_wait_of_a_probe_is_absent_from_older_brokers() {
    let old =
        r#"{"type":"capabilities_reply","req":9,"zone":"remote","runners":[],"start_now":false}"#;
    let back: BrokerToHub = serde_json::from_str(old).unwrap();
    assert!(matches!(
        back,
        BrokerToHub::CapabilitiesReply(CapabilitiesReply { wait: None, .. })
    ));
}

#[test]
fn runner_info_of_an_older_broker_is_not_reconnecting() {
    let mut value = serde_json::to_value(runner_info()).unwrap();
    assert!(value.get("reconnecting").is_none());
    assert!(
        !serde_json::from_value::<RunnerInfo>(value.clone())
            .unwrap()
            .reconnecting
    );
    value["reconnecting"] = json!(true);
    assert!(
        serde_json::from_value::<RunnerInfo>(value)
            .unwrap()
            .reconnecting
    );
}
