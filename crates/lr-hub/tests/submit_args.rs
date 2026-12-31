mod common;

use common::broker::Script;
use common::*;
use lr_core::Zone;
use lr_proto::{CliReply, CliRequest, ProtocolErrorCode};

fn run() -> lr_hub::RunResources {
    lr_hub::RunResources::default()
}

const NARROW: &str = "
[profile.narrow]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"cargo test {target}\"
full = \"unit\"

[profile.narrow.args.target]
default = \"all\"
";

fn narrow() -> lr_core::Profile {
    lr_core::parse_profiles(&format!("{PROFILES}{NARROW}"))
        .unwrap()
        .into_iter()
        .find(|p| p.name == "narrow")
        .unwrap()
}

fn with_args(
    profile: &str,
    platform: Option<&str>,
    args: &[(&str, &str)],
) -> lr_proto::SubmitRequest {
    let mut req = submit(profile, platform);
    req.args = args
        .iter()
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect();
    req
}

#[tokio::test]
async fn arg_fills_the_command_and_is_recorded() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    cli.submit(with_args(
        "targeted",
        None,
        &[("target", "alpha"), ("pkg", "core")],
    ))
    .await;
    cli.submit(with_args("targeted", None, &[])).await;
    until(&local, "orders sent", || local.orders().len() == 2).await;
    let first = &local.orders()[0].spec;
    assert_eq!(first.steps[0].command, "cargo test -p core alpha");
    assert_eq!(
        first.args,
        vec![
            ("target".to_string(), "alpha".to_string()),
            ("pkg".to_string(), "core".to_string())
        ]
    );
    let pairs = |p: &[(&str, &str)]| -> Vec<(String, String)> {
        p.iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    };
    assert_eq!(
        first.bound_args,
        pairs(&[("target", "alpha"), ("pkg", "core")])
    );
    let second = &local.orders()[1].spec;
    assert_eq!(second.steps[0].command, "cargo test all");
    assert!(second.args.is_empty());
    assert_eq!(second.bound_args, pairs(&[("target", "all")]));
}

#[tokio::test]
async fn commit_order_gets_substitution_too() {
    let mut rig = Rig::new();
    rig.join("lan1").await;
    let lan = rig.broker("lan1", Zone::Lan, Script::linux(Zone::Lan));
    rig.start();
    until(&lan, "connected", || lan.resumed()).await;
    rig.cli()
        .await
        .submit(with_args(
            "targeted-remote",
            Some("linux"),
            &[("target", "beta")],
        ))
        .await;
    until(&lan, "order sent", || lan.orders().len() == 1).await;
    assert_eq!(lan.orders()[0].spec.steps[0].command, "cargo test beta");
}

#[tokio::test]
async fn platform_override_command_gets_substitution() {
    let mut rig = Rig::new();
    let lan = rig.local_broker(Script::linux(Zone::Local));
    rig.start();
    until(&lan, "connected", || lan.resumed()).await;
    rig.cli()
        .await
        .submit(with_args(
            "targeted-override",
            Some("linux"),
            &[("target", "beta")],
        ))
        .await;
    until(&lan, "order sent", || lan.orders().len() == 1).await;
    assert_eq!(
        lan.orders()[0].spec.steps[0].command,
        "cargo test --linux beta"
    );
}

#[tokio::test]
async fn bad_arg_is_malformed_and_nothing_is_sent() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    let cases = [
        (with_args("targeted", None, &[("nope", "1")]), "nope"),
        (with_args("targeted", None, &[("target", "gamma")]), "gamma"),
        (with_args("targeted", None, &[("pkg", "Bad_1")]), "pkg"),
        (
            with_args("targeted", None, &[("target", "a"), ("target", "b")]),
            "target",
        ),
        (with_args("unit", None, &[("target", "a")]), "none"),
    ];
    for (req, word) in cases {
        cli.send(CliRequest::Submit(req)).await;
        match cli.reply().await {
            CliReply::Error(e) => {
                assert_eq!(e.code, ProtocolErrorCode::Malformed);
                assert!(e.message.contains(word), "{}", e.message);
            }
            other => panic!("{other:?}"),
        }
    }
    settle().await;
    assert!(local.orders().is_empty());
}

#[tokio::test]
async fn args_do_not_change_requirements() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    cli.submit(with_args("targeted", None, &[("target", "alpha")]))
        .await;
    let mut big = with_args("targeted", None, &[("target", "beta")]);
    big.mem_mb = Some(4096);
    cli.submit(big).await;
    until(&local, "orders sent", || local.orders().len() == 2).await;
    assert_eq!(local.orders()[0].spec.requirements.mem_mb, 1024);
    assert_eq!(local.orders()[1].spec.requirements.mem_mb, 4096);
}

#[tokio::test]
async fn profile_without_args_is_unchanged() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    rig.cli().await.submit(submit("unit", None)).await;
    until(&local, "order sent", || local.orders().len() == 1).await;
    let spec = &local.orders()[0].spec;
    assert_eq!(spec.steps[0].command, "make test");
    assert!(spec.args.is_empty());
}

#[tokio::test]
async fn empty_arg_warns_and_counts_as_not_given() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    cli.send(CliRequest::Submit(with_args(
        "targeted",
        None,
        &[("target", ""), ("pkg", "")],
    )))
    .await;
    match cli.reply().await {
        CliReply::Submitted { warnings, .. } => assert_eq!(
            warnings,
            vec![
                "warning: argument `target` is empty and counts as not given".to_string(),
                "warning: argument `pkg` is empty and counts as not given".to_string(),
            ]
        ),
        other => panic!("{other:?}"),
    }
    until(&local, "order sent", || local.orders().len() == 1).await;
    let spec = &local.orders()[0].spec;
    assert_eq!(spec.steps[0].command, "cargo test all");
}

#[tokio::test]
async fn non_empty_arg_gives_no_empty_warning() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    cli.send(CliRequest::Submit(with_args(
        "targeted",
        None,
        &[("target", "alpha")],
    )))
    .await;
    match cli.reply().await {
        CliReply::Submitted { warnings, .. } => assert!(warnings.is_empty(), "{warnings:?}"),
        other => panic!("{other:?}"),
    }
    until(&local, "order sent", || local.orders().len() == 1).await;
}

#[test]
fn order_needs_narrows_the_zones_and_binds_the_args_into_the_step_commands() {
    let zoned = || {
        lr_core::parse_profiles(PROFILES)
            .unwrap()
            .into_iter()
            .find(|p| p.name == "zoned")
            .unwrap()
    };
    let alpha = [("target".to_string(), "alpha".to_string())];
    let all = lr_hub::order_needs(zoned(), None, None, &alpha, run()).unwrap();
    assert!(
        all.commands.contains("cargo test alpha"),
        "{:?}",
        all.commands
    );
    assert!(all
        .commands
        .contains("git fetch origin alpha && cargo test alpha"));
    let local: std::collections::BTreeSet<Zone> = [Zone::Local].into();
    let near = lr_hub::order_needs(zoned(), None, Some(&local), &alpha, run()).unwrap();
    assert_eq!(near.zones, Some(local));
    assert!(!near
        .commands
        .contains("git fetch origin alpha && cargo test alpha"));
    let beta = [("target".to_string(), "beta".to_string())];
    assert!(lr_hub::order_needs(zoned(), None, None, &beta, run())
        .unwrap()
        .commands
        .contains("cargo test beta"));
}

#[tokio::test]
async fn order_needs_equals_what_the_order_of_submit_carries() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    let args = [("target", "alpha"), ("pkg", "core")];
    cli.submit(with_args("targeted", None, &args)).await;
    until(&local, "order sent", || local.orders().len() == 1).await;
    let spec = &local.orders()[0].spec;
    let profile = lr_core::parse_profiles(PROFILES)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "targeted")
        .unwrap();
    let given: Vec<(String, String)> = args
        .iter()
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect();
    let mut want = spec.requirements.clone();
    want.commands = spec.all_steps().map(|s| s.command.clone()).collect();
    assert_eq!(
        lr_hub::order_needs(profile, None, None, &given, run()).unwrap(),
        want
    );
}

#[test]
fn order_needs_of_a_profile_that_leaves_values_to_the_run_names_the_missing_flags() {
    assert_eq!(
        lr_hub::order_needs(narrow(), None, None, &[], run()),
        Err(lr_hub::NotDerived::LeftToRun(vec![
            "--timeout",
            "--mem",
            "--cpu"
        ]))
    );
    let some = lr_hub::RunResources {
        mem_mb: Some(512),
        ..run()
    };
    assert_eq!(
        lr_hub::order_needs(narrow(), None, None, &[], some),
        Err(lr_hub::NotDerived::LeftToRun(vec!["--timeout", "--cpu"]))
    );
}

#[test]
fn order_needs_applies_the_flags_of_the_run() {
    let unit = lr_core::parse_profiles(PROFILES)
        .unwrap()
        .into_iter()
        .find(|p| p.name == "unit")
        .unwrap();
    let flags = lr_hub::RunResources {
        timeout_s: Some(120),
        mem_mb: Some(4096),
        cpu: Some(3),
    };
    let needs = lr_hub::order_needs(unit.clone(), None, None, &[], flags).unwrap();
    assert_eq!((needs.timeout_s, needs.mem_mb, needs.cpu), (120, 4096, 3));
    let above = lr_hub::RunResources {
        timeout_s: Some(601),
        ..run()
    };
    assert!(matches!(
        lr_hub::order_needs(unit, None, None, &[], above),
        Err(lr_hub::NotDerived::Refused(text)) if text.contains("it only lowers")
    ));
}

#[tokio::test]
async fn order_needs_with_the_flags_of_the_run_equals_what_the_order_of_submit_carries() {
    let mut rig = Rig::new();
    rig.files.put(
        &repo_root().join(".localrunner").join("profiles.toml"),
        format!("{PROFILES}{NARROW}").as_bytes(),
    );
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let cli = rig.cli().await;
    let mut req = with_args("narrow", None, &[("target", "alpha")]);
    req.timeout_s = Some(300);
    req.mem_mb = Some(2048);
    req.cpu = Some(2);
    cli.submit(req).await;
    until(&local, "order sent", || local.orders().len() == 1).await;
    let spec = &local.orders()[0].spec;
    let mut want = spec.requirements.clone();
    want.commands = spec.all_steps().map(|s| s.command.clone()).collect();
    let flags = lr_hub::RunResources {
        timeout_s: Some(300),
        mem_mb: Some(2048),
        cpu: Some(2),
    };
    let given = [("target".to_string(), "alpha".to_string())];
    assert_eq!(
        lr_hub::order_needs(narrow(), None, None, &given, flags).unwrap(),
        want
    );
    assert_eq!((want.timeout_s, want.mem_mb, want.cpu), (300, 2048, 2));
}

const FETCHING: &str = "
[profile.fetching]
timeout_s = 60
mem_mb = 128
cpu = 1

[profile.fetching.zone.local]
command = \"cargo test\"

[profile.fetching.zone.remote]
command = \"git fetch origin {ref} && cargo test\"

[profile.fetching.args.ref]
";

fn fetching() -> lr_core::Profile {
    lr_core::parse_profiles(FETCHING)
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
}

#[test]
fn an_argument_only_a_remote_zone_uses_is_not_asked_of_an_order_limited_to_the_zones_that_do_not() {
    let local: std::collections::BTreeSet<Zone> = [Zone::Local].into();
    let near = lr_hub::order_needs(fetching(), None, Some(&local), &[], run()).unwrap();
    assert_eq!(near.zones, Some(local));
    let all = lr_hub::order_needs(fetching(), None, None, &[], run()).unwrap_err();
    let text = format!("{all:?}");
    assert!(
        text.contains("ref") && text.contains("zone remote") && text.contains("--zones"),
        "{text}"
    );
}

const DROPPED: &str =
    "warning: profile unit: `zones` lists lan, remote without steps for them, so it runs only in local, shared";

#[tokio::test]
async fn submit_and_dry_run_warn_about_a_listed_zone_without_steps() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.files.put(
        &repo_root().join(".localrunner").join("profiles.toml"),
        b"[profile.unit]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncpu = 1\nmem_mb = 1\ntimeout_s = 5\ncommand = \"make\"\n",
    );
    rig.start();
    for dry_run in [true, false] {
        let cli = rig.cli().await;
        let mut req = submit("unit", None);
        req.dry_run = dry_run;
        cli.send(CliRequest::Submit(req)).await;
        let warnings = match cli.reply().await {
            CliReply::Submitted { warnings, .. } | CliReply::DryRun { warnings, .. } => warnings,
            other => panic!("{other:?}"),
        };
        assert!(
            warnings.iter().any(|w| w.starts_with(DROPPED)),
            "{warnings:?}"
        );
    }
    until(&local, "order sent", || local.orders().len() == 1).await;
}

#[test]
fn profile_needs_keeps_every_step_a_missing_required_argument_does_not_touch() {
    let text = r#"
[profile.t]
zones = ["local", "lan"]
timeout_s = 60
mem_mb = 1
cpu = 1
steps = [{ name = "ref", command = "git fetch {ref}", timeout_s = 9 }, { name = "build", command = "make {mode}", timeout_s = 9 }, { name = "test", command = "check{? --only {ref}}", timeout_s = 9 }]
[profile.t.args.ref]
[profile.t.args.mode]
default = "debug"
[profile.t.zone.lan]
steps = [{ name = "ref", command = "clone {ref}", timeout_s = 9 }, { name = "build", command = "lan make", timeout_s = 9 }, { name = "test", command = "lan check", timeout_s = 9 }]
[profile.t.zone.remote]
steps = [{ name = "ref", command = "r1", timeout_s = 9 }, { name = "build", command = "r2", timeout_s = 9 }, { name = "test", command = "r3", timeout_s = 9 }]
[profile.t.variant.win]
when = { zone = ["lan"], platforms = ["windows"] }
steps = [{ name = "ref", command = "win clone {ref}", timeout_s = 9 }, { name = "build", command = "nmake", timeout_s = 9 }, { name = "test", command = "win check", timeout_s = 9 }]
"#;
    let profile = lr_core::parse_profiles(text).unwrap().remove(0);
    let needs = lr_hub::profile_needs(&profile).unwrap();
    assert!(needs.left_to_run.is_empty());
    let [only] = needs.platforms.as_slice() else {
        panic!("{needs:?}");
    };
    let commands: Vec<&str> = only.commands.iter().map(String::as_str).collect();
    assert_eq!(
        commands,
        [
            "check",
            "lan check",
            "lan make",
            "make debug",
            "nmake",
            "win check"
        ]
    );
}
