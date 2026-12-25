//! The `_airplay._tcp` and `_raop._tcp` adverts, so iOS lists the receiver in Screen Mirroring.

use std::net::IpAddr;

use mdns_sd::{ServiceDaemon, ServiceInfo};

use crate::info::Receiver;

/// Interface names containing any of these are virtual (VM, container, tunnel or VPN), not
/// LAN adapters iOS can reach: docker, veth pairs, libvirt bridges, LXC/LXD, TUN/TAP,
/// WireGuard, Tailscale, VMware and VirtualBox host-only networks.
const SKIP: [&str; 18] = [
    "loopback",
    "virtual",
    "vmware",
    "vmnet",
    "vboxnet",
    "tap",
    "docker",
    "veth",
    "virbr",
    "br-",
    "lxc",
    "lxd",
    "podman",
    "cni",
    "flannel",
    "tun",
    "wg",
    "tailscale",
];

/// Whether an interface name looks like a real LAN adapter (the loopback address itself is
/// filtered by IP in [`lan_ipv4`]).
fn is_lan_adapter(name: &str) -> bool {
    let n = name.to_lowercase();
    !SKIP.iter().any(|s| n.contains(s))
}

/// IPv4 addresses of real LAN adapters (no virtual switches, VPN taps, containers, or
/// loopback).
pub fn lan_ipv4() -> Vec<IpAddr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| is_lan_adapter(&i.name))
        .map(|i| i.ip())
        .filter(|ip| matches!(ip, IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local()))
        .collect()
}

/// Registered adverts; dropping it withdraws them.
pub struct Advert {
    daemon: ServiceDaemon,
    names: Vec<String>,
}

impl Advert {
    pub fn start(r: &Receiver, port: u16) -> Result<Self, String> {
        let ips = lan_ipv4();
        let daemon = ServiceDaemon::new().map_err(|e| format!("mDNS: {e}"))?;
        let mac = r.id.mac.replace(':', "");
        let host = format!("Lemrinux-{}.local.", &mac[mac.len() - 6..]);
        let raop = format!("{mac}@{}", r.name);
        let mut names = Vec::new();
        for (ty, name, txt) in [
            ("_airplay._tcp.local.", r.name.to_string(), r.txt_airplay()),
            ("_raop._tcp.local.", raop, r.txt_raop()),
        ] {
            let props: Vec<(&str, &str)> = txt.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let info = ServiceInfo::new(ty, &name, &host, &ips[..], port, &props[..])
                .map_err(|e| format!("mDNS {ty}: {e}"))?;
            names.push(info.get_fullname().to_string());
            daemon
                .register(info)
                .map_err(|e| format!("mDNS {ty}: {e}"))?;
        }
        log::info!("airplay: advertised \"{}\" on {ips:?}", r.name);
        Ok(Self { daemon, names })
    }
}

impl Drop for Advert {
    fn drop(&mut self) {
        for n in &self.names {
            let _ = self.daemon.unregister(n);
        }
        let _ = self.daemon.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_virtual_and_vpn_adapters() {
        for real in ["eth0", "enp3s0", "eno1", "wlan0", "wlp2s0", "Ethernet", "Wi-Fi"] {
            assert!(is_lan_adapter(real), "{real} should be kept");
        }
        for virtual_if in [
            "docker0",
            "veth1a2b3c",
            "virbr0",
            "br-0f3a9c",
            "lxcbr0",
            "lxcbr1",
            "lxdbr0",
            "podman0",
            "cni0",
            "flannel.1",
            "tun0",
            "tap0",
            "wg0",
            "tailscale0",
            "vmnet8",
            "vboxnet0",
            "VMware Network Adapter VMnet8",
            "VirtualBox Host-Only Network",
        ] {
            assert!(!is_lan_adapter(virtual_if), "{virtual_if} should be skipped");
        }
    }
}
