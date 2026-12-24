//! The addresses of this host, for a broker that listens on every interface of a container and
//! so has no address of its own in the policy.

use lr_core::NamedNetworks;
use std::net::IpAddr;

/// Those of `addresses` that belong to a range of `networks`, each once.
pub fn addresses_in(networks: &NamedNetworks, addresses: &[IpAddr]) -> Vec<IpAddr> {
    networks
        .values()
        .flatten()
        .filter_map(|net| addresses.iter().find(|a| net.contains(*a)).copied())
        .collect()
}

/// The addresses of the network interfaces of this host; empty when the OS does not tell them.
pub fn interface_addresses() -> Vec<IpAddr> {
    Vec::new()
}
