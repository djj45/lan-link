use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{Request, StatusCode},
    Router,
};
use lan_control_host::{
    capabilities::CapabilityRegistry,
    os_input::OsInputSink,
    pairing::PairingStore,
    server::{build_router, AppState},
};
use std::net::SocketAddr;
use tower::ServiceExt;

fn app() -> Router {
    build_router(AppState::new(
        PairingStore::new(),
        CapabilityRegistry::with_defaults(),
        Box::new(OsInputSink::new()),
    ))
}

#[tokio::test]
async fn targeted_console_upload_rejects_unknown_or_ambiguous_devices_without_sharing() {
    use lan_control_host::pairing::Access;
    let mut store = PairingStore::new();
    store.set_ticket_access(Access::Transfer);
    for id in ["desk", "phone"] {
        let ticket = store.issue_random_ticket(10, 100);
        store.redeem_ticket(&ticket.code, id, "Device", 11).unwrap();
    }
    let state = AppState::new(
        store,
        CapabilityRegistry::with_defaults(),
        Box::new(OsInputSink::new()),
    );
    let router = build_router(state.clone());
    let host = "127.0.0.1:9845";
    let key = token(&router, host).await;
    let send = |target: &str| {
        let url = format!("/api/host/files/upload?name=doc.txt&target={target}");
        router.clone().oneshot(
            request(&url, host)
                .method("POST")
                .header("origin", "http://127.0.0.1:9845")
                .header("x-console-token", &key)
                .body(Body::from("personal"))
                .unwrap(),
        )
    };
    for invalid in ["", "unknown", "host", "desk&target=all", "desk&unrelated=1"] {
        assert_eq!(
            send(invalid).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert!(state.files.list_files().await.unwrap().is_empty());
    assert_eq!(send("desk").await.unwrap().status(), StatusCode::OK);
    assert!(state.peers.can_device_access_file("doc.txt", "desk"));
    assert!(!state.peers.can_device_access_file("doc.txt", "phone"));
    state.pairing.lock().unwrap().revoke_device("desk").unwrap();
    assert_eq!(
        send("desk").await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(state.files.list_files().await.unwrap().len(), 1);
    std::fs::remove_dir_all(state.files.root_dir()).unwrap();
}
fn request(path: &str, host: &str) -> axum::http::request::Builder {
    Request::builder()
        .uri(path)
        .header("host", host)
        .extension(ConnectInfo(
            "127.0.0.1:43123".parse::<SocketAddr>().unwrap(),
        ))
}
async fn token(router: &Router, host: &str) -> String {
    let r = router
        .clone()
        .oneshot(request("/host", host).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["x-frame-options"], "DENY");
    assert!(r.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("frame-ancestors 'none'"));
    assert_eq!(r.headers()["cache-control"], "no-store");
    let html = String::from_utf8(to_bytes(r.into_body(), 100_000).await.unwrap().to_vec()).unwrap();
    let key = html
        .split_once("name=\"console-token\" content=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    assert!(key.len() >= 32);
    key.to_string()
}

#[tokio::test]
async fn image_preview_is_local_only_and_refuses_non_images_and_paths() {
    let state = AppState::new(
        PairingStore::new(),
        CapabilityRegistry::with_defaults(),
        Box::new(OsInputSink::new()),
    );
    let router = build_router(state.clone());
    let host = "127.0.0.1:9845";
    let key = token(&router, host).await;
    let root = state.files.root_dir();
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(root.join("test.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(root.join("fake.png"), b"<svg></svg>").unwrap();
    for (peer, name, expected) in [
        ("127.0.0.1:4321", "test.png", StatusCode::OK),
        ("192.168.1.8:4321", "test.png", StatusCode::FORBIDDEN),
        ("127.0.0.1:4321", "fake.png", StatusCode::NOT_FOUND),
        ("127.0.0.1:4321", "../test.png", StatusCode::NOT_FOUND),
        ("127.0.0.1:4321", "test.svg", StatusCode::NOT_FOUND),
    ] {
        let req = request("/api/host/files/image", host)
            .method("POST")
            .header("origin", "http://127.0.0.1:9845")
            .header("content-type", "application/json")
            .header("x-console-token", &key)
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
            .body(Body::from(serde_json::json!({"name": name}).to_string()))
            .unwrap();
        let response = router.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            assert_eq!(response.headers()["content-type"], "image/png");
            assert_eq!(response.headers()["cache-control"], "no-store");
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn console_requires_local_peer_expected_authority_and_same_origin() {
    let app = app();
    let local = "127.0.0.1:9845";
    let key = token(&app, local).await;
    assert_eq!(key, token(&app, "localhost:9845").await);
    assert_eq!(key, token(&app, "[::1]:9845").await);
    for req in [
        request("/host", "other.invalid:9845"),
        request("/host", "localhost:1234"),
        request("/host", local).header("host", "other.invalid:9845"),
        request("/api/host/status", local)
            .header("origin", "http://127.0.0.1:9845")
            .header("origin", "http://other.invalid")
            .header("x-console-token", &key),
        request("/api/host/status", local)
            .header("x-console-token", &key)
            .header("x-console-token", "duplicate"),
        request("/host", local).extension(ConnectInfo(
            "192.168.1.33:123".parse::<SocketAddr>().unwrap(),
        )),
        request("/api/host/status", local),
        request("/api/host/ca", local),
        request("/api/host/status", local)
            .header("x-console-token", &key)
            .header("sec-fetch-site", "cross-site"),
        request("/api/host/status", local)
            .header("x-console-token", &key)
            .header("origin", "null"),
        request("/api/host/ticket", local)
            .method("POST")
            .header("x-console-token", &key),
        request("/api/host/ticket", local)
            .method("POST")
            .header("x-console-token", &key)
            .header("origin", "http://localhost:9845"),
    ] {
        let response = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    for route in [
        "ticket",
        "mode",
        "revoke",
        "request-screen-permission",
        "files/upload",
        "files/reveal",
        "files/image",
    ] {
        let req = request(&format!("/api/host/{route}"), local)
            .method("POST")
            .header("origin", "http://127.0.0.1:9845");
        let response = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let req = request("/", "192.168.1.42:9845").extension(ConnectInfo(
        "192.168.1.33:123".parse::<SocketAddr>().unwrap(),
    ));
    assert_eq!(
        app.oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn console_get_without_origin_and_same_origin_refresh_work_and_token_expires_on_restart() {
    let router = app();
    let local = "localhost:9845";
    let key = token(&router, local).await;
    let mut codes = vec![];
    for path in ["/api/host/status", "/api/host/ticket"] {
        let mut req = request(path, local).header("x-console-token", &key);
        if path.ends_with("ticket") {
            req = req.method("POST").header("origin", "http://localhost:9845");
        }
        let r = router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let val: serde_json::Value =
            serde_json::from_slice(&to_bytes(r.into_body(), 1_000_000).await.unwrap()).unwrap();
        #[cfg(windows)]
        if path.ends_with("status") {
            let counters = val["screenMotion"].as_object().unwrap();
            assert!(counters.contains_key("indexed"));
            assert!(counters.contains_key("meanError"));
            assert!(counters.values().all(|v| v.as_u64() == Some(0)));
        }
        codes.push(val["ticketCode"].as_str().unwrap().to_owned());
    }
    assert_ne!(codes[0], codes[1]);
    let req = request("/api/host/status", local).header("x-console-token", &key);
    let response = app()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    // Only this error asks an open console to reload after Host restart.
    let body = to_bytes(response.into_body(), 100).await.unwrap();
    assert_eq!(body, "console_token_expired");
}

#[tokio::test]
async fn only_the_console_can_switch_transport_and_export_the_public_ca() {
    let router = app();
    let local = "127.0.0.1:9845";
    let key = token(&router, local).await;
    let call = |path: &'static str, body: Option<&'static str>| {
        let mut req = request(path, local).header("x-console-token", &key);
        if body.is_some() {
            req = req
                .method("POST")
                .header("origin", "http://127.0.0.1:9845")
                .header("content-type", "application/json");
        }
        router
            .clone()
            .oneshot(req.body(Body::from(body.unwrap_or_default())).unwrap())
    };
    async fn body(r: axum::response::Response) -> serde_json::Value {
        assert_eq!(r.status(), 200);
        serde_json::from_slice(&to_bytes(r.into_body(), 1_000_000).await.unwrap()).unwrap()
    }
    let old = body(call("/api/host/status", None).await.unwrap()).await;
    assert_eq!(old["mode"], "http");
    assert_eq!(call("/api/host/ca", None).await.unwrap().status(), 404);
    let change = "/api/host/mode";
    let https = Some(r#"{"mode":"https"}"#);
    let status = body(call(change, https).await.unwrap()).await;
    assert_eq!(status["mode"], "https");
    assert_ne!(old["ticketCode"], status["ticketCode"]);
    assert_eq!(status["tls"]["source"], "local");
    assert!(status["nics"]
        .as_array()
        .unwrap()
        .iter()
        .all(
            |nic| nic["pairingUrl"].as_str().unwrap().starts_with("https://")
                && nic["qrSvg"].as_str().unwrap().contains("<svg")
        ));
    let cert = call("/api/host/ca", None).await.unwrap();
    assert_eq!(cert.status(), 200);
    assert_eq!(cert.headers()["cache-control"], "no-store");
    let cert = to_bytes(cert.into_body(), 16384).await.unwrap();
    let fp = lan_control_host::crypto::hex_encode(&lan_control_host::crypto::sha256(&cert))
        .to_uppercase();
    assert_eq!(status["tls"]["caSha256"], fp);
    let repeated = body(call(change, https).await.unwrap()).await;
    assert_eq!(status["ticketCode"], repeated["ticketCode"]);
    let restored = body(call(change, Some(r#"{"mode":"http"}"#)).await.unwrap()).await;
    assert_eq!(restored["mode"], "http");
    assert!(restored["tls"].is_null());
    assert_ne!(status["ticketCode"], restored["ticketCode"]);
    assert_eq!(call("/api/host/ca", None).await.unwrap().status(), 404);
    assert!(call(change, Some(r#"{"mode":"auto"}"#))
        .await
        .unwrap()
        .status()
        .is_client_error());
    assert_eq!(
        body(call(change, https).await.unwrap()).await["tls"]["caSha256"],
        fp
    );
}
