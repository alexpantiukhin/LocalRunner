use std::path::Path;
use std::process::{Command, Output};

const GOOD: &str = "[profile.unit]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test\"\ntimeout_s = 900\n";

fn check(dir: &Path, text: &str, extra: &[&str]) -> Output {
    let file = dir.join("profiles.toml");
    std::fs::write(&file, text).unwrap();
    Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["profile", "check", "--file"])
        .arg(&file)
        .args(extra)
        .env("LOCALRUNNER_STATE_DIR", dir.join("state"))
        .output()
        .expect("the binary runs")
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn a_good_file_prints_the_summary_then_the_secrets_report_and_exits_0() {
    let dir = crate::common::TempDir::new("good");
    let o = check(dir.path(), GOOD, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let text = out(&o);
    let summary = text
        .find("profile unit: no platforms, timeout 900 s")
        .unwrap_or_else(|| panic!("{text}"));
    let secrets = text
        .find("no profile asks for a secret")
        .unwrap_or_else(|| panic!("{text}"));
    assert!(summary < secrets);
}

#[test]
fn zero_profiles_fails() {
    let dir = crate::common::TempDir::new("zero");
    let o = check(dir.path(), "# nothing\n", &[]);
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("no profiles in"), "{}", out(&o));
}

#[test]
fn a_typo_section_warns_and_fails_on_zero_profiles() {
    let dir = crate::common::TempDir::new("typo");
    let o = check(
        dir.path(),
        "[profiles.x]\ncommand = \"true\"\ntimeout_s = 5\n",
        &[],
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(
        out(&o).contains("ignored top-level section [profiles]"),
        "{}",
        out(&o)
    );
    assert!(out(&o).contains("[profile.<name>]"));
}

#[test]
fn a_typo_section_next_to_a_good_profile_warns_and_exits_0() {
    let dir = crate::common::TempDir::new("typo-good");
    let text = format!("{GOOD}[profiles.x]\ncommand = \"true\"\ntimeout_s = 5\n");
    let o = check(dir.path(), &text, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(out(&o).contains("ignored top-level section [profiles]"));
}

#[test]
fn a_syntax_error_fails_with_the_parser_message_on_stderr() {
    let dir = crate::common::TempDir::new("syntax");
    let o = check(dir.path(), "[profile", &[]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("profiles.toml:"), "{}", err(&o));
}

#[test]
fn json_is_one_document() {
    let dir = crate::common::TempDir::new("json");
    let text =
        "[profile.unit]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test\"\ntimeout_s = 900\nplatforms = [\"linux\"]\n";
    let o = check(dir.path(), text, &["--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let v: serde_json::Value =
        serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", out(&o)));
    assert_eq!(v["profiles"][0]["platform_mode"], "with platforms");
    assert_eq!(v["ok"], true);
    assert_eq!(v["ignored_sections"], serde_json::json!([]));
    assert_eq!(v["secrets"]["ok"], true);
}

#[test]
fn json_for_zero_profiles_has_ok_false_and_exit_1() {
    let dir = crate::common::TempDir::new("json-zero");
    let o = check(dir.path(), "", &["--json"]);
    assert_eq!(o.status.code(), Some(1));
    let v: serde_json::Value =
        serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", out(&o)));
    assert_eq!(v["ok"], false);
}

#[test]
fn json_errors_go_to_stderr_and_stdout_stays_empty() {
    let dir = crate::common::TempDir::new("json-syntax");
    let o = check(dir.path(), "[profile", &["--json"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(o.stdout.is_empty());
    assert!(!err(&o).is_empty());
}

#[test]
fn an_unknown_profile_name_keeps_the_old_error() {
    let dir = crate::common::TempDir::new("unknown");
    let o = check(dir.path(), GOOD, &["unit2"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("no profile unit2 in"), "{}", err(&o));
}

#[test]
fn a_broken_profile_is_named_and_fails_the_check_while_the_good_one_is_listed() {
    let dir = crate::common::TempDir::new("one-broken");
    let text =
        format!("{GOOD}[profile.new]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\nbrand_new_key = 1\n");
    let o = check(dir.path(), &text, &[]);
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    let text = out(&o);
    assert!(text.contains("error: profile new cannot be used"), "{text}");
    assert!(text.contains("brand_new_key"), "{text}");
    assert!(text.contains("profile unit:"), "{text}");
}

#[test]
fn checking_the_good_profile_by_name_ignores_the_broken_one() {
    let dir = crate::common::TempDir::new("one-broken-by-name");
    let text =
        format!("{GOOD}[profile.new]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\nbrand_new_key = 1\n");
    assert_eq!(check(dir.path(), &text, &["unit"]).status.code(), Some(0));
    let o = check(dir.path(), &text, &["new"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("brand_new_key"), "{}", err(&o));
}

#[test]
fn profile_check_without_a_hub_falls_back_to_the_local_runners_and_says_so_in_one_line() {
    let dir = crate::common::TempDir::new("no-hub");
    let o = check(dir.path(), GOOD, &[]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let text = out(&o);
    let notes: Vec<&str> = text.lines().filter(|l| l.contains("hub")).collect();
    assert_eq!(
        notes,
        vec!["note: the hub is not running: only the variants are checked, against the runners of this installation (localrunner up starts it)"],
        "{text}"
    );
    let o = check(dir.path(), GOOD, &["--json"]);
    let v: serde_json::Value =
        serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", out(&o)));
    assert_eq!(v["runners"], serde_json::Value::Null);
    assert_eq!(
        v["note"],
        "the hub is not running: only the variants are checked, against the runners of this installation (localrunner up starts it)"
    );
}

#[test]
fn profile_check_takes_the_options_of_submit_that_change_requirements() {
    let dir = crate::common::TempDir::new("submit-options");
    let o = check(
        dir.path(),
        GOOD,
        &[
            "unit",
            "--platform",
            "linux",
            "--zones",
            "local,shared",
            "--arg",
            "a=b",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
}

#[test]
fn the_flags_of_the_run_are_taken_as_submit_takes_them() {
    let dir = crate::common::TempDir::new("run-flags");
    let o = check(
        dir.path(),
        GOOD,
        &["--timeout", "60", "--mem", "2g", "--cpu", "2"],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let bad = check(dir.path(), GOOD, &["--mem", "lots"]);
    assert_eq!(bad.status.code(), Some(2), "{}", err(&bad));
    assert!(err(&bad).contains("is not a memory size"), "{}", err(&bad));
    let zero = check(dir.path(), GOOD, &["--cpu", "0"]);
    assert_eq!(zero.status.code(), Some(2), "{}", err(&zero));
}

const LISTED: &str = "[profile.p]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\nplatforms = [\"linux\"]\n[profile.p.platform.ios]\ncommand = \"true\"\n";

#[test]
fn an_unlisted_platform_fails_the_check_and_names_the_listed_ones_once() {
    let dir = crate::common::TempDir::new("platform-refused");
    let o = check(dir.path(), LISTED, &["p", "--platform", "bogus"]);
    assert_eq!(o.status.code(), Some(1), "{}", err(&o));
    let text = out(&o);
    let lines: Vec<&str> = text.lines().filter(|l| l.contains("bogus")).collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert!(
        lines[0].contains("does not support platform `bogus`")
            && lines[0].contains("it lists ios, linux"),
        "{text}"
    );
    let o = check(dir.path(), LISTED, &["p", "--platform", "bogus", "--json"]);
    assert_eq!(o.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert!(
        v["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["check"] == "platform"
                && p["message"].as_str().unwrap().contains("ios, linux"))
    );
}

#[test]
fn a_listed_platform_passes_without_a_platform_note() {
    let dir = crate::common::TempDir::new("platform-listed");
    let o = check(dir.path(), LISTED, &["p", "--platform", "ios"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(!out(&o).contains("lists no platforms"), "{}", out(&o));
}

#[test]
fn a_platform_on_a_profile_without_platforms_prints_the_note_and_passes() {
    let dir = crate::common::TempDir::new("platform-note");
    let o = check(dir.path(), GOOD, &["unit", "--platform", "bogus"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        out(&o).contains("note: profile unit lists no platforms: --platform bogus is matched against the platform label of the runners as is"),
        "{}",
        out(&o)
    );
    let o = check(dir.path(), GOOD, &["unit", "--platform", "bogus", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["platform_notes"].as_array().unwrap().len(), 1);
}

#[test]
fn the_help_of_platform_says_what_it_takes_on_submit_run_and_check() {
    for args in [
        ["submit", "--help"],
        ["run", "--help"],
        ["profile", "check"],
    ] {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_localrunner"));
        cmd.args(args);
        if args[1] == "check" {
            cmd.arg("--help");
        }
        let o = cmd.output().unwrap();
        let text = out(&o);
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("One of the platforms the profile lists")
                && flat.contains("the platform label of a runner"),
            "{args:?}: {text}"
        );
    }
}

#[test]
fn a_listed_zone_without_steps_warns_and_strict_fails() {
    let dir = crate::common::TempDir::new("dropped-zone");
    let o = check(dir.path(), GOOD, &["unit"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let text = out(&o);
    assert!(
        text.contains("warning: profile unit: `zones` lists lan, remote without steps"),
        "{text}"
    );
    assert!(text.contains("zones local, shared\n"), "{text}");
    let o = check(dir.path(), GOOD, &["--strict"]);
    assert_eq!(o.status.code(), Some(1), "{}", out(&o));
    let short =
        "[profile.unit]\nzone = \"remote\"\ncommand = \"true\"\ntimeout_s = 5\nmem_mb = 1\ncpu = 1\n";
    let o = check(dir.path(), short, &["--strict"]);
    assert_eq!(o.status.code(), Some(0), "{}", out(&o));
    assert!(!out(&o).contains("without steps"), "{}", out(&o));
}

#[test]
fn without_a_name_an_argument_no_profile_declares_is_an_error() {
    let dir = crate::common::TempDir::new("unknown-arg");
    let text = "[profile.a]\nzones = [\"local\"]\ncommand = \"make {what}\"\ntimeout_s = 5\n[profile.a.args.what]\n[profile.b]\nzones = [\"local\"]\ncommand = \"true\"\ntimeout_s = 5\n";
    let o = check(dir.path(), text, &["--arg", "what=x"]);
    assert_eq!(o.status.code(), Some(0), "{}", out(&o));
    let o = check(dir.path(), text, &["--arg", "whta=x"]);
    assert_eq!(o.status.code(), Some(1), "{}", out(&o));
    assert!(
        out(&o).contains("argument `whta`: no profile of the file declares it"),
        "{}",
        out(&o)
    );
}

#[test]
fn an_argument_a_broken_profile_declares_is_not_called_undeclared() {
    let dir = crate::common::TempDir::new("broken-arg");
    let text = "[profile.a]\nzones = [\"local\"]\ncommand = \"true\"\ntimeout_s = 5\n[profile.b]\nzones = [\"local\"]\ncommand = \"make {mode}\"\nbrand_new_key = 1\n[profile.b.args.mode]\n";
    let o = check(dir.path(), text, &["--arg", "mode=x"]);
    assert!(out(&o).contains("profile b cannot be used"), "{}", out(&o));
    assert!(!out(&o).contains("declares it"), "{}", out(&o));
}

#[test]
fn the_one_line_of_a_profile_names_its_effective_zones() {
    let dir = crate::common::TempDir::new("compact-zones");
    let o = check(dir.path(), GOOD, &[]);
    assert!(
        out(&o).contains("profile unit: no platforms, timeout 900 s, zones local, shared\n"),
        "{}",
        out(&o)
    );
}
