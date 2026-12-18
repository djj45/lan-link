use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use lan_control_host::net_discovery::{rank_lan_candidates, NicCandidate};
use lan_control_host::pairing::{PairingError, PairingStore};
use lan_control_host::server::is_loopback_peer;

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

#[test]
fn persists_trusted_devices_with_0600_permissions_and_enforces_loopback_console_guard() {
    // 1. Loopback peer security guard for /host console
    assert!(is_loopback_peer(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        51234
    )));
    assert!(is_loopback_peer(SocketAddr::new(
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        51234
    )));
    assert!(!is_loopback_peer(SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 55)),
        51234
    )));

    // 2. 0600 file persistence round-trip
    let tmp_path = std::env::temp_dir().join(format!(
        "lan_control_pairing_test_{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp_path);

    let token = {
        let mut store = PairingStore::load_with_persistence(&tmp_path);
        let t = store.issue_ticket("tkt_persist_1", 2_000, 120);
        let dev = store
            .redeem_ticket(&t.code, "pixel-9", "Android Browser", 2_010)
            .expect("pair");
        dev.session_token
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(&tmp_path).expect("persisted file exists");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }

    let mut reloaded = PairingStore::load_with_persistence(&tmp_path);
    assert!(reloaded.verify_session(&token).is_ok());
    assert!(reloaded.revoke_device("pixel-9"));

    let reloaded_after_revoke = PairingStore::load_with_persistence(&tmp_path);
    assert!(reloaded_after_revoke.verify_session(&token).is_err());

    let _ = std::fs::remove_file(&tmp_path);
}
