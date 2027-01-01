mod common;

use common::broker::{FakeBroker, Script};
use common::*;
use lr_abstractions::{Files, BENCH_VERSION};
use lr_core::{Requirements, Zone};
use lr_proto::{CliReply, CliRequest, DryRunVerdict, SubmitRequest};

const FORMULAS: &str =
    "project = \"acme/app\"\n[profile.unit]\ntimeout_s = \"200 + 400 / speed\"\ncpu = \"2 / speed\"\n";

fn rig() -> Rig {
    let rig = Rig::new();
    rig.files
        .put(&layers_dir().join("a.toml"), FORMULAS.as_bytes());
    rig
}

/// A runner with a timeout ceiling.
fn capped(mut script: Script, ceiling: u64) -> Script {
    script.runners[0].caps.max_job_timeout_s = Some(ceiling);
    script
}

async fn sent(rig: &Rig, broker: &FakeBroker, req: SubmitRequest) -> Requirements {
    let cli = rig.cli().await;
    cli.submit(req).await;
    until(broker, "order sent", || broker.orders().len() == 1).await;
    broker.orders()[0].spec.requirements.clone()
}

async fn dry_run(rig: &Rig) -> (DryRunVerdict, Vec<String>) {
    dry_run_on(rig, None).await
}

async fn dry_run_on(rig: &Rig, platform: Option<&str>) -> (DryRunVerdict, Vec<String>) {
    let cli = rig.cli().await;
    let mut req = submit("unit", platform);
    req.dry_run = true;
    cli.send(CliRequest::Submit(req)).await;
    match cli.reply().await {
        CliReply::DryRun {
            verdict, warnings, ..
        } => (verdict, warnings),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_formula_is_sent_with_its_base_value() {
    let mut rig = rig();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let needs = sent(&rig, &local, submit("unit", None)).await;
    assert_eq!((needs.timeout_s, needs.cpu), (600, 2));
    assert_eq!(needs.hub_values, ["timeout_s", "cpu"]);
    let scaling = needs.scaling.unwrap();
    assert_eq!(scaling.timeout.as_deref(), Some("200 + 400 / speed"));
    assert_eq!(scaling.cpu.as_deref(), Some("2 / speed"));
    assert_eq!((scaling.base_timeout_s, scaling.base_cpu), (600, 2));
    assert!(scaling.speeds_milli.is_empty());
}

#[tokio::test]
async fn run_flags_replace_a_formula() {
    let mut rig = rig();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    let mut req = submit("unit", None);
    req.timeout_s = Some(500);
    req.cpu = Some(3);
    let needs = sent(&rig, &local, req).await;
    assert_eq!((needs.timeout_s, needs.cpu), (500, 3));
    assert_eq!(needs.scaling, None);
    assert!(needs.hub_values.is_empty());
}

async fn speeds_are(rig: &Rig, text: &str) {
    rig.files
        .write(&speeds_file(), text.as_bytes())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_order_carries_the_speeds_of_the_runners_of_its_broker() {
    let mut rig = rig();
    let local = rig.local_broker(capped(Script::local_runner(), 500));
    let far = rig.broker("far", Zone::Shared, Script::linux(Zone::Shared));
    let text = format!(
        "[own]\n\"far:r1\" = 3\n\"local:r1\" = 0.25\n[measured]\n\"far:r1\" = {{ speed = 0.5, bench = {BENCH_VERSION} }}\n\"far:r2\" = {{ speed = 0.5, bench = {BENCH_VERSION} }}\n\"far:r3\" = {{ speed = 0.5, bench = {} }}\n",
        BENCH_VERSION + 1
    );
    speeds_are(&rig, &text).await;
    rig.join("far").await;
    rig.start();
    let needs = sent(&rig, &far, submit("unit", None)).await;
    assert!(local.orders().is_empty());
    let speeds = needs.scaling.unwrap().speeds_milli;
    assert_eq!(
        speeds.into_iter().collect::<Vec<_>>(),
        [("r1".to_string(), 3000), ("r2".to_string(), 500)]
    );
}

#[tokio::test]
async fn a_runner_is_judged_by_the_values_of_its_speed() {
    let mut rig = rig();
    let _far = rig.broker(
        "far",
        Zone::Shared,
        capped(Script::linux(Zone::Shared), 800),
    );
    let text = format!("[measured]\n\"far:r1\" = {{ speed = 0.5, bench = {BENCH_VERSION} }}\n");
    speeds_are(&rig, &text).await;
    rig.join("far").await;
    rig.start();
    let (verdict, _) = dry_run_on(&rig, Some("linux")).await;
    let DryRunVerdict::Refused { detail, .. } = verdict else {
        panic!("{verdict:?}")
    };
    assert!(
        detail.contains("the runner ceiling is 800 s (speed 0.50)"),
        "{detail}"
    );
}

#[tokio::test]
async fn an_older_broker_gets_base_values_and_a_warning() {
    let mut rig = rig();
    let script = capped(Script::local_runner(), 800);
    let local = rig.local_broker(script.without_speed_formulas());
    rig.start();
    let (verdict, warnings) = dry_run(&rig).await;
    assert!(
        matches!(verdict, DryRunVerdict::Accepted { .. }),
        "{verdict:?}"
    );
    let warning = "warning: broker local is older than speed formulas: runners there get the values of speed 1; upgrade localrunner on its machine";
    assert_eq!(warnings, [warning]);
    let needs = sent(&rig, &local, submit("unit", None)).await;
    assert_eq!((needs.timeout_s, needs.cpu), (600, 2));
}
