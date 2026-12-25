use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::log_cmd::{find_log, LogQuery};
use lr_cli::ipc_client::IpcClient;
use lr_core::{Endpoint, JobId, Timestamp, Zone};
use lr_obs::Redactor;
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, IpcChannel, IpcOpenReply, ReadReply, ReadRequest,
    PROTOCOL_VERSION,
};
use std::sync::Arc;

async fn hub_with_a_silent_broker() -> IpcClient {
    let peer = || Peer {
        endpoint: Endpoint::Ipc {
            os_user: "alex".into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer(), peer());
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let replies = match &req {
                CliRequest::Brokers => vec![CliReply::Brokers {
                    brokers: ["vps2", "vps"]
                        .iter()
                        .map(|n| BrokerStatus {
                            name: n.to_string(),
                            zone: Some(Zone::Lan),
                            available: true,
                            outbox: 0,
                            since: None,
                            version: None,
                        })
                        .collect(),
                }],
                CliRequest::Read(CliRead {
                    broker: Some(b),
                    request: ReadRequest::Log { .. },
                }) if b == "vps2" => vec![CliReply::Read {
                    broker: b.clone(),
                    reply: ReadReply::Failed {
                        message: "broker vps2 did not answer".into(),
                    },
                }],
                CliRequest::Read(CliRead {
                    broker: Some(b),
                    request: ReadRequest::Log { .. },
                }) => vec![CliReply::LogChunk {
                    broker: b.clone(),
                    text: "the log\n".into(),
                    end: true,
                }],
                other => panic!("log asked {other:?}"),
            };
            for reply in replies {
                hub.send(Frame::json(&reply).unwrap()).await.unwrap();
            }
        }
    });
    IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel")
}

fn query() -> LogQuery {
    LogQuery {
        job: JobId("j1".into()),
        step: None,
        tail: None,
        follow: false,
    }
}

#[tokio::test]
async fn a_broker_that_does_not_answer_does_not_hide_the_log_of_another() {
    let client = hub_with_a_silent_broker().await;
    let redactor = Arc::new(Redactor::new(&[]));
    let mut text = String::new();
    let found = find_log(&client, None, &query(), &redactor, &mut |t| {
        text.push_str(t)
    })
    .await
    .expect("the log is found on the reachable broker");
    assert_eq!(found.broker, "vps");
    assert_eq!(text, "the log\n");
}

#[tokio::test]
async fn a_named_broker_that_does_not_answer_is_still_an_error() {
    let client = hub_with_a_silent_broker().await;
    let redactor = Arc::new(Redactor::new(&[]));
    let err = find_log(&client, Some("vps2"), &query(), &redactor, &mut |_| {})
        .await
        .expect_err("the asked broker is silent");
    assert!(err.contains("did not answer"), "{err}");
}
