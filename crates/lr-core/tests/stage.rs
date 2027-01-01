mod common;

use common::{
    caps, declared_mem, entry, entry_with, idle, pair, plan, policy, req, runner, runner_at,
    running, started,
};
use lr_core::{
    Capabilities, Leftover, Measure, Policy, Prefer, QueueEntry, ResourceStage, RunnerStage,
    RunnerView, Zone, ZoneRanking,
};

fn ranking(steps: &[&str]) -> ZoneRanking {
    let steps: Vec<String> = steps.iter().map(|s| s.to_string()).collect();
    ZoneRanking::parse(&steps).unwrap()
}

fn sized(name: &str, mem_mb: u64, cpu: u32) -> RunnerView {
    RunnerView {
        caps: Capabilities {
            core_score: None,
            bench: None,
            mem_mb,
            cpu,
            ..caps()
        },
        ..runner(name)
    }
}

fn resources(prefer: Prefer, measure: Measure, step: Option<u64>) -> RunnerStage {
    RunnerStage::Resources(ResourceStage {
        prefer,
        measure,
        step,
    })
}

fn asking(mem_mb: u64, cpu: u32, stages: Vec<RunnerStage>) -> QueueEntry {
    let mut e = entry("j", "agent", 0);
    e.order.requirements.mem_mb = mem_mb;
    e.order.requirements.cpu = cpu;
    e.order.runner_stages = stages;
    e
}

fn names(entry: &QueueEntry, candidates: Vec<(&RunnerView, Zone)>) -> Vec<String> {
    let p = policy(65_536, 32);
    p.rank_runners(entry, candidates, idle(&p), &declared_mem(entry))
        .iter()
        .map(|r| r.candidate.0.name.clone())
        .collect()
}

#[test]
fn zones_of_one_step_rank_equal() {
    let r = ranking(&["remote+lan", "local"]);
    assert_eq!(r.rank(Zone::Remote), r.rank(Zone::Lan));
    assert!(r.rank(Zone::Lan) < r.rank(Zone::Local));
    assert_eq!(r.to_string(), "remote+lan > local");
}

#[test]
fn an_unnamed_shared_zone_lies_between_local_and_lan() {
    let near = ZoneRanking::nearest_first();
    assert!(near.rank(Zone::Local) < near.rank(Zone::Shared));
    assert!(near.rank(Zone::Shared) < near.rank(Zone::Lan));
    let far = ranking(&["remote", "lan", "local"]);
    assert!(far.rank(Zone::Lan) < far.rank(Zone::Shared));
    assert!(far.rank(Zone::Shared) < far.rank(Zone::Local));
    let one = ranking(&["local+lan", "remote"]);
    assert_eq!(one.rank(Zone::Shared), one.rank(Zone::Local));
    let named = ranking(&["shared", "remote", "lan", "local"]);
    assert!(named.rank(Zone::Shared) < named.rank(Zone::Remote));
}

#[test]
fn a_zone_order_names_each_zone_once() {
    for steps in [
        vec!["local", "lan"],
        vec!["local", "lan", "remote", "lan"],
        vec!["local", "lan", "moon"],
        vec!["local+", "lan", "remote"],
        vec![],
    ] {
        let steps: Vec<String> = steps.into_iter().map(String::from).collect();
        assert!(ZoneRanking::parse(&steps).is_err(), "accepted: {steps:?}");
    }
}

#[test]
fn the_leftover_is_what_the_capacity_and_the_free_part_leave() {
    let left = Leftover::after((16_384, 8), (8_192, 6), 4_096, 2);
    assert_eq!((left.mem_mb, left.cpu), (4_096, 4));
    assert_eq!(left.share_bp, 2_500);
    let runner_is_smaller = Leftover::after((4_096, 4), (65_536, 32), 1_024, 1);
    assert_eq!(
        (runner_is_smaller.mem_mb, runner_is_smaller.cpu),
        (3_072, 3)
    );
    assert_eq!(Leftover::after((0, 0), (0, 0), 1, 1).share_bp, 0);
}

#[test]
fn a_step_makes_close_values_equal_and_a_missing_value_goes_last() {
    let small = ResourceStage {
        prefer: Prefer::Smallest,
        measure: Measure::Memory,
        step: Some(4_096),
    };
    assert_eq!(small.key(Some(100)), small.key(Some(4_095)));
    assert!(small.key(Some(4_095)) < small.key(Some(4_096)));
    assert!(small.key(Some(u64::MAX)) < small.key(None));
    let large = ResourceStage {
        prefer: Prefer::Largest,
        ..small
    };
    assert!(large.key(Some(4_096)) < large.key(Some(100)));
    assert!(large.key(Some(0)) < large.key(None));
}

#[test]
fn the_stages_of_the_order_rank_the_runners() {
    let (big, small, far) = (
        sized("big", 32_768, 16),
        sized("small", 8_192, 4),
        sized("far", 4_096, 4),
    );
    let candidates = || {
        vec![
            (&big, Zone::Local),
            (&small, Zone::Local),
            (&far, Zone::Remote),
        ]
    };
    assert_eq!(
        names(&asking(2_048, 1, vec![]), candidates()),
        ["big", "small", "far"]
    );
    let smallest = resources(Prefer::Smallest, Measure::Memory, None);
    assert_eq!(
        names(&asking(2_048, 1, vec![smallest.clone()]), candidates()),
        ["far", "small", "big"]
    );
    let local_first = RunnerStage::Zone {
        order: ZoneRanking::nearest_first(),
    };
    assert_eq!(
        names(&asking(2_048, 1, vec![local_first, smallest]), candidates()),
        ["small", "big", "far"]
    );
    let remote_first = RunnerStage::Zone {
        order: ranking(&["remote", "lan", "local"]),
    };
    assert_eq!(
        names(&asking(2_048, 1, vec![remote_first]), candidates()),
        ["far", "big", "small"]
    );
    let equal_enough = resources(Prefer::Smallest, Measure::Memory, Some(65_536));
    assert_eq!(
        names(&asking(2_048, 1, vec![equal_enough]), candidates()),
        ["big", "small", "far"]
    );
}

#[test]
fn the_runner_order_of_the_broker_goes_before_the_stages() {
    let (big, small) = (sized("big", 32_768, 16), sized("small", 8_192, 4));
    let e = asking(
        1_024,
        1,
        vec![resources(Prefer::Smallest, Measure::Memory, None)],
    );
    let candidates = || vec![(&small, Zone::Local), (&big, Zone::Local)];
    let mut p = policy(65_536, 32);
    assert_eq!(
        p.runner_order_reason(&e).as_deref(),
        Some("stages of the hub: resources smallest memory")
    );
    p.runner_order = vec!["big".into()];
    let ranked = p.rank_runners(&e, candidates(), idle(&p), &declared_mem(&e));
    assert_eq!(ranked[0].candidate.0.name, "big");
    assert_eq!(
        p.runner_order_reason(&e).as_deref(),
        Some("runner order, then stages of the hub: resources smallest memory")
    );
}

#[test]
fn a_stage_of_an_order_reads_back_from_its_wire_form() {
    let stages = vec![
        RunnerStage::Zone {
            order: ranking(&["remote+lan", "local"]),
        },
        resources(Prefer::Largest, Measure::Fill, Some(10)),
    ];
    let json = serde_json::to_string(&stages).unwrap();
    assert_eq!(
        json,
        r#"[{"by":"zone","order":["remote+lan","local"]},{"by":"resources","prefer":"largest","measure":"fill","step":10}]"#
    );
    assert_eq!(
        serde_json::from_str::<Vec<RunnerStage>>(&json).unwrap(),
        stages
    );
}

fn chosen_while_part_of_the_pool_is_held(
    stages: Vec<RunnerStage>,
    idle: [RunnerView; 2],
) -> Vec<(String, String)> {
    let holding = running(
        entry_with("held", "agent", 0, req(10_240, 1, 600)),
        "busy",
        0,
    );
    let [a, b] = idle;
    started(&plan(
        &policy(16_384, 8),
        &[asking(1_024, 1, stages)],
        &[sized("busy", 16_384, 8), a, b],
        &[holding],
        1_000,
    ))
}

#[test]
fn a_resources_stage_compares_what_is_free_now_and_not_the_capacity() {
    for (prefer, expected) in [(Prefer::Largest, "small"), (Prefer::Smallest, "large")] {
        let chosen = chosen_while_part_of_the_pool_is_held(
            vec![resources(prefer, Measure::Fill, None)],
            [sized("large", 16_384, 8), sized("small", 4_096, 4)],
        );
        assert_eq!(chosen, [pair("j", expected)], "{prefer:?}");
    }
}

#[test]
fn runners_with_equal_free_memory_go_to_the_next_stage() {
    let far = RunnerView {
        caps: sized("small", 8_192, 4).caps,
        ..runner_at("small", "8.8.8.8")
    };
    let nearest = RunnerStage::Zone {
        order: ZoneRanking::nearest_first(),
    };
    let chosen = chosen_while_part_of_the_pool_is_held(
        vec![resources(Prefer::Smallest, Measure::Memory, None), nearest],
        [sized("large", 16_384, 8), far],
    );
    assert_eq!(chosen, [pair("j", "large")]);
}

#[test]
fn runners_equal_on_every_stage_are_compared_by_capacity() {
    for (prefer, expected) in [(Prefer::Largest, "large"), (Prefer::Smallest, "small")] {
        let chosen = chosen_while_part_of_the_pool_is_held(
            vec![resources(prefer, Measure::Memory, None)],
            [sized("large", 16_384, 8), sized("small", 8_192, 4)],
        );
        assert_eq!(chosen, [pair("j", expected)], "{prefer:?}");
    }
}

#[test]
fn a_busy_large_runner_is_passed_over_for_an_idle_smaller_one() {
    for prefer in [Prefer::Largest, Prefer::Smallest] {
        let out = plan(
            &policy(32_768, 16),
            &[asking(
                1_024,
                1,
                vec![resources(prefer, Measure::Memory, None)],
            )],
            &[sized("large", 16_384, 8), sized("small", 8_192, 4)],
            &[running(
                entry_with("held", "agent", 0, req(2_048, 1, 600)),
                "large",
                0,
            )],
            1_000,
        );
        assert_eq!(started(&out), [pair("j", "small")], "{prefer:?}");
    }
}
