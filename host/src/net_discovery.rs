use std::net::Ipv4Addr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NicCandidate {
    pub interface_name: String,
    pub ip: Ipv4Addr,
    broadcast: Option<Ipv4Addr>,
}

impl NicCandidate {
    pub fn new(interface_name: impl Into<String>, ip: Ipv4Addr) -> Self {
        Self {
            interface_name: interface_name.into(),
            ip,
            broadcast: None,
        }
    }

    pub fn with_netmask(mut self, netmask: Ipv4Addr) -> Self {
        let mask = u32::from(netmask);
        let prefix = mask.leading_ones();
        let addr = Ipv4Addr::from(u32::from(self.ip) | !mask);
        self.broadcast = (prefix <= 30
            && prefix + mask.trailing_zeros() == 32
            && addr != self.ip
            && addr.is_private())
        .then_some(addr);
        self
    }

    pub fn subnet_broadcast(&self) -> Option<Ipv4Addr> {
        self.broadcast
    }
}

const VIRTUAL_INTERFACE_PREFIXES: &[&str] = &[
    "loopback",
    "vethernet",
    "vmware network adapter",
    "virtualbox host-only",
    "wireguard",
    "zerotier",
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
    // "Local Area Connection* 4" can be the Windows mobile hotspot.
    if lower
        .strip_prefix("lo")
        .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()))
        || VIRTUAL_INTERFACE_PREFIXES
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
    let mut seen = std::collections::HashSet::new();
    usable.retain(|nic| seen.insert(nic.ip));
    usable
}

pub fn discover_system_lan_candidates() -> Vec<NicCandidate> {
    rank_lan_candidates(&system_ipv4_interfaces())
}

pub(crate) fn system_ipv4_interfaces() -> Vec<NicCandidate> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    interfaces
        .into_iter()
        .filter_map(|iface| match iface.addr {
            if_addrs::IfAddr::V4(v4) => {
                Some(NicCandidate::new(iface.name, v4.ip).with_netmask(v4.netmask))
            }
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect()
}
