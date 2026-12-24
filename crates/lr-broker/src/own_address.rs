//! The addresses of this host, for a broker that listens on every interface of a container and
//! so has no address of its own in the policy.

use lr_core::NamedNetworks;
use std::net::IpAddr;

/// Those of `addresses` that belong to a range of `networks`.
pub fn addresses_in(networks: &NamedNetworks, addresses: &[IpAddr]) -> Vec<IpAddr> {
    addresses
        .iter()
        .filter(|a| networks.values().flatten().any(|net| net.contains(*a)))
        .copied()
        .collect()
}

/// The addresses of the network interfaces of this host; empty when the OS does not tell them.
pub fn interface_addresses() -> Vec<IpAddr> {
    if_addrs::get_if_addrs()
        .map(|found| found.iter().map(|i| i.ip()).collect())
        .unwrap_or_default()
}
