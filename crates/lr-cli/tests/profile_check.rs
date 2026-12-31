use lr_cli::commands::profile_cmd::{report, Machine, SecretAnswer};
use lr_cli::runner_config::SecretFrom;
use std::collections::BTreeMap;

const PROFILES: &str = r#"
[profile.build]
zones = ["local", "shared", "lan", "remote"]
command = "cargo build"
timeout_s = 60
secrets = ["registry_cred"]

[profile.plain]
zones = ["local", "shared", "lan", "remote"]
command = "true"
timeout_s = 5
"#;

const POLICY: &str = r#"
[[local_user]]
name = "alex"
label = "dev"

[[secrets.allow]]
label = "dev"
names = ["registry_cred"]
"#;

fn machine(label: &str, source: Option<SecretFrom>, set: fn(&str) -> bool) -> Machine {
    let mut sources = BTreeMap::new();
    if let Some(s) = source {
        sources.insert("registry_cred".to_string(), s);
    }
    Machine {
        policy: Some(lr_broker::policy::load(POLICY).unwrap()),
        label: label.into(),
        runners: vec![("r1".into(), sources)],
        env_set: set,
        answered: None,
    }
}

fn profiles() -> Vec<lr_core::Profile> {
    lr_core::parse_profiles(PROFILES).unwrap()
}

#[test]
fn a_secret_that_is_allowed_has_a_source_and_a_set_variable_passes() {
    let m = machine("dev", Some(SecretFrom::Env("PKG_CRED".into())), |_| true);
    let (lines, ok) = report(&profiles(), &m);
    let text = lines.join("\n");
    assert!(ok, "{text}");
    assert!(text.contains("as the variable REGISTRY_CRED"), "{text}");
    assert!(text.contains("allowed for the label \"dev\""), "{text}");
    assert!(text.contains("env:PKG_CRED, set in this shell"), "{text}");
    assert!(!text.contains("profile plain"), "{text}");
}

#[test]
fn every_problem_is_named_in_one_run_with_the_secret_and_the_fix() {
    let m = machine("agent", Some(SecretFrom::Env("PKG_CRED".into())), |_| false);
    let (lines, ok) = report(&profiles(), &m);
    let text = lines.join("\n");
    assert!(!ok);
    assert!(
        text.contains("NOT allowed for the label \"agent\""),
        "{text}"
    );
    assert!(text.contains("env:PKG_CRED is not set"), "{text}");
    let none = machine("dev", None, |_| true);
    let text = report(&profiles(), &none).0.join("\n");
    assert!(text.contains("no [secret.registry_cred]"), "{text}");
}

#[test]
fn an_unreadable_policy_is_said_not_guessed() {
    let mut m = machine("dev", Some(SecretFrom::Env("PKG_CRED".into())), |_| true);
    m.policy = None;
    let (lines, ok) = report(&profiles(), &m);
    assert!(ok);
    assert!(lines.join("\n").contains("policy: not checked"));
}

#[test]
fn a_file_source_is_checked_for_existence_and_never_read() {
    let dir = std::env::temp_dir().join(format!("lr-profile-file-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let present = dir.join("token");
    std::fs::write(&present, "fake-value-not-for-output").unwrap();
    let m = machine("dev", Some(SecretFrom::File(present.clone())), |_| false);
    let (lines, ok) = report(&profiles(), &m);
    let text = lines.join("\n");
    assert!(ok, "{text}");
    assert!(text.contains("exists (not read by this check)"), "{text}");
    assert!(!text.contains("fake-value-not-for-output"), "{text}");
    let m = machine("dev", Some(SecretFrom::File(dir.join("gone"))), |_| false);
    let (lines, ok) = report(&profiles(), &m);
    assert!(!ok);
    assert!(lines.join("\n").contains("does not exist"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn strict_turns_a_warning_into_a_failure() {
    use lr_cli::commands::profile_summary::Totals;
    let warned = Totals {
        profiles: 1,
        errors: 0,
        warnings: 2,
    };
    assert!(warned.passes(false));
    assert!(!warned.passes(true));
    let broken = Totals {
        profiles: 1,
        errors: 1,
        warnings: 0,
    };
    assert!(!broken.passes(false));
    let clean = Totals {
        profiles: 1,
        errors: 0,
        warnings: 0,
    };
    assert!(clean.passes(true));
}

#[test]
fn profile_check_takes_strict() {
    use clap::Parser;
    use lr_cli::commands::{args::ProfileAction, Cli, Command};
    let cli = Cli::try_parse_from(["localrunner", "profile", "check", "--strict"]).unwrap();
    match cli.command {
        Command::Profile {
            action: ProfileAction::Check { strict, .. },
        } => assert!(strict),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_unreadable_policy_takes_the_answer_of_the_broker() {
    let mut m = machine("dev", Some(SecretFrom::Env("PKG_CRED".into())), |_| true);
    m.policy = None;
    let answered = |allowed: &[&str]| {
        Some(SecretAnswer {
            label: "dev".into(),
            allowed: allowed.iter().map(|n| n.to_string()).collect(),
        })
    };
    m.answered = answered(&["registry_cred"]);
    let (lines, ok) = report(&profiles(), &m);
    let text = lines.join("\n");
    assert!(ok, "{text}");
    assert!(
        text.contains("policy: allowed for the label \"dev\""),
        "{text}"
    );
    m.answered = answered(&[]);
    let (lines, ok) = report(&profiles(), &m);
    let text = lines.join("\n");
    assert!(!ok, "{text}");
    assert!(text.contains("NOT allowed for the label \"dev\""), "{text}");
    m.label = "other".into();
    let text = report(&profiles(), &m).0.join("\n");
    assert!(text.contains("policy: not checked"), "{text}");
}
