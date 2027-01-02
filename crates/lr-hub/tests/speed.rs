mod common;

use common::broker::{FakeBroker, Script};
use common::*;
use lr_abstractions::{Files, BENCH_VERSION};
use lr_core::{Requirements, Zone};
use lr_proto::{
    BrokerToHub, CliReply, CliRequest, DryRunVerdict, ProtocolError, ProtocolErrorCode, SpeedScore,
    SpeedScores, SubmitRequest,
};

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
    let cli = rig.cli().await;
    let mut req = submit("unit", None);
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
    let _local = rig.local_broker(capped(Script::local_runner(), 500));
    let _far = rig.broker(
        "far",
        Zone::Shared,
        capped(Script::linux(Zone::Shared), 800),
    );
    let text = format!("[measured]\n\"far:r1\" = {{ speed = 0.5, bench = {BENCH_VERSION} }}\n");
    speeds_are(&rig, &text).await;
    rig.join("far").await;
    rig.start();
    let (verdict, _) = dry_run(&rig).await;
    let DryRunVerdict::Refused { detail, .. } = verdict else {
        panic!("{verdict:?}")
    };
    assert!(
        detail.contains("the runner ceiling is 800 s (speed 0.5)"),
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

async fn measured(broker: &FakeBroker, scores: &[(Option<&str>, u64)]) {
    let scores = scores
        .iter()
        .map(|(runner, score)| SpeedScore {
            runner: runner.map(str::to_string),
            score: *score,
            bench: BENCH_VERSION,
        })
        .collect();
    broker
        .send(BrokerToHub::SpeedScores(SpeedScores { scores }))
        .await;
}

async fn taken(rig: &Rig, broker: &FakeBroker, nth: usize) -> String {
    broker
        .send(BrokerToHub::Error(ProtocolError {
            code: ProtocolErrorCode::Malformed,
            message: "after the scores".into(),
            supported: None,
        }))
        .await;
    until_log(&rig.log, "the scores are taken", || {
        rig.log_text().matches("after the scores").count() == nth
    })
    .await;
    let bytes = rig.files.read(&speeds_file()).await.unwrap();
    String::from_utf8(bytes.unwrap_or_default()).unwrap()
}

#[tokio::test]
async fn pushed_scores_are_stored_against_the_own_machine() {
    let mut rig = Rig::new();
    let local = rig.local_broker(Script::local_runner());
    rig.start();
    until(&local, "connected", || local.hellos() == 1).await;
    let stored = format!(
        "[own]\n\"far:r9\" = 2.0\n[measured]\n\"far:r7\" = {{ speed = 0.7, bench = {BENCH_VERSION} }}\n"
    );
    speeds_are(&rig, &stored).await;
    measured(&local, &[(Some("local:vm"), 500)]).await;
    let text = taken(&rig, &local, 1).await;
    assert!(!text.contains("local:vm"), "no unit yet: {text}");
    measured(&local, &[(None, 1000)]).await;
    let speeds = lr_hub::parse_speeds(&taken(&rig, &local, 2).await).unwrap();
    assert_eq!(speeds.measured["local:vm"].milli, 500);
    assert_eq!(speeds.measured["far:r7"].milli, 700);
    assert_eq!(speeds.own["far:r9"], 2000);
    measured(&local, &[(None, 2000)]).await;
    let speeds = lr_hub::parse_speeds(&taken(&rig, &local, 3).await).unwrap();
    assert_eq!(speeds.measured["local:vm"].milli, 300);
    assert_eq!(speeds.unit.map(|u| u.score), Some(2000));
}
