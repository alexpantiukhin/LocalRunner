mod common;

use common::*;
use lr_proto::*;
use serde_json::{json, Value};

fn keys(v: &Value) -> Vec<String> {
    v.as_object().unwrap().keys().cloned().collect()
}

#[test]
fn a_summary_of_an_older_peer_parses_and_empty_new_fields_are_not_sent() {
    let s = summary();
    let v = serde_json::to_value(&s).unwrap();
    for new in ["timeout_s", "github_run_url"] {
        assert!(
            !keys(&v).contains(&new.to_string()),
            "{new} not sent when empty"
        );
    }
    let old: JobSummary = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(old.timeout_s, None);
    assert_eq!(old.github_run_url, None);

    let mut newer = v;
    newer["timeout_s"] = json!(600);
    newer["github_run_url"] = json!("https://github.com/o/r/actions/runs/1");
    let parsed: JobSummary = serde_json::from_value(newer).unwrap();
    assert_eq!(parsed.timeout_s, Some(600));
    assert_eq!(
        parsed.github_run_url.as_deref(),
        Some("https://github.com/o/r/actions/runs/1")
    );
}

#[test]
fn the_time_at_the_cpu_quota_is_optional_on_the_wire() {
    let held = lr_core::CpuHeld {
        held_ms: 4_600,
        run_ms: 12_000,
        cores: 1.5,
    };
    let wire = json!({"held_ms": 4600, "run_ms": 12000, "cores": 1.5});

    let mut result = job_result(3);
    let old = serde_json::to_value(&result).unwrap();
    assert!(!keys(&old).contains(&"cpu_held".to_string()));
    assert_eq!(serde_json::from_value::<JobResult>(old).unwrap(), result);
    result.cpu_held = Some(held);
    let new = serde_json::to_value(&result).unwrap();
    assert_eq!(new["cpu_held"], wire);
    assert_eq!(serde_json::from_value::<JobResult>(new).unwrap(), result);

    let mut row = summary();
    let old = serde_json::to_value(&row).unwrap();
    assert!(!keys(&old).contains(&"cpu_held".to_string()));
    assert_eq!(serde_json::from_value::<JobSummary>(old).unwrap(), row);
    row.cpu_held = Some(held);
    let new = serde_json::to_value(&row).unwrap();
    assert_eq!(new["cpu_held"], wire);
    assert_eq!(serde_json::from_value::<JobSummary>(new).unwrap(), row);

    let exit = |cpu_held| CliReply::Exit {
        job: job(1),
        state: lr_core::JobState::Passed,
        exit_code: Some(0),
        reason: None,
        cpu_held,
    };
    let old = serde_json::to_value(exit(None)).unwrap();
    assert!(!old.to_string().contains("cpu_held"), "{old}");
    assert_eq!(serde_json::from_value::<CliReply>(old).unwrap(), exit(None));
    let new = serde_json::to_value(exit(Some(held))).unwrap();
    assert_eq!(
        serde_json::from_value::<CliReply>(new).unwrap(),
        exit(Some(held))
    );
}

#[test]
fn a_summary_with_a_branch_from_an_older_peer_still_parses() {
    let mut v = serde_json::to_value(summary()).unwrap();
    v["branch"] = json!("x");
    let parsed: JobSummary = serde_json::from_value(v).unwrap();
    let out = serde_json::to_value(&parsed).unwrap();
    assert!(!keys(&out).contains(&"branch".to_string()), "{out}");
}

#[test]
fn a_queue_item_and_a_dashboard_job_of_an_older_peer_parse_without_the_wait_code() {
    let item = json!({"summary": serde_json::to_value(summary()).unwrap(), "position": 1, "wait_reason": "busy"});
    let parsed: QueueItem = serde_json::from_value(item).unwrap();
    assert_eq!(parsed.wait_code, None);
    let v = serde_json::to_value(&parsed).unwrap();
    assert!(!keys(&v).contains(&"wait_code".to_string()));

    let detail = json!({
        "summary": serde_json::to_value(summary()).unwrap(), "note": null, "branch": null,
        "cwd": null, "os_user": null, "source": null, "github_run_url": null,
        "steps": [], "secrets": [], "cancelled_by": null, "wait_reason": null
    });
    let job = json!({"broker": "home", "list": "queued", "detail": detail});
    let parsed: DashboardJob = serde_json::from_value(job).unwrap();
    assert_eq!(parsed.wait_code, None);
    let v = serde_json::to_value(&parsed).unwrap();
    assert!(!keys(&v).contains(&"wait_code".to_string()));
}

#[test]
fn the_history_details_request_and_reply_round_trip() {
    let req = ReadRequest::HistoryDetails(HistoryFilter::default());
    let text = serde_json::to_string(&req).unwrap();
    assert_eq!(serde_json::from_str::<ReadRequest>(&text).unwrap(), req);
    let reply = ReadReply::Details {
        jobs: Vec::new(),
        next: Some("c1".into()),
        total: None,
        moved: None,
        selected: false,
    };
    let text = serde_json::to_string(&reply).unwrap();
    assert_eq!(serde_json::from_str::<ReadReply>(&text).unwrap(), reply);
}

#[test]
fn the_limit_mode_travels_and_a_newer_mode_reads_as_unknown() {
    let limits: WireLimits = serde_json::from_value(
        json!({"mode": "limit", "mem_headroom_pct": 125, "disk_headroom_pct": 125}),
    )
    .unwrap();
    assert_eq!(limits.mode, WireEnforce::Limit);
    assert_eq!(serde_json::to_value(limits).unwrap()["mode"], "limit");
    let newer: WireEnforce = serde_json::from_value(json!("squeeze")).unwrap();
    assert_eq!(newer, WireEnforce::Unknown);
}

#[test]
fn the_limit_capability_is_absent_from_older_runners_and_sent_only_when_set() {
    let old = serde_json::to_value(caps()).unwrap();
    assert!(!keys(&old).contains(&"enforce_limit".to_string()));
    let parsed: WireCapabilities = serde_json::from_value(old).unwrap();
    assert!(!parsed.enforce_limit);
    let mut new = caps();
    new.enforce_limit = true;
    let v = serde_json::to_value(&new).unwrap();
    assert_eq!(v["enforce_limit"], true);
    assert_eq!(serde_json::from_value::<WireCapabilities>(v).unwrap(), new);
}
#[test]
fn runner_capabilities_of_an_older_runner_have_no_os() {
    let mut caps = caps();
    caps.os = None;
    let v = serde_json::to_value(&caps).unwrap();
    assert!(!keys(&v).contains(&"os".to_string()));
    let old: WireCapabilities = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(old.os, None);
    let mut newer = v.clone();
    newer["os"] = json!("Debian GNU/Linux 12 (bookworm)");
    let parsed: WireCapabilities = serde_json::from_value(newer).unwrap();
    assert_eq!(parsed.os.as_deref(), Some("Debian GNU/Linux 12 (bookworm)"));
}

#[test]
fn runner_capabilities_of_an_older_runner_have_no_environment() {
    let mut caps = caps();
    caps.environment = None;
    let v = serde_json::to_value(&caps).unwrap();
    assert!(!keys(&v).contains(&"environment".to_string()));
    let old: WireCapabilities = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(old.environment, None);

    for (text, want) in [
        ("container", RunnerEnvironment::Container),
        ("host", RunnerEnvironment::Host),
        ("vm", RunnerEnvironment::Unknown),
    ] {
        let mut newer = v.clone();
        newer["environment"] = json!(text);
        let parsed: WireCapabilities = serde_json::from_value(newer).unwrap();
        assert_eq!(parsed.environment, Some(want), "{text}");
    }
}

#[test]
fn load_rows_of_an_older_peer_parse_without_the_fit_counts_and_none_are_sent() {
    let runner: RunnerLoad =
        serde_json::from_value(json!({"runner": "r", "mem_mb": 1024, "cpu": 2, "load": {}}))
            .unwrap();
    assert_eq!(runner.fits, None);
    assert!(!keys(&serde_json::to_value(&runner).unwrap()).contains(&"fits".to_string()));
    let row: GroupReport = serde_json::from_value(json!({"name": "r", "runs": 3})).unwrap();
    assert_eq!((row.only_here, row.any), (None, None));
    let sent = keys(&serde_json::to_value(&row).unwrap());
    assert!(!sent.contains(&"only_here".to_string()) && !sent.contains(&"any".to_string()));
}

#[test]
fn an_order_without_disk_retry_still_reads() {
    let spec = order_spec();
    let v = serde_json::to_value(&spec).unwrap();
    assert!(!keys(&v).contains(&"disk_retry".to_string()));
    let old: OrderSpec = serde_json::from_value(v).unwrap();
    assert_eq!(old.disk_retry, None);

    let back: Returned =
        serde_json::from_value(json!({"job": "j", "seq": 1, "code": "moved", "detail": null}))
            .unwrap();
    assert_eq!(back.runner, None);
    assert!(!keys(&serde_json::to_value(&back).unwrap()).contains(&"runner".to_string()));

    let retry: DiskRetry = serde_json::from_value(json!({})).unwrap();
    assert_eq!(retry, DiskRetry::default());
}

#[test]
fn bound_args_are_optional_on_the_wire() {
    let v = serde_json::to_value(order_spec()).unwrap();
    assert!(!keys(&v).contains(&"bound_args".to_string()), "{v}");
    let old: OrderSpec = serde_json::from_value(v).unwrap();
    assert!(old.bound_args.is_empty());

    let mut newer = order_spec();
    newer.bound_args = vec![("ref".into(), "main".into())];
    let parsed: OrderSpec = serde_json::from_value(serde_json::to_value(&newer).unwrap()).unwrap();
    assert_eq!(parsed, newer);
}

#[test]
fn runner_capabilities_of_an_older_runner_have_no_cache_free_space() {
    let v = serde_json::to_value(caps()).unwrap();
    assert!(!keys(&v).contains(&"cache_free_mb".to_string()));
    let old: WireCapabilities = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(old.cache_free_mb, None);
    let mut newer = v;
    newer["cache_free_mb"] = json!(68_000);
    let parsed: WireCapabilities = serde_json::from_value(newer).unwrap();
    assert_eq!(parsed.cache_free_mb, Some(68_000));
}

#[test]
fn the_exclusive_directory_is_optional_on_the_wire() {
    let mut needs = requirements();
    let old = serde_json::to_value(&needs).unwrap();
    assert!(!keys(&old).contains(&"exclusive_dir".to_string()));
    let read: lr_core::Requirements = serde_json::from_value(old).unwrap();
    assert_eq!(read, needs);
    needs.exclusive_dir = Some("/work/repo".into());
    let new = serde_json::to_value(&needs).unwrap();
    assert_eq!(new["exclusive_dir"], json!("/work/repo"));
    let read: lr_core::Requirements = serde_json::from_value(new).unwrap();
    assert_eq!(read, needs);

    let mut hello = welcome();
    let old = serde_json::to_value(&hello).unwrap();
    assert!(!keys(&old).contains(&"exclusive_dir".to_string()));
    assert_eq!(serde_json::from_value::<Welcome>(old).unwrap(), hello);
    hello.exclusive_dir = true;
    let new = serde_json::to_value(&hello).unwrap();
    assert_eq!(serde_json::from_value::<Welcome>(new).unwrap(), hello);
}

#[test]
fn the_programs_of_the_variants_are_optional_on_the_wire() {
    let mut needs = requirements();
    let old = serde_json::to_value(&needs).unwrap();
    assert!(!keys(&old).contains(&"variant_programs".to_string()));
    needs.variant_programs = vec![lr_core::VariantPrograms {
        when: lr_core::VariantWhen::default(),
        programs: Some(vec![lr_core::Program {
            name: "tool@0.6".into(),
            check: None,
        }]),
    }];
    let new = serde_json::to_value(&needs).unwrap();
    let read: lr_core::Requirements = serde_json::from_value(new).unwrap();
    assert_eq!(read, needs);

    let mut hello = welcome();
    let old = serde_json::to_value(&hello).unwrap();
    assert!(!keys(&old).contains(&"variant_programs".to_string()));
    assert_eq!(serde_json::from_value::<Welcome>(old).unwrap(), hello);
    hello.variant_programs = true;
    let new = serde_json::to_value(&hello).unwrap();
    assert_eq!(serde_json::from_value::<Welcome>(new).unwrap(), hello);
}

#[test]
fn the_hub_values_are_optional_on_the_wire() {
    let mut needs = requirements();
    let old = serde_json::to_value(&needs).unwrap();
    assert!(!keys(&old).contains(&"hub_values".to_string()));
    assert_eq!(
        serde_json::from_value::<lr_core::Requirements>(old).unwrap(),
        needs
    );
    needs.hub_values = vec!["mem_mb".into()];
    let new = serde_json::to_value(&needs).unwrap();
    assert_eq!(new["hub_values"], json!(["mem_mb"]));
    assert_eq!(
        serde_json::from_value::<lr_core::Requirements>(new).unwrap(),
        needs
    );
}
