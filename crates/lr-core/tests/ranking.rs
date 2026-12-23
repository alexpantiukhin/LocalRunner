mod common;

use common::{caps, entry, policy, runner};
use lr_core::{Capabilities, Policy, RunnerView, Zone};

fn sized(name: &str, mem_mb: u64, cpu: u32) -> RunnerView {
    RunnerView {
        caps: Capabilities {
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
    let ranked = policy(8192, 8).rank_runners(&entry("j", "agent", 0), candidates);
    let names: Vec<&str> = ranked.iter().map(|r| r.candidate.0.name.as_str()).collect();
    assert_eq!(names, ["d", "a", "b", "c"]);
    assert!(ranked
        .iter()
        .all(|r| r.reason == "zone, memory, cores, name"));
}
