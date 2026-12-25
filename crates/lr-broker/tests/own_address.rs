use lr_broker::own_address::{addresses_in, interface_addresses};
use lr_core::NamedNetworks;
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
