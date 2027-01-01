mod common;

use common::harness::*;
use lr_abstractions::{BrokerStore, MachineKind};
use lr_broker::own_address::{
    addresses_in, interface_addresses, interfaces, on_this_machine, Interface,
};
use lr_core::NamedNetworks;
use lr_proto::*;
use std::net::IpAddr;

fn addresses(list: &[&str]) -> Vec<IpAddr> {
    list.iter().map(|a| a.parse().unwrap()).collect()
}

#[test]
fn every_interface_inside_a_named_network_is_an_own_address() {
    let networks: NamedNetworks = [
        ("office", vec!["10.0.0.0/8", "fd00::/8"]),
        ("lab", vec!["10.1.0.0/16", "192.168.5.0/24"]),
    ]
    .into_iter()
    .map(|(name, ranges)| {
        let ranges = ranges.iter().map(|r| r.parse().unwrap()).collect();
        (name.to_string(), ranges)
    })
    .collect();
    let host = addresses(&[
        "127.0.0.1",
        "10.1.0.7",
        "172.17.0.2",
        "10.200.3.4",
        "fd00::5",
    ]);
    assert_eq!(
        addresses_in(&networks, &host),
        addresses(&["10.1.0.7", "10.200.3.4", "fd00::5"])
    );
}

#[test]
fn the_host_tells_the_addresses_of_its_interfaces() {
    let found = interface_addresses();
    assert!(found.contains(&IpAddr::from([127, 0, 0, 1])), "{found:?}");
}

fn host(list: &[(&str, &str)]) -> Vec<Interface> {
    list.iter()
        .map(|(name, net)| {
            let (ip, prefix) = net.split_once('/').unwrap();
            Interface {
                name: name.to_string(),
                ip: ip.parse().unwrap(),
                prefix: prefix.parse().unwrap(),
            }
        })
        .collect()
}

#[test]
fn a_runner_of_the_brokers_machine_is_told_from_one_of_another_machine() {
    let linux = host(&[
        ("lo", "127.0.0.1/8"),
        ("eth0", "192.168.1.35/24"),
        ("eth0", "fe80::35/64"),
        ("wg0", "10.8.0.1/24"),
        ("br-lan", "10.9.0.1/16"),
        ("docker0", "172.17.0.1/16"),
        ("docker0", "fe80::1/64"),
        ("br-0a1b2c3d4e5f", "172.18.0.1/16"),
        ("virbr0", "192.168.122.1/24"),
    ]);
    let windows = host(&[
        ("Wi-Fi", "192.168.1.35/24"),
        ("vEthernet (WSL (Hyper-V firewall))", "172.23.176.1/20"),
        ("vEthernet (Default Switch)", "172.20.48.1/20"),
        ("vEthernet (Office)", "10.1.0.5/16"),
        ("VMware Network Adapter VMnet8", "192.168.80.1/24"),
    ]);
    let macos = host(&[
        ("en0", "192.168.1.35/24"),
        ("bridge0", "10.5.0.1/24"),
        ("bridge100", "192.168.64.1/24"),
    ]);
    let compose = host(&[("lo", "127.0.0.1/8"), ("eth0", "172.18.0.2/16")]);
    type Case<'a> = (&'a str, &'a [Interface], bool, &'a [&'a str], &'a [&'a str]);
    let cases: [Case; 7] = [
        (
            "a Linux host",
            &linux,
            false,
            &[
                "127.0.0.1",
                "::1",
                "::ffff:127.0.0.1",
                "192.168.1.35",
                "::ffff:192.168.1.35",
                "10.8.0.1",
                "fe80::35",
                "172.17.0.2",
                "172.18.3.4",
                "192.168.122.50",
            ],
            &[
                "192.168.1.36",
                "::ffff:192.168.1.36",
                "10.8.0.2",
                "10.9.0.7",
                "fe80::2",
                "8.8.8.8",
            ],
        ),
        (
            "a Windows host with WSL and Hyper-V",
            &windows,
            false,
            &[
                "172.23.180.9",
                "172.20.60.2",
                "192.168.1.35",
                "192.168.80.7",
            ],
            &["192.168.1.40", "10.1.0.6"],
        ),
        (
            "a macOS host",
            &macos,
            false,
            &["192.168.64.2"],
            &["10.5.0.2", "192.168.1.36"],
        ),
        (
            "a broker in a container",
            &compose,
            true,
            &["172.18.0.1", "172.18.0.3", "127.0.0.1"],
            &["192.168.1.35", "172.19.0.3"],
        ),
        (
            "the same network outside",
            &compose,
            false,
            &[],
            &["172.18.0.3"],
        ),
        (
            "a container on the network of the host",
            &linux,
            true,
            &["172.17.0.2"],
            &["192.168.1.36"],
        ),
        ("an OS that tells nothing", &[], false, &["8.8.8.8"], &[]),
    ];
    for (what, interfaces, in_container, own, foreign) in cases {
        for (list, expected) in [(own, true), (foreign, false)] {
            for from in list {
                assert_eq!(
                    on_this_machine(from.parse().unwrap(), interfaces, in_container),
                    expected,
                    "{what}: {from}"
                );
            }
        }
    }
}

#[test]
fn every_address_of_this_host_is_on_this_machine() {
    let found = interfaces();
    assert!(!found.is_empty());
    for i in &found {
        assert!(on_this_machine(i.ip, &found, false), "{i:?}");
    }
}

async fn row(hub: &mut Conn, name: &str) -> RunnerInfo {
    match hub.read(ReadRequest::Runners).await {
        ReadReply::Runners { runners, .. } => runners
            .into_iter()
            .find(|r| r.name == name)
            .expect("the runner is listed"),
        other => panic!("expected runners, got {other:?}"),
    }
}

const ALLOWED: &str = "[[remote_runner]]\nname = \"r1\"\n";

#[tokio::test]
async fn a_runner_of_another_machine_is_refused_at_hello_and_keeps_its_key() {
    let h = Harness::on_host(ALLOWED, host(&[("eth0", "192.168.1.35/24")]));
    let mut hub = h.member_hub("laptop", "dev", "10.0.0.9").await;
    let _own = h.member_runner("own", "192.168.1.35", linux()).await;
    let mut r = h.member_runner("r1", "10.0.0.7", linux()).await;
    h.handle.reload_policy(&policy("")).await.unwrap();
    r.quiet().await;
    r.close().await;
    hub.until_runner("r1", false).await;

    let mut again = h.dial(member_peer("pk-r1", "10.0.0.7")).await;
    again.send(&hello("r1", Some(linux()))).await;
    match again.runner().await {
        BrokerToRunner::Error(e) => {
            assert_eq!(e.code, ProtocolErrorCode::OtherMachine);
            assert!(!e.code.kills_running_jobs());
            for part in ["10.0.0.7", "Install a broker", "allow-remote-runner r1"] {
                assert!(e.message.contains(part), "{part}: {}", e.message);
            }
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(again.closed().await);
    let kept = h.store.machine_by_key("pk-r1").await.unwrap().unwrap();
    assert_eq!((kept.kind, kept.revoked_at), (MachineKind::Runner, None));
    let refused = row(&mut hub, "r1").await;
    assert!(!refused.online);
    assert!(
        refused.unmet.iter().any(|u| u.contains("another machine")),
        "{:?}",
        refused.unmet
    );

    h.handle.reload_policy(&policy(ALLOWED)).await.unwrap();
    assert!(row(&mut hub, "r1").await.unmet.is_empty());
    let mut back = h.dial(member_peer("pk-r1", "10.0.0.7")).await;
    back.send(&hello("r1", Some(linux()))).await;
    back.welcome().await;
}

#[tokio::test]
async fn the_runner_list_tells_a_runner_of_another_machine() {
    let h = Harness::on_host(ALLOWED, host(&[("eth0", "192.168.1.35/24")]));
    let mut hub = h.member_hub("laptop", "dev", "10.0.0.9").await;
    let _own = h.member_runner("own", "192.168.1.35", linux()).await;
    let mut away = h.member_runner("r1", "10.0.0.7", linux()).await;
    assert!(!row(&mut hub, "own").await.other_machine);
    assert!(row(&mut hub, "r1").await.other_machine);
    away.close().await;
    hub.until_runner("r1", false).await;
    assert!(row(&mut hub, "r1").await.other_machine);
}

#[test]
fn a_remote_runner_is_listed_once_by_a_name() {
    use lr_broker::policy::load;
    assert_eq!(load(ALLOWED).unwrap().remote_runners, ["r1"]);
    assert!(load("").unwrap().remote_runners.is_empty());
    let twice = load(&format!("{ALLOWED}{ALLOWED}")).unwrap_err();
    assert!(twice.to_string().contains("listed twice"), "{twice}");
    assert!(load("[[remote_runner]]\nname = \" \"\n").is_err());
}
