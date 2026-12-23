use lr_cli::commands::history_cmd::show_lines;
use lr_core::{Requirements, Zone};
use lr_proto::{JobDetail, JobNeeds, JobSummary};
use std::collections::BTreeMap;

fn card(zones_default: bool) -> String {
    let summary: JobSummary = serde_json::from_value(serde_json::json!({
        "job": "j1", "client_label": "", "state": "queued", "platform": null, "runner": null,
        "queued_at": 0, "started_at": null, "finished_at": null, "exit_code": null,
        "reason": null, "project": null, "label": null, "profile": "unit"
    }))
    .unwrap();
    let detail = JobDetail {
        runner_os: None,
        summary,
        note: None,
        cwd: None,
        os_user: None,
        source: None,
        github_run_url: None,
        steps: Vec::new(),
        secrets: Vec::new(),
        cancelled_by: None,
        wait_reason: None,
        needs: Some(JobNeeds {
            requirements: Requirements {
                platform: None,
                timeout_s: 600,
                mem_mb: 1024,
                cpu: 1,
                disk_mb: 0,
                programs: Vec::new(),
                tags: Default::default(),
                exclusive: Default::default(),
                services: Vec::new(),
                secrets: Default::default(),
                cache: Vec::new(),
                zones: Some([Zone::Local, Zone::Shared].into_iter().collect()),
                commands: Default::default(),
                variant_gate: BTreeMap::new(),
                env: Default::default(),
            },
            args: BTreeMap::new(),
            bound_args: Vec::new(),
            zones_default,
        }),
    };
    show_lines("office", &detail).join("\n")
}

#[test]
fn the_card_says_any_zone_when_zones_were_not_given() {
    let text = card(true);
    assert!(
        text.contains("zones") && text.contains("any (default)"),
        "{text}"
    );
    assert!(!text.contains("local, shared"), "{text}");
}

#[test]
fn the_card_lists_the_zones_that_were_given() {
    let text = card(false);
    assert!(text.contains("local, shared"), "{text}");
    assert!(!text.contains("any (default)"), "{text}");
}
