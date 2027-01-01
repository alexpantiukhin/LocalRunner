use crate::common::TempDir;
use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::runner_speed_cmd::speed_on;
use lr_cli::ipc_client::IpcClient;
use lr_core::{Endpoint, Timestamp, Zone};
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, IpcChannel, IpcOpenReply, ReadReply, ReadRequest,
    PROTOCOL_VERSION,
};
use std::sync::Arc;

async fn hub_with(broker: &str, available: bool) -> IpcClient {
    let peer = |user: &str| Peer {
        endpoint: Endpoint::Ipc {
            os_user: user.into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer("alex"), peer("alex"));
    let name = broker.to_string();
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let reply = match req {
                CliRequest::Brokers => CliReply::Brokers {
                    brokers: vec![BrokerStatus {
                        name: name.clone(),
                        zone: Some(Zone::Lan),
                        available,
                        outbox: 0,
                        since: None,
                        version: None,
                    }],
                },
                CliRequest::Read(CliRead {
                    broker: Some(b),
                    request: ReadRequest::Runners,
                }) => CliReply::Read {
                    broker: b,
                    reply: ReadReply::Runners {
                        runners: Vec::new(),
                        pools: Vec::new(),
                    },
                },
                other => panic!("runner speed asked {other:?}"),
            };
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel")
}

fn stored(dir: &TempDir) -> String {
    std::fs::read_to_string(dir.path().join("runner-speeds.toml")).unwrap_or_default()
}

#[tokio::test]
async fn a_speed_is_set_and_returned_to_the_measured_one() {
    let dir = TempDir::new("runner-speed");
    let client = hub_with("home", true).await;
    let set = speed_on(dir.path(), &client, "home:r1", Some(0.5))
        .await
        .unwrap();
    assert_eq!(set.line, "speed of home:r1 set to 0.50");
    assert_eq!(
        set.warning.as_deref(),
        Some(
            "warning: broker home does not list a runner r1 now: the speed applies when it appears"
        )
    );
    assert!(
        stored(&dir).contains("\"home:r1\" = 0.5"),
        "{}",
        stored(&dir)
    );
    let back = speed_on(dir.path(), &client, "home:r1", None)
        .await
        .unwrap();
    assert_eq!(back.line, "speed of home:r1: the measured value is used");
    assert_eq!(stored(&dir), "");
}

#[tokio::test]
async fn an_unknown_broker_and_a_value_out_of_range_are_refused() {
    let dir = TempDir::new("runner-speed-refused");
    let client = hub_with("home", true).await;
    for (target, value, why) in [
        ("away:r1", 1.0, "broker away is not known to this hub"),
        ("r1", 1.0, "r1: name the runner as broker:runner"),
        (
            "home:r1",
            200.0,
            "200: a speed is a number from 0.01 to 100",
        ),
    ] {
        let refused = speed_on(dir.path(), &client, target, Some(value)).await;
        assert_eq!(refused.unwrap_err(), why);
    }
    assert_eq!(stored(&dir), "");
}

#[tokio::test]
async fn a_silent_broker_keeps_the_speed_with_a_warning() {
    let dir = TempDir::new("runner-speed-silent");
    let client = hub_with("home", false).await;
    let set = speed_on(dir.path(), &client, "home:r1", Some(2.0))
        .await
        .unwrap();
    assert_eq!(set.line, "speed of home:r1 set to 2.00");
    assert_eq!(
        set.warning.as_deref(),
        Some("warning: broker home does not answer: the speed applies when its runner is listed")
    );
}
