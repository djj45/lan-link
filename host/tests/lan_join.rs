use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use lan_control_host::{
    capabilities::CapabilityRegistry,
    crypto::{
        base64url_encode, derive_pairing_master_key, derive_subkey, random_bytes, seal_b64_token,
        x25519_base, x25519_ecdh,
    },
    lan_join::{
        derive_join_material, is_allowed_join_target, JoinRejectReason, LanJoinHub, PollOutcome,
        APPROVED_TICKET_TTL_SEC,
    },
    os_input::OsInputSink,
    pairing::{unix_now_sec, Access, PairingError, PairingStore},
    server::{build_router, AppState},
};
use tokio::net::TcpListener;
use tower::ServiceExt;

#[test]
fn broadcast_uses_the_real_lan_mask_and_skips_point_to_point_links() {
    use lan_control_host::net_discovery::NicCandidate;
    let nic = |mask: [u8; 4]| {
        NicCandidate::new("en0", [192, 168, 10, 17].into())
            .with_netmask(mask.into())
            .subnet_broadcast()
    };
    assert_eq!(
        nic([255, 255, 252, 0]),
        Some(Ipv4Addr::new(192, 168, 11, 255))
    );
    assert_eq!(
        nic([255, 255, 255, 192]),
        Some(Ipv4Addr::new(192, 168, 10, 63))
    );
    assert_eq!(nic([255, 255, 255, 254]), None);
    assert_eq!(nic([255, 255, 255, 255]), None);
    assert_eq!(nic([255, 0, 255, 0]), None);
}

fn test_state() -> std::sync::Arc<AppState> {
    AppState::new(
        PairingStore::new(),
        CapabilityRegistry::with_defaults(),
        Box::new(OsInputSink::new()),
    )
}

#[test]
fn rejects_non_private_ssrf_targets_and_enforces_rate_limits_and_queue_caps() {
    for blocked in [
        "8.8.8.8",
        "169.254.169.254",
        "198.18.0.1",
        "100.64.0.1",
        "224.0.0.1",
        "255.255.255.255",
        "127.0.0.1",
    ] {
        let ip: IpAddr = blocked.parse().unwrap();
        assert!(
            !is_allowed_join_target(ip, false),
            "expected {blocked} to be rejected"
        );
    }
    assert!(is_allowed_join_target("127.0.0.1".parse().unwrap(), true));
    for allowed in ["192.168.1.7", "10.0.0.4", "172.16.12.9"] {
        assert!(is_allowed_join_target(allowed.parse().unwrap(), false));
    }

    let hub = LanJoinHub::new(false);
    let host_sk = random_bytes::<32>();
    let host_pk = x25519_base(&host_sk);
    let client_pk_b64 = base64url_encode(&x25519_base(&random_bytes::<32>()));
    let nonce = base64url_encode(&random_bytes::<16>());

    // Window is closed by default.
    let closed = hub.receive_request(
        "192.168.1.20".parse().unwrap(),
        "PC-B",
        &client_pk_b64,
        &nonce,
        &host_sk,
        &host_pk,
        100,
    );
    assert_eq!(closed.unwrap_err(), JoinRejectReason::WindowClosed);

    hub.set_window(true, 100);

    // Fill global queue (max 4 pending requests) from distinct IPs.
    for i in 1..=4 {
        let ip: IpAddr = format!("192.168.1.{}", 20 + i).parse().unwrap();
        assert!(hub
            .receive_request(ip, "PC", &client_pk_b64, &nonce, &host_sk, &host_pk, 100)
            .is_ok());
    }
    let fifth = hub.receive_request(
        "192.168.1.99".parse().unwrap(),
        "PC-5",
        &client_pk_b64,
        &nonce,
        &host_sk,
        &host_pk,
        100,
    );
    assert_eq!(fifth.unwrap_err(), JoinRejectReason::QueueFull);

    // Clear queue and test per-IP rate limit (max 4 / minute per IP).
    hub.set_window(false, 100);
    hub.set_window(true, 100);
    let spam_ip: IpAddr = "192.168.1.50".parse().unwrap();
    for _ in 0..4 {
        let ok = hub
            .receive_request(
                spam_ip,
                "Spam",
                &client_pk_b64,
                &nonce,
                &host_sk,
                &host_pk,
                100,
            )
            .unwrap();
        // Reject immediately so queue doesn't hit cap before per-IP rate limit does.
        hub.decide(
            &ok.request_id,
            false,
            Access::Transfer,
            100,
            |_| unreachable!(),
        );
    }
    let limited = hub.receive_request(
        spam_ip,
        "Spam",
        &client_pk_b64,
        &nonce,
        &host_sk,
        &host_pk,
        100,
    );
    assert_eq!(limited.unwrap_err(), JoinRejectReason::RateLimited);
}

#[test]
fn mitm_key_substitution_produces_different_sas() {
    let a_sk = random_bytes::<32>();
    let a_pk = x25519_base(&a_sk);
    let b_sk = random_bytes::<32>();
    let b_pk = x25519_base(&b_sk);
    let m_sk = random_bytes::<32>();
    let m_pk = x25519_base(&m_sk);

    let ab = x25519_ecdh(&a_sk, &b_pk).unwrap();
    let ba = x25519_ecdh(&b_sk, &a_pk).unwrap();
    let leg_a = derive_join_material(&ab, "jrq_1", "nonce12345678901", &a_pk, &b_pk);
    let leg_b = derive_join_material(&ba, "jrq_1", "nonce12345678901", &a_pk, &b_pk);
    assert_eq!(leg_a.sas_code, leg_b.sas_code);
    assert_eq!(leg_a.reply_key, leg_b.reply_key);
    assert_eq!(leg_a.poll_token, leg_b.poll_token);

    // MITM substitutes its own pubkey on one side.
    let am = x25519_ecdh(&a_sk, &m_pk).unwrap();
    let bm = x25519_ecdh(&b_sk, &m_pk).unwrap();
    let mitm_a = derive_join_material(&am, "jrq_1", "nonce12345678901", &a_pk, &m_pk);
    let mitm_b = derive_join_material(&bm, "jrq_1", "nonce12345678901", &m_pk, &b_pk);
    assert_ne!(mitm_a.reply_key, mitm_b.reply_key);
    assert_ne!(mitm_a.poll_token, mitm_b.poll_token);
}

#[tokio::test]
async fn end_to_end_lan_join_matches_sas_encrypts_ticket_and_enforces_chosen_access() {
    let state_a = test_state();
    let qr_ticket = state_a
        .pairing
        .lock()
        .unwrap()
        .current_or_issue_ticket(unix_now_sec(), 1800);
    assert_eq!(qr_ticket.access, Access::Control);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port_a = listener.local_addr().unwrap().port();
    let app_a = build_router(state_a.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app_a.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let state_b = test_state();

    // 1. Closed window rejects B immediately.
    let err = state_b
        .lan_join
        .start_outgoing(Ipv4Addr::LOCALHOST, port_a, None)
        .await
        .unwrap_err();
    assert_eq!(err, "join_window_closed");

    // 2. Open A's join window; mismatched expectedPubKey is rejected by B.
    let now = unix_now_sec();
    state_a.lan_join.set_window(true, now);
    let wrong_pk = base64url_encode(&x25519_base(&random_bytes::<32>()));
    let mismatch = state_b
        .lan_join
        .start_outgoing(Ipv4Addr::LOCALHOST, port_a, Some(&wrong_pk))
        .await
        .unwrap_err();
    assert_eq!(mismatch, "host_key_mismatch");

    // 3. B initiates legitimate join request to A.
    let expected_pk = state_a.pairing.lock().unwrap().host_public_key_b64();
    let outgoing = state_b
        .lan_join
        .start_outgoing(Ipv4Addr::LOCALHOST, port_a, Some(&expected_pk))
        .await
        .unwrap();
    assert_eq!(outgoing.status, "pending");
    assert_eq!(outgoing.sas_code.len(), 7); // "NNN NNN"

    let pending = state_a.lan_join.list_pending(unix_now_sec());
    assert_eq!(pending.len(), 2); // mismatch request + valid request
    let matching = pending
        .iter()
        .find(|p| p.sas_code == outgoing.sas_code)
        .expect("host A and host B must derive the identical 6-digit SAS");

    // 4. Attacker with wrong poll token cannot poll or steal the request.
    let fake_token = base64url_encode(&random_bytes::<32>());
    assert_eq!(
        state_a
            .lan_join
            .poll_incoming(&matching.request_id, &fake_token, unix_now_sec()),
        PollOutcome::NotFound
    );

    // 5. While pending, B's poll stays pending.
    let still_pending = state_b.lan_join.poll_outgoing().await.unwrap();
    assert_eq!(still_pending.status, "pending");

    // 6. Host A approves with Access::Transfer (independent of A's Control QR!).
    let approved = state_a.lan_join.decide(
        &matching.request_id,
        true,
        Access::Transfer,
        unix_now_sec(),
        |granted| {
            let mut store = state_a.pairing.lock().unwrap();
            let t =
                store.issue_direct_join_ticket(granted, unix_now_sec(), APPROVED_TICKET_TTL_SEC);
            (t.code, store.host_public_key_b64())
        },
    );
    assert!(approved);

    // 7. B polls, decrypts the one-time ticket, and builds the pairing URL.
    let done = state_b.lan_join.poll_outgoing().await.unwrap();
    assert_eq!(done.status, "approved");
    assert_eq!(done.access, Some(Access::Transfer));
    let url = done.pairing_url.expect("approved pairing URL");
    assert_eq!(
        url.split_once('#').unwrap().0,
        format!("http://127.0.0.1:{port_a}/?join=1")
    );
    let expired = state_b.lan_join.outgoing_view(done.expires_at_sec).unwrap();
    assert_eq!(expired.status, "expired");
    assert!(expired.pairing_url.is_none());
    let frag = url.split_once('#').unwrap().1;
    let mut ticket_code = "";
    let mut pk_b64 = "";
    for part in frag.split('&') {
        if let Some(v) = part.strip_prefix("ticket=") {
            ticket_code = v;
        } else if let Some(v) = part.strip_prefix("pk=") {
            pk_b64 = v;
        }
    }
    assert!(ticket_code.starts_with("tkt_"));
    assert_eq!(pk_b64, expected_pk);

    // 8. Redeem B's direct-join ticket via the standard encrypted pairing path on A.
    let host_pk = state_a.pairing.lock().unwrap().host_public_key();
    let browser_sk = random_bytes::<32>();
    let browser_pk = x25519_base(&browser_sk);
    let ecdh = x25519_ecdh(&browser_sk, &host_pk).unwrap();
    let master =
        derive_pairing_master_key(&ecdh, ticket_code, "pc_b_browser", &browser_pk, &host_pk);
    let c2s = derive_subkey(&master, b"", "lan-pair-c2s-v1");
    let inner = serde_json::json!({ "ticket": ticket_code, "deviceLabel": "Desktop B" });
    let sealed = seal_b64_token(
        &c2s,
        b"pair-req-v1|pc_b_browser",
        inner.to_string().as_bytes(),
    );

    let (dev, _) = state_a
        .pairing
        .lock()
        .unwrap()
        .redeem_encrypted_pair_request(
            "pc_b_browser",
            &base64url_encode(&browser_pk),
            &sealed,
            unix_now_sec(),
        )
        .unwrap();
    assert_eq!(dev.access, Access::Transfer);

    // 9. Reusing the ephemeral ticket fails, while the original Control QR ticket still works!
    let replay = state_a
        .pairing
        .lock()
        .unwrap()
        .redeem_encrypted_pair_request(
            "pc_b_replay",
            &base64url_encode(&browser_pk),
            &sealed,
            unix_now_sec(),
        );
    assert_eq!(replay.unwrap_err(), PairingError::InvalidOrUsedTicket);

    let qr_dev = state_a
        .pairing
        .lock()
        .unwrap()
        .redeem_ticket(&qr_ticket.code, "phone_1", "Phone", unix_now_sec())
        .unwrap();
    assert_eq!(qr_dev.access, Access::Control);

    server.abort();
}

#[tokio::test]
async fn console_lan_join_routes_enforce_loopback_and_console_token() {
    let state = test_state();
    let router = build_router(state);

    // Non-loopback peer is denied even on /api/host/lan-join/window.
    let mut remote_req = Request::builder()
        .method("POST")
        .uri("/api/host/lan-join/window")
        .header("host", "127.0.0.1:9845")
        .header("origin", "http://127.0.0.1:9845")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"open":true}"#))
        .unwrap();
    remote_req
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 99], 54321))));
    let resp = router.clone().oneshot(remote_req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Loopback peer without X-Console-Token is also denied.
    let mut local_req = Request::builder()
        .method("POST")
        .uri("/api/host/lan-join/decision")
        .header("host", "127.0.0.1:9845")
        .header("origin", "http://127.0.0.1:9845")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"requestId":"jrq_1","decision":"approve"}"#))
        .unwrap();
    local_req
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54321))));
    let resp = router.oneshot(local_req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}
