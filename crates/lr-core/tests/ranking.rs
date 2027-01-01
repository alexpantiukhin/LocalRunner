mod common;

use common::{caps, declared_mem, entry, idle, policy, runner};
use lr_core::{
    Capabilities, Condition, Policy, QueueEntry, RulePolicy, RunnerRule, RunnerView, Zone,
};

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

#[test]
fn default_runner_ranking_is_zone_then_memory_cores_name() {
    let runners = [
        sized("c", 16384, 8),
        sized("b", 8192, 8),
        sized("a", 8192, 8),
        sized("d", 8192, 16),
    ];
    let zones = [Zone::Lan, Zone::Local, Zone::Local, Zone::Local];
    let candidates: Vec<(&RunnerView, Zone)> = runners.iter().zip(zones).collect();
    let p = policy(8192, 8);
    let e = entry("j", "agent", 0);
    let ranked = p.rank_runners(&e, candidates, idle(&p), &declared_mem(&e));
    let names: Vec<&str> = ranked.iter().map(|r| r.candidate.0.name.as_str()).collect();
    assert_eq!(names, ["d", "a", "b", "c"]);
    assert!(ranked
        .iter()
        .all(|r| r.reason == "zone, memory, cores, name"));
}

#[test]
fn runner_order_is_the_first_key_and_a_rule_replaces_it() {
    let runners = [
        sized("c", 16384, 8),
        sized("b", 8192, 8),
        sized("a", 8192, 8),
        sized("d", 8192, 16),
    ];
    let zones = [Zone::Lan, Zone::Local, Zone::Local, Zone::Local];
    let candidates = || -> Vec<(&RunnerView, Zone)> { runners.iter().zip(zones).collect() };
    let names = |p: &RulePolicy, e: &QueueEntry| -> Vec<String> {
        p.rank_runners(e, candidates(), idle(p), &declared_mem(e))
            .iter()
            .map(|r| r.candidate.0.name.clone())
            .collect()
    };
    let mut p = policy(8192, 8);
    p.runner_order = vec!["c".into()];
    let mut of_x = entry("j", "agent", 0);
    of_x.order.declared.project = Some("x".into());
    let other = entry("k", "agent", 0);
    assert_eq!(names(&p, &of_x), ["c", "d", "a", "b"]);
    assert_eq!(
        p.rank_runners(&of_x, candidates(), idle(&p), &declared_mem(&of_x))[0].reason,
        "runner order"
    );
    p.runner_rules.push(RunnerRule {
        name: Some("x-first".into()),
        when: Condition {
            project: Some("x".into()),
            ..Condition::default()
        },
        runner_order: vec!["b".into()],
    });
    assert_eq!(names(&p, &of_x), ["b", "d", "a", "c"]);
    assert_eq!(
        p.rank_runners(&of_x, candidates(), idle(&p), &declared_mem(&of_x))[0].reason,
        "runner rule `x-first`"
    );
    assert_eq!(names(&p, &other), ["c", "d", "a", "b"]);
}
