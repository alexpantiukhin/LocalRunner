mod common;

use common::{
    entry, entry_with, ipc_runner, policy, req, runner, runner_at, running, set, site, slot_entry,
    slots_only_runner,
};
use lr_core::{
    check_runners, pick_next, suitable, suitable_for, Endpoint, MachineRef, MismatchReason, Plan,
    QueueEntry, QueueState, Reject, RulePolicy, RunnerView, RunningJob, ServeLog, Timestamp, Wait,
    Zone,
};

fn plan(p: &RulePolicy, queue: &[QueueEntry], runners: &[RunnerView], run: &[RunningJob]) -> Plan {
    let served = ServeLog::default();
    let state = QueueState {
        queue,
        runners,
        running: run,
        served: &served,
    };
    pick_next(p, &site(), &state, Timestamp(1_000))
}

fn runner_of(p: &Plan, job: &str) -> Option<String> {
    p.assignments
        .iter()
        .find(|a| a.job.0 == job)
        .map(|a| a.runner.clone())
}

fn local_only_entry(job: &str, user: &str) -> QueueEntry {
    let mut r = req(1024, 1, 600);
    r.platform = None;
    r.zones = Some(std::collections::BTreeSet::from([Zone::Local]));
    let mut e = entry_with(job, "agent", 0, r);
    e.client.endpoint = Endpoint::Ipc {
        os_user: user.into(),
    };
    e
}

#[test]
fn a_local_only_order_matches_only_the_runner_of_that_installation() {
    let runners = [
        runner("lan-free"),
        ipc_runner("bob-runner", "bob"),
        ipc_runner("alex-runner", "alex"),
    ];
    let e = local_only_entry("wt", "alex");
    let out = plan(&policy(8192, 8), std::slice::from_ref(&e), &runners, &[]);
    assert_eq!(runner_of(&out, "wt").as_deref(), Some("alex-runner"));
    let busy = running(entry("x", "agent", 0), "alex-runner", 0);
    let out = plan(
        &policy(8192, 8),
        std::slice::from_ref(&e),
        &runners,
        &[busy],
    );
    assert!(out.assignments.is_empty());
    assert_eq!(out.waiting[0].1, Wait::RunnerBusy);
    assert_eq!(Wait::RunnerBusy.to_string(), "the runner is busy");
}

#[test]
fn a_joined_runner_is_not_in_the_local_zone_and_the_reason_names_the_zones() {
    let e = local_only_entry("wt", "alex");
    let err = suitable(&e, &runner("office"), &site()).unwrap_err();
    assert!(
        err.reasons.iter().any(|r| matches!(
            r,
            MismatchReason::Zone {
                runner: Zone::Lan,
                ..
            }
        )),
        "{err:?}"
    );
    assert!(err.to_string().contains("allowed zones local"), "{err}");
    let err = suitable(&e, &ipc_runner("bob-runner", "bob"), &site()).unwrap_err();
    assert!(err.to_string().contains("allowed zones"), "{err}");
}

#[test]
fn a_local_only_order_with_no_online_local_runner_is_rejected_with_the_start_hint() {
    let e = local_only_entry("wt", "alex");
    let mut off = ipc_runner("alex-runner", "alex");
    off.online = false;
    let err = check_runners(&e, &[runner("lan"), runner("office")], &site()).unwrap_err();
    assert_eq!(err, Reject::NoRunnerOnMachine);
    assert!(err.to_string().contains("start it"));
    assert_eq!(
        check_runners(&e, &[off], &site()),
        Err(Reject::NoRunnerOnMachine)
    );
}

#[test]
fn a_local_only_order_with_an_online_unsuitable_runner_is_rejected_with_numbers() {
    let mut e = local_only_entry("wt", "alex");
    e.order.requirements.mem_mb = 32768;
    let err = check_runners(&e, &[ipc_runner("alex-runner", "alex")], &site()).unwrap_err();
    let Reject::NoMatchingRunner { runners } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(runners[0].0, "alex-runner");
    assert!(err
        .to_string()
        .contains("needs 32768 MB, the runner has 16384"));
}

#[test]
fn order_no_runner_suits_is_rejected_with_numbers() {
    let mut r = req(1024, 1, 600);
    r.programs = vec![lr_core::Program {
        name: "adb".into(),
        check: None,
    }];
    let e = entry_with("x", "agent", 0, r);
    let mut off = runner("off");
    off.online = false;
    let err = check_runners(&e, &[runner("r1"), off], &site()).unwrap_err();
    assert!(err.to_string().contains("r1: adb not found"));
    assert!(err.to_string().contains("off: adb not found"));
}

#[test]
fn order_whose_suitable_runners_are_offline_waits() {
    let e = entry("x", "agent", 0);
    let mut off = runner("off");
    off.online = false;
    assert!(check_runners(&e, std::slice::from_ref(&off), &site()).is_ok());
    let out = plan(&policy(8192, 8), &[e], &[off], &[]);
    assert_eq!(
        out.waiting[0].1,
        Wait::RunnerOffline {
            runners: vec!["off".into()],
            unreported: Vec::new(),
        }
    );
}

#[test]
fn order_whose_suitable_runner_is_draining_waits_for_the_drain_not_for_a_return() {
    let e = entry("x", "agent", 0);
    let mut draining = runner("r1");
    draining.online = false;
    draining.draining = true;
    let out = plan(&policy(8192, 8), &[e], &[draining], &[]);
    assert_eq!(out.waiting[0].1, Wait::RunnerDraining);
    assert_eq!(
        Wait::RunnerDraining.to_string(),
        "the matching runners are draining"
    );
}

fn zoned_runners() -> Vec<RunnerView> {
    vec![
        runner_at("remote", "8.8.8.8"),
        runner_at("lan", "192.168.1.20"),
        RunnerView {
            caps: lr_core::Capabilities {
                machine: Some(MachineRef("alex".into())),
                ..common::caps()
            },
            ..ipc_runner("local", "alex")
        },
    ]
}

fn local_client(job: &str) -> QueueEntry {
    let mut e = entry(job, "agent", 0);
    e.client.endpoint = Endpoint::Ipc {
        os_user: "alex".into(),
    };
    e
}

#[test]
fn nearest_suitable_runner_is_preferred() {
    let out = plan(
        &policy(8192, 8),
        &[local_client("a")],
        &zoned_runners(),
        &[],
    );
    assert_eq!(runner_of(&out, "a").as_deref(), Some("local"));
    assert_eq!(out.assignments[0].zone, Zone::Local);
}

#[test]
fn zone_order_can_be_reversed() {
    let mut p = policy(8192, 8);
    p.runner_zone_order = vec![Zone::Remote, Zone::Lan, Zone::Local];
    let out = plan(&p, &[local_client("a")], &zoned_runners(), &[]);
    assert_eq!(runner_of(&out, "a").as_deref(), Some("remote"));
}

#[test]
fn busy_near_runner_does_not_block_a_free_far_one() {
    let busy = running(entry("x", "agent", 0), "local", 0);
    let out = plan(
        &policy(8192, 8),
        &[local_client("a")],
        &zoned_runners(),
        &[busy],
    );
    assert_eq!(runner_of(&out, "a").as_deref(), Some("lan"));
}

#[test]
fn unsuitable_near_runner_is_skipped_for_a_suitable_far_one() {
    let mut runners = zoned_runners();
    runners[2].caps.platforms = set(&["windows"]);
    runners[1].caps.platforms = set(&["windows"]);
    let out = plan(&policy(8192, 8), &[local_client("a")], &runners, &[]);
    assert_eq!(runner_of(&out, "a").as_deref(), Some("remote"));
}

#[test]
fn order_zone_limit_is_a_hard_boundary() {
    let mut e = local_client("a");
    e.order.requirements.zones = Some(Zone::up_to(Zone::Lan));
    let runners = zoned_runners();
    let busy = [
        running(entry("x", "agent", 0), "local", 0),
        running(entry("y", "agent", 0), "lan", 0),
    ];
    let mut p = policy(8192, 8);
    p.runner_zone_order = vec![Zone::Remote, Zone::Lan, Zone::Local];
    let out = plan(&p, std::slice::from_ref(&e), &runners, &busy);
    assert!(out.assignments.is_empty());
    assert_eq!(out.waiting[0].1, Wait::RunnerBusy);
    let err = suitable(&e, &runners[0], &site()).unwrap_err();
    assert!(err.reasons.contains(&MismatchReason::Zone {
        runner: Zone::Remote,
        allowed: Zone::up_to(Zone::Lan)
    }));
}

#[test]
fn zone_is_pairwise_per_client_not_from_the_runner_report() {
    let mut office = runner_at("office", "10.1.0.7");
    office.caps.zone = Zone::Local;
    let mut e = entry("a", "agent", 0);
    e.order.requirements.zones = Some(Zone::up_to(Zone::Lan));
    assert_eq!(
        suitable(&e, &office, &site()).unwrap_err().reasons,
        [MismatchReason::Zone {
            runner: Zone::Remote,
            allowed: Zone::up_to(Zone::Lan)
        }]
    );
    e.client.endpoint = Endpoint::Addr("10.1.3.3".parse().unwrap());
    assert_eq!(suitable(&e, &office, &site()), Ok(Zone::Lan));
}

#[test]
fn equal_zone_prefers_largest_capacity() {
    let small = runner_at("a-small", "192.168.1.21");
    let mut big = runner_at("z-big", "192.168.1.22");
    big.caps.mem_mb = 65536;
    let out = plan(
        &policy(8192, 8),
        &[entry("a", "agent", 0)],
        &[small, big],
        &[],
    );
    assert_eq!(runner_of(&out, "a").as_deref(), Some("z-big"));
}

#[test]
fn an_avoided_runner_does_not_suit_the_order() {
    let mut e = entry("x", "agent", 0);
    e.order.avoid = set(&["r1"]);
    let err = suitable(&e, &runner("r1"), &site()).unwrap_err();
    assert_eq!(err.reasons, [MismatchReason::OutOfDiskBefore]);
    assert_eq!(err.to_string(), "ran out of disk for this order before");
    assert!(suitable(&e, &runner("r2"), &site()).is_ok());
    let out = plan(
        &policy(8192, 8),
        std::slice::from_ref(&e),
        &[runner("r1"), runner("r2")],
        &[],
    );
    assert_eq!(runner_of(&out, "x").as_deref(), Some("r2"));
}

#[test]
fn suitable_for_equals_suitable_for_the_same_client_and_requirements() {
    let mut big = entry_with("big", "agent", 0, req(1024, 1, 600));
    big.order.requirements.mem_mb = 32768;
    let entries = [
        local_only_entry("wt", "alex"),
        entry_with("x", "agent", 0, req(1024, 1, 600)),
        big,
    ];
    let runners = [
        runner("lan"),
        ipc_runner("alex-runner", "alex"),
        ipc_runner("bob-runner", "bob"),
    ];
    let mut fits = 0;
    for e in &entries {
        for r in &runners {
            let direct = suitable_for(&e.client, &e.order.requirements, r, &site());
            fits += usize::from(direct.is_ok());
            assert_eq!(
                direct,
                suitable(e, r, &site()),
                "{} on {}",
                e.order.job.0,
                r.name
            );
        }
    }
    assert!(fits > 0 && fits < entries.len() * runners.len());
}

#[test]
fn an_ordinary_order_only_a_slots_only_runner_suits_is_refused_at_intake() {
    let e = entry("x", "agent", 0);
    let err = check_runners(&e, &[slots_only_runner("ci")], &site()).unwrap_err();
    let Reject::NoMatchingRunner { runners } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(runners.len(), 1);
    assert_eq!(runners[0].0, "ci");
    assert_eq!(runners[0].1.reasons, [MismatchReason::SlotsOnly]);
    assert!(err
        .to_string()
        .contains("ci: the runner takes only the slot of its unmanaged registration"));
}

#[test]
fn the_fit_verdict_of_a_slots_only_runner_for_an_ordinary_order_is_not_suitable() {
    let e = entry("x", "agent", 0);
    let ci = slots_only_runner("ci");
    let err = suitable_for(&e.client, &e.order.requirements, &ci, &site()).unwrap_err();
    assert_eq!(err.reasons, [MismatchReason::SlotsOnly]);
    assert_eq!(suitable(&e, &ci, &site()), Err(err));
    assert!(suitable_for(&e.client, &e.order.requirements, &runner("r1"), &site()).is_ok());
}

#[test]
fn a_slot_entry_fits_only_its_own_runner() {
    let e = slot_entry("ci", req(1024, 1, 600));
    assert!(suitable(&e, &slots_only_runner("ci"), &site()).is_ok());
    let elsewhere = [MismatchReason::SlotOfAnotherRunner {
        runner: "ci".into(),
    }];
    assert_eq!(
        suitable(&e, &slots_only_runner("other"), &site())
            .unwrap_err()
            .reasons,
        elsewhere
    );
    assert_eq!(
        suitable(&e, &runner("r1"), &site()).unwrap_err().reasons,
        elsewhere
    );
    assert!(check_runners(&e, &[runner("r1")], &site()).is_err());
    assert!(check_runners(&e, &[runner("r1"), slots_only_runner("ci")], &site()).is_ok());
}

#[test]
fn an_order_waits_for_offline_and_unreported_runners_alike_and_names_both() {
    let mut e = entry("x", "agent", 0);
    e.order.requirements.secrets = set(&["token"]);
    let mut off = runner("off");
    off.online = false;
    off.caps.secrets = Some(set(&["token"]));
    let mut other = runner("other");
    other.caps.secrets = Some(set(&["unrelated"]));
    let old = runner("old");
    let out = plan(&policy(8192, 8), &[e], &[off, old, other], &[]);
    let wait = &out.waiting[0].1;
    assert_eq!(
        *wait,
        Wait::RunnerOffline {
            runners: vec!["off".into()],
            unreported: vec!["old".into()],
        }
    );
    assert_eq!(
        wait.to_string(),
        "the matching runners are offline: off; runner old has not reported its secrets yet"
    );
}

#[test]
fn an_online_runner_that_reported_and_suits_keeps_the_order_off_the_offline_wait() {
    let mut e = entry("x", "agent", 0);
    e.order.requirements.secrets = set(&["token"]);
    let mut reported = runner("reported");
    reported.caps.secrets = Some(set(&["token"]));
    let out = plan(&policy(8192, 8), &[e], &[reported, runner("old")], &[]);
    assert!(out.waiting.is_empty(), "{:?}", out.waiting);
    assert_eq!(runner_of(&out, "x").as_deref(), Some("reported"));
}

#[test]
fn a_refusal_leaves_out_unmanaged_runners_when_ordinary_ones_are_listed() {
    let mut e = entry("x", "agent", 0);
    e.order.requirements.mem_mb = u64::MAX;
    let err = check_runners(&e, &[slots_only_runner("ci"), runner("r1")], &site()).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("r1: "), "{text}");
    assert!(!text.contains("ci: "), "{text}");
}

#[test]
fn a_refusal_names_no_unmanaged_runner_also_when_there_are_no_others() {
    let mut e = entry("x", "agent", 0);
    e.order.requirements.mem_mb = u64::MAX;
    let err = check_runners(&e, &[slots_only_runner("ci")], &site()).unwrap_err();
    let text = err.to_string();
    assert!(!text.contains("ci"), "{text}");
    assert!(text.contains("unmanaged"), "{text}");
}
