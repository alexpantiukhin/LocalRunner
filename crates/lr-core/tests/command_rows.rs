use lr_core::{command_rows, parse_profiles, CommandRow};

fn rows(text: &str) -> Vec<CommandRow> {
    command_rows(&parse_profiles(text).unwrap()[0])
}

/// The rows as `variant | zones | os | conditions | steps`.
fn shown(text: &str) -> Vec<String> {
    rows(text)
        .iter()
        .map(|r| {
            let zones: Vec<&str> = r.zones.iter().map(|z| z.as_str()).collect();
            let os = match (r.platforms.is_empty(), r.platforms_except.is_empty()) {
                (true, true) => "any".to_string(),
                (true, false) => format!("any except {}", r.platforms_except.join(",")),
                (false, _) => r.platforms.join(","),
            };
            let steps: Vec<&str> = r.steps.iter().map(|s| s.name.as_str()).collect();
            format!(
                "{} | {} | {os} | {} | {}",
                r.variant,
                zones.join(","),
                r.conditions.join("; "),
                steps.join(",")
            )
        })
        .collect()
}

const HEAD: &str =
    "[profile.t]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 60\n";

fn with(rest: &str) -> String {
    format!("{HEAD}{rest}")
}

#[test]
fn a_variant_takes_its_runners_away_from_the_common_and_the_zone_blocks() {
    let text = with(
        r#"
steps = [{ name = "ref", command = "a", timeout_s = 9 }, { name = "build", command = "b", timeout_s = 9 }]
[profile.t.zone.lan]
steps = [{ name = "ref", command = "c", timeout_s = 9 }, { name = "build", command = "d", timeout_s = 9 }]
[profile.t.zone.remote]
steps = [{ name = "ref", command = "e", timeout_s = 9 }, { name = "build", command = "f", timeout_s = 9 }]
[profile.t.variant.win-lan]
when = { zone = ["lan"], platforms = ["windows"] }
steps = [{ name = "ref", command = "g", timeout_s = 9 }, { name = "build", command = "h", timeout_s = 9 }]
"#,
    );
    assert_eq!(
        shown(&text),
        [
            "common | local,shared | any |  | ref,build",
            "zone lan | lan | any except windows |  | ref,build",
            "zone remote | remote | any |  | ref,build",
            "variant win-lan | lan | windows |  | ref,build",
        ]
    );
    let steps = &rows(&text)[3].steps;
    assert_eq!(steps[1].command, "h");
}

#[test]
fn a_replaced_zone_is_not_listed_twice() {
    let text = with(
        r#"
command = "a"
[profile.t.zone.local]
command = "b"
[profile.t.variant.far]
when = { zone = ["shared", "lan"] }
command = "c"
"#,
    );
    assert_eq!(
        shown(&text),
        [
            "common |  | any |  | run",
            "zone local | local | any |  | run",
            "variant far | shared,lan | any |  | run",
        ]
    );
}

#[test]
fn without_common_steps_there_is_no_common_row() {
    let text = with("[profile.t.zone.local]\ncommand = \"b\"\n");
    assert_eq!(shown(&text), ["zone local | local | any |  | run"]);
}

#[test]
fn a_zone_the_profile_does_not_allow_is_not_served() {
    let text = "[profile.t]\nzones = [\"local\"]\ntimeout_s = 60\ncommand = \"a\"\n[profile.t.zone.lan]\ncommand = \"b\"\n";
    assert_eq!(
        shown(text),
        [
            "common | local | any |  | run",
            "zone lan |  | any |  | run"
        ]
    );
}

#[test]
fn a_variant_with_other_conditions_is_named_in_the_rows_it_takes_runners_from() {
    let text = with(
        r#"
command = "a"
programs = ["python"]
[profile.t.variant.a-gpu]
when = { zone = ["local"], tags = ["gpu", "cuda"] }
command = "b"
[profile.t.variant.b-mac]
when = { platforms = ["macos"], programs = ["brew"], runner = ["m1"] }
programs = ["python3@3.12"]
command = "c"
"#,
    );
    assert_eq!(
        shown(&text),
        [
            "common | local,shared | any | not taken by variant a-gpu; not taken by variant b-mac | run",
            "variant a-gpu | local | any | tags gpu or cuda | run",
            "variant b-mac | local,shared | macos | programs brew; runner m1; needs python3@3.12 instead of the programs of the profile; not taken by variant a-gpu | run",
        ]
    );
}

#[test]
fn zones_left_with_different_platforms_give_a_row_each() {
    let text = with(
        r#"
command = "a"
[profile.t.variant.win]
when = { zone = ["local"], platforms = ["windows"] }
command = "b"
"#,
    );
    assert_eq!(
        shown(&text),
        [
            "common | local | any except windows |  | run",
            "common | shared | any |  | run",
            "variant win | local | windows |  | run",
        ]
    );
}

#[test]
fn a_variant_an_earlier_one_hides_is_left_with_no_zone() {
    let text = with(
        r#"
command = "a"
[profile.t.variant.a]
when = { tags = ["x"] }
command = "b"
[profile.t.variant.b]
when = { tags = ["x"], platforms = ["linux"] }
command = "c"
"#,
    );
    assert_eq!(
        shown(&text)[2],
        "variant b |  | linux | tags x | run",
        "{:?}",
        shown(&text)
    );
}

#[test]
fn a_platform_override_has_its_own_row_and_leaves_the_common_one_the_other_platforms() {
    let text = with(
        r#"
command = "a"
platforms = ["linux", "ios"]
[profile.t.platform.ios]
command = "b"
[profile.t.zone.lan]
command = "c"
"#,
    );
    assert_eq!(
        shown(&text),
        [
            "common | local,shared | linux |  | run",
            "zone lan | lan | ios,linux |  | run",
            "platform ios | local,shared | ios |  | run",
        ]
    );
    assert_eq!(rows(&text)[2].steps[0].command, "b");
}

#[test]
fn a_platform_override_of_resources_only_changes_no_row() {
    let text = with(
        r#"
command = "a"
platforms = ["linux", "ios"]
[profile.t.platform.ios]
mem_mb = 64
timeout_s = 30
"#,
    );
    assert_eq!(shown(&text), ["common | local,shared | ios,linux |  | run"]);
}

#[test]
fn a_variant_serves_only_the_platforms_the_profile_lists() {
    let text = with(
        r#"
command = "a"
platforms = ["linux", "windows"]
[profile.t.variant.mac]
when = { zone = ["lan"], platforms = ["macos"] }
command = "b"
[profile.t.variant.win]
when = { zone = ["shared"], platforms = ["windows", "macos"] }
command = "c"
"#,
    );
    assert_eq!(
        shown(&text),
        [
            "common | local | linux,windows |  | run",
            "common | shared | linux |  | run",
            "variant mac |  | macos |  | run",
            "variant win | shared | windows |  | run",
        ]
    );
}
