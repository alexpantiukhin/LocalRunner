use crate::common::TempDir;
use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::jobs::{follow, submit_on};
use lr_cli::ipc_client::IpcClient;
use lr_core::{Endpoint, JobId, JobState, Timestamp};
use lr_obs::Redactor;
use lr_proto::{CliReply, CliRequest, IpcChannel, IpcOpenReply, SubmitRequest, PROTOCOL_VERSION};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<CliRequest>>>;

#[derive(Clone, Copy, PartialEq)]
enum Then {
    Nothing,
    Output,
    Fail,
    Vanish,
}

async fn fake_hub(then: Then) -> (IpcClient, Seen, tokio::task::JoinHandle<()>) {
    let peer = Peer {
        endpoint: Endpoint::Ipc {
            os_user: "alex".into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer.clone(), peer);
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let task = tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let submit = matches!(req, CliRequest::Submit(_));
            log.lock().unwrap().push(req);
            if !submit {
                continue;
            }
            let job = JobId("j-1".into());
            let mut replies = vec![CliReply::Submitted {
                job: job.clone(),
                warnings: Vec::new(),
            }];
            if then == Then::Output {
                replies.push(CliReply::Output {
                    job: job.clone(),
                    text: "built\npassword=letmein1\n".into(),
                });
                replies.push(CliReply::Exit {
                    job,
                    state: JobState::Failed,
                    exit_code: Some(3),
                    reason: None,
                    cpu_held: None,
                });
            }
            if then == Then::Fail {
                replies.push(CliReply::Error(lr_proto::ProtocolError {
                    code: lr_proto::ProtocolErrorCode::Unavailable,
                    message: "gone".into(),
                    supported: None,
                }));
            }
            for r in replies {
                hub.send(Frame::json(&r).unwrap()).await.unwrap();
            }
            if then == Then::Vanish {
                hub.close().await;
                return;
            }
        }
    });
    let client = IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel");
    (client, seen, task)
}

fn request(wait: bool) -> SubmitRequest {
    let dir = TempDir::new("submit-done");
    SubmitRequest {
        identity: crate::common::session("agent", None, dir.path()).unwrap(),
        profile: Some("unit".into()),
        platform: None,
        timeout_s: None,
        mem_mb: None,
        cpu: None,
        args: Vec::new(),
        zones: None,
        detach: false,
        wait,
        intake_wait_s: None,
        dry_run: false,
        repo_only: false,
    }
}

#[tokio::test]
async fn submit_says_done_on_the_same_channel_right_after_the_job_id() {
    let (client, seen, task) = fake_hub(Then::Nothing).await;
    let mut printed = String::new();
    let code = submit_on(
        client,
        request(false),
        false,
        &Arc::new(Redactor::new(&[])),
        &mut |t| printed.push_str(t),
    )
    .await;
    assert_eq!(code, Ok(0));
    task.await.unwrap();
    let frames = seen.lock().unwrap().clone();
    assert_eq!(frames.len(), 2, "{frames:?}");
    assert!(matches!(&frames[0], CliRequest::Submit(s) if !s.wait));
    assert_eq!(
        frames[1],
        CliRequest::Done {
            job: JobId("j-1".into())
        }
    );
    assert_eq!(printed, "j-1\n");

    let (client, _, _) = fake_hub(Then::Nothing).await;
    let mut printed = String::new();
    submit_on(
        client,
        request(false),
        true,
        &Arc::new(Redactor::new(&[])),
        &mut |t| printed.push_str(t),
    )
    .await
    .unwrap();
    assert_eq!(printed, "{\"job\":\"j-1\"}\n");
}

#[tokio::test]
async fn run_waits_on_the_same_channel_and_never_says_done() {
    let (client, seen, _task) = fake_hub(Then::Output).await;
    let mut printed = String::new();
    let code = submit_on(
        client,
        request(true),
        false,
        &Arc::new(Redactor::new(&[])),
        &mut |t| printed.push_str(t),
    )
    .await;
    assert_eq!(code, Ok(3), "the job's own exit code");
    assert_eq!(printed, "built\npassword=letmein1\n");
    let frames = seen.lock().unwrap().clone();
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert!(matches!(&frames[0], CliRequest::Submit(s) if s.wait));
}

#[test]
fn a_submit_that_does_not_wait_holds_its_answer_for_the_brokers_verdict() {
    use lr_cli::commands::jobs::intake_wait;
    assert_eq!(intake_wait(false, false), Some(5));
    assert_eq!(intake_wait(false, true), None, "--no-intake-check");
    assert_eq!(
        intake_wait(true, false),
        None,
        "a waiting submit sees it in the stream"
    );
}

#[test]
fn no_intake_check_is_a_flag_of_submit() {
    use clap::Parser;
    use lr_cli::commands::{Cli, Command};
    let parsed = Cli::try_parse_from([
        "localrunner",
        "submit",
        "unit",
        "--as",
        "x",
        "--no-intake-check",
    ])
    .unwrap();
    match parsed.command {
        Command::Submit { order, .. } => assert!(order.no_intake_check),
        other => panic!("{other:?}"),
    }
}

#[test]
fn repo_only_is_a_flag_of_submit() {
    use clap::Parser;
    use lr_cli::commands::{Cli, Command};
    let parsed =
        Cli::try_parse_from(["localrunner", "submit", "unit", "--as", "x", "--repo-only"]).unwrap();
    match parsed.command {
        Command::Submit { order, .. } => assert!(order.repo_only),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_refusal_answers_the_submit_and_prints_no_job_id() {
    let peer = Peer {
        endpoint: Endpoint::Ipc {
            os_user: "alex".into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer.clone(), peer);
    let task = tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        let _submit = hub.recv().await.expect("submit");
        let refused = CliReply::Rejected {
            code: lr_proto::ReasonCode::Rejected(lr_proto::RejectReason::NoMatchingRunner),
            detail: "needs a timeout of 99999 s, the runner ceiling is 3600 s".into(),
        };
        hub.send(Frame::json(&refused).unwrap()).await.unwrap();
    });
    let client = IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .unwrap();
    let mut printed = String::new();
    let code = submit_on(
        client,
        request(false),
        false,
        &Arc::new(Redactor::new(&[])),
        &mut |t| printed.push_str(t),
    )
    .await;
    task.await.unwrap();
    assert_eq!(code, Ok(1));
    assert_eq!(printed, "", "a refused order is not queued");
}

#[tokio::test]
async fn a_dry_run_that_reaches_a_hub_which_places_it_anyway_is_cancelled_and_refused() {
    let (client, seen, task) = fake_hub(Then::Nothing).await;
    let mut printed = String::new();
    let mut req = request(false);
    req.dry_run = true;
    let code = submit_on(
        client,
        req,
        false,
        &Arc::new(Redactor::new(&[])),
        &mut |t| printed.push_str(t),
    )
    .await;
    let message = code.expect_err("an old hub does not answer a dry run");
    assert!(message.contains("does not know --dry-run"), "{message}");
    assert!(message.contains("j-1"), "{message}");
    assert_eq!(printed, "");
    task.await.unwrap();
    let frames = seen.lock().unwrap().clone();
    assert!(
        matches!(
            frames.last(),
            Some(CliRequest::Cancel(c)) if c.target == lr_proto::CancelTarget::Job(JobId("j-1".into()))
        ),
        "{frames:?}"
    );
}

#[tokio::test]
async fn a_run_that_loses_the_hub_exits_3() {
    let (client, _seen, _task) = fake_hub(Then::Vanish).await;
    let code = submit_on(
        client,
        request(true),
        false,
        &Arc::new(Redactor::new(&[])),
        &mut |_| {},
    )
    .await;
    assert_eq!(code, Ok(3));
}

#[tokio::test]
async fn following_a_job_whose_hub_goes_away_names_the_command_that_reads_the_result() {
    let (client, _seen, task) = fake_hub(Then::Vanish).await;
    let submit = CliRequest::Submit(request(true));
    let submitted: CliReply = client.call(&submit).await.unwrap();
    assert!(matches!(submitted, CliReply::Submitted { .. }));
    task.await.unwrap();
    let mut notes = Vec::new();
    let code = follow(
        &client,
        &JobId("j-1".into()),
        &Arc::new(Redactor::new(&[])),
        &mut |_| {},
        &mut |note| notes.push(note.to_string()),
    )
    .await;
    assert_eq!(code, Ok(3));
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("job j-1: the connection to the hub is lost")
            && notes[0].contains("`localrunner wait j-1`"),
        "{notes:?}"
    );
}

#[tokio::test]
async fn a_run_whose_wait_fails_exits_5() {
    let (client, _seen, _task) = fake_hub(Then::Fail).await;
    let mut printed = String::new();
    let code = submit_on(
        client,
        request(true),
        false,
        &Arc::new(Redactor::new(&[])),
        &mut |t| printed.push_str(t),
    )
    .await;
    assert_eq!(code, Ok(5));
}
