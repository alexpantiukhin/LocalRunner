mod common;

use common::broker::Script;
use common::*;
use lr_core::Zone;
use lr_proto::{CliReply, CliRequest, DryRunVerdict};

const OWN: &str = r#"
[profile.own]
zones = ["local", "lan"]
cpu = 1
mem_mb = 256
timeout_s = 60
programs = ["git"]
command = "python x.py"
[profile.own.zone.lan]
command = "python x.py"
[profile.own.variant.mac]
when = { platforms = ["macos"] }
programs = ["python3"]
command = "python3 x.py"
"#;

const TOO_OLD: &str = "broker local is older than the key `programs` of a profile variant";

fn mac(mut script: Script, programs: &[&str]) -> Script {
    let caps = &mut script.runners[0].caps;
    caps.platforms = ["macos".to_string()].into();
    caps.programs = programs.iter().map(|p| p.to_string()).collect();
    script
}

fn rig() -> Rig {
    let rig = Rig::new();
    let profiles = repo_root().join(".localrunner").join("profiles.toml");
    rig.files
        .put(&profiles, format!("{PROFILES}{OWN}").as_bytes());
    rig
}

async fn verdict(rig: &Rig) -> DryRunVerdict {
    let cli = rig.cli().await;
    let mut req = submit("own", None);
    req.dry_run = true;
    cli.send(CliRequest::Submit(req)).await;
    match cli.reply().await {
        CliReply::DryRun { verdict, .. } => verdict,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_runner_is_judged_by_the_programs_of_the_variant_it_matches() {
    for (has, fits) in [("python3", true), ("git", false)] {
        let mut rig = rig();
        let _local = rig.local_broker(mac(Script::local_runner(), &[has]));
        rig.start();
        match verdict(&rig).await {
            DryRunVerdict::Accepted { .. } => assert!(fits, "{has}"),
            DryRunVerdict::Refused { detail, .. } => {
                assert!(!fits, "{has}: {detail}");
                assert!(detail.contains("python3 not found"), "{detail}");
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn an_older_broker_does_not_get_an_order_whose_variant_has_its_own_programs() {
    let mut rig = rig();
    let script = mac(Script::local_runner(), &["git", "python3"]);
    let local = rig.local_broker(script.without_variant_programs());
    rig.start();
    let DryRunVerdict::Refused { detail, .. } = verdict(&rig).await else {
        panic!("the only broker is too old")
    };
    assert!(detail.contains(TOO_OLD), "{detail}");
    let cli = rig.cli().await;
    cli.submit(submit("unit", None)).await;
    until(&local, "order sent", || local.orders().len() == 1).await;
    assert_eq!(local.orders()[0].spec.profile, "unit");
}

#[tokio::test]
async fn the_order_goes_past_an_older_broker_to_one_that_knows_the_key() {
    let mut rig = rig();
    let script = mac(Script::local_runner(), &["git", "python3"]);
    let local = rig.local_broker(script.without_variant_programs());
    let far = rig.broker(
        "far",
        Zone::Lan,
        mac(Script::linux(Zone::Lan), &["python3"]),
    );
    rig.join("far").await;
    rig.start();
    let cli = rig.cli().await;
    cli.submit(submit("own", None)).await;
    until(&far, "order sent", || far.orders().len() == 1).await;
    assert!(local.orders().is_empty());
    let sent = &far.orders()[0].spec;
    assert_eq!(sent.requirements.variant_programs.len(), 1);
}
