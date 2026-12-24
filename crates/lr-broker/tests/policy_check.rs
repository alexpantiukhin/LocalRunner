mod common;

use common::{ok, HOST, SPEC_EXAMPLE};
use lr_broker::policy::{check, explain_rules, PolicyWarning};

fn warnings(text: &str) -> Vec<PolicyWarning> {
    check(&ok(text), &HOST)
}

fn has(ws: &[PolicyWarning], needle: &str) -> bool {
    ws.iter().any(|w| w.message.contains(needle))
}

#[test]
fn fully_shadowed_rule_warned_with_its_line() {
    let ws = warnings(
        "[[rule]]\nname = \"all\"\npriority = 1\n\n[[rule]]\nname = \"ci\"\nwhen = { client_label = \"ci\" }\npriority = 5\n",
    );
    let w = ws
        .iter()
        .find(|w| w.message.contains("never"))
        .expect("shadow warning");
    assert!(w.message.contains("rule ci"), "{w:?}");
    assert!(w.message.contains("all"), "{w:?}");
    assert_eq!(w.table.as_deref(), Some("rule"));
    assert_eq!(w.line, Some(5));
}

#[test]
fn rule_with_another_field_is_not_shadowed() {
    let ws = warnings(
        "[[rule]]\npriority = 1\n\n[[rule]]\nwhen = { client_label = \"ci\" }\npriority = 5\nweight = 2\n",
    );
    assert!(!has(&ws, "never"), "{ws:?}");
}

#[test]
fn narrower_earlier_rule_does_not_shadow() {
    let ws = warnings(
        "[[rule]]\nwhen = { client_label = \"ci\", source = \"github\" }\npriority = 1\n\n[[rule]]\nwhen = { client_label = \"ci\" }\npriority = 5\n",
    );
    assert!(!has(&ws, "never"), "{ws:?}");
}

#[test]
fn fields_covered_by_different_earlier_rules_shadow_together() {
    let ws = warnings(
        "[[rule]]\npriority = 1\n\n[[rule]]\nweight = 2\n\n[[rule]]\nwhen = { client_label = \"ci\" }\npriority = 5\nweight = 3\n",
    );
    assert!(has(&ws, "never"), "{ws:?}");
}

#[test]
fn smaller_memory_condition_shadows_larger_one() {
    let ws = warnings(
        "[[rule]]\nwhen = { client_label = \"ci\", min_mem_mb = 1024 }\npriority = 1\n\n[[rule]]\nwhen = { client_label = \"ci\", min_mem_mb = 4096 }\npriority = 2\n",
    );
    assert!(has(&ws, "never"), "{ws:?}");
}

#[test]
fn spec_example_rules_are_not_shadowed() {
    let ws = check(&ok(SPEC_EXAMPLE), &HOST);
    assert!(!has(&ws, "never"), "{ws:?}");
}

#[test]
fn rule_without_action_warned() {
    let ws = warnings("[[rule]]\nname = \"idle\"\nwhen = { client_label = \"ci\" }\n");
    assert!(has(&ws, "sets no"), "{ws:?}");
}

#[test]
fn memory_condition_above_the_pool_warned() {
    let ws = warnings(
        "[pool]\nmem_mb = 8192\ncpu = 4\n\n[[rule]]\nwhen = { client_label = \"ci\", min_mem_mb = 9000 }\npriority = 1\n",
    );
    assert!(has(&ws, "min_mem_mb"), "{ws:?}");
}

#[test]
fn reserves_covering_the_pool_warned() {
    let ws = warnings(
        "[pool]\nmem_mb = 8192\ncpu = 4\n\n[[rule]]\nwhen = { client_label = \"ci\" }\nreserve = { cpu = 2 }\n\n[[rule]]\nwhen = { client_label = \"night\" }\nreserve = { cpu = 2 }\n",
    );
    assert!(has(&ws, "reserve"), "{ws:?}");
    let fine = warnings(
        "[pool]\nmem_mb = 8192\ncpu = 4\n\n[[rule]]\nwhen = { client_label = \"ci\" }\nreserve = { cpu = 2 }\n",
    );
    assert!(!has(&fine, "reserve"), "{fine:?}");
}

#[test]
fn zero_running_quota_warned() {
    let ws =
        warnings("[[rule]]\nwhen = { client_label = \"guest\" }\nquota = { max_running = 0 }\n");
    assert!(has(&ws, "max_running = 0"), "{ws:?}");
}

#[test]
fn wide_network_range_warned() {
    for range in ["10.0.0.0/8", "0.0.0.0/0", "2001:db8::/32"] {
        let ws = warnings(&format!("[networks]\nall = [\"{range}\"]\n"));
        let w = ws
            .iter()
            .find(|w| w.table.as_deref() == Some("networks"))
            .unwrap_or_else(|| panic!("{range}: {ws:?}"));
        assert_eq!(w.key.as_deref(), Some("all"));
    }
    let ws = warnings("[networks]\nhome = [\"192.168.0.0/16\", \"fd00::/48\"]\n");
    assert!(
        ws.iter().all(|w| w.table.as_deref() != Some("networks")),
        "{ws:?}"
    );
}

#[test]
fn secrets_without_named_commands_warned() {
    let ws = warnings("[[secrets.allow]]\nlabel = \"ci\"\nnames = [\"key\"]\n");
    assert!(
        ws.iter()
            .any(|w| w.table.as_deref() == Some("secrets.allow")),
        "{ws:?}"
    );
    let named = warnings(
        "[[secrets.allow]]\nlabel = \"ci\"\nnames = [\"key\"]\n\n[[commands.client]]\nlabel = \"ci\"\nmode = \"named\"\n",
    );
    assert!(
        named
            .iter()
            .all(|w| w.table.as_deref() != Some("secrets.allow")),
        "{named:?}"
    );
    let all_named = warnings(
        "[[secrets.allow]]\nlabel = \"ci\"\nnames = [\"key\"]\n\n[commands]\ndefault = \"named\"\n",
    );
    assert!(all_named
        .iter()
        .all(|w| w.table.as_deref() != Some("secrets.allow")));
}

#[test]
fn shared_project_cache_warned() {
    let ws = warnings("[cache]\nshare = \"project\"\n");
    assert!(
        ws.iter().any(|w| w.table.as_deref() == Some("cache")),
        "{ws:?}"
    );
}

#[test]
fn shared_project_cache_with_a_named_client_is_warned_apart() {
    let share = "[cache]\nshare = \"project\"\n";
    let guest = "[[commands.client]]\nlabel = \"guest\"\nmode = \"named\"\n";
    assert!(!has(&warnings(share), "mode = \"named\""));
    assert!(!has(&warnings(guest), "share = \"project\""));
    let ws = warnings(&format!("{share}{guest}"));
    let w = ws
        .iter()
        .find(|w| w.message.contains("mode = \"named\""))
        .expect("named client warning");
    assert_eq!(w.table.as_deref(), Some("cache"));
    assert!(w.message.contains("declared"), "{w:?}");
    let all = warnings(&format!("{share}[commands]\ndefault = \"named\"\n"));
    assert!(has(&all, "limited to [commands]"), "{all:?}");
}

#[test]
fn full_visibility_warned() {
    let ws = warnings("[visibility]\nothers_orders = \"full\"\n");
    assert!(
        ws.iter().any(|w| w.table.as_deref() == Some("visibility")),
        "{ws:?}"
    );
}

#[test]
fn repeated_allow_label_warned() {
    let ws = warnings(
        "[[services.allow]]\nlabel = \"ci\"\nnames = [\"a\"]\n\n[[services.allow]]\nlabel = \"ci\"\nnames = [\"b\"]\n",
    );
    assert!(
        ws.iter()
            .any(|w| w.table.as_deref() == Some("services.allow")),
        "{ws:?}"
    );
}

#[test]
fn first_matching_allow_entry_decides() {
    let f = ok(
        "[[secrets.allow]]\nlabel = \"ci\"\nnames = [\"a\"]\n\n[[secrets.allow]]\nlabel = \"ci\"\nnames = [\"b\"]\n",
    );
    assert_eq!(f.secrets_allowed("ci"), ["a"]);
    assert!(f.secrets_allowed("agent").is_empty());
}

#[test]
fn first_matching_command_client_decides() {
    let f = ok(
        "[commands]\ndefault = \"any\"\n\n[[commands.client]]\nlabel = \"guest\"\nmode = \"named\"\n\n[[commands.client]]\nkey = \"k1\"\nmode = \"any\"\n",
    );
    assert_eq!(
        f.command_mode("k1", "guest"),
        lr_broker::policy::CommandMode::Named
    );
    assert_eq!(
        f.command_mode("k1", "agent"),
        lr_broker::policy::CommandMode::Any
    );
    assert_eq!(
        f.command_mode("k2", "agent"),
        lr_broker::policy::CommandMode::Any
    );
}

#[test]
fn default_file_has_no_warnings() {
    assert!(check(&ok(""), &HOST).is_empty());
}

#[test]
fn trim_without_a_timeout_maximum_warned() {
    let ws = warnings("[limits]\ntimeout_above_max = \"trim\"\n");
    assert!(
        ws.iter()
            .any(|w| w.key.as_deref() == Some("timeout_above_max")),
        "{ws:?}"
    );
    let with_max = warnings("[limits]\nmax_job_timeout_s = 600\ntimeout_above_max = \"trim\"\n");
    assert!(
        !with_max
            .iter()
            .any(|w| w.key.as_deref() == Some("timeout_above_max")),
        "{with_max:?}"
    );
}

#[test]
fn age_after_min_loads_and_warns() {
    let f = ok("[queue]\nage_after_min = 30\n");
    assert_eq!(f.queue.age_after_min, Some(30));
    let ws = check(&f, &HOST);
    let w = ws
        .iter()
        .find(|w| w.message == "[queue] age_after_min is no longer used")
        .expect("age_after_min warning");
    assert_eq!(w.table.as_deref(), Some("queue"));
    assert_eq!(w.key.as_deref(), Some("age_after_min"));
    assert!(!has(&warnings(""), "no longer used"));
}

#[test]
fn tree_rule_shadowed_by_equal_earlier_rule() {
    let when = r#"{ client_label = "ci", any = [{ project = "a" }, { project = "b" }] }"#;
    let ws = warnings(&format!(
        "[[rule]]\nwhen = {when}\npriority = 1\n\n[[rule]]\nname = \"dup\"\nwhen = {when}\npriority = 2\n"
    ));
    let w = ws
        .iter()
        .find(|w| w.message.contains("never"))
        .expect("shadow warning");
    assert!(w.message.contains("rule dup"), "{w:?}");
}

#[test]
fn broader_condition_with_terms_shadows() {
    let ws = warnings(
        "[[rule]]\nwhen = { client_label = \"ci\", mem_mb = { ge = 1024 } }\npriority = 1\n\n[[rule]]\nwhen = { client_label = \"ci\", mem_mb = { ge = 1024 }, project = \"p\" }\npriority = 2\n",
    );
    assert!(has(&ws, "never"), "{ws:?}");
}

#[test]
fn different_terms_do_not_shadow() {
    let ws = warnings(
        "[[rule]]\nwhen = { client_label = \"ci\", mem_mb = { ge = 1024 } }\npriority = 1\n\n[[rule]]\nwhen = { client_label = \"ci\", mem_mb = { ge = 4096 } }\npriority = 2\n",
    );
    assert!(!has(&ws, "never"), "{ws:?}");
}

#[test]
fn not_and_any_are_not_guessed() {
    let ws = warnings(
        "[[rule]]\nwhen = { client_label = \"ci\", not = { project = \"a\" } }\npriority = 1\n\n[[rule]]\nwhen = { client_label = \"ci\", project = \"b\" }\npriority = 2\n",
    );
    assert!(!has(&ws, "never"), "{ws:?}");
}

#[test]
fn memory_term_above_pool_warned() {
    for cond in [
        "mem_mb = { ge = 99999 }",
        "mem_mb = 99999",
        "mem_mb = { gt = 32768 }",
    ] {
        let ws = warnings(&format!(
            "[[rule]]\nwhen = {{ client_label = \"ci\", {cond} }}\npriority = 1\n"
        ));
        assert!(has(&ws, "is more than the pool"), "{cond}: {ws:?}");
    }
    let ws = warnings(
        "[[rule]]\nwhen = { client_label = \"ci\", mem_mb = { ge = 32768 } }\npriority = 1\n",
    );
    assert!(!has(&ws, "is more than the pool"), "{ws:?}");
}

#[test]
fn explain_rules_names_every_rule() {
    let f = ok(
        "[[rule]]\nname = \"ci-first\"\nwhen = { client_label = \"ci\" }\npriority = 100\n\n[[rule]]\nwhen = { client_label = \"ci\", project = { in = [\"a\", \"b\"] } }\npriority = -1\nreserve = { cpu = 2, mem_mb = 4096 }\nquota = { max_running = 3 }\nweight = 2\n",
    );
    assert_eq!(
        explain_rules(&f),
        [
            "rule 1 ci-first (line 1): when client_label = \"ci\"; priority 100",
            "rule 2 (line 6): when client_label = \"ci\", project in [\"a\", \"b\"]; priority -1; reserve cpu 2, mem_mb 4096; quota max_running 3; weight 2",
        ]
    );
}

#[test]
fn explain_rules_lists_the_runner_rules_after_the_others() {
    let f = ok(
        "[[rule]]\nname = \"ci-first\"\nwhen = { client_label = \"ci\" }\npriority = 100\n\n[[routing.rule]]\nname = \"big-box\"\nwhen = { project = \"x\" }\nrunner_order = [\"local:r2\", \"r3\"]\n\n[[routing.rule]]\nwhen = { mem_mb = { ge = 4096 } }\nrunner_order = [\"r1\"]\n",
    );
    assert_eq!(
        explain_rules(&f),
        [
            "rule 1 ci-first (line 1): when client_label = \"ci\"; priority 100",
            "runner rule 1 big-box: when project = \"x\"; runner_order [\"local:r2\", \"r3\"]",
            "runner rule 2: when mem_mb >= 4096; runner_order [\"r1\"]",
        ]
    );
}

#[test]
fn explain_rules_default_rule() {
    assert_eq!(
        explain_rules(&ok("")),
        ["rule 1 ci-first: when client_label = \"ci\"; priority 100"]
    );
}

#[test]
fn empty_label_of_a_secret_entry_is_warned_as_matching_only_unlabelled_clients() {
    let ws = warnings("[[secrets.allow]]\nlabel = \"\"\nnames = [\"registry_auth\"]\n");
    let w = ws
        .iter()
        .find(|w| w.message.contains("matches only clients without a label"))
        .expect("empty label warning");
    assert_eq!(w.table.as_deref(), Some("secrets.allow"));
    assert!(w.message.contains("not any client"), "{w:?}");
}

#[test]
fn empty_label_of_a_service_entry_is_warned_too() {
    let ws = warnings("[[services.allow]]\nlabel = \"\"\nnames = [\"db\"]\n");
    assert!(
        ws.iter()
            .any(|w| w.table.as_deref() == Some("services.allow")
                && w.message.contains("matches only clients without a label")),
        "{ws:?}"
    );
}

#[test]
fn a_named_label_is_not_warned_as_empty() {
    let ws = warnings("[[secrets.allow]]\nlabel = \"dev\"\nnames = [\"registry_auth\"]\n");
    assert!(!has(&ws, "without a label"), "{ws:?}");
}

#[test]
fn an_accepted_same_os_user_risk_silences_its_warning_and_is_listed() {
    use lr_broker::policy::{accepted_risk_lines, load};
    let secrets = "[[secrets.allow]]\nlabel = \"ci\"\nnames = [\"token\"]\n";
    let before = warnings(secrets);
    assert!(
        has(&before, "gets secrets but may run any command"),
        "{before:?}"
    );
    let accepted = format!("accepted_risks = [\"same-os-user\"]\n{secrets}");
    let file = ok(&accepted);
    assert!(file.accepts("same-os-user"));
    let after = check(&file, &HOST);
    assert!(
        !has(&after, "gets secrets but may run any command"),
        "{after:?}"
    );
    let lines = accepted_risk_lines(&file);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("accepted risk: same-os-user"),
        "{lines:?}"
    );
    let refused = load("accepted_risks = [\"anything\"]\n")
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("accepted_risks") && refused.contains("same-os-user"),
        "{refused}"
    );
}
