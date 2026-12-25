mod common;

use common::*;
use lr_core::{Timestamp, Zone};
use lr_proto::*;

fn detail() -> JobDetail {
    JobDetail {
        runner_os: None,
        summary: summary(),
        note: Some("check".into()),
        cwd: Some("/work/repo".into()),
        os_user: Some("alex".into()),
        source: Some(WireSource::Session),
        github_run_url: None,
        steps: vec![step_view()],
        secrets: vec!["registry_auth".into()],
        cancelled_by: None,
        wait_reason: Some("runner busy".into()),
        cancel_text: None,
        needs: None,
    }
}

fn snapshot() -> DashboardSnapshot {
    let lists = [
        DashboardList::Running,
        DashboardList::Queued,
        DashboardList::Outbox,
        DashboardList::History,
    ];
    DashboardSnapshot {
        taken_at: Timestamp(1_700_000_000_000),
        brokers: vec![BrokerStatus {
            name: "home".into(),
            zone: Some(Zone::Lan),
            available: false,
            outbox: 1,
            since: None,
            version: None,
        }],
        jobs: lists
            .iter()
            .enumerate()
            .map(|(i, list)| DashboardJob {
                slot: None,
                waiting_slot: None,
                broker: (*list != DashboardList::Outbox).then(|| "home".into()),
                list: *list,
                position: Some(i as u32 + 1),
                detail: detail(),
                last_lines: vec!["tail".into()],
                stale: i % 2 == 0,
                wait_code: None,
                priority: None,
                requested: None,
                needs: Vec::new(),
                ending: None,
                moved_from: Vec::new(),
            })
            .collect(),
        runners: vec![BrokerRunners {
            broker: "home".into(),
            pool: PoolLoad {
                used_mem_mb: 1,
                total_mem_mb: 2,
                used_cpu: 0,
                total_cpu: 1,
            },
            runners: vec![runner_info()],
            stale: true,
            note: None,
        }],
        history_silent: Vec::new(),
        runner_cards: vec![RunnerCardRows {
            broker: "home".into(),
            runner: "r-1".into(),
            rows: vec![
                CardRow::new("name", "r-1", CardTone::Plain),
                CardRow::new("unmet", "adb not found", CardTone::Bad),
            ],
        }],
        history_page: Some(HistoryPage {
            offset: 100,
            limit: 100,
            total: 250,
            approximate: false,
        }),
        queue_count: Some(GridCount {
            shown: 50,
            total: 80,
        }),
    }
}

#[test]
fn one_snapshot_model_survives_json_for_the_page_the_file_and_the_export() {
    let snap = snapshot();
    let json = serde_json::to_string(&snap).unwrap();
    let back: DashboardSnapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(back, snap);
    let lists: Vec<String> = serde_json::to_value(&snap).unwrap()["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["list"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(lists, ["running", "queued", "outbox", "history"]);
    let event = DashboardEvent {
        broker: "home".into(),
        event: QueueEvent::RunnerOnline { name: "r1".into() },
    };
    let text = serde_json::to_string(&event).unwrap();
    assert_eq!(
        serde_json::from_str::<DashboardEvent>(&text).unwrap(),
        event
    );
}

#[test]
fn a_job_row_of_an_older_hub_and_a_list_of_a_newer_one_still_read() {
    let mut row = serde_json::to_value(&snapshot().jobs[0]).unwrap();
    let object = row.as_object_mut().unwrap();
    for newer in ["position", "last_lines", "stale"] {
        object.remove(newer);
    }
    object.insert("list".into(), "parked".into());
    let old: DashboardJob = serde_json::from_value(row).unwrap();
    assert_eq!(old.list, DashboardList::Unknown);
    assert_eq!(old.position, None);
    assert!(old.last_lines.is_empty());
    assert!(!old.stale, "a row without the mark is fresh");
    let mut runners = serde_json::to_value(&snapshot().runners[0]).unwrap();
    runners.as_object_mut().unwrap().remove("stale");
    let runners: BrokerRunners = serde_json::from_value(runners).unwrap();
    assert!(!runners.stale);
}

#[test]
fn a_snapshot_has_runner_cards_and_an_older_snapshot_without_them_parses() {
    let snap = snapshot();
    let mut json = serde_json::to_value(&snap).unwrap();
    assert_eq!(
        json["runner_cards"],
        serde_json::json!([{
            "broker": "home",
            "runner": "r-1",
            "rows": [
                {"label": "name", "value": "r-1", "tone": "plain"},
                {"label": "unmet", "value": "adb not found", "tone": "bad"}
            ]
        }])
    );
    assert_eq!(
        serde_json::from_value::<DashboardSnapshot>(json.clone()).unwrap(),
        snap
    );
    json.as_object_mut().unwrap().remove("runner_cards");
    let old: DashboardSnapshot = serde_json::from_value(json).unwrap();
    assert!(old.runner_cards.is_empty());
    assert_eq!(old.runners, snap.runners);
}
