//! Public handshake behavior shared by the native Host and the browser.

#[path = "support/connection.rs"]
mod connection;
mod support;
use axum::{body::Body, http::Request, Router};
use lan_control_host::{
    capabilities::CapabilityRegistry,
    crypto::{base64url_encode, derive_subkey, seal_b64_token, ClientHandshake, ServerHandshake},
    pairing::{unix_now_ms, PairingStore},
    server::{build_router, AppState},
};
use std::sync::Arc;
use tower::ServiceExt;

#[test]
fn independent_ephemeral_handshakes_agree_only_with_their_own_peer() {
    let pairing = [19; 32];
    let client = || ClientHandshake::start(&pairing, "phone", "boot", 42).unwrap();
    let respond = |hello: &[u8]| {
        let request = ServerHandshake::read(&pairing, "phone", "boot", hello).unwrap();
        assert_eq!(request.timestamp_ms(), 42);
        request.respond().unwrap()
    };
    let first = client();
    let second = client();
    assert_ne!(first.message(), second.message());
    let (reply, server) = respond(first.message());
    let (reply2, server2) = respond(first.message());
    assert_ne!(reply, reply2);
    let remote = first.finish(&reply).unwrap();
    assert_eq!(remote.id(), server.id());
    assert!(remote.http_key() == server.http_key() && remote.ws_key() == server.ws_key());
    assert!(remote.http_key() != remote.ws_key());
    assert!(remote.http_key() != server2.http_key() && remote.ws_key() != server2.ws_key());
    assert!(second.finish(&reply).is_err());
}

fn paired() -> (Arc<AppState>, Router, [u8; 32]) {
    let mut store = PairingStore::new();
    let ticket = store.issue_random_ticket(10, 30);
    let device = store
        .redeem_ticket(&ticket.code, "phone", "Phone", 11)
        .unwrap();
    let sink = support::SharedRecordingSink::default();
    let state = AppState::new(
        store,
        CapabilityRegistry::with_defaults(),
        Box::new(sink.clone()),
    );
    assert!(sink.snapshot().is_empty());
    let app = build_router(state.clone());
    (state, app, device.master_key_bytes().unwrap())
}

async fn verify(app: &Router, epoch: &str, sid: &str, key: &[u8; 32]) -> u16 {
    let path = "/api/session/verify";
    let claim = serde_json::json!({"epoch":epoch,"tsMs":unix_now_ms(),"method":"GET","path":path});
    let header = seal_b64_token(
        key,
        format!("http-auth-v3|phone|{sid}").as_bytes(),
        claim.to_string().as_bytes(),
    );
    app.clone()
        .oneshot(
            Request::get(path)
                .header("X-Lan-Device", "phone")
                .header("X-Lan-Session", sid)
                .header("X-Lan-Auth", header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test]
async fn only_the_negotiated_session_can_authorize_mobile_http() {
    let (state, app, credential) = paired();
    let a = connection::negotiate(&app, "phone", &state.epoch, &credential).await;
    let b = connection::negotiate(&app, "phone", &state.epoch, &credential).await;
    assert_ne!(a.id(), b.id());
    assert_eq!(verify(&app, &state.epoch, a.id(), a.http_key()).await, 200);
    for key in [
        b.http_key(),
        a.ws_key(),
        &credential,
        &derive_subkey(&credential, b"", "lan-http-v1"),
    ] {
        assert_eq!(verify(&app, &state.epoch, a.id(), key).await, 401);
    }
    assert!(state.collect_online_peers().is_empty());
}

#[test]
fn handshake_authenticates_the_device_epoch_and_both_messages() {
    let secret = [11; 32];
    let device = "phone";
    let client = ClientHandshake::start(&secret, device, "boot", 99).unwrap();
    let message = client.message();
    assert!(ServerHandshake::read(&[12; 32], device, "boot", message).is_err());
    assert!(ServerHandshake::read(&secret, "other", "boot", message).is_err());
    assert!(ServerHandshake::read(&secret, device, "other", message).is_err());
    assert!(ServerHandshake::read(&secret, device, "boot", &message[..55]).is_err());
    let mut changed = message.to_vec();
    changed[40] ^= 1;
    assert!(ServerHandshake::read(&secret, device, "boot", &changed).is_err());
    let (mut reply, _) = ServerHandshake::read(&secret, device, "boot", message)
        .unwrap()
        .respond()
        .unwrap();
    reply[47] ^= 1;
    assert!(client.finish(&reply).is_err());
}

async fn open(app: &Router, epoch: &str, hello: &[u8]) -> u16 {
    let body =
        serde_json::json!({"deviceId":"phone","epoch":epoch,"hello":base64url_encode(hello)});
    app.clone()
        .oneshot(
            Request::post("/api/session/open")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test]
async fn rejects_replayed_stale_wrong_context_and_oversized_opens() {
    let (state, app, secret) = paired();
    let epoch = state.epoch.as_str();
    let now = unix_now_ms();
    let message =
        |key: &[u8; 32], boot: &str, ts| ClientHandshake::start(key, "phone", boot, ts).unwrap();
    let original = message(&secret, epoch, now);
    assert_eq!(open(&app, epoch, original.message()).await, 200);
    assert_eq!(open(&app, epoch, original.message()).await, 409);
    assert_eq!(
        open(
            &app,
            epoch,
            message(&secret, epoch, now - 301_000).message()
        )
        .await,
        409
    );
    assert_eq!(
        open(
            &app,
            epoch,
            message(&secret, epoch, now + 301_000).message()
        )
        .await,
        409
    );
    assert_eq!(
        open(&app, "stale", message(&secret, "stale", now).message()).await,
        409
    );
    assert_eq!(
        open(&app, epoch, message(&secret, "stale", now).message()).await,
        401
    );
    assert_eq!(
        open(&app, epoch, message(&[7; 32], epoch, now).message()).await,
        401
    );
    assert_eq!(open(&app, epoch, &[7; 1024]).await, 413);
}

#[tokio::test(start_paused = true)]
async fn unclaimed_sessions_are_bounded_and_expire_without_a_socket() {
    let (state, app, credential) = paired();
    let epoch = &state.epoch;
    let first = connection::negotiate(&app, "phone", epoch, &credential).await;
    for _ in 1..16 {
        connection::negotiate(&app, "phone", epoch, &credential).await;
    }
    let next = ClientHandshake::start(&credential, "phone", epoch, unix_now_ms()).unwrap();
    assert_eq!(open(&app, epoch, next.message()).await, 429);
    assert_eq!(verify(&app, epoch, first.id(), first.http_key()).await, 200);
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    assert_eq!(verify(&app, epoch, first.id(), first.http_key()).await, 401);
    let fresh = connection::negotiate(&app, "phone", epoch, &credential).await;
    assert_eq!(verify(&app, epoch, fresh.id(), fresh.http_key()).await, 200);
}

#[tokio::test]
async fn old_static_tokens_cannot_authorize_either_transport_and_each_ws_claim_is_single_use() {
    let (state, app, credential) = paired();
    let epoch = &state.epoch;
    let keys = connection::negotiate(&app, "phone", epoch, &credential).await;
    let sid = keys.id();
    let old_key = derive_subkey(&credential, b"", "lan-http-v1");
    let path = "/api/session/verify";
    let http = serde_json::json!({"epoch":epoch,"tsMs":unix_now_ms(),"method":"GET","path":path});
    let token = seal_b64_token(&old_key, b"http-auth-v1|phone", http.to_string().as_bytes());
    for header in [None, Some(sid)] {
        let mut req = Request::get(path)
            .header("X-Lan-Device", "phone")
            .header("X-Lan-Auth", &token);
        if let Some(id) = header {
            req = req.header("X-Lan-Session", id);
        }
        let response = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        // A v2 page erases the saved pairing on 401. Require a reload
        // without suggesting that its persistent credential was revoked.
        assert_eq!(response.status(), if header.is_none() { 426 } else { 401 });
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let claim=serde_json::json!({"tsMs":unix_now_ms(),"epoch":epoch,"connSalt":base64url_encode(&[4;16])}).to_string();
    let old_token = seal_b64_token(&old_key, b"ws-auth-v1|phone", claim.as_bytes());
    let valid = || {
        seal_b64_token(
            &derive_subkey(keys.ws_key(), b"", "lan-ws-auth-v3"),
            format!("ws-auth-v3|phone|{sid}").as_bytes(),
            claim.as_bytes(),
        )
    };
    let dial = |data: String| {
        tokio_tungstenite::connect_async(format!("ws://{addr}/ws?device=phone&{data}"))
    };
    let denied = |r| matches!(r,Err(tokio_tungstenite::tungstenite::Error::Http(resp)) if resp.status()==401);
    assert!(denied(dial(format!("auth={old_token}")).await));
    assert!(denied(dial(format!("sid={sid}&auth={old_token}")).await));
    let (mut socket, _) = dial(format!("sid={sid}&auth={}", valid())).await.unwrap();
    assert!(denied(dial(format!("sid={sid}&auth={}", valid())).await));
    assert_eq!(state.collect_online_peers().len(), 1);
    socket.close(None).await.unwrap();
    task.abort();
}

#[test]
fn client_interoperates_with_a_stock_snow_responder() {
    // Exercise the wire protocol against Snow's default resolver, independently
    // of the Host adapter, including the exact PSK, prologue and key labels.
    let credential = [23; 32];
    let psk = derive_subkey(&credential, b"", "lan-noise-psk-v3");
    let mut responder = snow::Builder::new("Noise_NNpsk0_25519_ChaChaPoly_SHA256".parse().unwrap())
        .psk(0, &psk)
        .unwrap()
        .prologue(b"lan-control-v3|boot|phone")
        .unwrap()
        .build_responder()
        .unwrap();
    let remote = ClientHandshake::start(&credential, "phone", "boot", 1234).unwrap();
    let mut hello = [0; 8];
    assert_eq!(
        responder
            .read_message(remote.message(), &mut hello)
            .unwrap(),
        8
    );
    assert_eq!(u64::from_be_bytes(hello), 1234);
    let seed = [89; 32];
    let mut reply = [0; 80];
    assert_eq!(responder.write_message(&seed, &mut reply).unwrap(), 80);
    assert!(responder.is_handshake_finished());
    let transcript = responder.get_handshake_hash();
    let accepted = remote.finish(&reply).unwrap();
    assert_eq!(accepted.id(), base64url_encode(&transcript[..16]));
    assert!(accepted.http_key() == &derive_subkey(&seed, transcript, "lan-http-v3"));
    assert!(accepted.ws_key() == &derive_subkey(&seed, transcript, "lan-ws-v3"));
}

#[tokio::test]
async fn persisting_a_rename_never_saves_live_sessions_and_restart_requires_a_new_handshake() {
    use std::fs;
    let root = std::env::temp_dir().join(format!("lan-pfs-restart-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("state.json");
    let mut store = PairingStore::load_with_persistence(&path).unwrap();
    let ticket = store.issue_random_ticket(10, 30);
    let credential = store
        .redeem_ticket(&ticket.code, "phone", "Phone", 11)
        .unwrap()
        .master_key_bytes()
        .unwrap();
    let before = fs::read(&path).unwrap();
    let host = |store| {
        AppState::new(
            store,
            CapabilityRegistry::with_defaults(),
            Box::new(support::SharedRecordingSink::default()),
        )
    };
    let state = host(store);
    let app = build_router(state.clone());
    let keys = connection::negotiate(&app, "phone", &state.epoch, &credential).await;
    assert!(fs::read(&path).unwrap() == before);
    state
        .pairing
        .lock()
        .unwrap()
        .rename_device("phone", "Renamed")
        .unwrap()
        .unwrap();
    let mut expected: serde_json::Value = serde_json::from_slice(&before).unwrap();
    expected["devices"][0]["device_label"] = "Renamed".into();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(
        saved == expected,
        "persisted data must contain only the original pairing and new name"
    );
    drop(app);
    drop(state);
    let state = host(PairingStore::load_with_persistence(&path).unwrap());
    let app = build_router(state.clone());
    assert_eq!(
        verify(&app, &state.epoch, keys.id(), keys.http_key()).await,
        401
    );
    let new = connection::negotiate(&app, "phone", &state.epoch, &credential).await;
    assert_ne!(keys.id(), new.id());
    assert_eq!(
        verify(&app, &state.epoch, new.id(), new.http_key()).await,
        200
    );
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn a_claimed_session_survives_the_handshake_deadline_but_an_idle_socket_expires() {
    use futures_util::StreamExt;
    use tokio::time::{advance, pause, resume, timeout, Duration};
    let (state, app, credential) = paired();
    let keys = connection::negotiate(&app, "phone", &state.epoch, &credential).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let sid = keys.id();
    let claim = serde_json::json!({"tsMs":unix_now_ms(),"epoch":state.epoch,"connSalt":base64url_encode(&[11;16])});
    let token = seal_b64_token(
        &derive_subkey(keys.ws_key(), b"", "lan-ws-auth-v3"),
        format!("ws-auth-v3|phone|{sid}").as_bytes(),
        claim.to_string().as_bytes(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/ws?device=phone&sid={sid}&auth={token}"
    ))
    .await
    .unwrap();
    assert!(ws.next().await.unwrap().unwrap().is_binary());
    pause();
    advance(Duration::from_secs(31)).await;
    tokio::task::yield_now().await;
    assert_eq!(verify(&app, &state.epoch, sid, keys.http_key()).await, 200);
    assert_eq!(state.collect_online_peers().len(), 1);
    advance(Duration::from_secs(61)).await;
    resume();
    timeout(Duration::from_secs(2), async {
        while !state.collect_online_peers().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(verify(&app, &state.epoch, sid, keys.http_key()).await, 401);
    server.abort();
}
