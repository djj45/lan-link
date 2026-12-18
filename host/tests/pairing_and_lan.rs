use std::net::Ipv4Addr;

use lan_control_host::net_discovery::{rank_lan_candidates, NicCandidate};
use lan_control_host::pairing::{PairingError, PairingStore};

#[test]
fn filters_virtual_tunnels_and_prioritizes_wifi_lan_ips() {
    let candidates = vec![
        NicCandidate::new("lo0", Ipv4Addr::new(127, 0, 0, 1)),
        NicCandidate::new("utun4", Ipv4Addr::new(198, 18, 0, 1)),
        NicCandidate::new("tailscale0", Ipv4Addr::new(100, 90, 12, 4)),
        NicCandidate::new("docker0", Ipv4Addr::new(172, 17, 0, 1)),
        NicCandidate::new("en5", Ipv4Addr::new(10, 0, 8, 15)),
        NicCandidate::new("en0", Ipv4Addr::new(192, 168, 31, 88)),
    ];

    let ranked = rank_lan_candidates(&candidates);
    let ips: Vec<Ipv4Addr> = ranked.into_iter().map(|c| c.ip).collect();

    assert_eq!(
        ips,
        vec![
            Ipv4Addr::new(192, 168, 31, 88),
            Ipv4Addr::new(10, 0, 8, 15),
        ]
    );
}

#[test]
fn enforces_single_use_pairing_ticket_and_revocation() {
    let mut store = PairingStore::new();
    let ticket = store.issue_ticket("otp_99281", 1_000, 60);

    let trusted = store
        .redeem_ticket(&ticket.code, "iphone-16", "DJJ iPhone", 1_020)
        .expect("valid ticket should pair device");

    assert!(store.verify_session(&trusted.session_token).is_ok());

    let replay = store.redeem_ticket(&ticket.code, "attacker", "Rogue", 1_025);
    assert_eq!(replay, Err(PairingError::InvalidOrUsedTicket));

    assert!(store.revoke_device("iphone-16"));
    assert_eq!(
        store.verify_session(&trusted.session_token),
        Err(PairingError::UntrustedSession)
    );
}
