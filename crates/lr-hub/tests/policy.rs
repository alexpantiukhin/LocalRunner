use lr_core::{
    ClientView, Declared, Endpoint, JobId, Measure, Order, Prefer, QueueEntry, Requirements,
    ResourceStage, RunnerStage, Timestamp, ZoneRanking,
};
use lr_hub::{parse_hub_policy, HubPolicy, LoadMetric, LoadStage, OnExpire, Stage, ZoneQuery};

fn zones(steps: &[&str]) -> Stage {
    let steps: Vec<String> = steps.iter().map(|s| s.to_string()).collect();
    Stage::Zone(ZoneRanking::parse(&steps).unwrap())
}

fn resources(prefer: Prefer, measure: Measure, step: Option<u64>) -> Stage {
    Stage::Resources(ResourceStage {
        prefer,
        measure,
        step,
    })
}

fn load(metric: LoadMetric, window_s: u64, step: Option<u64>) -> Stage {
    Stage::Load(LoadStage {
        metric,
        window_s,
        step,
    })
}

fn nearest() -> Stage {
    zones(&["local", "lan", "remote"])
}

fn refused(text: &str) -> String {
    parse_hub_policy(text)
        .err()
        .unwrap_or_else(|| panic!("accepted: {text}"))
        .to_string()
}

#[test]
fn empty_file_gives_the_defaults() {
    let p = parse_hub_policy("").unwrap();
    assert_eq!(p, HubPolicy::default());
    assert!(p.brokers.order.is_empty());
    assert_eq!(p.brokers.stages, None);
    assert_eq!(p.brokers.preference(&entry(1)).stages[..], [nearest()]);
    assert_eq!(p.brokers.query_timeout_s, 3);
    assert_eq!(p.brokers.query_attempts, 3);
    assert_eq!(p.brokers.zone_query, ZoneQuery::Sequential);
    assert_eq!(p.brokers.query_retry_s, 5);
    assert_eq!(p.outbox.ttl_hours, 24);
    assert_eq!(p.outbox.on_expire, OnExpire::Fail);
}

#[test]
fn every_key_of_the_spec_example_is_read() {
    let p = parse_hub_policy(
        r#"
[brokers]
order             = ["win-host", "linux-box"]
query_timeout_s   = 7
query_attempts    = 4
zone_query        = "all"
query_retry_s     = 9

[[brokers.stage]]
by    = "zone"
order = ["remote+lan", "local"]

[[brokers.stage]]
by      = "resources"
prefer  = "smallest"
measure = "memory"
step    = 4096

[[brokers.stage]]
by     = "load"
metric = "jobs"

[[brokers.stage]]
by     = "load"
metric = "busy"
window = "6h"
step   = "10m"

[outbox]
ttl_hours = 48
on_expire = "keep"
"#,
    )
    .unwrap();
    assert_eq!(p.brokers.order, vec!["win-host", "linux-box"]);
    assert_eq!(
        p.brokers.stages,
        Some(vec![
            zones(&["remote+lan", "local"]),
            resources(Prefer::Smallest, Measure::Memory, Some(4096)),
            load(LoadMetric::Jobs, 86_400, None),
            load(LoadMetric::Busy, 21_600, Some(600)),
        ])
    );
    assert_eq!(
        (
            p.brokers.query_timeout_s,
            p.brokers.query_attempts,
            p.brokers.query_retry_s
        ),
        (7, 4, 9)
    );
    assert_eq!(p.brokers.zone_query, ZoneQuery::All);
    assert_eq!(p.outbox.ttl_hours, 48);
    assert_eq!(p.outbox.on_expire, OnExpire::Keep);
}

#[test]
fn unknown_key_or_table_is_refused_with_its_name_and_line() {
    let e = parse_hub_policy("[brokers]\nordr = []\n")
        .unwrap_err()
        .to_string();
    assert!(e.contains("ordr") && e.contains("line 2"), "{e}");
    let e = parse_hub_policy("[queue]\n").unwrap_err().to_string();
    assert!(e.contains("queue"), "{e}");
}

#[test]
fn unknown_values_are_refused() {
    for text in [
        "[brokers]\nzone_query = \"some\"",
        "[outbox]\non_expire = \"retry\"",
        "[brokers]\norder = [\"a\", \"a\"]",
        "[brokers]\nquery_timeout_s = 0",
        "[brokers]\nquery_attempts = 0",
        "[brokers]\nquery_timeout_s = 3601",
        "[outbox]\nttl_hours = 0",
        "[outbox]\nttl_hours = 8761",
    ] {
        assert!(parse_hub_policy(text).is_err(), "accepted: {text}");
    }
}

#[test]
fn bounds_are_inclusive() {
    let p = parse_hub_policy(
        "[brokers]\nquery_timeout_s = 3600\nquery_retry_s = 0\nquery_attempts = 100\n[outbox]\nttl_hours = 8760",
    )
    .unwrap();
    assert_eq!(p.brokers.query_timeout_s, 3600);
    assert_eq!(p.brokers.query_retry_s, 0);
    assert_eq!(p.brokers.query_attempts, 100);
    assert_eq!(p.outbox.ttl_hours, 8760);
    assert!(parse_hub_policy("[brokers]\nquery_attempts = 101").is_err());
}

fn entry(mem_mb: u64) -> QueueEntry {
    QueueEntry {
        order: Order {
            job: JobId("j".into()),
            requirements: Requirements {
                platform: None,
                timeout_s: 600,
                mem_mb,
                cpu: 1,
                disk_mb: 0,
                programs: Vec::new(),
                tags: Default::default(),
                exclusive: Default::default(),
                services: Vec::new(),
                secrets: Default::default(),
                cache: Vec::new(),
                zones: None,
                commands: Default::default(),
                variant_gate: Default::default(),
                variant_programs: Vec::new(),
                exclusive_dir: None,
                env: Default::default(),
                hub_values: Vec::new(),
                scaling: None,
            },
            enqueued_at: Timestamp(0),
            declared: Declared::default(),
            wanted_priority: None,
            avoid: Default::default(),
            runner_stages: Vec::new(),
        },
        client: ClientView {
            key: String::new(),
            label: String::new(),
            machine_id: String::new(),
            endpoint: Endpoint::Ipc {
                os_user: String::new(),
            },
        },
        accepted_at: Timestamp(0),
    }
}

#[test]
fn a_broker_rule_replaces_the_whole_stage_list_or_leaves_it() {
    let p = parse_hub_policy(
        r#"
[brokers]
order = ["a", "b"]
stage = [{ by = "zone", order = ["remote", "lan", "local"] }]

[[brokers.rule]]
name = "heavy"
when = { mem_mb = { ge = 4096 } }
stage = [{ by = "load", metric = "runs" }]

[[brokers.rule]]
order = ["c"]
"#,
    )
    .unwrap();
    let heavy = p.brokers.preference(&entry(8192));
    assert_eq!(heavy.rule.as_deref(), Some("heavy"));
    assert_eq!(heavy.order, ["a", "b"]);
    assert_eq!(heavy.stages[..], [load(LoadMetric::Runs, 86_400, None)]);
    let light = p.brokers.preference(&entry(1024));
    assert_eq!(light.rule.as_deref(), Some("2"));
    assert_eq!(light.order, ["c"]);
    assert_eq!(light.stages[..], [zones(&["remote", "lan", "local"])]);
}

#[test]
fn an_explicit_empty_list_leaves_only_the_order() {
    let p = parse_hub_policy("[brokers]\nstage = []").unwrap();
    assert_eq!(p.brokers.stages, Some(Vec::new()));
    assert!(p.brokers.preference(&entry(1)).stages.is_empty());
    let p = parse_hub_policy("[[brokers.rule]]\nstage = []").unwrap();
    assert!(p.brokers.preference(&entry(1)).stages.is_empty());
}

#[test]
fn only_configured_zone_and_resource_stages_reach_the_runners() {
    let sent = |text: &str| {
        let p = parse_hub_policy(text).unwrap();
        p.brokers.preference(&entry(1)).runner_stages()
    };
    assert!(sent("").is_empty());
    assert!(sent("[[brokers.rule]]\norder = [\"a\"]").is_empty());
    let stages = sent(
        r#"
[brokers]
stage = [
  { by = "load", metric = "jobs" },
  { by = "zone", order = ["local", "lan", "remote"] },
  { by = "resources", prefer = "largest", measure = "runners" },
  { by = "resources", prefer = "smallest", measure = "cpu" },
]
"#,
    );
    let cores = ResourceStage {
        prefer: Prefer::Smallest,
        measure: Measure::Cpu,
        step: None,
    };
    assert_eq!(
        stages,
        [
            RunnerStage::Zone {
                order: ZoneRanking::nearest_first()
            },
            RunnerStage::Resources(cores)
        ]
    );
}

#[test]
fn a_bad_stage_is_refused_with_its_number_and_key() {
    for (stage, says) in [
        (r#"by = "size""#, "expected zone, resources or load"),
        (r#"by = "zone""#, "order"),
        (
            r#"by = "zone", order = ["local", "lan"]"#,
            "each exactly once",
        ),
        (
            r#"by = "zone", order = ["local", "lan", "remote"], step = 1"#,
            "step",
        ),
        (r#"by = "resources", measure = "memory""#, "prefer"),
        (r#"by = "resources", prefer = "smallest""#, "measure"),
        (
            r#"by = "resources", prefer = "least", measure = "cpu""#,
            "smallest or largest",
        ),
        (
            r#"by = "resources", prefer = "smallest", measure = "disk""#,
            "memory, cpu, fill or runners",
        ),
        (
            r#"by = "resources", prefer = "smallest", measure = "cpu", step = 0"#,
            "step",
        ),
        (
            r#"by = "resources", prefer = "smallest", measure = "cpu", step = "2h""#,
            "step",
        ),
        (r#"by = "load""#, "metric"),
        (
            r#"by = "load", metric = "wait""#,
            "jobs, busy, runs or fill",
        ),
        (r#"by = "load", metric = "jobs", window = "6h""#, "window"),
        (r#"by = "load", metric = "busy", step = 5"#, "step"),
        (
            r#"by = "load", metric = "fill", prefer = "smallest""#,
            "prefer",
        ),
    ] {
        let first = r#"{ by = "load", metric = "runs" }"#;
        let e = refused(&format!("[brokers]\nstage = [{first}, {{ {stage} }}]"));
        assert!(e.contains("stage 2") && e.contains(says), "{stage}: {e}");
        let e = refused(&format!(
            "[[brokers.rule]]\nname = \"x\"\nstage = [{first}, {{ {stage} }}]"
        ));
        assert!(
            e.contains("[[brokers.rule]] x: stage 2") && e.contains(says),
            "{stage}: {e}"
        );
    }
    let e = refused("[brokers]\nstage = [{ by = \"load\", metrics = \"runs\" }]");
    assert!(e.contains("metrics") && e.contains("line 2"), "{e}");
}

#[test]
fn zones_are_compared_by_one_stage_only() {
    let zone = r#"{ by = "zone", order = ["local", "lan", "remote"] }"#;
    let e = refused(&format!("[brokers]\nstage = [{zone}, {zone}]"));
    assert!(e.contains("stage 2"), "{e}");
}

#[test]
fn a_hub_rule_refuses_broker_judged_attributes() {
    for (name, when) in [
        ("client_label", r#"{ client_label = "ci" }"#),
        ("client_key", r#"{ not = { client_key = "k" } }"#),
        (
            "machine_id",
            r#"{ any = [{ machine_id = { prefix = "m" } }] }"#,
        ),
    ] {
        let text = format!("[[brokers.rule]]\nwhen = {when}\norder = [\"a\"]");
        let e = parse_hub_policy(&text).unwrap_err().to_string();
        assert!(e.contains(name) && e.contains("[[brokers.rule]]"), "{e}");
    }
}

#[test]
fn a_rule_that_sets_nothing_is_refused() {
    let e = parse_hub_policy("[[brokers.rule]]\nname = \"idle\"\nwhen = { cpu = 1 }")
        .unwrap_err()
        .to_string();
    assert!(e.contains("idle") && e.contains("[[brokers.rule]]"), "{e}");
}

#[test]
fn repeated_rule_names_are_refused() {
    let rule = "[[brokers.rule]]\nname = \"x\"\norder = [\"a\"]\n";
    let e = parse_hub_policy(&format!("{rule}{rule}"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("`x`") && e.contains("1 and 2"), "{e}");
}

#[test]
fn a_rule_is_checked_like_the_defaults() {
    for text in [
        "[[brokers.rule]]\norder = [\"a\", \"a\"]",
        "[[brokers.rule]]\nname = \" \"\norder = [\"a\"]",
        "[[brokers.rule]]\nwhen = { branch = \"main\" }\norder = [\"a\"]",
        "[[brokers.rule]]\nwhen = { any = [] }\norder = [\"a\"]",
    ] {
        assert!(parse_hub_policy(text).is_err(), "accepted: {text}");
    }
}

#[test]
fn a_window_is_a_period() {
    let stage = |window: &str| {
        format!(
            "[brokers]\nstage = [{{ by = \"load\", metric = \"fill\", window = \"{window}\" }}]"
        )
    };
    for (text, seconds) in [
        ("1m", 60),
        ("6h", 21_600),
        ("7d", 604_800),
        ("365d", 31_536_000),
    ] {
        let p = parse_hub_policy(&stage(text)).unwrap();
        assert_eq!(
            p.brokers.stages,
            Some(vec![load(LoadMetric::Fill, seconds, None)]),
            "{text}"
        );
    }
    for text in [
        "6",
        "0h",
        "",
        "h",
        "+6h",
        "1.5h",
        "6s",
        "366d",
        "99999999999999999d",
    ] {
        let e = refused(&stage(text));
        assert!(e.contains("window"), "{text}: {e}");
    }
}

#[test]
fn a_removed_key_is_refused_with_the_equivalent_stages() {
    let zone = r#"{ by = "zone", order = ["local", "lan", "remote"] }"#;
    for (old, key, stages) in [
        ("strategy = \"first\"", "strategy", format!("[{zone}]")),
        (
            "strategy = \"least_loaded\"",
            "strategy",
            format!(
                r#"[{zone}, {{ by = "resources", prefer = "largest", measure = "runners" }}]"#
            ),
        ),
        (
            "strategy = \"balanced\"",
            "strategy",
            format!(
                r#"[{zone}, {{ by = "load", metric = "jobs" }}, {{ by = "load", metric = "fill", window = "24h" }}]"#
            ),
        ),
        (
            "strategy = \"balanced\"\nbalance_metric = \"busy\"\nbalance_window = \"7d\"\nbroker_zone_order = [\"remote\", \"lan\", \"local\"]",
            "strategy, balance_metric, balance_window, broker_zone_order",
            r#"[{ by = "zone", order = ["remote", "lan", "local"] }, { by = "load", metric = "jobs" }, { by = "load", metric = "busy", window = "7d" }]"#.to_string(),
        ),
        ("broker_zone_order = \"any\"", "broker_zone_order", "[]".to_string()),
    ] {
        let e = refused(&format!("[brokers]\n{old}"));
        assert!(e.contains(&format!("[brokers] {key}")), "{old}: {e}");
        assert!(e.contains(&format!("stage = {stages}\n")), "{old}: {e}");
        let equivalent = parse_hub_policy(&format!("[brokers]\nstage = {stages}"));
        assert!(equivalent.is_ok(), "{stages}: {equivalent:?}");
        let typed = stages.replace('"', "'");
        assert!(
            e.contains(&format!("localrunner policy set-broker-stages \"{typed}\"")),
            "{old}: {e}"
        );
    }
}

#[test]
fn a_removed_key_of_a_rule_is_refused_with_the_stages_of_the_rule() {
    let e = refused(
        r#"
[brokers]
broker_zone_order = ["remote", "lan", "local"]

[[brokers.rule]]
name = "heavy"
order = ["a"]
strategy = "least_loaded"

[[brokers.rule]]
broker_zone_order = "any"

[[brokers.rule]]
order = ["b"]
"#,
    );
    let remote = r#"{ by = "zone", order = ["remote", "lan", "local"] }"#;
    let most = r#"{ by = "resources", prefer = "largest", measure = "runners" }"#;
    assert!(e.contains("[brokers] broker_zone_order"), "{e}");
    assert!(e.contains("[[brokers.rule]] heavy: strategy"), "{e}");
    assert!(e.contains("[[brokers.rule]] 2: broker_zone_order"), "{e}");
    assert!(
        e.contains(&format!(
            "[[brokers.rule]] heavy: stage = [{remote}, {most}]\n"
        )),
        "{e}"
    );
    assert!(e.contains("[[brokers.rule]] 2: stage = []\n"), "{e}");
    assert!(!e.contains("[[brokers.rule]] 3"), "{e}");
    assert!(e.contains(" --rule heavy \"[{ by = 'zone'"), "{e}");
    assert!(e.contains(" --rule-number 2 \"[]\""), "{e}");
}

#[test]
fn the_stages_of_a_rule_with_a_removed_key_start_from_the_new_list() {
    let e = refused(
        r#"
[brokers]
stage = [{ by = "zone", order = ["lan+remote", "local"] }, { by = "load", metric = "runs", window = "6h" }]

[[brokers.rule]]
broker_zone_order = ["remote", "lan", "local"]
"#,
    );
    assert!(!e.contains("[brokers] stage"), "{e}");
    assert!(
        e.contains(
            r#"[[brokers.rule]] 1: stage = [{ by = "zone", order = ["remote", "lan", "local"] }, { by = "load", metric = "runs", window = "6h" }]"#
        ),
        "{e}"
    );
}

#[test]
fn a_list_compares_at_most_eight_windows() {
    let stages = |count: u64| {
        let of = |h: u64| format!(r#"{{ by = "load", metric = "runs", window = "{h}h" }}"#);
        let list: Vec<String> = (1..=count).map(of).collect();
        let jobs = r#"{ by = "load", metric = "jobs" }"#;
        format!("[{jobs}, {}, {}]", list.join(", "), of(1))
    };
    let p = parse_hub_policy(&format!("[brokers]\nstage = {}", stages(8))).unwrap();
    assert_eq!(p.brokers.stages.unwrap().len(), 10);
    for (head, at) in [
        ("[brokers]", "[brokers]"),
        ("[[brokers.rule]]", "[[brokers.rule]] 1"),
    ] {
        let e = refused(&format!("{head}\nstage = {}", stages(9)));
        assert!(e.contains(&format!("{at}: stage 10: window")), "{e}");
        assert!(e.contains("at most 8 different windows"), "{e}");
    }
}
