use lr_core::{
    parse_profile_file, parse_profiles, resolve_for_platform, Profile, ProfileError, StepState,
    Zone,
};

const SPEC_EXAMPLES: &str = r#"
[profile.rust-unit]
zones = ["local", "shared", "lan", "remote"]
command = "cargo test --workspace"
timeout_s = 900
mem_mb = 4096
cpu = 4
tags = ["cargo"]

[profile.android-tier]
zones = ["local", "shared", "lan", "remote"]
command = "pwsh scripts/android-tier.ps1"
timeout_s = 3600
mem_mb = 12288
cpu = 6
tags = ["gradle", "emulator"]
exclusive = ["gradle", "emulator"]
"#;

const GATE: &str = r#"
[profile.rust-gate]
zones = ["local", "shared", "lan", "remote"]
timeout_s = 1800
tags = ["cargo"]
steps = [
  { name = "fmt",    command = "cargo fmt --all --check", timeout_s = 120 },
  { name = "clippy", command = "cargo clippy --workspace --all-targets -- -D warnings", timeout_s = 600 },
  { name = "test",   command = "cargo test --workspace", timeout_s = 900, mem_mb = 8192 },
]
"#;

fn one(text: &str) -> Profile {
    parse_profiles(text).unwrap().remove(0)
}

fn invalid(text: &str) -> (String, String) {
    match parse_profiles(text).unwrap_err() {
        ProfileError::Invalid { profile, field, .. } => (profile, field),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn spec_example_profiles_parse() {
    let profiles = parse_profiles(SPEC_EXAMPLES).unwrap();
    assert_eq!(profiles.len(), 2);
    let android = profiles.iter().find(|p| p.name == "android-tier").unwrap();
    assert_eq!(android.mem_mb, Some(12288));
    assert_eq!(android.cpu, Some(6));
    assert_eq!(android.timeout_s, Some(3600));
    assert_eq!(android.tags, ["gradle", "emulator"]);
    assert_eq!(android.exclusive, ["gradle", "emulator"]);
    let unit = profiles.iter().find(|p| p.name == "rust-unit").unwrap();
    assert_eq!(unit.mem_mb, Some(4096));
}

#[test]
fn step_example_profile_parses() {
    let p = one(GATE);
    assert_eq!(p.steps.len(), 3);
    assert_eq!(p.steps[2].mem_mb, Some(8192));
    assert_eq!(p.steps[1].name, "clippy");
}

#[test]
fn command_and_steps_together_rejected() {
    let text = r#"
[profile.both]
zones = ["local", "shared", "lan", "remote"]
command = "a"
timeout_s = 10
steps = [{ name = "s", command = "b", timeout_s = 5 }]
"#;
    assert_eq!(invalid(text), ("both".into(), "command".into()));
}

#[test]
fn neither_command_nor_steps_rejected() {
    let text = "[profile.none]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
timeout_s = 10
";
    assert_eq!(invalid(text), ("none".into(), "command".into()));
}

#[test]
fn a_profile_without_timeout_memory_and_cpu_leaves_them_to_the_run() {
    let u =
        one("[profile.p]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\n")
            .undeclared();
    assert!(u.timeout && u.mem && u.cpu);
    let p = one("[profile.p]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\ntimeout_s = 9\nmem_mb = 1\ncpu = 1\n");
    assert!(p.undeclared().is_empty());
    assert_eq!(p.job_timeout_s(), 9);
}

#[test]
fn steps_with_their_own_values_declare_them_without_the_profile() {
    let text = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
steps = [
  { name = "a", command = "x", timeout_s = 5, mem_mb = 100, cpu = 1 },
  { name = "b", command = "y", timeout_s = 7, mem_mb = 200, cpu = 2 },
]
"#;
    let p = one(text);
    assert!(p.undeclared().is_empty());
    assert_eq!(p.job_timeout_s(), 12);
    let partial = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
steps = [
  { name = "a", command = "x", timeout_s = 5, mem_mb = 100, cpu = 1 },
  { name = "b", command = "y", timeout_s = 7 },
]
"#;
    let u = one(partial).undeclared();
    assert!(!u.timeout && u.mem && u.cpu);
}

#[test]
fn full_must_name_a_profile_that_declares_everything() {
    let ok = "[profile.all]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\ntimeout_s = 9\nmem_mb = 1\ncpu = 1\n[profile.one]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\nfull = \"all\"\n";
    assert_eq!(parse_profiles(ok).unwrap().len(), 2);
    let own = "[profile.one]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\nfull = \"one\"\n";
    assert_eq!(invalid(own), ("one".into(), "full".into()));
    let unknown = "[profile.one]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\nfull = \"nope\"\n";
    assert_eq!(invalid(unknown), ("one".into(), "full".into()));
    let lacking = "[profile.all]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\ntimeout_s = 9\n[profile.one]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\nfull = \"all\"\n";
    assert_eq!(invalid(lacking), ("one".into(), "full".into()));
    let chain = "[profile.all]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\ntimeout_s = 9\nmem_mb = 1\ncpu = 1\nfull = \"x\"\n[profile.x]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\ntimeout_s = 9\nmem_mb = 1\ncpu = 1\n[profile.one]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"a\"\nfull = \"all\"\n";
    assert_eq!(invalid(chain), ("one".into(), "full".into()));
}

#[test]
fn missing_step_timeout_rejected() {
    let text = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
timeout_s = 100
steps = [{ name = "a", command = "x", timeout_s = 5 }, { name = "b", command = "y" }]
"#;
    assert_eq!(invalid(text), ("p".into(), "steps[1].timeout_s".into()));
}

#[test]
fn zero_timeout_rejected_as_no_unlimited_run() {
    let text = "[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"a\"
timeout_s = 0
";
    assert_eq!(invalid(text), ("p".into(), "timeout_s".into()));
}

#[test]
fn zero_step_timeout_rejected() {
    let text = "[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
timeout_s = 9
steps = [{ name = \"a\", command = \"x\", timeout_s = 0 }]
";
    assert_eq!(invalid(text), ("p".into(), "steps[0].timeout_s".into()));
}

#[test]
fn empty_steps_rejected() {
    let text = "[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
timeout_s = 9
steps = []
";
    assert_eq!(invalid(text), ("p".into(), "steps".into()));
}

#[test]
fn empty_command_rejected() {
    let text = "[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
timeout_s = 9
command = \"  \"
";
    assert_eq!(invalid(text), ("p".into(), "command".into()));
}

#[test]
fn unknown_zone_rejected() {
    let text = "[profile.p]
timeout_s = 9
command = \"a\"
zone = \"moon\"
";
    assert_eq!(invalid(text), ("p".into(), "zone".into()));
}

#[test]
fn a_zone_variant_with_another_key_names_the_key_and_what_a_variant_takes() {
    let text = "[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
timeout_s = 9
command = \"a\"
[profile.p.zone.remote]
command = \"b\"
timeout_s = 5
";
    let err = parse_profiles(text).unwrap_err().to_string();
    assert!(err.contains("zone.remote"), "{err}");
    assert!(err.contains("unknown key `timeout_s`"), "{err}");
    assert!(err.contains("takes only `command` or `steps`"), "{err}");
    assert!(!err.contains("RawZone"), "{err}");
}

#[test]
fn unknown_key_rejected_with_profile_name() {
    let text = "[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
timeout_s = 9
command = \"a\"
level = \"heavy\"
";
    assert_eq!(invalid(text).0, "p");
}

#[test]
fn broken_toml_is_a_syntax_error() {
    assert!(matches!(
        parse_profiles(
            "[profile.p
"
        ),
        Err(ProfileError::Syntax(_))
    ));
}

#[test]
fn single_command_becomes_one_step() {
    let p = one("[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"cargo test\"
timeout_s = 900
");
    assert_eq!(p.steps.len(), 1);
    assert_eq!(p.steps[0].command, "cargo test");
    assert_eq!(p.steps[0].timeout_s, 900);
    assert!(p.from_command);
}

#[test]
fn profile_without_platforms_resolves_for_any_platform() {
    let p = one("[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"a\"
timeout_s = 9
");
    assert!(resolve_for_platform(&p, "anything").is_ok());
}

const MULTI: &str = r#"
[profile.app]
zones = ["local", "shared", "lan", "remote"]
command = "build-all"
timeout_s = 600
mem_mb = 2048

[profile.app.platform.ios]
command = "xcodebuild"
timeout_s = 1200
mem_mb = 8192

[profile.app.platform.android]
steps = [{ name = "g", command = "gradle assemble", timeout_s = 300 }]
"#;

#[test]
fn platform_override_replaces_command() {
    let p = one(MULTI);
    let ios = resolve_for_platform(&p, "ios").unwrap();
    assert_eq!(ios.steps.len(), 1);
    assert_eq!(ios.steps[0].command, "xcodebuild");
    assert_eq!(ios.steps[0].timeout_s, 1200);
    assert_eq!(ios.timeout_s, Some(1200));
    assert_eq!(ios.mem_mb, Some(8192));
    assert_eq!(ios.platforms, ["ios"]);
    assert!(ios.platform_overrides.is_empty());
}

#[test]
fn platform_override_replaces_steps() {
    let p = one(MULTI);
    let android = resolve_for_platform(&p, "android").unwrap();
    assert_eq!(android.steps[0].name, "g");
    assert!(!android.from_command);
    assert_eq!(android.timeout_s, Some(600));
}

#[test]
fn platform_override_with_command_and_steps_rejected() {
    let text = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
command = "a"
timeout_s = 9
[profile.p.platform.ios]
command = "b"
steps = [{ name = "s", command = "c", timeout_s = 1 }]
"#;
    assert_eq!(invalid(text), ("p".into(), "platform.ios.command".into()));
}

#[test]
fn platform_without_override_keeps_profile_command() {
    let p = one("[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"a\"
timeout_s = 9
platforms = [\"linux\", \"macos\"]
");
    let r = resolve_for_platform(&p, "macos").unwrap();
    assert_eq!(r.steps[0].command, "a");
}

#[test]
fn unsupported_platform_rejected() {
    let p = one(MULTI);
    assert_eq!(
        resolve_for_platform(&p, "windows").unwrap_err(),
        ProfileError::UnsupportedPlatform {
            profile: "app".into(),
            platform: "windows".into(),
            listed: "android, ios".into()
        }
    );
}

#[test]
fn unlisted_platform_error_names_the_listed_values_in_every_path() {
    let p = one(MULTI);
    let text = resolve_for_platform(&p, "bogus").unwrap_err().to_string();
    assert!(
        text.contains("bogus") && text.contains("android, ios"),
        "{text}"
    );
    let derived = lr_core::Requirements::from_profile(&p, Some("bogus")).unwrap_err();
    assert_eq!(derived.to_string(), text);
}

#[test]
fn listed_platforms_reject_unlisted_platform() {
    let p = one("[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"a\"
timeout_s = 9
platforms = [\"linux\"]
");
    assert!(resolve_for_platform(&p, "macos").is_err());
}

#[test]
fn step_timeout_inside_job_timeout() {
    let p = one(GATE);
    let test_step = &p.steps[2];
    assert_eq!(test_step.effective_timeout_s(1800), 900);
    assert_eq!(test_step.effective_timeout_s(300), 300);
}

#[test]
fn step_override_of_tags_and_cpu_parses() {
    let text = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
timeout_s = 100
tags = ["a"]
steps = [{ name = "s", command = "x", timeout_s = 5, cpu = 2, tags = ["b"], secrets = ["k"] }]
"#;
    let s = &one(text).steps[0];
    assert_eq!(s.cpu, Some(2));
    assert_eq!(s.tags.as_deref(), Some(&["b".to_string()][..]));
    assert_eq!(s.secrets, ["k"]);
}

const FAILING: &str = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
timeout_s = 100
steps = [
  { name = "a", command = "x", timeout_s = 5 },
  { name = "b", command = "y", timeout_s = 5 },
  { name = "c", command = "z", timeout_s = 5 },
]
"#;

#[test]
fn failed_step_skips_the_rest() {
    let p = one(FAILING);
    assert_eq!(p.skipped_after_failure(0), [1, 2]);
    assert_eq!(
        p.states_after_failure(1),
        [StepState::Passed, StepState::Failed, StepState::Skipped]
    );
}

#[test]
fn continue_on_failure_keeps_the_rest_queued() {
    let text = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
timeout_s = 100
steps = [
  { name = "a", command = "x", timeout_s = 5, continue_on_failure = true },
  { name = "b", command = "y", timeout_s = 5 },
]
"#;
    let p = one(text);
    assert!(p.skipped_after_failure(0).is_empty());
    assert_eq!(
        p.states_after_failure(0),
        [StepState::Failed, StepState::Queued]
    );
}

#[test]
fn needs_set_supplies_fields_and_profile_overrides_them() {
    let text = r#"
[needs.heavy]
mem_mb = 8192
cpu = 4
tags = ["gradle"]

[profile.a]
zones = ["local", "shared", "lan", "remote"]
needs = "heavy"
command = "x"
timeout_s = 10

[profile.b]
zones = ["local", "shared", "lan", "remote"]
needs = "heavy"
command = "x"
timeout_s = 10
mem_mb = 16384
"#;
    let ps = parse_profiles(text).unwrap();
    assert_eq!((ps[0].mem_mb, ps[0].cpu), (Some(8192), Some(4)));
    assert_eq!(ps[0].tags, ["gradle"]);
    assert_eq!((ps[1].mem_mb, ps[1].cpu), (Some(16384), Some(4)));
}

#[test]
fn needs_set_can_supply_timeout() {
    let text = "[needs.n]
timeout_s = 77
[profile.a]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
needs = \"n\"
command = \"x\"
";
    assert_eq!(one(text).timeout_s, Some(77));
}

#[test]
fn unknown_needs_set_rejected() {
    let text = "[profile.a]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
needs = \"ghost\"
command = \"x\"
timeout_s = 1
";
    assert_eq!(invalid(text), ("a".into(), "needs".into()));
}

#[test]
fn programs_accept_names_and_checked_entries() {
    let text = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
command = "x"
timeout_s = 1
programs = ["git", "adb", { name = "gradle", check = "gradle --version" }]
"#;
    let p = one(text);
    assert_eq!(p.programs.len(), 3);
    assert_eq!(p.programs[0].check, None);
    assert_eq!(p.programs[2].name, "gradle");
    assert_eq!(p.programs[2].check.as_deref(), Some("gradle --version"));
}

#[test]
fn project_fields_cache_services_secrets_zone_parse() {
    let text = r#"
[profile.p]
command = "x"
timeout_s = 1
cache = ["gradle", "cargo"]
services = ["build-daemon"]
secrets = ["registry_auth"]
zone = "lan"
disk_mb = 51200
"#;
    let p = one(text);
    assert_eq!(p.cache, ["gradle", "cargo"]);
    assert_eq!(p.services, ["build-daemon"]);
    assert_eq!(p.secrets, ["registry_auth"]);
    assert_eq!(p.zones, Some(Zone::up_to(Zone::Lan)));
    assert_eq!(p.disk_mb, Some(51200));
}

#[test]
fn override_with_only_timeout_moves_single_step_timeout() {
    let text = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
command = "x"
timeout_s = 100
[profile.p.platform.ios]
timeout_s = 500
"#;
    let r = resolve_for_platform(&one(text), "ios").unwrap();
    assert_eq!(r.timeout_s, Some(500));
    assert_eq!(r.steps[0].timeout_s, 500);
}

#[test]
fn override_replaces_cpu_and_disk() {
    let text = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
command = "x"
timeout_s = 100
cpu = 1
disk_mb = 10
[profile.p.platform.ios]
cpu = 8
disk_mb = 9000
"#;
    let r = resolve_for_platform(&one(text), "ios").unwrap();
    assert_eq!((r.cpu, r.disk_mb), (Some(8), Some(9000)));
}

#[test]
fn zero_timeout_in_platform_override_rejected() {
    let text = "[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"x\"
timeout_s = 9
[profile.p.platform.ios]
timeout_s = 0
";
    assert_eq!(invalid(text), ("p".into(), "platform.ios.timeout_s".into()));
}

#[test]
fn unknown_key_in_needs_set_rejected() {
    let text = "[needs.n]
level = \"x\"
[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"x\"
timeout_s = 1
";
    assert_eq!(invalid(text), ("needs.n".into(), "level".into()));
}

#[test]
fn needs_set_supplies_platforms() {
    let text = "[needs.n]
platforms = [\"linux\"]
[profile.p]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
needs = \"n\"
command = \"x\"
timeout_s = 1
";
    let p = one(text);
    assert_eq!(p.platforms, ["linux"]);
    assert!(resolve_for_platform(&p, "macos").is_err());
}

#[test]
fn duplicate_step_names_rejected() {
    let text = r#"
[profile.p]
zones = ["local", "shared", "lan", "remote"]
timeout_s = 100
steps = [
  { name = "a", command = "x", timeout_s = 5 },
  { name = "a", command = "y", timeout_s = 5 },
]
"#;
    assert_eq!(invalid(text), ("p".into(), "steps[1].name".into()));
}

const VARIANTS: &str = r#"
[profile.t]
zones = ["local", "shared", "lan", "remote"]
timeout_s = 60
command = "echo common"
[profile.t.variant.linux-remote]
when = { zone = ["lan", "remote"], platforms = ["linux", "macos"] }
command = "sh run.sh"
[profile.t.variant.win-remote]
when = { zone = ["remote"], platforms = ["windows"], runner = ["box"] }
command = "pwsh run.ps1"
"#;

fn set(items: &[&str]) -> std::collections::BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn variants_parse_with_their_filters_and_steps() {
    let p = &parse_profiles(VARIANTS).unwrap()[0];
    assert_eq!(p.variants.len(), 2);
    assert_eq!(p.variants[0].name, "linux-remote");
    assert_eq!(p.variants[0].when.zones, [Zone::Lan, Zone::Remote]);
    assert_eq!(p.variants[0].when.platforms, ["linux", "macos"]);
    assert_eq!(p.variants[0].steps[0].command, "sh run.sh");
    assert_eq!(p.variants[1].when.runners, ["box"]);
}

#[test]
fn variants_parse_their_programs() {
    let text = "[profile.t]\nzones = [\"local\"]\ntimeout_s = 60\nprograms = [\"git\"]\ncommand = \"a\"\n[profile.t.variant.mac]\nwhen = { platforms = [\"macos\"] }\nprograms = [\"python3\", { name = \"tool@0.6\", check = \"tool -V\" }]\ncommand = \"b\"\n[profile.t.variant.win]\nwhen = { platforms = [\"windows\"] }\ncommand = \"c\"\n";
    let p = &parse_profiles(text).unwrap()[0];
    let of = |i: usize| {
        let programs = p.variants[i].programs.as_ref()?;
        Some(programs.iter().map(|x| x.name.as_str()).collect::<Vec<_>>())
    };
    assert_eq!(of(0), Some(vec!["python3", "tool@0.6"]));
    assert_eq!(of(1), None);
    let (_, field) = invalid(&text.replace("tool@0.6", "tool@x"));
    assert_eq!(field, "variant.mac.programs");
}

#[test]
fn a_variant_matches_when_every_key_has_one_of_its_values() {
    let p = &parse_profiles(VARIANTS).unwrap()[0];
    let w = &p.variants[0].when;
    let none = set(&[]);
    assert!(w.matches(
        Zone::Remote,
        &set(&["linux"]),
        &none,
        &none,
        &Default::default(),
        "a"
    ));
    assert!(w.matches(
        Zone::Lan,
        &set(&["macos"]),
        &none,
        &none,
        &Default::default(),
        "a"
    ));
    assert!(!w.matches(
        Zone::Remote,
        &set(&["windows"]),
        &none,
        &none,
        &Default::default(),
        "a"
    ));
    assert!(!w.matches(
        Zone::Local,
        &set(&["linux"]),
        &none,
        &none,
        &Default::default(),
        "a"
    ));
    let w2 = &p.variants[1].when;
    assert!(w2.matches(
        Zone::Remote,
        &set(&["windows"]),
        &none,
        &none,
        &Default::default(),
        "box"
    ));
    assert!(!w2.matches(
        Zone::Remote,
        &set(&["windows"]),
        &none,
        &none,
        &Default::default(),
        "other"
    ));
}

#[test]
fn the_zones_of_variants_have_steps() {
    let p = &parse_profiles(VARIANTS).unwrap()[0];
    let zones: Vec<Zone> = p.zone_steps_effective().keys().copied().collect();
    assert!(
        zones.contains(&Zone::Lan) && zones.contains(&Zone::Remote),
        "{zones:?}"
    );
}

#[test]
fn a_variant_with_an_unknown_key_or_zone_names_it() {
    let bad_key = "[profile.t]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"a\"\n[profile.t.variant.v]\nwhen = { colour = [\"red\"] }\ncommand = \"b\"\n";
    let err = parse_profiles(bad_key).unwrap_err().to_string();
    assert!(err.contains("variant.v") && err.contains("colour"), "{err}");
    let bad_zone = "[profile.t]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"a\"\n[profile.t.variant.v]\nwhen = { zone = [\"moon\"] }\ncommand = \"b\"\n";
    let err = parse_profiles(bad_zone).unwrap_err().to_string();
    assert!(err.contains("variant.v"), "{err}");
}

const ONE_BROKEN: &str = "[profile.good]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"a\"\n[profile.new]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"b\"\nbrand_new_key = 1\n";

#[test]
fn an_unknown_key_breaks_only_its_own_profile() {
    let file = lr_core::parse_profile_file(ONE_BROKEN).unwrap();
    let good: Vec<&str> = file.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(good, ["good"]);
    assert_eq!(file.broken.len(), 1);
    assert_eq!(file.broken[0].name, "new");
    assert!(file.broken[0].error.to_string().contains("brand_new_key"));
}

#[test]
fn the_strict_parse_refuses_the_file_with_the_message_of_the_broken_profile() {
    let alone = "[profile.new]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"b\"\nbrand_new_key = 1\n";
    let want = parse_profiles(alone).unwrap_err().to_string();
    assert_eq!(parse_profiles(ONE_BROKEN).unwrap_err().to_string(), want);
}

#[test]
fn invalid_toml_still_refuses_the_whole_file() {
    assert!(matches!(
        lr_core::parse_profile_file("[profile"),
        Err(ProfileError::Syntax(_))
    ));
}

#[test]
fn a_full_link_to_a_broken_profile_breaks_the_linking_profile_only() {
    let text = "[profile.a]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"a\"\nfull = \"b\"\n[profile.b]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"b\"\nnope = 1\n[profile.c]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"c\"\n";
    let file = lr_core::parse_profile_file(text).unwrap();
    let good: Vec<&str> = file.profiles.iter().map(|p| p.name.as_str()).collect();
    let bad: Vec<&str> = file.broken.iter().map(|b| b.name.as_str()).collect();
    assert_eq!((good, bad), (vec!["c"], vec!["a", "b"]));
}

#[test]
fn a_zone_variant_with_other_step_names_lists_both_name_lists() {
    let text = "[profile.p]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 5\ncommand = \"a\"\n[profile.p.zone.remote]\nsteps = [{ name = \"fetch\", command = \"f\", timeout_s = 1 }, { name = \"build\", command = \"b\", timeout_s = 1 }]\n";
    let err = parse_profiles(text).unwrap_err().to_string();
    assert!(
        err.contains("zone.remote has steps [fetch, build]"),
        "{err}"
    );
    assert!(err.contains("the common steps are [run]"), "{err}");
    assert!(err.contains("named `run`"), "{err}");
}

#[test]
fn common_block_without_zone_is_refused() {
    let text = "[profile.p]\ntimeout_s = 5\ncommand = \"a\"\n";
    match parse_profiles(text).unwrap_err() {
        ProfileError::Invalid {
            profile,
            field,
            reason,
        } => {
            assert_eq!(profile, "p");
            assert_eq!(field, "zones");
            assert!(
                reason.contains("zones = [\"local\", \"shared\"]"),
                "{reason}"
            );
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn zone_only_profile_needs_no_zone_key() {
    let text = "[profile.p]\ntimeout_s = 5\n[profile.p.zone.local]\ncommand = \"a\"\n";
    let p = one(text);
    assert!(!p.common);
    assert_eq!(p.zones, None);
}

#[test]
fn needs_set_zones_satisfy_the_requirement() {
    let listed = "[needs.n]\nzones = [\"local\"]\n[profile.p]\nneeds = \"n\"\ntimeout_s = 5\ncommand = \"a\"\n";
    assert_eq!(one(listed).zones, Some(Zone::up_to(Zone::Local)));
    let max =
        "[needs.n]\nzone = \"lan\"\n[profile.p]\nneeds = \"n\"\ntimeout_s = 5\ncommand = \"a\"\n";
    assert_eq!(one(max).zones, Some(Zone::up_to(Zone::Lan)));
}

#[test]
fn zone_table_with_common_block_still_requires_key() {
    let text =
        "[profile.p]\ntimeout_s = 5\ncommand = \"a\"\n[profile.p.zone.remote]\ncommand = \"b\"\n";
    assert_eq!(invalid(text), ("p".into(), "zones".into()));
}

#[test]
fn one_bad_profile_leaves_the_others_usable() {
    let text = "[profile.bad]\ntimeout_s = 5\ncommand = \"a\"\n[profile.good]\ntimeout_s = 5\nzones = [\"local\"]\ncommand = \"b\"\n";
    let file = parse_profile_file(text).unwrap();
    assert_eq!(file.broken.len(), 1);
    assert_eq!(file.broken[0].name, "bad");
    assert_eq!(file.profiles.len(), 1);
    assert_eq!(file.profiles[0].name, "good");
}

#[test]
fn retry_on_disk_is_read_from_the_profile() {
    let text = "[profile.a]\nzones = [\"local\"]\ncommand = \"make\"\n";
    assert!(!one(text).retry_on_disk);
    assert!(one(&format!("{text}retry_on_disk = true\n")).retry_on_disk);
}

const LISTED_WITHOUT_STEPS: &str = r#"
[profile.wide]
zones = ["local", "shared", "lan", "remote"]
command = "a"
timeout_s = 10

[profile.covered]
zones = ["local", "lan", "remote"]
command = "a"
timeout_s = 10
[profile.covered.zone.lan]
command = "b"
[profile.covered.variant.v]
when = { zone = ["remote"] }
command = "c"

[profile.shorthand]
zone = "remote"
command = "a"
timeout_s = 10

[needs.far]
zones = ["local", "remote"]
[profile.inherited]
needs = "far"
command = "a"
timeout_s = 10
"#;

#[test]
fn a_zone_listed_without_steps_is_dropped_and_warned_about() {
    let profiles = parse_profiles(LISTED_WITHOUT_STEPS).unwrap();
    let get = |name: &str| profiles.iter().find(|p| p.name == name).unwrap();
    assert_eq!(
        lr_core::dropped_zones(get("wide")),
        [Zone::Lan, Zone::Remote]
    );
    assert_eq!(lr_core::dropped_zones(get("inherited")), [Zone::Remote]);
    assert_eq!(lr_core::dropped_zones(get("covered")), []);
    assert_eq!(lr_core::dropped_zones(get("shorthand")), []);
    assert_eq!(
        lr_core::effective_zones(get("wide"))
            .into_iter()
            .collect::<Vec<_>>(),
        [Zone::Local, Zone::Shared]
    );
    let text = lr_core::dropped_zones_warning(get("wide")).unwrap();
    assert!(
        text.starts_with("profile wide: `zones` lists lan, remote without steps"),
        "{text}"
    );
    assert!(text.contains("it runs only in local, shared"), "{text}");
    assert_eq!(lr_core::dropped_zones_warning(get("shorthand")), None);
}

#[test]
fn exclusive_dir_is_read_from_the_profile_and_its_needs() {
    let own = "[profile.p]\nzones = [\"local\"]\ncommand = \"make\"\n";
    assert!(!one(own).exclusive_dir);
    assert!(one(&format!("{own}exclusive_dir = true\n")).exclusive_dir);
    let set = "[needs.n]\nexclusive_dir = true\n";
    let inherits = format!("{set}{own}needs = \"n\"\n");
    assert!(one(&inherits).exclusive_dir);
    assert!(!one(&format!("{inherits}exclusive_dir = false\n")).exclusive_dir);
}

#[test]
fn the_filter_key_of_a_variant_is_platforms_and_stays_os_on_the_wire() {
    let p = &parse_profiles(VARIANTS).unwrap()[0];
    let wire = serde_json::to_value(&p.variants[0].when).unwrap();
    assert_eq!(wire["os"], serde_json::json!(["linux", "macos"]), "{wire}");
    assert!(wire.get("platforms").is_none(), "{wire}");
}

#[test]
fn os_in_when_is_rejected_and_the_refusal_names_platforms() {
    let text = VARIANTS.replace("platforms = [\"windows\"]", "os = [\"windows\"]");
    let error = parse_profiles(&text).unwrap_err().to_string();
    assert!(
        error.contains("variant.win-remote.when") && error.contains("use `platforms`"),
        "{error}"
    );
}
