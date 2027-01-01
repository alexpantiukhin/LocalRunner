mod common;

use common::{caps, req};
use lr_core::{
    apply_layer, parse_layer_file, parse_profiles, satisfies, Capabilities, LayerError,
    Requirements, Scaling,
};

fn measured(score: u64) -> Capabilities {
    Capabilities {
        core_score: Some(score),
        bench: Some(1),
        ..caps()
    }
}

fn scaled() -> Requirements {
    let mut r = req(1024, 2, 600);
    r.scaling = Some(Box::new(Scaling {
        timeout: Some("200 + 400 / speed".into()),
        cpu: Some("2 / speed".into()),
        base_timeout_s: 600,
        base_cpu: 2,
        hub_score: 1000,
        bench: 1,
        ..Scaling::default()
    }));
    r
}

#[test]
fn the_values_follow_the_speed_of_the_runner() {
    let r = scaled();
    let slow = r.for_runner("slow", &measured(500));
    assert_eq!((slow.timeout_s, slow.cpu), (1000, 4));
    let ran = slow.ran_with().unwrap();
    assert_eq!((ran.timeout_s, ran.cpu, ran.speed_milli), (1000, 4, 500));
    let fast = r.for_runner("fast", &measured(2000));
    assert_eq!((fast.timeout_s, fast.cpu), (400, 1));
    let again = slow.for_runner("slow", &measured(500));
    assert_eq!((again.timeout_s, again.cpu), (1000, 4));
    let back = slow.unscaled();
    assert_eq!(back, r);
}

#[test]
fn a_runner_without_a_comparable_measurement_counts_as_speed_one() {
    let r = scaled();
    let other_bench = Capabilities {
        bench: Some(2),
        ..measured(500)
    };
    for caps in [caps(), other_bench] {
        assert_eq!(r.for_runner("r", &caps).timeout_s, 600);
    }
}

#[test]
fn a_speed_set_by_hand_wins_over_the_measured_one() {
    let mut r = scaled();
    r.scaling
        .as_mut()
        .unwrap()
        .manual_milli
        .insert("r".into(), 250);
    assert_eq!(r.for_runner("r", &measured(2000)).timeout_s, 1800);
    assert_eq!(r.for_runner("local:r", &measured(2000)).timeout_s, 1800);
    assert_eq!(r.for_runner("other", &measured(2000)).timeout_s, 400);
}

#[test]
fn step_timeouts_scale_in_the_proportion_of_the_job_timeout() {
    let r = scaled();
    let slow = r.for_runner("slow", &measured(500));
    assert_eq!(slow.step_timeout_s(600), 1000);
    assert_eq!(slow.step_timeout_s(60), 100);
    assert_eq!(slow.step_timeout_s(100), 167);
    assert_eq!(slow.step_timeout_s(0), 0);
    assert_eq!(r.step_timeout_s(60), 60);
}

#[test]
fn a_broker_that_trims_clamps_the_value_of_the_runner() {
    let mut r = scaled();
    let scaling = r.scaling.as_mut().unwrap();
    scaling.limit_timeout_s = Some(900);
    scaling.limit_trim = true;
    let slow = r.for_runner("slow", &measured(500));
    assert_eq!(slow.timeout_s, 900);
    assert_eq!(slow.step_timeout_s(600), 900);
    assert_eq!(slow.step_timeout_s(60), 90);
}

#[test]
fn a_step_follows_the_timeout_granted_after_the_trim() {
    let mut r = req(1024, 1, 100);
    r.scaling = Some(Box::new(Scaling {
        timeout: Some("200".into()),
        base_timeout_s: 100,
        hub_score: 1000,
        bench: 1,
        limit_timeout_s: Some(150),
        limit_trim: true,
        ..Scaling::default()
    }));
    let granted = r.for_runner("r", &measured(1000));
    assert_eq!(granted.timeout_s, 150);
    assert_eq!(granted.step_timeout_s(40), 60);
}

#[test]
fn a_runner_the_computed_values_do_not_suit_says_its_speed() {
    let mut r = scaled();
    let small = Capabilities {
        cpu: 3,
        max_job_timeout_s: Some(800),
        ..measured(500)
    };
    let why = satisfies(&small, &r, "slow").unwrap_err().to_string();
    assert!(
        why.contains("needs 4 CPU, the runner has 3 (speed 0.50)"),
        "{why}"
    );
    assert!(
        why.contains("needs a timeout of 1000 s, the runner ceiling is 800 s (speed 0.50)"),
        "{why}"
    );
    let scaling = r.scaling.as_mut().unwrap();
    scaling.limit_cpu = Some(3);
    scaling.limit_timeout_s = Some(900);
    let why = satisfies(&measured(500), &r, "slow")
        .unwrap_err()
        .to_string();
    assert!(
        why.contains("needs 4 CPU, the pool maximum is 3 (speed 0.50)"),
        "{why}"
    );
    assert!(
        why.contains("the timeout ceiling is 900 s, 1000 needed (speed 0.50)"),
        "{why}"
    );
    assert!(satisfies(&measured(2000), &r, "fast").is_ok());
}

#[test]
fn an_order_stored_without_formulas_reads_as_before() {
    let mut value = serde_json::to_value(req(1024, 1, 600)).unwrap();
    assert!(value.get("scaling").is_none());
    value.as_object_mut().unwrap().remove("scaling");
    let back: Requirements = serde_json::from_value(value).unwrap();
    assert_eq!(back.scaling, None);
    let text = serde_json::to_string(&scaled()).unwrap();
    let back: Requirements = serde_json::from_str(&text).unwrap();
    assert_eq!(back, scaled());
}

#[test]
fn a_formula_of_the_hub_layer_sets_the_value_of_speed_one() {
    let file = parse_layer_file(
        "f.toml",
        "project = \"a/b\"\n[profile.x]\ntimeout_s = \"200 + 400 / speed\"\ncpu = \"2 / speed\"\n",
    )
    .unwrap();
    let mut profile =
        parse_profiles("[profile.x]\nzones = [\"local\"]\ncommand = \"c\"\ntimeout_s = 100\n")
            .unwrap()
            .remove(0);
    let keys = apply_layer(&mut profile, &file.profiles["x"]);
    assert_eq!(keys, ["timeout_s", "cpu"]);
    let needs = Requirements::from_profile(&profile, None).unwrap();
    assert_eq!((needs.timeout_s, needs.cpu), (600, 2));
}

#[test]
fn a_bad_formula_in_a_layer_file_names_the_profile_and_the_key() {
    let text = "project = \"a/b\"\n[profile.x]\ncpu = \"2 / cores\"\n";
    match parse_layer_file("f.toml", text) {
        Err(LayerError::Invalid { reason, .. }) => {
            assert!(reason.contains("profile x: cpu:"), "{reason}");
            assert!(reason.contains("cores"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
}
