use axum::{
    body::{to_bytes, Body},
    http::Request,
    Router,
};
use lan_control_host::{
    crypto::{base64url_decode, base64url_encode, ClientHandshake, TrafficKeys},
    pairing::unix_now_ms,
};
use tower::ServiceExt;

pub async fn negotiate(app: &Router, id: &str, epoch: &str, secret: &[u8; 32]) -> TrafficKeys {
    let request = ClientHandshake::start(secret, id, epoch, unix_now_ms()).unwrap();
    let hello = serde_json::json!({"deviceId":id,"epoch":epoch,"hello":base64url_encode(request.message())});
    let r = app
        .clone()
        .oneshot(
            Request::post("/api/session/open")
                .header("content-type", "application/json")
                .body(Body::from(hello.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let value: serde_json::Value =
        serde_json::from_slice(&to_bytes(r.into_body(), 2048).await.unwrap()).unwrap();
    let reply = base64url_decode(value["reply"].as_str().unwrap()).unwrap();
    request.finish(&reply).unwrap()
}
