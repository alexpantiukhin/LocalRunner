mod common;

use common::harness::*;
use lr_core::JobState;
use lr_proto::*;

const ALLOW: &str =
    "[[secrets.allow]]\nlabel = \"ci\"\nnames = [\"registry_auth\", \"signing_key\"]\n\
[[secrets.allow]]\nlabel = \"agent\"\nnames = [\"registry_auth\"]\n";

fn with_secrets(names: &[&str]) -> lr_core::Requirements {
    let mut r = req(512, 1, 60);
    r.secrets = names.iter().map(|s| s.to_string()).collect();
    r
}

#[tokio::test]
async fn secret_not_allowed_for_label_rejected() {
    let h = Harness::start(ALLOW);
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.member_hub("laptop", "agent", "10.0.0.20").await;
    hub.send(&order(
        "j1",
        with_secrets(&["registry_auth", "signing_key"]),
    ))
    .await;
    let r = hub.rejected().await;
    assert_eq!(r.code.as_str(), "rejected_secret_not_allowed");
    assert_eq!(
        r.detail,
        "secret signing_key is not allowed for label agent; to allow it: localrunner policy allow-secret signing_key --label agent"
    );
    h.assert_recorded_rejection("laptop", "j1", "rejected_secret_not_allowed")
        .await;
}

#[tokio::test]
async fn allowed_secret_names_travel_in_the_assignment() {
    let h = Harness::start(ALLOW);
    let mut r = h
        .member_runner(
            "r1",
            "10.0.0.7",
            declaring(&["registry_auth", "signing_key"]),
        )
        .await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.send(&order(
        "j1",
        with_secrets(&["signing_key", "registry_auth"]),
    ))
    .await;
    hub.accepted().await;
    assert_eq!(
        r.assign().await.spec.secrets,
        ["registry_auth", "signing_key"]
    );
}

#[tokio::test]
async fn no_label_may_request_secrets_without_an_allow_entry() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    let r = hub.rejected().await;
    assert_eq!(r.code.as_str(), "rejected_secret_not_allowed");
    assert_eq!(
        r.detail,
        "secret registry_auth is not allowed for label ci; to allow it: localrunner policy allow-secret registry_auth --label ci"
    );
}

#[tokio::test]
async fn not_allowed_secret_names_the_file_the_label_and_the_fix() {
    let path = "/home/alex/.config/localrunner/policy.toml";
    let h = Harness::with_policy_path(ALLOW, path, false);
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.member_hub("laptop", "agent", "10.0.0.20").await;
    hub.send(&order("j1", with_secrets(&["signing_key"]))).await;
    let r = hub.rejected().await;
    assert_eq!(r.code.as_str(), "rejected_secret_not_allowed");
    assert_eq!(
        r.detail,
        format!("secret signing_key is not allowed for label agent in {path}; to allow it: localrunner policy allow-secret signing_key --label agent")
    );
}

#[tokio::test]
async fn not_allowed_secret_of_the_service_file_says_to_run_the_fix_as_administrator() {
    let path = "C:\\ProgramData\\Al.LocalRunner\\policy.toml";
    let h = Harness::with_policy_path("", path, true);
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.member_hub("blank", "", "10.0.0.20").await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    let r = hub.rejected().await;
    assert_eq!(r.code.as_str(), "rejected_secret_not_allowed");
    assert_eq!(
        r.detail,
        format!("secret registry_auth is not allowed for label (empty) in {path}; to allow it, run it as administrator: localrunner policy allow-secret registry_auth --label ''")
    );
}

#[tokio::test]
async fn empty_label_matches_only_clients_without_a_label() {
    let h = Harness::start("[[secrets.allow]]\nlabel = \"\"\nnames = [\"registry_auth\"]\n");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut local = h.local_hub("root").await;
    local
        .send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    local.accepted().await;
    let mut blank = h.member_hub("blank", "", "10.0.0.20").await;
    blank
        .send(&order("j2", with_secrets(&["registry_auth"])))
        .await;
    blank.accepted().await;
    let mut ci = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    ci.send(&order("j3", with_secrets(&["registry_auth"])))
        .await;
    assert_eq!(
        ci.rejected().await.code.as_str(),
        "rejected_secret_not_allowed"
    );
}

#[tokio::test]
async fn secret_missing_on_the_runner_ends_the_job_with_its_reason() {
    let h = Harness::start(ALLOW);
    let mut r = h
        .member_runner("r1", "10.0.0.7", declaring(&["registry_auth"]))
        .await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    hub.accepted().await;
    r.assign().await;
    r.send(&RunnerToBroker::JobResult(JobResult {
        job: lr_core::JobId("j1".into()),
        seq: 1,
        state: JobState::Failed,
        exit_code: None,
        reason: Some(ReasonCode::SecretMissing),
        detail: Some("secret not found: registry_auth".into()),
        peak_disk_mb: None,
        cpu_held: None,
        peak_mem_mb: None,
        finished_at: None,
    }))
    .await;
    r.acked(1).await;
    let row = h.until_state("ci-box", "j1", JobState::Failed).await;
    assert_eq!(
        row.job.cancel_reason.as_deref(),
        Some("secret_missing: secret not found: registry_auth")
    );
    let result = loop {
        if let BrokerToHub::JobResult(res) = hub.hub().await {
            break res;
        }
    };
    assert_eq!(result.reason, Some(ReasonCode::SecretMissing));
}

#[tokio::test]
async fn the_suggested_fix_quotes_what_a_shell_would_expand() {
    let h = Harness::start("");
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    for (i, (label, name, words)) in [
        (
            "team$HOME",
            "registry_auth",
            "registry_auth --label 'team$HOME'",
        ),
        (
            "my team",
            "registry_auth",
            "registry_auth --label 'my team'",
        ),
        ("", "registry_auth", "registry_auth --label ''"),
        ("ci", "db$x", "'db$x' --label ci"),
        ("it's", "a b", "'a b' --label 'it''s'"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut hub = h
            .member_hub(&format!("hub{i}"), label, &format!("10.0.0.{}", 20 + i))
            .await;
        hub.send(&order("j1", with_secrets(&[name]))).await;
        let r = hub.rejected().await;
        assert_eq!(r.code.as_str(), "rejected_secret_not_allowed");
        assert!(
            r.detail
                .ends_with(&format!("localrunner policy allow-secret {words}")),
            "{}",
            r.detail
        );
    }
}

const EMPTY_LABEL: &str = "[[secrets.allow]]\nlabel = \"\"\nnames = [\"registry_auth\"]\n";

#[tokio::test]
async fn not_allowed_secret_explains_that_an_empty_label_entry_matches_only_unlabelled_clients() {
    let h = Harness::start(EMPTY_LABEL);
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.member_hub("laptop", "dev", "10.0.0.20").await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    let r = hub.rejected().await;
    assert_eq!(r.code.as_str(), "rejected_secret_not_allowed");
    assert_eq!(
        r.detail,
        "secret registry_auth is not allowed for label dev (no [[secrets.allow]] entry has this label; labels with entries: (empty); an entry with an empty label matches only clients without a label); to allow it: localrunner policy allow-secret registry_auth --label dev"
    );
}

#[tokio::test]
async fn not_allowed_secret_lists_the_labels_that_have_entries() {
    let h = Harness::start(ALLOW);
    let _r = h.member_runner("r1", "10.0.0.7", linux()).await;
    let mut hub = h.member_hub("laptop", "ops", "10.0.0.20").await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    let r = hub.rejected().await;
    assert_eq!(
        r.detail,
        "secret registry_auth is not allowed for label ops (no [[secrets.allow]] entry has this label; labels with entries: ci, agent); to allow it: localrunner policy allow-secret registry_auth --label ops"
    );
}

fn declaring(secrets: &[&str]) -> WireCapabilities {
    let mut caps = linux();
    caps.version = Some("0.25.0".into());
    caps.secrets = secrets
        .iter()
        .map(|name| {
            let secret = WireSecret {
                source: "env".into(),
                set: true,
                checked_at: None,
            };
            (name.to_string(), secret)
        })
        .collect();
    caps
}

#[tokio::test]
async fn an_order_for_a_secret_no_known_runner_declares_is_refused_at_intake() {
    let h = Harness::start(ALLOW);
    let _r1 = h
        .member_runner("r1", "10.0.0.7", declaring(&["registry_read"]))
        .await;
    let mut small = declaring(&[]);
    small.mem_mb = 256;
    let r2 = h.member_runner("r2", "10.0.0.8", small).await;
    r2.close().await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.until_runner("r2", false).await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    let r = hub.rejected().await;
    assert_eq!(r.code, ReasonCode::Rejected(RejectReason::NoMatchingRunner));
    assert!(
        r.detail
            .contains("r1: secret registry_auth is not declared by the runner"),
        "{}",
        r.detail
    );
    assert!(
        r.detail.contains(
            "r2: needs 512 MB, the runner has 256; secret registry_auth is not declared by the runner"
        ),
        "{}",
        r.detail
    );
    h.assert_recorded_rejection("ci-box", "j1", "rejected_no_matching_runner")
        .await;
}

#[tokio::test]
async fn an_order_for_a_secret_only_an_offline_runner_declares_waits() {
    let h = Harness::start(ALLOW);
    let _r1 = h.member_runner("r1", "10.0.0.7", declaring(&[])).await;
    let r2 = h
        .member_runner("r2", "10.0.0.8", declaring(&["registry_auth"]))
        .await;
    r2.close().await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.until_runner("r2", false).await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    let a = hub.accepted().await;
    assert_eq!(
        a.waiting.as_deref(),
        Some("the matching runners are offline: r2")
    );
    let row = h.job_row("ci-box", "j1").await.expect("the order is kept");
    assert_eq!(row.job.state, JobState::Queued);
}

async fn returned(hub: &mut Conn) -> Returned {
    loop {
        if let BrokerToHub::Returned(r) = hub.hub().await {
            return r;
        }
    }
}

fn older() -> WireCapabilities {
    let mut caps = declaring(&["registry_auth"]);
    caps.version = Some("0.17.0".into());
    caps
}

#[tokio::test]
async fn an_order_for_a_secret_an_older_runner_may_declare_waits_and_names_it() {
    let h = Harness::start(ALLOW);
    let _r1 = h
        .member_runner("r1", "10.0.0.7", declaring(&["registry_read"]))
        .await;
    let _old = h.member_runner("old", "10.0.0.8", older()).await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.until_runner("old", true).await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    let a = hub.accepted().await;
    assert_eq!(
        a.waiting.as_deref(),
        Some("runner old has not reported its secrets yet")
    );
    let row = h.job_row("ci-box", "j1").await.expect("the order is kept");
    assert_eq!(row.job.state, JobState::Queued);
}

#[tokio::test]
async fn a_waiting_order_is_refused_when_the_last_runner_that_may_supply_its_secret_reports_others()
{
    let h = Harness::start(ALLOW);
    let _r1 = h
        .member_runner("r1", "10.0.0.7", declaring(&["registry_read"]))
        .await;
    let old = h.member_runner("old", "10.0.0.8", older()).await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.until_runner("old", true).await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    hub.accepted().await;
    hub.send(&order("j2", req(512, 1, 60))).await;
    hub.accepted().await;
    old.send(&RunnerToBroker::CapabilitiesUpdate(CapabilitiesUpdate {
        capabilities: declaring(&["registry_read"]),
    }))
    .await;
    let back = returned(&mut hub).await;
    assert_eq!(back.job.0, "j1");
    assert_eq!(
        back.code,
        ReasonCode::Rejected(RejectReason::NoMatchingRunner)
    );
    let detail = back.detail.unwrap_or_default();
    assert!(
        detail.contains("old: secret registry_auth is not declared by the runner"),
        "{detail}"
    );
    assert!(
        detail.contains("r1: secret registry_auth is not declared by the runner"),
        "{detail}"
    );
    h.assert_recorded_rejection("ci-box", "j1", "rejected_no_matching_runner")
        .await;
    assert_ne!(
        h.job_row("ci-box", "j2").await.expect("kept").job.state,
        JobState::Cancelled
    );
}

#[tokio::test]
async fn a_waiting_order_starts_when_the_runner_reports_the_secret() {
    let h = Harness::start(ALLOW);
    let mut old = h.member_runner("old", "10.0.0.8", older()).await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.until_runner("old", true).await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    hub.accepted().await;
    old.send(&RunnerToBroker::CapabilitiesUpdate(CapabilitiesUpdate {
        capabilities: declaring(&["registry_auth"]),
    }))
    .await;
    assert_eq!(old.assign().await.job.0, "j1");
}

#[tokio::test]
async fn a_runner_restored_after_a_restart_has_not_reported_its_secrets_and_its_report_settles_the_order(
) {
    let h = Harness::start(ALLOW);
    let r2 = h
        .member_runner("r2", "10.0.0.8", declaring(&["registry_auth"]))
        .await;
    r2.close().await;
    let h = h.restart().await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.until_runner("r2", false).await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    assert_eq!(
        hub.accepted().await.waiting.as_deref(),
        Some("runner r2 has not reported its secrets yet")
    );
    let mut r2 = h.dial(member_peer("pk-r2", "10.0.0.8")).await;
    r2.send(&hello("r2", Some(declaring(&["registry_read"]))))
        .await;
    r2.welcome().await;
    let back = returned(&mut hub).await;
    assert_eq!(
        back.code,
        ReasonCode::Rejected(RejectReason::NoMatchingRunner)
    );
    assert!(back
        .detail
        .unwrap_or_default()
        .contains("r2: secret registry_auth is not declared by the runner"),);
}

const HOUR_S: u64 = 3600;

async fn an_hour_less_a_second_passes(h: &Harness, hub: &mut Conn, alive: &[&Conn]) {
    let mut passed = 0;
    while passed < HOUR_S - 1 {
        let step = 10.min(HOUR_S - 1 - passed);
        h.clock.advance(std::time::Duration::from_secs(step));
        passed += step;
        for r in alive {
            r.send(&RunnerToBroker::Heartbeat { load: None }).await;
        }
        hub.send(&HubToBroker::Heartbeat).await;
        let early = hub.sync().await;
        assert!(
            !early.iter().any(|m| matches!(m, BrokerToHub::Returned(_))),
            "{early:?}"
        );
    }
}

async fn the_last_second(h: &Harness, hub: &mut Conn, alive: &[&Conn]) -> Vec<BrokerToHub> {
    h.clock.advance(std::time::Duration::from_secs(1));
    for r in alive {
        r.send(&RunnerToBroker::Heartbeat { load: None }).await;
    }
    hub.send(&HubToBroker::Heartbeat).await;
    hub.sync().await
}

#[tokio::test]
async fn an_order_that_waits_only_for_a_runner_that_has_not_reported_is_given_back_after_an_hour() {
    let h = Harness::start(ALLOW);
    let old = h.member_runner("old", "10.0.0.8", older()).await;
    old.close().await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.until_runner("old", false).await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    assert_eq!(
        hub.accepted().await.waiting.as_deref(),
        Some("runner old has not reported its secrets yet")
    );
    an_hour_less_a_second_passes(&h, &mut hub, &[]).await;
    h.clock.advance(std::time::Duration::from_secs(1));
    hub.send(&HubToBroker::Heartbeat).await;
    let back = returned(&mut hub).await;
    assert_eq!(back.job.0, "j1");
    assert_eq!(back.code, ReasonCode::Rejected(RejectReason::RunnerOffline));
}

#[tokio::test]
async fn an_order_that_waits_for_an_offline_runner_and_one_that_has_not_reported_is_given_back_after_an_hour(
) {
    let h = Harness::start(ALLOW);
    let r2 = h
        .member_runner("r2", "10.0.0.7", declaring(&["registry_auth"]))
        .await;
    r2.close().await;
    let old = h.member_runner("old", "10.0.0.8", older()).await;
    old.close().await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.until_runner("r2", false).await;
    hub.until_runner("old", false).await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    assert_eq!(
        hub.accepted().await.waiting.as_deref(),
        Some("the matching runners are offline: r2; runner old has not reported its secrets yet")
    );
    an_hour_less_a_second_passes(&h, &mut hub, &[]).await;
    h.clock.advance(std::time::Duration::from_secs(1));
    hub.send(&HubToBroker::Heartbeat).await;
    let back = returned(&mut hub).await;
    assert_eq!(back.job.0, "j1");
    assert_eq!(back.code, ReasonCode::Rejected(RejectReason::RunnerOffline));
}

#[tokio::test]
async fn an_online_runner_that_reported_the_secret_keeps_the_order_off_the_offline_timer() {
    let h = Harness::start(ALLOW);
    let mut r1 = h
        .member_runner("r1", "10.0.0.7", declaring(&["registry_auth"]))
        .await;
    let old = h.member_runner("old", "10.0.0.8", older()).await;
    old.close().await;
    let mut hub = h.member_hub("ci-box", "ci", "10.0.0.21").await;
    hub.until_runner("old", false).await;
    let mut long = with_secrets(&["registry_auth"]);
    long.timeout_s = 7200;
    hub.send(&order("j0", long)).await;
    hub.accepted().await;
    assert_eq!(r1.assign().await.job.0, "j0");
    r1.send(&started("j0", 1)).await;
    hub.send(&order("j1", with_secrets(&["registry_auth"])))
        .await;
    assert_eq!(
        hub.accepted().await.waiting.as_deref(),
        Some("the runner is busy")
    );
    an_hour_less_a_second_passes(&h, &mut hub, &[&r1]).await;
    let late = the_last_second(&h, &mut hub, &[&r1]).await;
    assert!(
        !late.iter().any(|m| matches!(m, BrokerToHub::Returned(_))),
        "{late:?}"
    );
    let row = h.job_row("ci-box", "j1").await.expect("the order is kept");
    assert_eq!(row.job.state, JobState::Queued);
}
