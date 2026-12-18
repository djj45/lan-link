use std::net::Ipv4Addr;

use lan_control_host::capabilities::CapabilityRegistry;
use lan_control_host::net_discovery::{rank_lan_candidates, NicCandidate};
use lan_control_host::pairing::PairingStore;

fn main() {
    let registry = CapabilityRegistry::with_defaults();
    let mut pairing = PairingStore::new();
    let ticket = pairing.issue_ticket("ticket-boot-demo", 1_000, 300);

    let sample_nics = vec![
        NicCandidate::new("en0", Ipv4Addr::new(192, 168, 1, 42)),
        NicCandidate::new("utun3", Ipv4Addr::new(198, 18, 0, 1)),
    ];
    let usable = rank_lan_candidates(&sample_nics);

    println!("LAN Control Host (Day-1 Skeleton)");
    println!("Registered capabilities: {:?}", registry.registered_names());
    if let Some(primary) = usable.first() {
        println!(
            "Sample pairing URL: http://{}:9845/#ticket={}",
            primary.ip, ticket.code
        );
    }
}
