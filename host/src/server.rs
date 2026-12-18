use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::capabilities::{CapabilityError, CapabilityRegistry, Command, InputSink};
use crate::os_input::{check_input_permissions, PermissionStatus};
use crate::pairing::{unix_now_sec, PairingStore};

const INDEX_HTML: &str = include_str!("../../web/dist/index.html");
const STYLES_CSS: &str = include_str!("../../web/dist/styles.css");
const MANIFEST_JSON: &str = include_str!("../../web/dist/manifest.webmanifest");

const ASSET_APP_JS: &str = include_str!("../../web/dist/assets/app.js");
const ASSET_FRAMES_JS: &str = include_str!("../../web/dist/assets/protocol/frames.js");
const ASSET_SESSION_CLIENT_JS: &str =
    include_str!("../../web/dist/assets/protocol/session_client.js");
const ASSET_REGISTRY_JS: &str = include_str!("../../web/dist/assets/capabilities/registry.js");
const ASSET_TOUCHPAD_JS: &str = include_str!("../../web/dist/assets/capabilities/touchpad.js");
const ASSET_KEYBOARD_JS: &str = include_str!("../../web/dist/assets/capabilities/keyboard.js");
const ASSET_DECK_JS: &str = include_str!("../../web/dist/assets/capabilities/deck.js");

pub struct AppState {
    pub pairing: Mutex<PairingStore>,
    pub capabilities: CapabilityRegistry,
    pub sink: Mutex<Box<dyn InputSink + Send>>,
}

impl AppState {
    pub fn new(
        pairing: PairingStore,
        capabilities: CapabilityRegistry,
        sink: Box<dyn InputSink + Send>,
    ) -> Arc<Self> {
        Arc::new(Self {
            pairing: Mutex::new(pairing),
            capabilities,
            sink: Mutex::new(sink),
        })
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/styles.css", get(serve_styles))
        .route("/manifest.webmanifest", get(serve_manifest))
        .route("/assets/{*path}", get(serve_js_asset))
        .route("/api/health", get(api_health))
        .route("/api/pair", post(api_pair))
        .route("/api/session/verify", get(api_verify_session))
        .route("/ws", get(ws_upgrade))
        .with_state(state)
}

fn static_response(content_type: &'static str, body: &'static str) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

async fn serve_index() -> Response {
    static_response("text/html; charset=utf-8", INDEX_HTML)
}

async fn serve_styles() -> Response {
    static_response("text/css; charset=utf-8", STYLES_CSS)
}

async fn serve_manifest() -> Response {
    static_response("application/manifest+json; charset=utf-8", MANIFEST_JSON)
}

async fn serve_js_asset(Path(path): Path<String>) -> Response {
    let asset = match path.as_str() {
        "app.js" => Some(ASSET_APP_JS),
        "protocol/frames.js" => Some(ASSET_FRAMES_JS),
        "protocol/session_client.js" => Some(ASSET_SESSION_CLIENT_JS),
        "capabilities/registry.js" => Some(ASSET_REGISTRY_JS),
        "capabilities/touchpad.js" => Some(ASSET_TOUCHPAD_JS),
        "capabilities/keyboard.js" => Some(ASSET_KEYBOARD_JS),
        "capabilities/deck.js" => Some(ASSET_DECK_JS),
        _ => None,
    };

    match asset {
        Some(js) => static_response("application/javascript; charset=utf-8", js),
        None => (StatusCode::NOT_FOUND, "asset not found").into_response(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HealthResponse {
    ok: bool,
    capabilities: Vec<&'static str>,
    permissions: PermissionStatus,
}

async fn api_health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        capabilities: state.capabilities.registered_names(),
        permissions: check_input_permissions(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairRequest {
    ticket: String,
    device_id: String,
    device_label: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PairResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<Vec<&'static str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

async fn api_pair(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PairRequest>,
) -> (StatusCode, Json<PairResponse>) {
    let now = unix_now_sec();
    let result = {
        let mut store = state.pairing.lock().expect("pairing lock");
        store.redeem_ticket(&req.ticket, req.device_id, req.device_label, now)
    };

    match result {
        Ok(trusted) => (
            StatusCode::OK,
            Json(PairResponse {
                ok: true,
                device_id: Some(trusted.device_id),
                session_token: Some(trusted.session_token),
                capabilities: Some(state.capabilities.registered_names()),
                error: None,
            }),
        ),
        Err(err) => (
            StatusCode::UNAUTHORIZED,
            Json(PairResponse {
                ok: false,
                device_id: None,
                session_token: None,
                capabilities: None,
                error: Some(err.as_code()),
            }),
        ),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VerifySessionResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capabilities: Option<Vec<&'static str>>,
}

async fn api_verify_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> (StatusCode, Json<VerifySessionResponse>) {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or("");

    let store = state.pairing.lock().expect("pairing lock");
    match store.verify_session(bearer) {
        Ok(device) => (
            StatusCode::OK,
            Json(VerifySessionResponse {
                ok: true,
                device_id: Some(device.device_id.clone()),
                device_label: Some(device.device_label.clone()),
                capabilities: Some(state.capabilities.registered_names()),
            }),
        ),
        Err(_) => (
            StatusCode::UNAUTHORIZED,
            Json(VerifySessionResponse {
                ok: false,
                device_id: None,
                device_label: None,
                capabilities: None,
            }),
        ),
    }
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let token = params.get("token").cloned().unwrap_or_default();
    let is_valid = {
        let store = state.pairing.lock().expect("pairing lock");
        store.verify_session(&token).is_ok()
    };

    if !is_valid {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    }

    ws.on_upgrade(move |socket| handle_control_session(socket, token, state))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum IncomingTextEnvelope {
    Ping { r#type: String, ts: u64 },
    Command(Command),
}

#[derive(Serialize)]
struct CommandAck {
    id: String,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn format_capability_error(err: CapabilityError) -> String {
    match err {
        CapabilityError::UnknownCapability(c) => format!("unknown_capability:{c}"),
        CapabilityError::UnknownAction { cap, action } => format!("unknown_action:{cap}.{action}"),
        CapabilityError::InvalidArgument(msg) => format!("invalid_argument:{msg}"),
    }
}

async fn handle_control_session(mut socket: WebSocket, token: String, state: Arc<AppState>) {
    while let Some(Ok(msg)) = socket.recv().await {
        // Re-verify session so revoked devices lose control immediately
        let still_trusted = {
            let store = state.pairing.lock().expect("pairing lock");
            store.verify_session(&token).is_ok()
        };
        if !still_trusted {
            let _ = socket.send(Message::Close(None)).await;
            break;
        }

        match msg {
            Message::Binary(bytes) => {
                let mut sink = state.sink.lock().expect("sink lock");
                let _ = state.capabilities.handle_pointer_bytes(&bytes, &mut **sink);
            }
            Message::Text(text) => {
                match serde_json::from_str::<IncomingTextEnvelope>(&text) {
                    Ok(IncomingTextEnvelope::Ping { r#type, ts }) if r#type == "ping" => {
                        let pong = serde_json::json!({ "type": "pong", "ts": ts }).to_string();
                        if socket.send(Message::Text(pong.into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(IncomingTextEnvelope::Command(cmd)) => {
                        let id = cmd.id.clone();
                        let dispatch_res = {
                            let mut sink = state.sink.lock().expect("sink lock");
                            state.capabilities.dispatch(&cmd, &mut **sink)
                        };
                        let ack = match dispatch_res {
                            Ok(()) => CommandAck {
                                id,
                                ok: true,
                                error: None,
                            },
                            Err(err) => CommandAck {
                                id,
                                ok: false,
                                error: Some(format_capability_error(err)),
                            },
                        };
                        if let Ok(json) = serde_json::to_string(&ack) {
                            if socket.send(Message::Text(json.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    _ => {
                        let err_msg = serde_json::json!({
                            "ok": false,
                            "error": "malformed_text_frame"
                        })
                        .to_string();
                        let _ = socket.send(Message::Text(err_msg.into())).await;
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
}
