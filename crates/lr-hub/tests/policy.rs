use lr_core::{
    ClientView, Declared, Endpoint, JobId, Order, QueueEntry, Requirements, Timestamp, Zone,
};
use lr_hub::{
    parse_hub_policy, BalanceMetric, BrokerStrategy, HubPolicy, OnExpire, ZoneOrder, ZoneQuery,
};

#[test]
fn empty_file_gives_the_defaults() {
    let p = parse_hub_policy("").unwrap();
    assert_eq!(p, HubPolicy::default());
    assert!(p.brokers.order.is_empty());
    assert_eq!(p.brokers.strategy, BrokerStrategy::First);
    assert_eq!(
        p.brokers.broker_zone_order,
        ZoneOrder::Ranked(vec![Zone::Local, Zone::Lan, Zone::Remote])
    );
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
strategy          = "least_loaded"
broker_zone_order = ["remote", "lan", "local"]
query_timeout_s   = 7
query_attempts    = 4
zone_query        = "all"
query_retry_s     = 9

[outbox]
ttl_hours = 48
on_expire = "keep"
"#,
    )
    .unwrap();
    assert_eq!(p.brokers.order, vec!["win-host", "linux-box"]);
    assert_eq!(p.brokers.strategy, BrokerStrategy::LeastLoaded);
    assert_eq!(
        p.brokers.broker_zone_order,
        ZoneOrder::Ranked(vec![Zone::Remote, Zone::Lan, Zone::Local])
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
        "[brokers]\nstrategy = \"random\"",
        "[brokers]\nzone_query = \"some\"",
        "[outbox]\non_expire = \"retry\"",
        "[brokers]\nbroker_zone_order = [\"local\", \"lan\"]",
        "[brokers]\nbroker_zone_order = [\"local\", \"lan\", \"lan\"]",
        "[brokers]\nbroker_zone_order = [\"local\", \"lan\", \"moon\"]",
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
                env: Default::default(),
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
fn zone_order_any_is_accepted() {
    let p = parse_hub_policy("[brokers]\nbroker_zone_order = \"any\"").unwrap();
    assert_eq!(p.brokers.broker_zone_order, ZoneOrder::Any);
    let e = parse_hub_policy("[brokers]\nbroker_zone_order = \"all\"")
        .unwrap_err()
        .to_string();
    assert!(e.contains("broker_zone_order"), "{e}");
}

#[test]
fn a_broker_rule_overrides_only_what_it_sets() {
    let p = parse_hub_policy(
        r#"
[brokers]
order = ["a", "b"]

[[brokers.rule]]
name = "heavy"
when = { mem_mb = { ge = 4096 } }
broker_zone_order = "any"
"#,
    )
    .unwrap();
    let heavy = p.brokers.preference(&entry(8192));
    assert_eq!(heavy.rule.as_deref(), Some("heavy"));
    assert_eq!(heavy.order, ["a", "b"]);
    assert_eq!(heavy.zone_order, &ZoneOrder::Any);
    assert_eq!(heavy.strategy, BrokerStrategy::First);
    let light = p.brokers.preference(&entry(1024));
    assert_eq!(light.rule, None);
    assert_eq!(
        light.zone_order,
        &ZoneOrder::Ranked(vec![Zone::Local, Zone::Lan, Zone::Remote])
    );
}

#[test]
fn the_first_matching_rule_wins_and_an_unnamed_one_has_its_number() {
    let p = parse_hub_policy(
        r#"
[[brokers.rule]]
when = { mem_mb = { ge = 4096 } }
order = ["big"]

[[brokers.rule]]
strategy = "least_loaded"
"#,
    )
    .unwrap();
    let heavy = p.brokers.preference(&entry(8192));
    assert_eq!(heavy.rule.as_deref(), Some("1"));
    assert_eq!(heavy.order, ["big"]);
    assert_eq!(heavy.strategy, BrokerStrategy::First);
    let light = p.brokers.preference(&entry(1024));
    assert_eq!(light.rule.as_deref(), Some("2"));
    assert!(light.order.is_empty());
    assert_eq!(light.strategy, BrokerStrategy::LeastLoaded);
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
        let text = format!("[[brokers.rule]]\nwhen = {when}\nstrategy = \"first\"");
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
    let rule = "[[brokers.rule]]\nname = \"x\"\nstrategy = \"first\"\n";
    let e = parse_hub_policy(&format!("{rule}{rule}"))
        .unwrap_err()
        .to_string();
    assert!(e.contains("`x`") && e.contains("1 and 2"), "{e}");
}

#[test]
fn a_rule_is_checked_like_the_defaults() {
    for text in [
        "[[brokers.rule]]\nstrategy = \"random\"",
        "[[brokers.rule]]\norder = [\"a\", \"a\"]",
        "[[brokers.rule]]\nbroker_zone_order = [\"local\"]",
        "[[brokers.rule]]\nname = \" \"\nstrategy = \"first\"",
        "[[brokers.rule]]\nwhen = { branch = \"main\" }\nstrategy = \"first\"",
        "[[brokers.rule]]\nwhen = { any = [] }\nstrategy = \"first\"",
    ] {
        assert!(parse_hub_policy(text).is_err(), "accepted: {text}");
    }
}

#[test]
fn balance_settings_parse() {
    let d = parse_hub_policy("").unwrap().brokers;
    assert_eq!(d.balance_metric, BalanceMetric::Fill);
    assert_eq!(d.balance_window_s, 86_400);
    for (text, metric) in [
        ("busy", BalanceMetric::Busy),
        ("runs", BalanceMetric::Runs),
        ("fill", BalanceMetric::Fill),
    ] {
        let p = parse_hub_policy(&format!(
            "[brokers]\nstrategy = \"balanced\"\nbalance_metric = \"{text}\""
        ))
        .unwrap();
        assert_eq!(p.brokers.strategy, BrokerStrategy::Balanced);
        assert_eq!(p.brokers.balance_metric, metric);
    }
    for (text, seconds) in [
        ("1m", 60),
        ("6h", 21_600),
        ("7d", 604_800),
        ("365d", 31_536_000),
    ] {
        let p = parse_hub_policy(&format!("[brokers]\nbalance_window = \"{text}\"")).unwrap();
        assert_eq!(p.brokers.balance_window_s, seconds, "{text}");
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
        let e = parse_hub_policy(&format!("[brokers]\nbalance_window = \"{text}\""))
            .unwrap_err()
            .to_string();
        assert!(e.contains("[brokers] balance_window"), "{text}: {e}");
    }
    let e = parse_hub_policy("[brokers]\nbalance_metric = \"load\"")
        .unwrap_err()
        .to_string();
    assert!(e.contains("[brokers] balance_metric"), "{e}");
}

#[test]
fn a_rule_takes_the_balanced_strategy_but_not_its_settings() {
    let p = parse_hub_policy("[[brokers.rule]]\nstrategy = \"balanced\"").unwrap();
    assert_eq!(p.brokers.rules[0].strategy, Some(BrokerStrategy::Balanced));
    for key in ["balance_metric = \"runs\"", "balance_window = \"6h\""] {
        let text = format!("[[brokers.rule]]\nstrategy = \"balanced\"\n{key}");
        let e = parse_hub_policy(&text).unwrap_err().to_string();
        assert!(e.contains("balance_"), "{e}");
    }
}
