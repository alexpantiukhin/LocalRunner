use lr_cli::commands::dry_run::{claims_line, document, exit_code, lines, masked};
use lr_core::{Identity, Requirements, Source, StepSpec, Timestamp};
use lr_obs::Redactor;
use lr_proto::{DryRunRunner, DryRunVerdict, OrderSpec, ReasonCode, RejectReason, WireCode};

fn requirements() -> Requirements {
    Requirements {
        platform: None,
        timeout_s: 600,
        mem_mb: 2048,
        cpu: 2,
        disk_mb: 0,
        programs: Vec::new(),
        tags: ["gpu".to_string()].into(),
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
    }
}

pub(crate) fn spec() -> OrderSpec {
    OrderSpec {
        profile: "unit".into(),
        requirements: requirements(),
        steps: vec![StepSpec {
            name: "test".into(),
            command: "cargo test --ref main".into(),
            timeout_s: 300,
            mem_mb: None,
            cpu: None,
            tags: None,
            secrets: Vec::new(),
            continue_on_failure: false,
            requires_env: Vec::new(),
        }],
        zone_steps: Default::default(),
        variants: Default::default(),
        enqueued_at: Timestamp(1),
        identity: Identity {
            label: "agent".into(),
            note: None,
            os_user: "u".into(),
            host: "h".into(),
            sender_pid: 1,
            sender_start: None,
            cwd: "/w".into(),
            worktree_root: None,
            repo_root: None,
            project: "p".into(),
            source: Source::Session,
        },
        code: WireCode::Own,
        wanted_priority: None,
        overrides: Default::default(),
        args: vec![("ref".into(), "main".into())],
        bound_args: Vec::new(),
        labels: Vec::new(),
        zones_default: false,
        disk_retry: None,
        runner_stages: Vec::new(),
    }
}

fn runners() -> Vec<DryRunRunner> {
    vec![
        DryRunRunner {
            broker: "local".into(),
            runner: Some("r1".into()),
            fits: true,
            note: "fits".into(),
            variant: None,
        },
        DryRunRunner {
            broker: "vps".into(),
            runner: Some("r2".into()),
            fits: false,
            note: "tag gpu is not declared".into(),
            variant: None,
        },
    ]
}

#[test]
fn a_dry_run_prints_the_arguments_steps_claims_runners_and_verdict() {
    let verdict = DryRunVerdict::Accepted {
        broker: "local".into(),
    };
    let text = lines(&spec(), &verdict, &runners(), &[], &Redactor::new(&[])).join("\n");
    for needle in [
        "nothing was queued",
        "profile: unit",
        "arguments: ref=main",
        "test: cargo test --ref main (timeout 300 s)",
        "memory 2048 MB, cpu 2",
        "tags gpu",
        "local:r1: fits",
        "vps:r2: does not fit: tag gpu is not declared",
        "verdict: accepted; the order would go to broker local",
    ] {
        assert!(text.contains(needle), "{needle}\n{text}");
    }
    assert_eq!(exit_code(&verdict), 0);
}

#[test]
fn a_refused_order_gives_exit_code_one_and_the_reason() {
    let verdict = DryRunVerdict::Refused {
        code: ReasonCode::Rejected(RejectReason::NoMatchingRunner),
        detail: "no matching runner".into(),
    };
    let text = lines(&spec(), &verdict, &runners(), &[], &Redactor::new(&[])).join("\n");
    assert!(
        text.contains("verdict: refused") && text.contains("no matching runner"),
        "{text}"
    );
    assert_eq!(exit_code(&verdict), 1);
    let waits = DryRunVerdict::Waits {
        reason: "brokers unavailable".into(),
    };
    assert_eq!(exit_code(&waits), 0);
}

#[test]
fn the_json_document_says_whether_the_order_would_be_accepted() {
    let verdict = DryRunVerdict::Accepted {
        broker: "local".into(),
    };
    let doc = document(&spec(), &verdict, &runners(), &[], &Redactor::new(&[]));
    assert_eq!(doc["dry_run"], true);
    assert_eq!(doc["accepted"], true);
    assert_eq!(doc["profile"], "unit");
    assert_eq!(doc["claims"]["mem_mb"], 2048);
    assert_eq!(doc["runners"][1]["fits"], false);
    assert_eq!(doc["verdict"]["verdict"], "accepted");
    assert!(claims_line(&requirements()).contains("timeout 600 s"));
}

#[test]
fn an_argument_with_a_sensitive_name_is_not_printed_back() {
    let mut given = spec();
    given.args = vec![("token".into(), "very secret 123".into())];
    given.steps[0].command = "deploy --with 'very secret 123'".into();
    let shown = masked(&given, &Redactor::new(&[]));
    assert_eq!(shown.args, [("token".to_string(), "***".to_string())]);
    assert_eq!(shown.steps[0].command, "deploy --with '***'");
}

#[test]
fn the_claims_line_shows_the_program_requirement_as_written() {
    let mut r = requirements();
    r.programs = vec![lr_core::Program {
        name: "tool@0.6".into(),
        check: None,
    }];
    assert!(claims_line(&r).contains("programs tool@0.6;"));
}

#[test]
fn a_dry_run_names_the_own_programs_of_a_variant() {
    let mut spec = spec();
    spec.variants = vec![lr_proto::OrderVariant {
        name: "mac".into(),
        when: Default::default(),
        programs: Some(vec![lr_core::Program {
            name: "python3".into(),
            check: None,
        }]),
        steps: spec.steps.clone(),
    }];
    let verdict = DryRunVerdict::Accepted {
        broker: "local".into(),
    };
    let text = lines(&spec, &verdict, &[], &[], &Redactor::new(&[]));
    assert!(
        text.contains(&"  variant mac: programs python3".to_string()),
        "{text:?}"
    );
    let v = document(&spec, &verdict, &[], &[], &Redactor::new(&[]));
    assert_eq!(
        v["claims"]["variant_programs"],
        serde_json::json!({ "mac": ["python3"] })
    );
}

#[test]
fn a_silent_broker_reads_no_answer_and_not_as_an_unfit_runner() {
    let silent = [DryRunRunner {
        broker: "lan-a".into(),
        runner: None,
        fits: false,
        note: "no answer".into(),
        variant: None,
    }];
    let verdict = DryRunVerdict::Waits {
        reason: "the brokers did not answer in 3 attempts: lan-a".into(),
    };
    let text = lines(&spec(), &verdict, &silent, &[], &Redactor::new(&[]));
    assert!(
        text.contains(&"  broker lan-a: no answer".to_string()),
        "{text:?}"
    );
}

const SETS_ENV: &str = "pwsh -NoProfile -Command \"$env:CARGO_TARGET_DIR='x'; cargo fmt --check\"";

fn accepted() -> DryRunVerdict {
    DryRunVerdict::Accepted {
        broker: "local".into(),
    }
}

#[test]
fn a_step_that_assigns_environment_variables_is_printed_in_full() {
    let mut given = spec();
    given.steps[0].command = SETS_ENV.into();
    let redactor = Redactor::new(&[]);
    let text = lines(&given, &accepted(), &[], &[], &redactor).join("\n");
    assert!(text.contains(SETS_ENV), "{text}");
    let doc = document(&given, &accepted(), &[], &[], &redactor);
    assert_eq!(doc["steps"][0]["command"], SETS_ENV, "{doc}");
}

#[test]
fn the_steps_of_every_zone_and_variant_are_printed_with_secret_values_masked() {
    let mut given = spec();
    given.args = vec![("token".into(), "very-secret-123".into())];
    let with = |command: &str| {
        let mut step = spec().steps[0].clone();
        step.command = command.into();
        vec![step]
    };
    given.zone_steps = [(lr_core::Zone::Lan, with("deploy-lan very-secret-123"))].into();
    given.variants = vec![lr_proto::OrderVariant {
        name: "win".into(),
        when: Default::default(),
        programs: None,
        steps: with("$env:X='very-secret-123'; run"),
    }];
    let redactor = Redactor::new(&[]);
    redactor.protect("declared-value-9");
    given.steps = with("echo declared-value-9 https://u:p4ssword@host/x");
    let shown = masked(&given, &redactor);
    let found = [DryRunRunner {
        broker: "local".into(),
        runner: Some("r1".into()),
        fits: true,
        note: "fits".into(),
        variant: Some("variant win".into()),
    }];
    let text = lines(&shown, &accepted(), &found, &[], &redactor).join("\n");
    for needle in [
        "steps (zone lan):",
        "deploy-lan ***",
        "steps (variant win):",
        "$env:X='***'; run",
        "local:r1: fits: fits; runs the steps of variant win",
    ] {
        assert!(text.contains(needle), "{needle}\n{text}");
    }
    let doc = document(&shown, &accepted(), &found, &[], &redactor).to_string();
    for hidden in ["very-secret-123", "declared-value-9"] {
        assert!(!text.contains(hidden), "{hidden}\n{text}");
        assert!(!doc.contains(hidden), "{hidden}\n{doc}");
    }
    assert!(
        doc.contains("variant win") && doc.contains("zone_steps"),
        "{doc}"
    );
}

#[test]
fn step_and_variant_names_are_masked_like_commands() {
    let mut given = spec();
    given.steps[0].name = "use-declared-value-9".into();
    given.variants = vec![lr_proto::OrderVariant {
        name: "win-declared-value-9".into(),
        when: Default::default(),
        programs: Some(Vec::new()),
        steps: given.steps.clone(),
    }];
    let redactor = Redactor::new(&[]);
    redactor.protect("declared-value-9");
    let found = [DryRunRunner {
        broker: "local".into(),
        runner: Some("r1".into()),
        fits: true,
        note: "fits".into(),
        variant: Some("variant win-declared-value-9".into()),
    }];
    let text = lines(&given, &accepted(), &found, &[], &redactor).join("\n");
    let doc = document(&given, &accepted(), &found, &[], &redactor).to_string();
    assert!(!text.contains("declared-value-9"), "{text}");
    assert!(!doc.contains("declared-value-9"), "{doc}");
    assert!(text.contains("steps (variant win-***):"), "{text}");
}

#[test]
fn a_value_that_is_not_a_declared_secret_is_not_masked_by_its_shape() {
    let command = "curl -H 'Authorization: Bearer abcdef123456' https://user:pass@example.com/x";
    let mut given = spec();
    given.steps[0].command = command.into();
    let redactor = Redactor::new(&[]);
    let text = lines(&masked(&given, &redactor), &accepted(), &[], &[], &redactor).join("\n");
    assert!(text.contains(command), "{text}");
    let doc = document(&given, &accepted(), &[], &[], &redactor);
    assert_eq!(doc["steps"][0]["command"], command, "{doc}");
}
