use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{Request, StatusCode},
    response::Response,
    Router,
};
use lan_control_host::{
    capabilities::CapabilityRegistry,
    os_input::OsInputSink,
    pairing::{unix_now_sec, PairingStore},
    server::{build_router, AppState},
};
use serde_json::{json, Value};
use std::net::SocketAddr;
use tower::ServiceExt;

fn app() -> Router {
    let mut db = PairingStore::new();
    db.issue_random_ticket(unix_now_sec(), 300);
    build_router(AppState::new(
        db,
        CapabilityRegistry::with_defaults(),
        Box::new(OsInputSink::new()),
    ))
}

async fn pair(router: &Router, peer: &str, body: Value) -> Response {
    router
        .clone()
        .oneshot(
            Request::post("/api/pair")
                .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

fn message(size: usize) -> Value {
    // Use a valid X25519 point to distinguish a length rejection (400)
    // from an in-bounds but unauthenticated request (401).
    json!({
        "deviceId":"phone",
        "clientPubKey":"3p7bfXt9wbTTW2HC7OQ1Nz-DQ8hbeGdNrfx-FG-IK08",
        "sealed":"A".repeat(size),
    })
}

#[tokio::test]
async fn pairing_rejects_oversize_and_unknown_input_fields() {
    let app = app();
    let peer = "127.0.0.1:3421";
    assert_eq!(
        pair(&app, peer, message(4096)).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        pair(&app, peer, message(2049)).await.status(),
        StatusCode::BAD_REQUEST
    );
    for size in [38, 2048] {
        assert_eq!(
            pair(&app, peer, message(size)).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let mut req = message(80);
    req["deviceId"] = json!("a".repeat(65));
    assert_eq!(
        pair(&app, peer, req).await.status(),
        StatusCode::BAD_REQUEST
    );
    let mut req = message(80);
    req["extra"] = json!("unexpected");
    assert_eq!(
        pair(&app, peer, req).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut req = message(80);
    req["clientPubKey"] = json!("A".repeat(44));
    assert_eq!(
        pair(&app, peer, req).await.status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn pairing_budget_is_per_ip_not_per_tcp_port() {
    let app = app();
    for _ in 0..12 {
        assert_eq!(
            pair(&app, "127.0.0.1:3421", message(1)).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    let busy = pair(&app, "127.0.0.1:3422", message(1)).await;
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(busy.headers()["retry-after"], "10");
    assert_eq!(
        pair(&app, "127.0.0.2:3421", message(1)).await.status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn public_health_omits_os_permissions_and_capabilities() {
    let health = app()
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(health.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body, json!({"ok":true,"e2ee":true}));
}
