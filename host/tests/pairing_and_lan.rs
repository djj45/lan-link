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
        vec![Ipv4Addr::new(192, 168, 31, 88), Ipv4Addr::new(10, 0, 8, 15),]
    );
}

#[test]
fn enforces_single_use_pairing_ticket_and_revocation() {
    let mut store = PairingStore::new();
    let ticket = store.issue_ticket("otp_99281", 1_000, 60);

    let trusted = store
        .redeem_ticket(&ticket.code, "iphone-16", "DJJ iPhone", 1_020)
        .expect("valid ticket should pair device");

    assert!(store.get_trusted_device("iphone-16") == Some(&trusted));

    let replay = store.redeem_ticket(&ticket.code, "attacker", "Rogue", 1_025);
    assert_eq!(replay, Err(PairingError::InvalidOrUsedTicket));

    assert!(store.revoke_device("iphone-16").unwrap());
    assert!(store.get_trusted_device("iphone-16").is_none());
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

    let key = {
        let mut store = PairingStore::load_with_persistence(&tmp_path).unwrap();
        let t = store.issue_ticket("tkt_persist_1", 2_000, 120);
        let dev = store
            .redeem_ticket(&t.code, "pixel-9", "Android Browser", 2_010)
            .expect("pair");
        dev.master_key_bytes().unwrap()
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(&tmp_path).expect("persisted file exists");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }

    let mut reloaded = PairingStore::load_with_persistence(&tmp_path).unwrap();
    assert!(
        reloaded
            .get_trusted_device("pixel-9")
            .unwrap()
            .master_key_bytes()
            == Some(key)
    );
    assert!(reloaded.revoke_device("pixel-9").unwrap());

    let reloaded_after_revoke = PairingStore::load_with_persistence(&tmp_path).unwrap();
    assert!(reloaded_after_revoke
        .get_trusted_device("pixel-9")
        .is_none());

    let _ = std::fs::remove_file(&tmp_path);
}

#[test]
fn enforces_qr_bound_x25519_encrypted_pairing_and_blocks_mitm_without_burning_ticket() {
    use lan_control_host::crypto::{
        base64url_encode, derive_pairing_master_key, derive_subkey, seal_b64_token, x25519_base,
        x25519_ecdh,
    };

    let mut store = PairingStore::new();
    let ticket = store.issue_ticket("tkt_e2ee_secret", 5_000, 300);
    let host_pub = store.host_public_key();

    // 1. Active attacker who intercepted HTTP traffic but did NOT see the QR ticket tries to pair
    let attacker_sk = [0x11u8; 32];
    let attacker_pk = x25519_base(&attacker_sk);
    let attacker_ecdh = x25519_ecdh(&attacker_sk, &host_pub).unwrap();
    let wrong_master = derive_pairing_master_key(
        &attacker_ecdh,
        "tkt_guessed_wrong",
        "rem_attacker",
        &attacker_pk,
        &host_pub,
    );
    let wrong_c2s = derive_subkey(&wrong_master, b"", "lan-pair-c2s-v1");
    let bad_sealed = seal_b64_token(
        &wrong_c2s,
        b"pair-req-v1|rem_attacker",
        br#"{"ticket":"tkt_guessed_wrong","deviceLabel":"Evil"}"#,
    );
    assert_eq!(
        store.redeem_encrypted_pair_request(
            "rem_attacker",
            &base64url_encode(&attacker_pk),
            &bad_sealed,
            5_010,
        ),
        Err(PairingError::InvalidOrUsedTicket)
    );

    // 2. Real phone that scanned `#ticket=...&pk=...` pairs cleanly; ticket was NOT burned by attacker
    let phone_sk = [0x22u8; 32];
    let phone_pk = x25519_base(&phone_sk);
    let phone_ecdh = x25519_ecdh(&phone_sk, &host_pub).unwrap();
    let expected_master = derive_pairing_master_key(
        &phone_ecdh,
        &ticket.code,
        "rem_iphone",
        &phone_pk,
        &host_pub,
    );
    let phone_c2s = derive_subkey(&expected_master, b"", "lan-pair-c2s-v1");
    let valid_sealed = seal_b64_token(
        &phone_c2s,
        b"pair-req-v1|rem_iphone",
        br#"{"ticket":"tkt_e2ee_secret","deviceLabel":"DJJ iPhone"}"#,
    );
    let (trusted, host_derived_master) = store
        .redeem_encrypted_pair_request(
            "rem_iphone",
            &base64url_encode(&phone_pk),
            &valid_sealed,
            5_020,
        )
        .expect("QR-bound E2EE pairing must succeed");
    assert_eq!(host_derived_master, expected_master);
    assert_eq!(trusted.master_key_bytes(), Some(expected_master));

    // 3. Replaying the exact captured encrypted pair request fails because single-use ticket was burned
    assert_eq!(
        store.redeem_encrypted_pair_request(
            "rem_iphone",
            &base64url_encode(&phone_pk),
            &valid_sealed,
            5_021,
        ),
        Err(PairingError::InvalidOrUsedTicket)
    );
}

#[test]
fn refresh_retires_unspent_ticket_and_success_still_allows_next_phone() {
    let mut db = PairingStore::new();
    let old = db.current_or_issue_ticket(1, 1800);
    assert_eq!(db.current_or_issue_ticket(2, 1800), old);
    let current = db.issue_random_ticket(3, 1800);
    assert_eq!(
        db.redeem_ticket(&old.code, "phone", "Phone", 4),
        Err(PairingError::InvalidOrUsedTicket)
    );
    db.redeem_ticket(&current.code, "phone", "Phone", 5)
        .unwrap();
    let next = db.current_or_issue_ticket(6, 1800);
    assert_ne!(current.code, next.code);
    db.redeem_ticket(&next.code, "phone2", "Phone 2", 7)
        .unwrap();
    assert_eq!(db.list_devices().len(), 2);
}

#[test]
fn expired_qr_is_replaced_at_the_exact_expiry_boundary() {
    let mut db = PairingStore::new();
    let ticket = db.issue_random_ticket(100, 30);
    assert_eq!(db.current_or_issue_ticket(129, 30).code, ticket.code);
    assert_eq!(
        db.redeem_ticket(&ticket.code, "phone", "Phone", 130),
        Err(PairingError::ExpiredTicket)
    );
    let fresh = db.current_or_issue_ticket(130, 30);
    assert_ne!(fresh.code, ticket.code);
    assert!(db.redeem_ticket(&fresh.code, "phone", "Phone", 131).is_ok());
}

#[test]
fn new_pairings_cannot_overwrite_active_or_revoked_device_ids() {
    let mut db = PairingStore::new();
    db.issue_ticket("first", 10, 30);
    let original = db.redeem_ticket("first", "a", "Alice", 11).unwrap();
    db.issue_ticket("next", 12, 30);
    assert!(db.redeem_ticket("next", "a", "Other", 13).is_err());
    assert!(db.get_trusted_device("a").unwrap() == &original);
    db.revoke_device("a").unwrap();
    assert!(db.redeem_ticket("next", "a", "Other", 14).is_err());
    assert!(db.redeem_ticket("next", "b", "Bob", 15).is_ok());
}

#[test]
fn labels_are_cleaned_on_both_pairing_and_rename_and_reserved_ids_rejected() {
    let mut db = PairingStore::new();
    db.issue_ticket("one", 10, 30);
    for id in [
        "",
        "host",
        "all",
        "other id",
        "abc|def",
        "a\u{202e}b",
        " 手机",
    ] {
        assert!(db.redeem_ticket("one", id, "A", 11).is_err());
    }
    let dev = db
        .redeem_ticket("one", "rem_a123", "手\u{202e}机\u{2066}\n", 12)
        .unwrap();
    assert_eq!(dev.device_label, "手机");
    assert_eq!(
        db.rename_device("rem_a123", "平\u{061c}板\u{200f}")
            .unwrap()
            .as_deref(),
        Some("平板")
    );
    assert!(db
        .rename_device("rem_a123", "\u{202e}\u{2069}")
        .unwrap()
        .is_none());
    assert_eq!(db.device_label("rem_a123").as_deref(), Some("平板"));
}
