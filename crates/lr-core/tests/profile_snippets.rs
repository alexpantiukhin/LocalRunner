use lr_core::{
    arg_use, ignored_sections, parse_profile_file, parse_profiles, ArgUse, Profile, Zone,
};

const HEAD: &str = r#"
[snippet]
fetch = "git fetch &&"
empty = ""
"#;

const UNIT: &str = r#"
[profile.unit]
zones = ["local", "remote"]
timeout_s = 60
command = "{@fetch} cargo test"
"#;

fn only(text: &str) -> Profile {
    parse_profiles(text).unwrap().remove(0)
}

fn error(text: &str) -> String {
    parse_profiles(text).unwrap_err().to_string()
}

#[test]
fn a_snippet_is_replaced_in_a_command() {
    let profile = only(&format!("{HEAD}{UNIT}"));
    assert_eq!(profile.steps[0].command, "git fetch && cargo test");
}

#[test]
fn a_snippet_is_replaced_in_steps_zones_variants_and_platforms() {
    let text = format!(
        r#"{HEAD}
[profile.unit]
zones = ["local", "remote"]
timeout_s = 60
steps = [{{ name = "run", command = "{{@fetch}} step", timeout_s = 30 }}]

[profile.unit.zone.remote]
command = "{{@fetch}} zone"

[profile.unit.variant.mac]
when = {{ platforms = ["macos"] }}
command = "{{@fetch}} variant"

[profile.unit.platform.windows]
command = "{{@fetch}} platform"
"#
    );
    let profile = only(&text);
    assert_eq!(profile.steps[0].command, "git fetch && step");
    assert_eq!(
        profile.zone_steps[&Zone::Remote].steps[0].command,
        "git fetch && zone"
    );
    assert_eq!(profile.variants[0].steps[0].command, "git fetch && variant");
    assert_eq!(
        profile.platform_overrides["windows"].command.as_deref(),
        Some("git fetch && platform")
    );
}

#[test]
fn the_prelude_may_use_a_snippet() {
    let text = format!("{HEAD}[defaults]\nprelude = \"{{@fetch}} true\"\n{UNIT}");
    assert_eq!(
        only(&text).steps[0].command,
        "git fetch && true\ngit fetch && cargo test"
    );
}

#[test]
fn an_unknown_snippet_makes_the_file_unusable_and_is_named_with_its_profile() {
    let text = format!("{HEAD}{}", UNIT.replace("{@fetch}", "{@fetsh}"));
    let message = parse_profile_file(&text).unwrap_err().to_string();
    assert!(message.contains("profile `unit`"), "{message}");
    assert!(message.contains("unknown snippet `fetsh`"), "{message}");
}

#[test]
fn a_reference_without_a_snippet_section_is_unknown() {
    assert!(error(UNIT).contains("unknown snippet `fetch`"));
}

#[test]
fn a_snippet_cannot_use_a_snippet() {
    let text = format!("[snippet]\nfetch = \"{{@empty}} git\"\nempty = \"\"\n{UNIT}");
    let message = error(&text);
    assert!(message.contains("snippet `fetch`"), "{message}");
    assert!(message.contains("{@empty}"), "{message}");
}

#[test]
fn a_reference_inside_a_snippet_nobody_uses_makes_the_file_unusable() {
    let text = format!(
        "{HEAD}spare = \"{{@empty}} git\"\n{}",
        UNIT.replace("{@fetch} ", "")
    );
    let message = parse_profile_file(&text).unwrap_err().to_string();
    assert!(message.contains("snippet `spare`"), "{message}");
    assert!(message.contains("{@empty}"), "{message}");
}

#[test]
fn what_is_not_a_name_in_braces_stays_as_written() {
    for literal in ["{@(1)}", "{@{a=1}}", "{@}", "${@}", "{@ fetch}", "{@fetch"] {
        let text = format!(
            "{HEAD}{}",
            UNIT.replace("{@fetch}", &format!("x {literal}"))
        );
        let command = only(&text).steps[0].command.clone();
        assert_eq!(command, format!("x {literal} cargo test"));
    }
}

#[test]
fn a_placeholder_of_a_snippet_requires_the_argument_only_where_it_is_used() {
    let text = r#"
[snippet]
checkout = "git checkout {ref} &&"

[profile.used]
zones = ["local"]
timeout_s = 60
command = "{@checkout} true"
args.ref = {}

[profile.other]
zones = ["local"]
timeout_s = 60
command = "true"
args.ref = {}
"#;
    let profiles = parse_profiles(text).unwrap();
    let used_by = |name: &str| {
        let p = profiles.iter().find(|p| p.name == name).unwrap();
        arg_use(&[p.steps[0].command.as_str()], &p.args, "ref")
    };
    assert_eq!(used_by("used"), ArgUse::Always);
    assert_eq!(used_by("other"), ArgUse::Never);
}

#[test]
fn a_command_is_checked_for_emptiness_after_the_replacement() {
    let text = format!("{HEAD}{}", UNIT.replace("{@fetch} cargo test", "{@empty}"));
    let message = error(&text);
    assert!(message.contains("must not be empty"), "{message}");
}

#[test]
fn an_unused_snippet_is_fine_and_the_section_is_not_ignored() {
    let text = format!("{HEAD}{}", UNIT.replace("{@fetch} ", ""));
    assert_eq!(only(&text).steps[0].command, "cargo test");
    assert!(ignored_sections(&text).unwrap().is_empty());
}
