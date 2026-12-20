#[path = "support/connection.rs"]
mod connection;
#[path = "support/renew.rs"]
mod renew;
mod support;
use support::SharedRecordingSink;

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use lan_control_host::capabilities::{CapabilityRegistry, PointerFrame, PointerOp};
use lan_control_host::crypto::{
    base64url_encode, build_lancry1_header, derive_lancry1_key, derive_pairing_master_key,
    derive_subkey, encrypt_lancry1_chunk, open_b64_token, seal_b64_token, x25519_base, x25519_ecdh,
    Lancry1StreamDecryptor, WsCipherSession, WS_KIND_BINARY, WS_KIND_TEXT,
};
use lan_control_host::pairing::{unix_now_ms, PairingStore};
use lan_control_host::server::{build_router, AppState};

async fn raw_http_request_bytes(
    addr: std::net::SocketAddr,
    head_str: &str,
    body_bytes: &[u8],
) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream
        .write_all(head_str.as_bytes())
        .await
        .expect("write head");
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).await.expect("write body");
    }
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let sep = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let head = String::from_utf8_lossy(&buf[..sep]);
    let status_line = head.lines().next().expect("status line");
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric code");
    (code, buf[sep + 4..].to_vec())
}

async fn raw_http_request(addr: std::net::SocketAddr, raw_req: &str) -> (u16, String) {
    let (code, body) = raw_http_request_bytes(addr, raw_req, &[]).await;
    (code, String::from_utf8_lossy(&body).to_string())
}

#[tokio::test]
async fn pairs_via_e2ee_and_encrypts_ws_control_and_file_streams_with_anti_replay() {
    let mut pairing = PairingStore::new();
    let host_pub = pairing.host_public_key();
    let host_fp = pairing.host_fingerprint();
    pairing.issue_ticket("tkt_e2ee_live", 1_000, 9_999_999_999);

    let recorder = SharedRecordingSink::default();
    let state = AppState::new(
        pairing,
        CapabilityRegistry::with_defaults(),
        Box::new(recorder.clone()),
    );
    let app = build_router(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("serve");
    });

    // 1. Serves embedded zero-install PWA index, compiled crypto/transfer JS assets, and /host console
    let (host_status, host_html) = raw_http_request(
        addr,
        "GET /host HTTP/1.1\r\nHost: localhost:9845\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(host_status, 200);
    assert!(host_html.contains("设备与主机之间加密"));
    assert!(!host_html.contains("台手机"));
    assert!(host_html.contains("可信局域网"));
    let (status, remote) = raw_http_request(
        addr,
        "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 200);
    assert!(remote.contains("电脑会解密转发") && remote.contains("HTTP 页面"));
    let (status, store_js) = raw_http_request(
        addr,
        "GET /assets/protocol/session_store.js HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 200);
    assert!(store_js.contains("verifyStoredSession"));

    let (crypto_js_status, crypto_js) = raw_http_request(
        addr,
        "GET /assets/protocol/crypto.js HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(crypto_js_status, 200);
    assert!(crypto_js.contains("chacha20Poly1305Seal"));

    let (transfer_js_status, _) = raw_http_request(
        addr,
        "GET /assets/capabilities/transfer_ui.js HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(transfer_js_status, 200);

    // 2. Unauthenticated or legacy plaintext WebSocket connection is rejected
    let unauth_ws = tokio_tungstenite::connect_async(format!("ws://{addr}/ws?token=forged")).await;
    assert!(unauth_ws.is_err(), "legacy/forged token must be rejected");

    // 3. Perform Mutual QR-Bound X25519 + ChaCha20-Poly1305 Pairing
    let device_id = "iphone-16";
    let client_sk = [0x37u8; 32];
    let client_pk = x25519_base(&client_sk);
    let ecdh = x25519_ecdh(&client_sk, &host_pub).unwrap();
    let master_key =
        derive_pairing_master_key(&ecdh, "tkt_e2ee_live", device_id, &client_pk, &host_pub);
    let pair_c2s = derive_subkey(&master_key, b"", "lan-pair-c2s-v1");
    let pair_s2c = derive_subkey(&master_key, b"", "lan-pair-s2c-v1");

    let sealed_pair_req = seal_b64_token(
        &pair_c2s,
        b"pair-req-v1|iphone-16",
        br#"{"ticket":"tkt_e2ee_live","deviceLabel":"iPhone Safari"}"#,
    );
    let pair_json = serde_json::json!({
        "deviceId": device_id,
        "clientPubKey": base64url_encode(&client_pk),
        "sealed": sealed_pair_req,
    })
    .to_string();
    let pair_req = format!(
        "POST /api/pair HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        pair_json.len(),
        pair_json
    );
    let (pair_status, pair_body) = raw_http_request(addr, &pair_req).await;
    assert_eq!(pair_status, 200);
    let parsed: serde_json::Value = serde_json::from_str(&pair_body).expect("pair json");
    let sealed_resp = parsed["sealed"].as_str().expect("sealed pair response");
    let (_, resp_plain) =
        open_b64_token(&pair_s2c, b"pair-resp-v1|iphone-16", sealed_resp).expect("mutual auth");
    let resp_val: serde_json::Value = serde_json::from_slice(&resp_plain).unwrap();
    assert_eq!(resp_val["hostFingerprint"], host_fp);

    // Replay of the same pairing packet must fail with 401
    let (replay_status, _) = raw_http_request(addr, &pair_req).await;
    assert_eq!(replay_status, 401);

    // 4. Open E2EE WebSocket Control Session & verify handshake replay is blocked
    let keys = connection::negotiate(
        &build_router(state.clone()),
        device_id,
        &state.epoch,
        &master_key,
    )
    .await;
    let sid = keys.id();
    let http_key = *keys.http_key();
    let ws_auth_key = derive_subkey(keys.ws_key(), b"", "lan-ws-auth-v3");
    let conn_salt = [0x55u8; 16];
    let ws_claim = serde_json::json!({
        "tsMs": unix_now_ms(), "epoch": state.epoch,
        "connSalt": base64url_encode(&conn_salt),
    })
    .to_string();
    let ws_auth = seal_b64_token(
        &ws_auth_key,
        format!("ws-auth-v3|{device_id}|{sid}").as_bytes(),
        ws_claim.as_bytes(),
    );
    let ws_url = format!("ws://{addr}/ws?device={device_id}&sid={sid}&auth={ws_auth}");

    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("encrypted ws connect");

    // Replaying the exact captured WebSocket handshake URL must be rejected by ReplayGuard!
    let replayed_ws = tokio_tungstenite::connect_async(&ws_url).await;
    assert!(
        replayed_ws.is_err(),
        "replayed WebSocket auth token must be rejected"
    );

    let mut client_cipher = WsCipherSession::new_client(keys.ws_key(), &conn_salt);

    // Encrypted fast binary path: 9-byte PointerFrame wrapped in ChaCha20-Poly1305
    let ptr_frame = PointerFrame {
        op: PointerOp::Move,
        dx: 24,
        dy: -11,
        dt_ms: 8,
    }
    .encode();
    let enc_ptr = client_cipher.seal_frame(WS_KIND_BINARY, &ptr_frame);
    ws.send(WsMessage::Binary(enc_ptr.into()))
        .await
        .expect("send encrypted pointer frame");

    // Encrypted structured JSON Command path: Chinese IME commit
    let cmd = serde_json::json!({
        "id": "c1",
        "cap": "keyboard",
        "action": "ime_commit",
        "args": { "text": "测试中文输入和标点。" }
    })
    .to_string();
    let enc_cmd = client_cipher.seal_frame(WS_KIND_TEXT, cmd.as_bytes());
    ws.send(WsMessage::Binary(enc_cmd.into()))
        .await
        .expect("send encrypted command");

    // Receive encrypted PeersUpdated + encrypted CommandAck for c1
    let mut got_ack = false;
    for _ in 0..3 {
        let msg = ws.next().await.expect("ws frame").expect("ws ok");
        if let WsMessage::Binary(wire) = msg {
            let (kind, plain) = client_cipher.open_frame(&wire).expect("decrypt server ws");
            if kind == WS_KIND_TEXT {
                let v: serde_json::Value = serde_json::from_slice(&plain).expect("json");
                if v["id"] == "c1" {
                    assert_eq!(v["ok"], true);
                    got_ack = true;
                    break;
                }
            }
        }
    }
    assert!(got_ack, "expected encrypted ack for c1");
    assert_eq!(
        recorder.snapshot(),
        vec!["move:24,-11", "ime:测试中文输入和标点。"]
    );

    // 5. Encrypted LANCRY1 File Upload & Download round-trip (zero plaintext on wire)
    let secret_file_bytes = b"Top-secret contract PDF payload over public coffee-shop Wi-Fi";
    let up_auth = seal_b64_token(
        &http_key,
        format!("http-auth-v3|{device_id}|{sid}").as_bytes(),
        serde_json::json!({
            "tsMs": unix_now_ms(), "epoch": state.epoch,
            "method": "POST",
            "path": "/api/files/upload"
        })
        .to_string()
        .as_bytes(),
    );
    let up_exchange = derive_subkey(&http_key, up_auth.as_bytes(), "lan-http-exchange-v2");
    let sealed_meta = seal_b64_token(
        &up_exchange,
        b"file-upload-meta-v2|iphone-16",
        br#"{"name":"secret_contract.pdf","target":"host"}"#,
    );
    let up_key = derive_subkey(&up_exchange, sealed_meta.as_bytes(), "lan-file-upload-v2");
    let upload_salt = [0x77u8; 16];
    let upload_skey = derive_lancry1_key(&up_key, &upload_salt, device_id);
    let mut upload_wire = Vec::new();
    upload_wire.extend_from_slice(&build_lancry1_header(&upload_salt));
    upload_wire.extend_from_slice(&encrypt_lancry1_chunk(
        &upload_skey,
        0,
        true,
        secret_file_bytes,
    ));

    let up_head = format!(
        "POST /api/files/upload?meta={sealed_meta} HTTP/1.1\r\nHost: localhost\r\nX-Lan-Device: {device_id}\r\nX-Lan-Session: {sid}\r\nX-Lan-Auth: {up_auth}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        upload_wire.len()
    );
    let (up_code, _) = raw_http_request_bytes(addr, &up_head, &upload_wire).await;
    assert_eq!(up_code, 200);

    // Download via sealed POST /api/files/download and decrypt LANCRY1 response stream
    let dl_auth = seal_b64_token(
        &http_key,
        format!("http-auth-v3|{device_id}|{sid}").as_bytes(),
        serde_json::json!({
            "tsMs": unix_now_ms(), "epoch": state.epoch,
            "method": "POST",
            "path": "/api/files/download"
        })
        .to_string()
        .as_bytes(),
    );
    let dl_exchange = derive_subkey(&http_key, dl_auth.as_bytes(), "lan-http-exchange-v2");
    let dl_req_sealed = seal_b64_token(
        &dl_exchange,
        b"http-req-v2|iphone-16|/api/files/download",
        br#"{"name":"secret_contract.pdf"}"#,
    );
    let dl_body_json = serde_json::json!({ "sealed": dl_req_sealed }).to_string();
    let dl_head = format!(
        "POST /api/files/download HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nX-Lan-Device: {device_id}\r\nX-Lan-Session: {sid}\r\nX-Lan-Auth: {dl_auth}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        dl_body_json.len()
    );
    let (dl_code, dl_wire_raw) =
        raw_http_request_bytes(addr, &dl_head, dl_body_json.as_bytes()).await;
    assert_eq!(dl_code, 200);
    // Note: Hyper chunked transfer encoding on streaming response — decode HTTP chunks if chunked
    let dl_lancry = decode_http_chunked_if_needed(&dl_wire_raw);
    let dl_key = derive_subkey(&dl_exchange, b"secret_contract.pdf", "lan-file-download-v2");
    let mut dec = Lancry1StreamDecryptor::new(dl_key, device_id);
    let mut downloaded_plain = Vec::new();
    for chunk in dec.push_bytes(&dl_lancry).expect("decrypt download") {
        downloaded_plain.extend_from_slice(&chunk);
    }
    dec.finish().expect("download stream complete");
    assert_eq!(downloaded_plain, secret_file_bytes);

    // 6. Sending an unencrypted plaintext WS frame or revoked command terminates session immediately
    {
        let mut store = state.pairing.lock().unwrap();
        assert!(store.revoke_device(device_id).unwrap());
    }
    let post_revoke = client_cipher.seal_frame(
        WS_KIND_TEXT,
        br#"{"id":"c2","cap":"deck","action":"lock_screen"}"#,
    );
    let _ = ws.send(WsMessage::Binary(post_revoke.into())).await;
    let close_or_end = ws.next().await;
    if let Some(Ok(msg)) = close_or_end {
        assert!(matches!(msg, WsMessage::Close(_)));
    }
    assert_eq!(recorder.snapshot().len(), 2);
}

fn decode_http_chunked_if_needed(raw: &[u8]) -> Vec<u8> {
    if raw.starts_with(b"LANCRY1\0") {
        return raw.to_vec();
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let Some(rel_crlf) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = String::from_utf8_lossy(&raw[pos..pos + rel_crlf]);
        let Ok(chunk_len) = usize::from_str_radix(size_str.trim(), 16) else {
            break;
        };
        pos += rel_crlf + 2;
        if chunk_len == 0 {
            break;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len + 2;
    }
    out
}

#[tokio::test]
async fn revoke_and_repair_close_idle_sessions_and_release_screen_without_heartbeat() {
    use tokio::time::{timeout, Duration};
    let mut pairing = PairingStore::new();
    let id = "phone";
    let issue = |db: &mut PairingStore| {
        let ticket = db.issue_random_ticket(10, 300);
        db.redeem_ticket(&ticket.code, id, "Phone", 11).unwrap()
    };
    let mut dev = issue(&mut pairing);
    let state = AppState::new(
        pairing,
        CapabilityRegistry::with_defaults(),
        Box::new(SharedRecordingSink::default()),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    for replace in [true, false] {
        let master = dev.master_key_bytes().unwrap();
        let keys =
            connection::negotiate(&build_router(state.clone()), id, &state.epoch, &master).await;
        let sid = keys.id();
        let key = derive_subkey(keys.ws_key(), b"", "lan-ws-auth-v3");
        let salt = [42u8; 16];
        let claim = serde_json::json!({"tsMs": unix_now_ms(), "epoch": state.epoch, "connSalt": base64url_encode(&salt)});
        let auth = seal_b64_token(
            &key,
            format!("ws-auth-v3|{id}|{sid}").as_bytes(),
            claim.to_string().as_bytes(),
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(format!(
            "ws://{addr}/ws?device={id}&sid={sid}&auth={auth}"
        ))
        .await
        .unwrap();
        let mut cipher = WsCipherSession::new_client(keys.ws_key(), &salt);
        let cmd = br#"{"id":"sub","cap":"screen","action":"subscribe","args":{}}"#;
        ws.send(WsMessage::Binary(
            cipher.seal_frame(WS_KIND_TEXT, cmd).into(),
        ))
        .await
        .unwrap();
        timeout(Duration::from_secs(2), async {
            while let Some(Ok(WsMessage::Binary(wire))) = ws.next().await {
                let (_, plain) = cipher.open_frame(&wire).unwrap();
                let json: serde_json::Value = serde_json::from_slice(&plain).unwrap();
                if json["id"] == "sub" {
                    return;
                }
            }
            panic!("missing subscribe ack");
        })
        .await
        .unwrap();
        assert_eq!(state.screen.subscriber_count(), 1);
        assert_eq!(state.collect_online_peers().len(), 1);
        {
            let mut db = state.pairing.lock().unwrap();
            if replace {
                dev = renew::renew_pairing(&mut db, id);
            } else {
                assert!(db.revoke_device(id).unwrap());
            }
        }
        assert!(state.collect_online_peers().is_empty());
        state.screen.inject_test_frame(&[1, 2, 3], 640, 480);
        state.peers.notify_peers_updated(vec![]);
        let next = timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("no heartbeat needed");
        assert!(matches!(next, Some(Ok(WsMessage::Close(_))) | None));
        assert_eq!(state.screen.subscriber_count(), 0);
    }
    server.abort();
}

#[tokio::test]
async fn screen_ack_flow_control_caps_in_flight_frames_and_skips_stale_frames() {
    use tokio::time::{timeout, Duration};

    let mut pairing = PairingStore::new();
    let sink = SharedRecordingSink::default();
    let id = "phone-flow";
    let ticket = pairing.issue_random_ticket(10, 300);
    let dev = pairing
        .redeem_ticket(&ticket.code, id, "Phone", 11)
        .unwrap();
    let state = AppState::new(
        pairing,
        CapabilityRegistry::with_defaults(),
        Box::new(sink.clone()),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let master = dev.master_key_bytes().unwrap();
    let keys = connection::negotiate(&build_router(state.clone()), id, &state.epoch, &master).await;
    let sid = keys.id();
    let key = derive_subkey(keys.ws_key(), b"", "lan-ws-auth-v3");
    let salt = [77u8; 16];
    let claim = serde_json::json!({
        "tsMs": unix_now_ms(),
        "epoch": state.epoch,
        "connSalt": base64url_encode(&salt),
    });
    let auth = seal_b64_token(
        &key,
        format!("ws-auth-v3|{id}|{sid}").as_bytes(),
        claim.to_string().as_bytes(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/ws?device={id}&sid={sid}&auth={auth}"
    ))
    .await
    .unwrap();
    let mut cipher = WsCipherSession::new_client(keys.ws_key(), &salt);

    let absolute = [3, 0, 0, 127, 255, 0, 0, 0, 0];
    ws.send(WsMessage::Binary(
        cipher.seal_frame(WS_KIND_BINARY, &absolute).into(),
    ))
    .await
    .unwrap();
    let sub_cmd = br#"{"id":"sub","cap":"screen","action":"subscribe","args":{"preset":"native","display":"0","flow":"ack"}}"#;
    ws.send(WsMessage::Binary(
        cipher.seal_frame(WS_KIND_TEXT, sub_cmd).into(),
    ))
    .await
    .unwrap();

    // Wait for subscribe ack
    timeout(Duration::from_secs(2), async {
        while let Some(Ok(WsMessage::Binary(wire))) = ws.next().await {
            let (kind, plain) = cipher.open_frame(&wire).unwrap();
            if kind == WS_KIND_TEXT {
                let json: serde_json::Value = serde_json::from_slice(&plain).unwrap();
                if json["id"] == "sub" {
                    return;
                }
            }
        }
        panic!("missing subscribe ack");
    })
    .await
    .unwrap();

    async fn next_screen_seq(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        cipher: &mut WsCipherSession,
    ) -> u32 {
        while let Some(Ok(WsMessage::Binary(wire))) = ws.next().await {
            let (kind, plain) = cipher.open_frame(&wire).unwrap();
            if kind == WS_KIND_BINARY && plain.len() >= 12 && plain[0] == 0x10 {
                return u32::from_be_bytes([plain[8], plain[9], plain[10], plain[11]]);
            }
        }
        panic!("socket closed before screen frame");
    }

    assert!(
        sink.snapshot().is_empty(),
        "motion before subscribing is ignored"
    );
    // First 2 frames should be delivered immediately (in-flight window = 2).
    state
        .screen
        .inject_test_frame(&[0xff, 0xd8, 1, 0xff, 0xd9], 3840, 2160);
    assert_eq!(
        timeout(
            Duration::from_secs(1),
            next_screen_seq(&mut ws, &mut cipher)
        )
        .await
        .unwrap(),
        1
    );
    state
        .screen
        .inject_test_frame(&[0xff, 0xd8, 2, 0xff, 0xd9], 3840, 2160);
    assert_eq!(
        timeout(
            Duration::from_secs(1),
            next_screen_seq(&mut ws, &mut cipher)
        )
        .await
        .unwrap(),
        2
    );

    // Inject frames 3, 4, 5 while window is full (neither 1 nor 2 acked yet).
    state
        .screen
        .inject_test_frame(&[0xff, 0xd8, 3, 0xff, 0xd9], 3840, 2160);
    state
        .screen
        .inject_test_frame(&[0xff, 0xd8, 4, 0xff, 0xd9], 3840, 2160);
    state
        .screen
        .inject_test_frame(&[0xff, 0xd8, 5, 0xff, 0xd9], 3840, 2160);

    // Nothing should be sent while window is full.
    assert!(
        timeout(
            Duration::from_millis(120),
            next_screen_seq(&mut ws, &mut cipher)
        )
        .await
        .is_err(),
        "host must pause sending while 2 frames remain unacked"
    );

    // Ack seq 2 (coalescing 1 & 2) -> host should immediately skip stale 3 & 4 and send latest frame 5!
    let ack = br#"{"type":"screen_ack","seq":2}"#;
    ws.send(WsMessage::Binary(
        cipher.seal_frame(WS_KIND_TEXT, ack).into(),
    ))
    .await
    .unwrap();
    assert_eq!(
        timeout(
            Duration::from_secs(1),
            next_screen_seq(&mut ws, &mut cipher)
        )
        .await
        .unwrap(),
        5
    );

    ws.send(WsMessage::Binary(
        cipher.seal_frame(WS_KIND_BINARY, &absolute).into(),
    ))
    .await
    .unwrap();
    let adaptive = br#"{"id":"adaptive","cap":"screen","action":"subscribe","args":{"flow":"ack","queue":"latest","cursor":"local","still":"png","motion":"1080"}}"#;
    ws.send(WsMessage::Binary(
        cipher.seal_frame(WS_KIND_TEXT, adaptive).into(),
    ))
    .await
    .unwrap();
    timeout(Duration::from_secs(2), async {
        while let Some(Ok(WsMessage::Binary(wire))) = ws.next().await {
            let (kind, plain) = cipher.open_frame(&wire).unwrap();
            if kind == WS_KIND_TEXT
                && serde_json::from_slice::<serde_json::Value>(&plain).unwrap()["id"] == "adaptive"
            {
                return;
            }
        }
        panic!("missing adaptive subscribe ack");
    })
    .await
    .unwrap();
    assert_eq!(sink.snapshot(), ["absolute:0.000,1.000"]);
    assert_eq!(state.screen.subscriber_count(), 1);
    state.screen.inject_test_frame(&[6], 1920, 1080);
    assert_eq!(
        timeout(
            Duration::from_secs(1),
            next_screen_seq(&mut ws, &mut cipher)
        )
        .await
        .unwrap(),
        6
    );
    state.screen.inject_test_frame(&[7], 1920, 1080);
    state.screen.inject_test_frame(&[8], 2880, 1620);
    assert!(timeout(
        Duration::from_millis(120),
        next_screen_seq(&mut ws, &mut cipher)
    )
    .await
    .is_err());
    ws.send(WsMessage::Binary(
        cipher
            .seal_frame(WS_KIND_TEXT, br#"{"type":"screen_ack","seq":6}"#)
            .into(),
    ))
    .await
    .unwrap();
    assert_eq!(
        timeout(
            Duration::from_secs(1),
            next_screen_seq(&mut ws, &mut cipher)
        )
        .await
        .unwrap(),
        8
    );

    server.abort();
}
