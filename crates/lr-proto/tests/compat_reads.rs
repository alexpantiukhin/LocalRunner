use lr_proto::*;
use serde_json::{json, Value};
#[test]
fn history_mine_is_optional_for_older_senders() {
    let old = json!({"type": "history", "project": "p", "active_only": false});
    let ReadRequest::History(f) = serde_json::from_value::<ReadRequest>(old).unwrap() else {
        panic!()
    };
    assert!(!f.mine);
    let v = serde_json::to_value(ReadRequest::History(HistoryFilter::default())).unwrap();
    assert!(v.get("mine").is_none(), "{v}");
    let v = serde_json::to_value(ReadRequest::History(HistoryFilter {
        mine: true,
        ..HistoryFilter::default()
    }))
    .unwrap();
    assert_eq!(v["mine"], true);
}

#[test]
fn the_run_window_is_optional_on_the_wire() {
    let older: HistoryFilter = serde_json::from_value(json!({"active_only": false})).unwrap();
    assert_eq!((older.ran_since, older.ran_until), (None, None));
    let v = serde_json::to_value(HistoryFilter::default()).unwrap();
    assert!(
        v.get("ran_since").is_none() && v.get("ran_until").is_none(),
        "{v}"
    );
    let v = serde_json::to_value(HistoryFilter {
        ran_since: Some(lr_core::Timestamp(5)),
        ran_until: Some(lr_core::Timestamp(9)),
        ..HistoryFilter::default()
    })
    .unwrap();
    assert_eq!(
        (v["ran_since"].as_u64(), v["ran_until"].as_u64()),
        (Some(5), Some(9))
    );
}

#[test]
fn history_paging_fields_are_optional_on_the_wire() {
    let older: HistoryFilter = serde_json::from_value(json!({"active_only": false})).unwrap();
    assert_eq!(older.offset, None);
    let v = serde_json::to_value(HistoryFilter::default()).unwrap();
    assert!(v.get("offset").is_none(), "{v}");
    let v = serde_json::to_value(HistoryFilter {
        offset: Some(200),
        ..HistoryFilter::default()
    })
    .unwrap();
    assert_eq!(v["offset"], 200);

    let old_reply = json!({"type": "history", "jobs": [], "next": null});
    let ReadReply::History { total, .. } = serde_json::from_value(old_reply).unwrap() else {
        panic!("history")
    };
    assert_eq!(total, None, "an older broker sends no total");
    let v = serde_json::to_value(ReadReply::History {
        jobs: Vec::new(),
        next: None,
        total: None,
        moved: None,
        selected: false,
    })
    .unwrap();
    assert!(v.get("total").is_none(), "{v}");
    let v = serde_json::to_value(ReadReply::History {
        jobs: Vec::new(),
        next: None,
        total: Some(7),
        moved: None,
        selected: false,
    })
    .unwrap();
    assert_eq!(v["total"], 7);

    let old_status = json!({
        "type": "status", "running": [], "queue": [], "recent": [],
        "pool": {"used_mem_mb": 0, "total_mem_mb": 1, "used_cpu": 0, "total_cpu": 1},
        "next": null
    });
    let ReadReply::Status(s) = serde_json::from_value(old_status).unwrap() else {
        panic!("status")
    };
    assert_eq!(s.queue_total, None);
}

#[test]
fn the_priority_is_optional_on_the_wire() {
    let wire = |extra: Value| {
        let mut v = json!({
            "summary": {
                "job": "j", "client_label": "c", "state": "queued", "platform": null,
                "runner": null, "queued_at": 1, "started_at": null, "finished_at": null,
                "exit_code": null, "reason": null, "project": null, "label": null, "profile": null
            },
            "position": 1,
            "wait_reason": null
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    };
    let old: QueueItem = serde_json::from_value(wire(json!({}))).unwrap();
    assert_eq!(old.priority, None);
    let v = serde_json::to_value(&old).unwrap();
    assert!(v.get("priority").is_none(), "{v}");
    let new: QueueItem = serde_json::from_value(wire(json!({"priority": -3}))).unwrap();
    assert_eq!(new.priority, Some(-3));
}

#[test]
fn unfollow_is_unknown_to_an_older_broker_and_new_cli_messages_to_an_older_hub() {
    let v = serde_json::to_value(ReadRequest::Unfollow { req: 7 }).unwrap();
    assert_eq!(v, json!({"type": "unfollow", "req": 7}));
    let older: Value = json!({"type": "unfollow_all"});
    assert_eq!(
        serde_json::from_value::<ReadRequest>(older).unwrap(),
        ReadRequest::Unknown
    );
    let shutdown = encode(&CliRequest::Shutdown { source: None }).unwrap();
    assert_eq!(
        decode_for_peer::<CliRequest>(&shutdown, PeerKind::Ipc).unwrap(),
        CliRequest::Shutdown { source: None }
    );
    assert!(decode_for_peer::<CliRequest>(&shutdown, PeerKind::Network).is_err());
    let err = decode::<HubToBroker>(br#"{"type":"shutdown"}"#).unwrap_err();
    assert_eq!(err, DecodeError::NotOverNetwork("shutdown".into()));
}

#[test]
fn policy_reply_rules_are_optional_for_older_brokers_and_round_trip() {
    let old = json!({"type": "policy", "path": "p.toml", "warnings": []});
    let AdminReply::Policy { rules, .. } = serde_json::from_value::<AdminReply>(old).unwrap()
    else {
        panic!()
    };
    assert!(rules.is_empty());
    let none = AdminReply::Policy {
        path: "p.toml".into(),
        warnings: Vec::new(),
        rules: Vec::new(),
    };
    assert!(serde_json::to_value(&none).unwrap().get("rules").is_none());
    let some = AdminReply::Policy {
        path: "p.toml".into(),
        warnings: Vec::new(),
        rules: vec!["rule 1: when everyone".into()],
    };
    let back: AdminReply = serde_json::from_value(serde_json::to_value(&some).unwrap()).unwrap();
    assert_eq!(back, some);
}

#[test]
fn load_request_from_an_older_sender_without_filters_parses() {
    let parsed: ReadRequest = serde_json::from_value(json!({"type": "load"})).unwrap();
    assert_eq!(parsed, ReadRequest::Load(LoadFilter::default()));
    let v = serde_json::to_value(ReadRequest::Load(LoadFilter::default())).unwrap();
    for key in ["client", "runner", "since"] {
        assert!(v.get(key).is_none(), "{v}");
    }
}

#[test]
fn an_older_broker_answers_a_load_request_with_unknown() {
    let reply: ReadReply = serde_json::from_value(json!({"type": "unknown"})).unwrap();
    assert_eq!(reply, ReadReply::Unknown);
}

#[test]
fn a_load_view_without_the_fields_of_a_newer_minor_parses() {
    let view = LoadView {
        own_only: None,
        others: None,
        now: lr_core::Timestamp(9),
        since: lr_core::Timestamp(1),
        truncated: true,
        all: RunLoad::default(),
        runners: vec![],
        clients: vec![],
        rejected: None,
        pool: None,
    };
    let mut v = serde_json::to_value(&view).unwrap();
    v["from_a_newer_minor"] = json!(1);
    assert_eq!(serde_json::from_value::<LoadView>(v.clone()).unwrap(), view);
    v.as_object_mut().unwrap().remove("truncated");
    assert!(!serde_json::from_value::<LoadView>(v).unwrap().truncated);
}

#[test]
fn an_older_broker_says_nothing_about_others_in_its_figures() {
    let stats: StatsView = serde_json::from_value(json!({"profiles": [], "clients": []})).unwrap();
    assert_eq!((stats.own_only, stats.others), (None, None));
    let load: LoadView = serde_json::from_value(json!({"now": 9, "since": 1})).unwrap();
    assert_eq!((load.own_only, load.others), (None, None));
}

#[test]
fn the_fields_about_moves_and_the_cancel_text_are_optional_on_the_wire() {
    let older: HistoryFilter = serde_json::from_value(json!({"active_only": false})).unwrap();
    assert_eq!(older.moved, None);
    let v = serde_json::to_value(HistoryFilter::default()).unwrap();
    assert!(v.get("moved").is_none(), "{v}");
    let old_reply = json!({"type": "history_page", "offset": 0, "limit": 20, "total": 7});
    let page: HistoryPage = serde_json::from_value(old_reply).unwrap();
    assert!(!page.approximate);
    assert!(serde_json::to_value(page)
        .unwrap()
        .get("approximate")
        .is_none());
    for kind in ["history", "details"] {
        let old = json!({"type": kind, "jobs": [], "next": null, "total": 7});
        let reply: ReadReply = serde_json::from_value(old).unwrap();
        let (ReadReply::History { moved, .. } | ReadReply::Details { moved, .. }) = &reply else {
            panic!("{reply:?}")
        };
        assert_eq!(*moved, None, "an older broker does not count them");
        let v = serde_json::to_value(&reply).unwrap();
        assert!(v.get("moved").is_none(), "{v}");
    }
}

#[test]
fn the_text_search_of_the_history_leaves_the_profile_labels_out() {
    let run: JobSummary = serde_json::from_value(json!({
        "job": "j1", "client_label": "laptop", "state": "passed", "queued_at": 1,
        "project": "acme/app", "labels": ["release"]
    }))
    .unwrap();
    assert_eq!(run.labels, ["release"]);
    let found = |text: &str| {
        let search = HistorySelect {
            text: Some(text.into()),
            ..HistorySelect::default()
        };
        search.matches(&SearchedRun {
            summary: &run,
            source: None,
            cwd: None,
            note: None,
            wait_reason: None,
        })
    };
    assert_eq!((found("acme"), found("release")), (true, false));
}

#[test]
fn the_search_of_the_history_and_its_echo_are_optional_on_the_wire() {
    let older: HistoryFilter = serde_json::from_value(json!({"active_only": false})).unwrap();
    assert_eq!((older.search, older.jobs), (None, None));
    let v = serde_json::to_value(HistoryFilter::default()).unwrap();
    assert!(v.get("search").is_none() && v.get("jobs").is_none(), "{v}");
    let search = HistorySelect {
        zone: Some("local".into()),
        ..HistorySelect::default()
    };
    let v = serde_json::to_value(HistoryFilter {
        search: Some(Box::new(search.clone())),
        ..HistoryFilter::default()
    })
    .unwrap();
    assert_eq!(v["search"], json!({"broker": "", "zone": "local"}));
    let mut newer = v["search"].clone();
    newer["from_a_newer_minor"] = json!(1);
    assert_eq!(
        serde_json::from_value::<HistorySelect>(newer).unwrap(),
        search
    );
    for kind in ["history", "details"] {
        let old = json!({"type": kind, "jobs": [], "next": null, "total": 7});
        let mut reply: ReadReply = serde_json::from_value(old).unwrap();
        let v = serde_json::to_value(&reply).unwrap();
        assert!(v.get("selected").is_none(), "{v}");
        let (ReadReply::History { selected, .. } | ReadReply::Details { selected, .. }) =
            &mut reply
        else {
            panic!("{reply:?}")
        };
        assert!(!*selected, "an older broker does not narrow its answer");
        *selected = true;
        assert_eq!(serde_json::to_value(&reply).unwrap()["selected"], true);
    }
}

#[test]
fn a_stop_request_without_a_source_is_the_old_one_and_a_new_one_parses_as_old() {
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Old {
        Shutdown,
        Down { mode: DownMode },
    }
    let none: CliRequest = serde_json::from_value(json!({"type": "shutdown"})).unwrap();
    assert_eq!(none, CliRequest::Shutdown { source: None });
    assert_eq!(
        serde_json::to_value(AdminRequest::Shutdown { source: None }).unwrap(),
        json!({"type": "shutdown"})
    );
    let source = StopSource {
        command: "restart".into(),
        user: "ci".into(),
        pid: 7,
        dir: "/x".into(),
    };
    let sent = serde_json::to_value(CliRequest::Shutdown {
        source: Some(source.clone()),
    })
    .unwrap();
    assert_eq!(serde_json::from_value::<Old>(sent).unwrap(), Old::Shutdown);
    let sent = serde_json::to_value(RunnerControl::Down {
        mode: DownMode::Drain,
        reason: None,
        source: Some(source),
    })
    .unwrap();
    assert_eq!(
        serde_json::from_value::<Old>(sent).unwrap(),
        Old::Down {
            mode: DownMode::Drain
        }
    );
}
