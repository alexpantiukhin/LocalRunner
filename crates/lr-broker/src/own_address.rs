//! The addresses of this host: for a broker that listens on every interface of a container and so
//! has no address of its own in the policy, and to tell a runner of the broker's machine from one
//! of another machine.

use crate::policy::PolicyFile;
use lr_core::NamedNetworks;
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::RwLock;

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

/// A network interface of the broker's host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    /// Its name; on Windows the name shown to the user, such as `vEthernet (WSL)`.
    pub name: String,
    /// Its address.
    pub ip: IpAddr,
    /// The length of its network prefix.
    pub prefix: u8,
}

/// The network interfaces of this host now; empty when the OS does not tell them.
pub fn interfaces() -> Vec<Interface> {
    if_addrs::get_if_addrs()
        .map(|found| {
            found
                .into_iter()
                .map(|i| Interface {
                    prefix: match &i.addr {
                        if_addrs::IfAddr::V4(a) => a.prefixlen,
                        if_addrs::IfAddr::V6(a) => a.prefixlen,
                    },
                    ip: i.ip(),
                    name: i.name,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn docker_network(name: &str) -> bool {
    name.strip_prefix("br-")
        .is_some_and(|id| id.len() == 12 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether the interface `name` leads only to guests of this host: WSL, virtual machines and
/// containers. A Hyper-V switch with a name of its own does not count, since an external one looks
/// the same and leads to the network of the office.
fn host_internal(name: &str) -> bool {
    const NAMED: [&str; 14] = [
        "vEthernet (WSL",
        "vEthernet (Default Switch)",
        "vEthernet (nat)",
        "VMware Network Adapter VMnet",
        "VirtualBox Host-Only",
        "docker",
        "podman",
        "cni-podman",
        "virbr",
        "lxcbr",
        "lxdbr",
        "incusbr",
        "vmnet",
        "vboxnet",
    ];
    let shared_by_macos = name
        .strip_prefix("bridge")
        .and_then(|n| n.parse::<u32>().ok())
        .is_some_and(|n| n >= 100);
    NAMED.iter().any(|p| name.starts_with(p)) || docker_network(name) || shared_by_macos
}

fn link_local(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_link_local(),
        IpAddr::V6(a) => a.segments()[0] & 0xffc0 == 0xfe80,
    }
}

fn in_subnet(interface: &Interface, ip: &IpAddr) -> bool {
    let net = ipnet::IpNet::new(interface.ip.to_canonical(), interface.prefix);
    !link_local(ip) && net.is_ok_and(|net| net.contains(ip))
}

/// Whether a peer that connects from `from` runs on the machine with `interfaces`: a loopback
/// address, an address of the machine, or an address behind an interface that leads only to its own
/// guests (WSL, virtual machines, containers). A broker `in_container` also takes the networks of
/// its container for its machine (Docker Compose), unless it shares the network of the host. With
/// no `interfaces` known every address passes. A guard against mistakes, not a security boundary.
pub fn on_this_machine(from: IpAddr, interfaces: &[Interface], in_container: bool) -> bool {
    let from = from.to_canonical();
    if from.is_loopback() || interfaces.is_empty() {
        return true;
    }
    let own_network = in_container && !interfaces.iter().any(|i| host_internal(&i.name));
    interfaces.iter().any(|i| i.ip.to_canonical() == from)
        || interfaces
            .iter()
            .filter(|i| own_network || host_internal(&i.name))
            .any(|i| in_subnet(i, &from))
}

type Interfaces = Box<dyn Fn() -> Vec<Interface> + Send + Sync>;

/// Refuses the runners of other machines: a broker serves the runners of its own machine, except
/// those its owner lists in `[[remote_runner]]`.
pub struct RunnerGate {
    interfaces: Interfaces,
    in_container: bool,
    allowed: RwLock<BTreeSet<String>>,
}

impl RunnerGate {
    /// The gate of a broker whose host has `interfaces`, read again for every runner.
    pub fn new(
        interfaces: impl Fn() -> Vec<Interface> + Send + Sync + 'static,
        in_container: bool,
    ) -> RunnerGate {
        RunnerGate {
            interfaces: Box::new(interfaces),
            in_container,
            allowed: RwLock::new(BTreeSet::new()),
        }
    }

    /// Takes the runners `[[remote_runner]]` of `file` allows from now on.
    pub fn apply(&self, file: &PolicyFile) {
        let allowed = file.remote_runners.iter().cloned().collect();
        *self.allowed.write().unwrap_or_else(|e| e.into_inner()) = allowed;
    }

    /// Whether the owner allows runner `name` to work from another machine.
    pub fn allows(&self, name: &str) -> bool {
        self.allowed
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(name)
    }

    /// Whether a peer that connects from `from` runs on the machine of this broker.
    pub fn here(&self, from: IpAddr) -> bool {
        on_this_machine(from, &(self.interfaces)(), self.in_container)
    }

    /// Why runner `name` that connects from `from` is refused, with the way out; `None` when it
    /// may work here.
    pub fn refusal(&self, name: &str, from: IpAddr) -> Option<String> {
        if self.allows(name) || self.here(from) {
            return None;
        }
        Some(format!(
            "runner {name} connects from {from}, another machine: a broker serves only the runners of its own machine. Install a broker on that machine and add it to the hub (localrunner hub join); if {from} belongs to the machine of this broker, or its owner accepts the runner, allow it there: localrunner policy allow-remote-runner {name}"
        ))
    }
}
