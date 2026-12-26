use clap::{CommandFactory, Parser};
use lr_cli::commands::Cli;

fn command() -> clap::Command {
    let mut root = Cli::command().version("test");
    root.build();
    root
}

fn find<'a>(root: &'a clap::Command, path: &[&str]) -> &'a clap::Command {
    path.iter().fold(root, |c, name| {
        c.find_subcommand(name)
            .unwrap_or_else(|| panic!("no command {path:?}"))
    })
}

fn has_long(c: &clap::Command, long: &str) -> bool {
    c.get_arguments().any(|a| a.get_long() == Some(long))
}

#[test]
fn every_read_command_prints_json_on_request() {
    let root = command();
    let read: &[&[&str]] = &[
        &["jobs"],
        &["status"],
        &["explain"],
        &["history"],
        &["history", "show"],
        &["stats"],
        &["runners"],
        &["brokers"],
        &["doctor"],
        &["submit"],
        &["wait"],
    ];
    let missing: Vec<String> = read
        .iter()
        .filter(|p| !has_long(find(&root, p), "json"))
        .map(|p| p.join(" "))
        .collect();
    assert!(missing.is_empty(), "no --json: {missing:?}");
}

#[test]
fn roles_take_the_flags_the_os_starts_them_with() {
    for args in [
        &["localrunner", "hub", "run", "--background"][..],
        &[
            "localrunner",
            "runner",
            "run",
            "--name",
            "box",
            "--background",
        ],
        &["localrunner", "broker", "run", "--background"],
        &[
            "localrunner",
            "broker",
            "run",
            "--service",
            "--state-dir",
            "/var/lib/al-localrunner",
        ],
        &[
            "localrunner",
            "runner",
            "run",
            "--name",
            "box",
            "--service",
            "--owner",
            r"PC\alex",
            "--state-dir",
            "/home/alex/state",
        ],
        &[
            "localrunner",
            "autostart",
            "on",
            "runner",
            "box",
            "--service",
            "--dry-run",
        ],
    ] {
        assert!(Cli::try_parse_from(args).is_ok(), "{args:?} refused");
    }
    let e = Cli::try_parse_from(["localrunner", "hub", "run", "--service"]).unwrap_err();
    assert_eq!(e.kind(), clap::error::ErrorKind::UnknownArgument);
    for args in [
        &["localrunner", "runner", "run", "--service"][..],
        &[
            "localrunner",
            "runner",
            "run",
            "--name",
            "box",
            "--owner",
            "alex",
        ],
    ] {
        let e = Cli::try_parse_from(args).unwrap_err();
        assert_eq!(
            e.kind(),
            clap::error::ErrorKind::MissingRequiredArgument,
            "{args:?}: a runner service is one named runner, --owner only goes with it"
        );
    }
}

#[test]
fn wait_json_names_the_final_state_exit_code_and_reason() {
    use lr_cli::commands::jobs::{ended_json, Ended};
    use lr_core::{JobId, JobState};
    let job = JobId("j-1".into());
    let failed = Ended::Exit {
        state: JobState::Failed,
        exit_code: Some(3),
        reason: None,
        cpu_held: None,
    };
    assert_eq!(
        ended_json(&job, &failed),
        serde_json::json!({
            "job": "j-1", "state": "failed", "exit_code": 3, "reason": null,
            "finished": true, "stopped_because": null, "runner": null, "broker": null,
            "platform": null, "runner_os": null, "moved": false
        })
    );
    assert_eq!(failed.process_code(), 3);
    assert_eq!(Ended::Rejected.process_code(), 1);
    assert_eq!(
        ended_json(&job, &Ended::Rejected)["state"],
        serde_json::Value::Null
    );
}

#[test]
fn a_wait_that_stopped_is_told_from_an_order_that_ended() {
    use lr_cli::commands::jobs::{ended_json_at, Ended, EXIT_LOST, EXIT_TIMED_OUT};
    use lr_cli::commands::wait_events::Place;
    use lr_core::JobId;
    let job = JobId("j-2".into());
    let lost = Ended::Lost {
        why: "closed".into(),
    };
    assert_eq!(lost.process_code(), EXIT_LOST);
    assert_eq!(Ended::TimedOut.process_code(), EXIT_TIMED_OUT);
    let json = ended_json_at(&job, &lost, &Place::default());
    assert_eq!(json["finished"], false);
    assert_eq!(json["stopped_because"], "connection_lost");
    assert_eq!(json["state"], serde_json::Value::Null);
    assert_eq!(
        ended_json_at(&job, &Ended::TimedOut, &Place::default())["stopped_because"],
        "timeout"
    );
    let text = lost.stop_notice(&job).unwrap();
    assert!(
        text.contains("the order may still be running") && text.contains("localrunner wait j-2"),
        "{text}"
    );
    assert!(Ended::Rejected.finished() && Ended::Rejected.stop_notice(&job).is_none());
}

#[test]
fn wait_says_where_the_order_ran_and_that_it_moved() {
    use lr_cli::commands::wait_events::Place;
    use lr_core::JobId;
    use lr_proto::QueueEvent;
    let job = JobId("j-3".into());
    let mut place = Place::default();
    assert_eq!(place.line(&job), None);
    place.observe(
        &QueueEvent::JobStarted {
            job: job.clone(),
            runner: "vps:vps-1b74".to_string(),
        },
        &job,
    );
    assert_eq!(
        place.line(&job).unwrap(),
        "job j-3: ran on runner vps:vps-1b74"
    );
    place.moved = true;
    assert!(place.line(&job).unwrap().contains("moved"));
}

#[test]
fn wait_takes_a_timeout() {
    let root = command();
    assert!(has_long(find(&root, &["wait"]), "timeout"));
    assert!(Cli::try_parse_from(["localrunner", "wait", "j1", "--timeout", "90s"]).is_ok());
}

#[test]
fn cli_surface_lists_config() {
    let root = command();
    for (path, flags) in [
        (
            &["config", "set"][..],
            &["string", "dry-run", "restart"][..],
        ),
        (&["config", "unset"], &["dry-run", "restart"]),
        (&["config", "get"], &[]),
        (&["config", "show"], &[]),
    ] {
        let c = find(&root, path);
        for flag in flags {
            assert!(has_long(c, flag), "{path:?} has no --{flag}");
        }
    }
    for target in ["broker", "hub", "runner:r1", "runner-template", "logging"] {
        Cli::try_parse_from(["localrunner", "config", "set", target, "cpu", "-1"])
            .unwrap_or_else(|e| panic!("{target}: {e}"));
    }
    assert!(Cli::try_parse_from(["localrunner", "config", "show", "nobody"]).is_err());
    assert!(Cli::try_parse_from(["localrunner", "config", "show", "runner:"]).is_err());
}

#[test]
fn wait_takes_a_broker_like_log_history_and_status() {
    let root = command();
    for path in [&["wait"][..], &["log"], &["history"], &["status"]] {
        assert!(has_long(find(&root, path), "broker"), "{path:?}");
    }
    assert!(Cli::try_parse_from(["localrunner", "wait", "j1", "--broker", "vps"]).is_ok());
}

#[test]
fn secret_has_set_list_and_remove() {
    let root = command();
    for sub in ["set", "list", "remove"] {
        find(&root, &["secret", sub]);
    }
    assert!(Cli::try_parse_from([
        "localrunner",
        "secret",
        "set",
        "r1",
        "TOKEN",
        "--value-file",
        "f"
    ])
    .is_ok());
    assert!(
        Cli::try_parse_from(["localrunner", "secret", "set", "r1", "TOKEN", "s3cret"]).is_err()
    );
}

#[test]
fn wait_json_codes_tell_a_job_that_did_not_pass_from_a_failed_wait() {
    use lr_cli::commands::jobs::{wait_result, Ended, EXIT_WAIT_FAILED};
    use lr_core::{JobId, JobState};
    let job = JobId("j-4".into());
    let end = |state, exit_code| Ended::Exit {
        state,
        exit_code,
        reason: None,
        cpu_held: None,
    };
    assert_eq!(EXIT_WAIT_FAILED, 5);
    assert_eq!(end(JobState::Passed, Some(0)).json_code(), 0);
    assert_eq!(end(JobState::Failed, Some(3)).json_code(), 1);
    assert_eq!(end(JobState::Timeout, None).json_code(), 1);
    assert_eq!(end(JobState::Cancelled, None).json_code(), 1);
    assert_eq!(Ended::Rejected.json_code(), 1);
    let lost = Ended::Lost {
        why: "closed".into(),
    };
    assert_eq!(lost.json_code(), 3);
    assert_eq!(Ended::TimedOut.json_code(), 4);
    let failed = end(JobState::Failed, Some(3));
    assert_eq!(wait_result(&job, None, Ok(failed.clone()), true).1, 1);
    assert_eq!(wait_result(&job, None, Ok(failed), false).1, 3);
}

#[tokio::test]
async fn a_wait_that_cannot_reach_the_hub_exits_5_with_and_without_json() {
    let dir = crate::common::TempDir::new("wait-nohub");
    let state = dir.path().join("state");
    let config = dir.path().join("config");
    for extra in [&[][..], &["--json"][..]] {
        let mut args = vec![
            "localrunner",
            "--state-dir",
            state.to_str().unwrap(),
            "--config-dir",
            config.to_str().unwrap(),
            "wait",
            "j1",
        ];
        args.extend_from_slice(extra);
        assert_eq!(
            lr_cli::commands::run(Cli::try_parse_from(args).unwrap()).await,
            5,
            "{extra:?}"
        );
    }
}

#[test]
fn a_failed_wait_outranks_a_failed_job() {
    use lr_cli::commands::jobs::{combined_code, wait_result, Ended};
    use lr_core::{JobId, JobState};
    let job = JobId("j-5".into());
    let code = |ended| wait_result(&job, None, ended, true).1;
    let failed = code(Ok(Ended::Exit {
        state: JobState::Failed,
        exit_code: Some(3),
        reason: None,
        cpu_held: None,
    }));
    let lost = Ended::Lost {
        why: "closed".into(),
    };
    for (other, expected) in [
        (code(Err("not found".into())), 5),
        (code(Ok(lost)), 3),
        (code(Ok(Ended::TimedOut)), 4),
    ] {
        assert_eq!(
            combined_code(combined_code(0, failed, true), other, true),
            expected
        );
        assert_eq!(
            combined_code(combined_code(0, other, true), failed, true),
            expected
        );
    }
    assert_eq!(combined_code(combined_code(0, 1, false), 5, false), 1);
}

#[test]
fn cli_surface_lists_preference_rules() {
    for line in [
        &["add-broker-rule", "n", "--when", "{}", "--order", "a,b"][..],
        &["add-broker-rule", "n", "--when", "{}", "--stages", "[]"],
        &["remove-broker-rule", "n"],
        &["add-runner-rule", "n", "--when", "{}", "--runners", "a,b"],
        &["remove-runner-rule", "n"],
    ] {
        let words = ["localrunner", "policy"]
            .into_iter()
            .chain(line.iter().copied());
        Cli::try_parse_from(words).unwrap_or_else(|e| panic!("{line:?}: {e}"));
    }
    assert!(Cli::try_parse_from([
        "localrunner",
        "policy",
        "add-runner-rule",
        "n",
        "--when",
        "{}"
    ])
    .is_err());
}

#[test]
fn the_words_of_a_stage_command_are_the_command() {
    use lr_cli::commands::policy_edit_cmd::Record;
    use lr_cli::config_edit::{RuleRef, StageEdit, StageFields};
    let name = |name: &str| RuleRef::Name(name.into());
    let fields = StageFields {
        by: Some("load".into()),
        order: vec!["remote+lan".into(), "local".into()],
        prefer: Some("smallest".into()),
        measure: Some("cpu".into()),
        metric: Some("busy".into()),
        window: Some("6h".into()),
        step: Some("10m".into()),
    };
    let edit = |rule: Option<RuleRef>, edit| Record::EditStage { rule, edit };
    for (record, words) in [
        (
            edit(
                Some(name("heavy")),
                StageEdit::Add {
                    fields: fields.clone(),
                    at: Some(2),
                },
            ),
            "add-broker-stage --by load --order remote+lan,local --prefer smallest --measure cpu --metric busy --window 6h --step 10m --at 2 --rule heavy",
        ),
        (
            edit(
                None,
                StageEdit::Change {
                    number: 3,
                    fields: StageFields {
                        step: Some("5".into()),
                        ..StageFields::default()
                    },
                },
            ),
            "change-broker-stage 3 --step 5",
        ),
        (
            edit(Some(RuleRef::Number(2)), StageEdit::Move { from: 1, to: 3 }),
            "move-broker-stage 1 3 --rule-number 2",
        ),
        (
            edit(None, StageEdit::Remove { number: 1 }),
            "remove-broker-stage 1",
        ),
        (
            Record::SetStages {
                top: Some("[]".into()),
                rules: vec![(name("a"), "[]".into()), (RuleRef::Number(2), "[]".into())],
            },
            "set-broker-stages [] --rule a [] --rule-number 2 []",
        ),
        (
            Record::SetStages {
                top: None,
                rules: vec![(RuleRef::Number(1), "[]".into())],
            },
            "set-broker-stages --rule-number 1 []",
        ),
    ] {
        assert_eq!(record.words().join(" "), words);
        let line = ["localrunner".to_string(), "policy".into()]
            .into_iter()
            .chain(record.words());
        Cli::try_parse_from(line).unwrap_or_else(|e| panic!("{words}: {e}"));
    }
    for line in [
        "add-broker-stage",
        "change-broker-stage 1",
        "set-broker-stages",
        "set-broker-stages --rule a",
        "remove-broker-stage 1 --rule a --rule-number 1",
        "add-broker-rule n --when {} --strategy first",
    ] {
        let words = ["localrunner", "policy"].into_iter().chain(line.split(' '));
        assert!(Cli::try_parse_from(words).is_err(), "{line}");
    }
}
