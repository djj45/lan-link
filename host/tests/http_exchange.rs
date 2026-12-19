#[path = "support/connection.rs"]
mod connection;
#[path = "support/renew.rs"]
mod renew;
mod support;

use axum::{body::Body, http::Request, Router};
use lan_control_host::{
    capabilities::CapabilityRegistry,
    crypto::{
        base64url_encode, build_lancry1_header, derive_lancry1_key, derive_subkey,
        encrypt_lancry1_chunk, seal_b64_token,
    },
    pairing::{unix_now_ms, PairingStore},
    server::{build_router, AppState},
};
use std::sync::Arc;
use support::SharedRecordingSink;
use tower::ServiceExt;

struct Fixture {
    state: Arc<AppState>,
    app: Router,
    keys: lan_control_host::crypto::TrafficKeys,
}

impl Fixture {
    async fn new() -> Self {
        let mut db = PairingStore::new();
        db.issue_ticket("test", 1, 20);
        let dev = db.redeem_ticket("test", "phone", "Phone", 2).unwrap();
        let sink = SharedRecordingSink::default();
        let state = AppState::new(
            db,
            CapabilityRegistry::with_defaults(),
            Box::new(sink.clone()),
        );
        assert!(sink.snapshot().is_empty());
        let app = build_router(state.clone());
        let keys = connection::negotiate(
            &app,
            "phone",
            &state.epoch,
            &dev.master_key_bytes().unwrap(),
        )
        .await;
        Self { app, state, keys }
    }

    fn exchange(&self, path: &str) -> (String, [u8; 32]) {
        let claim = serde_json::json!({"epoch":self.state.epoch,"tsMs":unix_now_ms(),"path":path,"method":"POST"});
        let header = seal_b64_token(
            self.keys.http_key(),
            format!("http-auth-v3|phone|{}", self.keys.id()).as_bytes(),
            claim.to_string().as_bytes(),
        );
        let key = derive_subkey(
            self.keys.http_key(),
            header.as_bytes(),
            "lan-http-exchange-v2",
        );
        (header, key)
    }

    async fn post(&self, path: &str, header: &str, body: impl Into<Body>) -> u16 {
        let request = Request::post(path)
            .header("x-lan-device", "phone")
            .header("x-lan-session", self.keys.id())
            .header("x-lan-auth", header)
            .header("content-type", "application/json")
            .body(body.into())
            .unwrap();
        self.app
            .clone()
            .oneshot(request)
            .await
            .unwrap()
            .status()
            .as_u16()
    }
}

#[tokio::test]
async fn rename_requires_the_body_of_this_exact_request_and_commits_once() {
    let f = Fixture::new().await;
    let path = "/api/device/rename";
    let (header, key) = f.exchange(path);
    let (second, _) = f.exchange(path);
    let sealed = seal_b64_token(
        &key,
        b"http-req-v2|phone|/api/device/rename",
        br#"{"label":"Renamed"}"#,
    );
    let body = serde_json::json!({"sealed":sealed}).to_string();
    assert_eq!(f.post(path, &second, body.clone()).await, 400);
    assert_eq!(
        f.state
            .pairing
            .lock()
            .unwrap()
            .device_label("phone")
            .unwrap(),
        "Phone"
    );
    assert_eq!(f.post(path, &header, body.clone()).await, 200);
    assert_eq!(f.post(path, &header, body).await, 409);
    assert_eq!(
        f.state
            .pairing
            .lock()
            .unwrap()
            .device_label("phone")
            .unwrap(),
        "Renamed"
    );
}

#[tokio::test]
async fn file_stream_requires_its_own_metadata_and_exchange_and_publishes_nothing_on_error() {
    let f = Fixture::new().await;
    let path = "/api/files/upload";
    let (header, key) = f.exchange(path);
    let (second, _) = f.exchange(path);
    let meta = seal_b64_token(
        &key,
        b"file-upload-meta-v2|phone",
        br#"{"name":"one.bin","target":"host"}"#,
    );
    let other = seal_b64_token(
        &key,
        b"file-upload-meta-v2|phone",
        br#"{"name":"two.bin","target":"all"}"#,
    );
    let salt = [4; 16];
    let file_key = derive_subkey(&key, meta.as_bytes(), "lan-file-upload-v2");
    let key = derive_lancry1_key(&file_key, &salt, "phone");
    let mut data = build_lancry1_header(&salt).to_vec();
    data.extend_from_slice(&encrypt_lancry1_chunk(&key, 0, true, b"fixture"));
    assert_eq!(
        f.post(&format!("{path}?meta={meta}"), &second, data.clone())
            .await,
        400
    );
    assert_eq!(
        f.post(&format!("{path}?meta={other}"), &header, data).await,
        400
    );
    assert!(f.state.files.list_files().await.unwrap().is_empty());
}

#[tokio::test]
async fn handshakes_are_bound_to_the_current_host_process() {
    let f = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = f.app;
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let claim = serde_json::json!({"epoch":"previous","tsMs":unix_now_ms(),"connSalt":base64url_encode(&[11;16])});
    let header = seal_b64_token(
        &derive_subkey(f.keys.ws_key(), b"", "lan-ws-auth-v3"),
        format!("ws-auth-v3|phone|{}", f.keys.id()).as_bytes(),
        claim.to_string().as_bytes(),
    );
    let result = tokio_tungstenite::connect_async(format!(
        "ws://{addr}/ws?device=phone&sid={}&auth={header}",
        f.keys.id()
    ))
    .await;
    assert!(
        matches!(result,Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status()==409)
    );
    task.abort();
}

#[tokio::test]
async fn revoke_cancels_an_idle_upload_without_publishing_or_marking_the_phone_online() {
    use tokio::time::{timeout, Duration};
    let f = Fixture::new().await;
    let (auth, key) = f.exchange("/api/files/upload");
    let meta = seal_b64_token(
        &key,
        b"file-upload-meta-v2|phone",
        br#"{"name":"pending.bin","target":"host"}"#,
    );
    let path = format!("/api/files/upload?meta={meta}");
    let (tx, rx) = tokio::sync::oneshot::channel();
    let idle = futures_util::stream::once(async {
        tx.send(()).unwrap();
        std::future::pending::<Result<axum::body::Bytes, std::io::Error>>().await
    });
    let upload = f.post(&path, &auth, Body::from_stream(idle));
    tokio::pin!(upload);
    tokio::select! {
        code=&mut upload=>panic!("early return: {code}"),
        ready=rx=>ready.unwrap(),
    }
    assert!(f.state.collect_online_peers().is_empty());
    f.state
        .pairing
        .lock()
        .unwrap()
        .revoke_device("phone")
        .unwrap();
    assert_eq!(timeout(Duration::from_secs(1), upload).await.unwrap(), 401);
    assert!(!f.state.files.root_dir().join("pending.bin").exists());
}

#[tokio::test]
async fn replacing_a_pairing_stops_an_existing_download_before_the_next_chunk() {
    use futures_util::StreamExt;
    use lan_control_host::peer_hub::FileShareOrigin;
    let f = Fixture::new().await;
    let bytes = futures_util::stream::iter([Ok::<_, &str>(vec![1; 1024])]);
    let entry = f
        .state
        .files
        .save_stream("sample.bin", bytes)
        .await
        .unwrap();
    f.state
        .peers
        .record_and_announce_file(
            entry.clone(),
            FileShareOrigin {
                from_device_id: "host".into(),
                from_label: "Computer".into(),
                target_device_id: None,
                target_label: None,
            },
        )
        .unwrap();
    let (auth, key) = f.exchange("/api/files/download");
    let payload = serde_json::json!({"name":entry.name});
    let sealed = seal_b64_token(
        &key,
        b"http-req-v2|phone|/api/files/download",
        payload.to_string().as_bytes(),
    );
    let req = Request::post("/api/files/download")
        .header("x-lan-device", "phone")
        .header("x-lan-session", f.keys.id())
        .header("x-lan-auth", auth)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({"sealed":sealed}).to_string()))
        .unwrap();
    let response = f.app.oneshot(req).await.unwrap();
    assert_eq!(response.status(), 200);
    let mut chunks = response.into_body().into_data_stream();
    assert_eq!(chunks.next().await.unwrap().unwrap().len(), 24);
    {
        let mut db = f.state.pairing.lock().unwrap();
        renew::renew_pairing(&mut db, "phone");
    }
    assert!(chunks.next().await.is_none());
}

#[tokio::test]
async fn incomplete_or_unknown_recipients_cannot_broadcast_or_grant_future_access() {
    let f = Fixture::new().await;
    for target in [None, Some(""), Some("unknown")] {
        let path = "/api/files/upload";
        let (header, key) = f.exchange(path);
        let mut metadata = serde_json::json!({"name":"test.txt"});
        if let Some(target) = target {
            metadata["target"] = serde_json::json!(target);
        }
        let meta = seal_b64_token(
            &key,
            b"file-upload-meta-v2|phone",
            metadata.to_string().as_bytes(),
        );
        let salt = [3; 16];
        let file_key = derive_subkey(&key, meta.as_bytes(), "lan-file-upload-v2");
        let stream_key = derive_lancry1_key(&file_key, &salt, "phone");
        let mut data = build_lancry1_header(&salt).to_vec();
        data.extend_from_slice(&encrypt_lancry1_chunk(&stream_key, 0, true, b"fixture"));
        assert_eq!(
            f.post(&format!("{path}?meta={meta}"), &header, data).await,
            400
        );
    }
    assert!(f.state.files.list_files().await.unwrap().is_empty());
    let path = "/api/peers/text";
    for target in ["", "host", "unknown"] {
        let (header, key) = f.exchange(path);
        let payload = serde_json::json!({"text":"Test","target":target});
        let sealed = seal_b64_token(
            &key,
            b"http-req-v2|phone|/api/peers/text",
            payload.to_string().as_bytes(),
        );
        let body = serde_json::json!({"sealed":sealed}).to_string();
        assert_eq!(f.post(path, &header, body).await, 400);
    }
}
