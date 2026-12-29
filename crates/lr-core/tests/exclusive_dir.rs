mod common;

use common::*;
use lr_core::{
    earliest_start, pick_next, ClientView, Endpoint, Plan, QueueEntry, QueueState, RulePolicy,
    RunnerView, RunningJob, ServeLog, Site, Timestamp, Wait, Zone,
};

fn here(label: &str) -> ClientView {
    ClientView {
        machine_id: format!("local:{label}"),
        endpoint: Endpoint::Ipc {
            os_user: label.into(),
        },
        ..client(label)
    }
}

fn order_in(job: &str, at: u64, dir: Option<&str>) -> QueueEntry {
    let mut e = entry(job, "alex", at);
    e.order.requirements.exclusive_dir = dir.map(str::to_string);
    e.client = here("alex");
    e
}

fn on(entry: QueueEntry, runner: &str, zone: Zone) -> RunningJob {
    RunningJob {
        zone: Some(zone),
        ..running(entry, runner, 0)
    }
}

fn wide() -> RulePolicy {
    policy(65536, 64)
}

fn two() -> Vec<RunnerView> {
    vec![ipc_runner("r1", "alex"), ipc_runner("r2", "alex")]
}

fn held_by(id: &str) -> Wait {
    Wait::Directory { holder: job(id) }
}

fn plan_at(site: &Site, queue: &[QueueEntry], runners: &[RunnerView], run: &[RunningJob]) -> Plan {
    let served = ServeLog::default();
    let state = QueueState {
        queue,
        runners,
        running: run,
        served: &served,
    };
    pick_next(&wide(), site, &state, Timestamp(10))
}

#[test]
fn two_orders_of_one_directory_start_one_at_a_time() {
    let queue = [order_in("a", 1, Some("/w")), order_in("b", 2, Some("/w"))];
    let p = plan(&wide(), &queue, &two(), &[], 10);
    assert_eq!(started(&p), [pair("a", "r1")]);
    assert_eq!(wait_of(&p, "b"), Some(&held_by("a")));
    assert_eq!(held_by("a").to_string(), "the directory is held by job a");
}

#[test]
fn orders_of_two_directories_and_orders_without_the_key_run_in_parallel() {
    for (first, second) in [
        (Some("/w"), Some("/other")),
        (Some("/w"), None),
        (None, Some("/w")),
        (None, None),
    ] {
        let queue = [order_in("a", 1, first), order_in("b", 2, second)];
        let p = plan(&wide(), &queue, &two(), &[], 10);
        assert_eq!(started(&p).len(), 2, "{first:?} {second:?}: {p:?}");
    }
}

#[test]
fn a_running_order_holds_its_directory_until_it_ends() {
    let next = [order_in("b", 2, Some("/w"))];
    let run = [on(order_in("a", 1, Some("/w")), "r1", Zone::Local)];
    let p = plan(&wide(), &next, &two(), &run, 10);
    assert_eq!(wait_of(&p, "b"), Some(&held_by("a")));
    let p = plan(&wide(), &next, &two(), &[], 10);
    assert_eq!(started(&p), [pair("b", "r1")]);
}

#[test]
fn the_holder_is_named_also_when_it_keeps_the_only_runner_busy() {
    let run = [on(order_in("a", 1, Some("/w")), "r1", Zone::Local)];
    let next = [order_in("b", 2, Some("/w"))];
    let p = plan(&wide(), &next, &[ipc_runner("r1", "alex")], &run, 10);
    assert_eq!(wait_of(&p, "b"), Some(&held_by("a")));
}

#[test]
fn one_path_on_two_machines_is_two_directories() {
    let shared = Site {
        shared: vec![set(&["alex", "far", "r1", "r2"])],
        ..site()
    };
    let far = |job: &str, at| QueueEntry {
        client: client("far"),
        ..order_in(job, at, Some("/w"))
    };
    let a = order_in("a", 1, Some("/w"));
    let p = plan_at(&shared, &[a, far("b", 2)], &two(), &[]);
    assert_eq!(p.assignments.len(), 2, "{p:?}");
    let p = plan_at(&shared, &[far("a", 1), far("b", 2)], &two(), &[]);
    assert_eq!(p.assignments.len(), 1, "{p:?}");
    assert_eq!(p.assignments[0].zone, Zone::Shared);
    assert_eq!(wait_of(&p, "b"), Some(&held_by("a")));
}

#[test]
fn two_os_users_of_one_machine_share_a_directory() {
    let other = QueueEntry {
        client: here("bob"),
        ..order_in("b", 2, Some("/w"))
    };
    let runners = [ipc_runner("r1", "alex"), ipc_runner("r2", "bob")];
    let queue = [order_in("a", 1, Some("/w")), other];
    let mut far_apart = site();
    far_apart.networks.clear();
    let mut queue = queue.to_vec();
    queue[1].order.requirements.zones = Some(Zone::up_to(Zone::Shared));
    let p = plan_at(&far_apart, &queue, &runners, &[]);
    assert_eq!(p.assignments.len(), 1, "{p:?}");
    assert_eq!(wait_of(&p, "b"), Some(&held_by("a")));
}

#[test]
fn runners_that_work_in_their_own_folder_are_not_affected() {
    let far = |job: &str, at| QueueEntry {
        client: client("far"),
        ..order_in(job, at, Some("/w"))
    };
    let lan = [
        runner_at("n1", "192.168.1.20"),
        runner_at("n2", "192.168.1.21"),
    ];
    let p = plan(&wide(), &[far("a", 1), far("b", 2)], &lan, &[], 10);
    assert_eq!(p.assignments.len(), 2, "{p:?}");
    assert!(p.assignments.iter().all(|a| a.zone == Zone::Lan));

    let run = [on(far("a", 1), "n1", Zone::Lan)];
    let p = plan(&wide(), &[order_in("b", 2, Some("/w"))], &two(), &run, 10);
    assert_eq!(started(&p), [pair("b", "r1")]);
}

#[test]
fn an_order_whose_directory_is_held_takes_a_runner_with_its_own_folder() {
    let run = [on(order_in("a", 1, Some("/w")), "r1", Zone::Local)];
    let runners = [
        ipc_runner("r1", "alex"),
        ipc_runner("r2", "alex"),
        runner_at("n1", "192.168.1.20"),
    ];
    let next = [order_in("b", 2, Some("/w"))];
    let p = plan(&wide(), &next, &runners, &run, 10);
    assert_eq!(started(&p), [pair("b", "n1")]);
}

#[test]
fn an_order_that_waits_for_its_directory_reserves_nothing() {
    let run = [on(order_in("a", 1, Some("/w")), "r1", Zone::Local)];
    let mut long = order_in("c", 3, None);
    long.order.requirements = req(1024, 1, 36_000);
    let queue = [order_in("b", 2, Some("/w")), long];
    let p = plan(&wide(), &queue, &two(), &run, 10);
    assert_eq!(started(&p), [pair("c", "r2")]);
    assert_eq!(wait_of(&p, "b"), Some(&held_by("a")));
    assert_eq!(p.reservation, None);
}

#[test]
fn the_start_is_predicted_from_the_end_of_the_holder() {
    let run = [on(order_in("a", 1, Some("/w")), "r1", Zone::Local)];
    let at = |dir| {
        earliest_start(
            &wide(),
            &site(),
            &order_in("b", 2, Some(dir)),
            &two(),
            &run,
            Timestamp(10),
        )
    };
    assert_eq!(at("/w"), Some(run[0].deadline()));
    assert_eq!(at("/other"), Some(Timestamp(10)));
}

#[test]
fn an_order_does_not_take_the_directory_of_the_head_order_for_longer_than_it_can_wait() {
    let mut big = order_in("h", 2, Some("/w"));
    big.order.requirements.mem_mb = 60_000;
    let mut other = order_in("a", 1, Some("/other"));
    other.order.requirements.mem_mb = 8_192;
    let run = [on(other, "r1", Zone::Local)];
    let mut small = order_in("s", 3, Some("/w"));
    small.order.requirements.timeout_s = 7_200;
    let mut runners = two();
    runners.push(ipc_runner("r3", "alex"));
    for r in &mut runners {
        r.caps.mem_mb = 65_536;
    }
    let p = plan(&wide(), &[big, small], &runners, &run, 10);
    assert!(
        matches!(wait_of(&p, "s"), Some(Wait::HeadReserved { head, .. }) if head.0 == "h"),
        "{p:?}"
    );
}
