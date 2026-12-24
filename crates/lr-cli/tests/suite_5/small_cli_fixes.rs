use clap::Parser;
use lr_cli::commands::args::{label_flag_hint, newer_release_hint};
use lr_cli::commands::Cli;

fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

#[test]
fn a_label_flag_on_a_job_command_is_told_to_be_as() {
    for command in ["submit", "run", "wait", "jobs", "cancel", "status", "log"] {
        let hint = label_flag_hint(&words(&["localrunner", command, "--label", "x"])).unwrap();
        assert!(
            hint.contains("--as <label>") && hint.contains(command),
            "{hint}"
        );
    }
    assert!(label_flag_hint(&words(&["localrunner", "jobs", "--label=x"])).is_some());
}

#[test]
fn other_commands_keep_their_own_label_flag() {
    assert_eq!(
        label_flag_hint(&words(&["localrunner", "profile", "check", "--label", "x"])),
        None
    );
    assert_eq!(
        label_flag_hint(&words(&["localrunner", "client", "add", "--label", "x"])),
        None
    );
    assert_eq!(
        label_flag_hint(&words(&["localrunner", "jobs", "--as", "x"])),
        None
    );
}

#[test]
fn an_empty_value_is_accepted_in_the_equals_form() {
    assert!(Cli::try_parse_from(["localrunner", "wait", "j1", "--as="]).is_ok());
    assert!(Cli::try_parse_from(["localrunner", "jobs", "--as="]).is_ok());
}

#[test]
fn an_unknown_flag_may_belong_to_a_newer_release() {
    let hint = newer_release_hint("0.20.0");
    assert!(hint.contains("newer release"), "{hint}");
    assert!(hint.contains("0.20.0"), "{hint}");
    assert!(hint.contains("localrunner upgrade"), "{hint}");
}

#[test]
fn the_binary_adds_the_release_hint_to_an_unknown_flag() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["status", "--no-such-flag-of-a-newer-release"])
        .output()
        .expect("the binary runs");
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains("unexpected argument '--no-such-flag-of-a-newer-release'"),
        "{err}"
    );
    assert!(err.contains("localrunner upgrade"), "{err}");
    assert!(err.contains(env!("CARGO_PKG_VERSION")), "{err}");
}

fn refused(args: &[&str]) -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(args)
        .output()
        .expect("the binary runs");
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(2), "{err}");
    err
}

#[test]
fn an_unknown_flag_shows_similar_flags_and_usage_before_the_release() {
    let err = refused(&["log", "j1", "--gerp", "x"]);
    let at = |needle: &str| {
        err.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {err}"))
    };
    assert!(
        at("unexpected argument '--gerp'") < at("similar flags: --grep"),
        "{err}"
    );
    assert!(at("similar flags: --grep") < at("Usage: "), "{err}");
    assert!(at("Usage: ") < at("newer release"), "{err}");
    assert!(err.contains("localrunner log"), "{err}");
    assert!(!err.contains("flags of "), "{err}");
    let last = err.trim_end().lines().last().unwrap();
    assert!(
        last.contains("newer release") && last.contains(env!("CARGO_PKG_VERSION")),
        "{err}"
    );
}

#[test]
fn an_unknown_flag_unlike_any_other_lists_the_flags_of_the_command() {
    let err = refused(&["--state-dir", "log", "history", "show", "--zzzzzzzz=1"]);
    assert!(
        err.contains("flags of `localrunner history show`: "),
        "{err}"
    );
    for flag in ["--broker", "--json", "--state-dir", "--config-dir"] {
        assert!(err.contains(flag), "{flag}: {err}");
    }
    for hidden in ["--help", "--elevated", "--since"] {
        assert!(!err.contains(hidden), "{hidden}: {err}");
    }
    assert!(!err.contains("similar flags"), "{err}");
}

#[test]
fn an_unknown_flag_before_the_command_is_judged_without_the_words_after_it() {
    for flag in ["--zzzzzzzz", "-z"] {
        let err = refused(&[flag, "log", "j1"]);
        assert!(err.contains("flags of `localrunner`: "), "{err}");
        assert!(err.contains("Usage: localrunner [OPTIONS]"), "{err}");
        assert!(!err.contains("--grep"), "{err}");
    }
}

#[test]
fn a_stray_argument_is_not_blamed_on_an_old_release() {
    let err = refused(&["jobs", "stray"]);
    assert!(err.contains("unexpected argument 'stray'"), "{err}");
    assert!(err.contains("Usage: "), "{err}");
    assert!(!err.contains("newer release"), "{err}");
    assert!(!err.contains("localrunner upgrade"), "{err}");
}

#[test]
fn the_label_hint_stays_the_more_specific_one() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["jobs", "--label", "x"])
        .output()
        .expect("the binary runs");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--as <label>"), "{err}");
    assert!(!err.contains("localrunner upgrade"), "{err}");
}
