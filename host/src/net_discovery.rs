use std::net::Ipv4Addr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NicCandidate {
    pub interface_name: String,
    pub ip: Ipv4Addr,
}

impl NicCandidate {
    pub fn new(interface_name: impl Into<String>, ip: Ipv4Addr) -> Self {
        Self {
            interface_name: interface_name.into(),
            ip,
        }
    }
}

const VIRTUAL_INTERFACE_PREFIXES: &[&str] = &[
    "lo",
    "utun",
    "tun",
    "tap",
    "docker",
    "br-",
    "veth",
    "vmnet",
    "vboxnet",
    "tailscale",
    "wg",
    "zt",
    "awdl",
    "llw",
    "bridge",
];

pub fn is_usable_lan_candidate(interface_name: &str, ip: Ipv4Addr) -> bool {
    let lower = interface_name.to_ascii_lowercase();
    if VIRTUAL_INTERFACE_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return false;
    }

    if ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_unspecified()
    {
        return false;
    }

    let octets = ip.octets();
    // Reject RFC 2544 / common proxy TUN fake-IP range 198.18.0.0/15 and CGNAT/Tailscale 100.64.0.0/10
    if octets[0] == 198 && (octets[1] == 18 || octets[1] == 19) {
        return false;
    }
    if octets[0] == 100 && (64..=127).contains(&octets[1]) {
        return false;
    }

    ip.is_private()
}

fn subnet_priority(ip: Ipv4Addr) -> u8 {
    match ip.octets() {
        [192, 168, _, _] => 0,
        [10, _, _, _] => 1,
        [172, second, _, _] if (16..=31).contains(&second) => 2,
        _ => 3,
    }
}

pub fn rank_lan_candidates(candidates: &[NicCandidate]) -> Vec<NicCandidate> {
    let mut usable: Vec<NicCandidate> = candidates
        .iter()
        .filter(|c| is_usable_lan_candidate(&c.interface_name, c.ip))
        .cloned()
        .collect();
    usable.sort_by_key(|c| subnet_priority(c.ip));
    usable.dedup_by(|a, b| a.ip == b.ip);
    usable
}

pub fn discover_system_lan_candidates() -> Vec<NicCandidate> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let raw: Vec<NicCandidate> = interfaces
        .into_iter()
        .filter_map(|iface| match iface.addr {
            if_addrs::IfAddr::V4(v4) => Some(NicCandidate::new(iface.name, v4.ip)),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect();
    rank_lan_candidates(&raw)
}
