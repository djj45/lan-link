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
async fn console_requires_local_peer_expected_authority_and_same_origin() {
    let app = app();
    let local = "127.0.0.1:9845";
    let key = token(&app, local).await;
    assert_eq!(key, token(&app, "localhost:9845").await);
    assert_eq!(key, token(&app, "[::1]:9845").await);
    for req in [
        request("/host", "other.invalid:9845"),
        request("/host", "localhost:1234"),
        request("/host", local).extension(ConnectInfo(
            "192.168.1.33:123".parse::<SocketAddr>().unwrap(),
        )),
        request("/api/host/status", local),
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
        "revoke",
        "request-screen-permission",
        "files/upload",
        "files/reveal",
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
