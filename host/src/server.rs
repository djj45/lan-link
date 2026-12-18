use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use crate::capabilities::{CapabilityError, CapabilityRegistry, Command, InputSink};
use crate::file_transfer::{
    default_transfer_dir, encode_rfc5987_filename, FileTransferStore, SharedFileEntry,
};
use crate::net_discovery::discover_system_lan_candidates;
use crate::os_input::{check_input_permissions, PermissionStatus};
use crate::pairing::{unix_now_sec, PairingStore};
use crate::peer_hub::{FileShareOrigin, OnlinePeerInfo, PeerBusEvent, PeerHub};
use crate::qr::render_svg_qr;
use crate::screen_stream::{
    check_screen_capture_permission, request_screen_capture_permission, LogicalDisplayRect,
    ScreenFrame, ScreenQualityPreset, ScreenStreamConfig, ScreenStreamManager,
};

const INDEX_HTML: &str = include_str!("../../web/dist/index.html");
const HOST_CONSOLE_HTML: &str = include_str!("./host_console.html");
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
const ASSET_CLIPBOARD_JS: &str = include_str!("../../web/dist/assets/capabilities/clipboard.js");
const ASSET_SCREEN_JS: &str = include_str!("../../web/dist/assets/capabilities/screen.js");
const ASSET_FILES_JS: &str = include_str!("../../web/dist/assets/capabilities/files.js");
const ASSET_PEERS_JS: &str = include_str!("../../web/dist/assets/capabilities/peers.js");

pub struct AppState {
    pub pairing: Mutex<PairingStore>,
    pub capabilities: CapabilityRegistry,
    pub sink: Mutex<Box<dyn InputSink + Send>>,
    pub screen: Arc<ScreenStreamManager>,
    pub files: FileTransferStore,
    pub peers: PeerHub,
    pub active_sessions: Mutex<HashMap<String, usize>>,
    pub port: u16,
}

impl AppState {
    pub fn new(
        pairing: PairingStore,
        capabilities: CapabilityRegistry,
        sink: Box<dyn InputSink + Send>,
    ) -> Arc<Self> {
        let rect = Arc::new(Mutex::new(None));
        let screen = Arc::new(ScreenStreamManager::new_headless_for_test(rect));
        let test_dir = std::env::temp_dir().join(format!(
            "lan_control_test_files_{}",
            std::process::id()
        ));
        Self::with_port_screen_and_files(
            pairing,
            capabilities,
            sink,
            screen,
            FileTransferStore::new(test_dir),
            9845,
        )
    }

    pub fn with_port(
        pairing: PairingStore,
        capabilities: CapabilityRegistry,
        sink: Box<dyn InputSink + Send>,
        port: u16,
    ) -> Arc<Self> {
        let rect = Arc::new(Mutex::new(None));
        let screen = Arc::new(ScreenStreamManager::new(rect));
        Self::with_port_screen_and_files(
            pairing,
            capabilities,
            sink,
            screen,
            FileTransferStore::new(default_transfer_dir()),
            port,
        )
    }

    pub fn with_port_screen_and_files(
        pairing: PairingStore,
        capabilities: CapabilityRegistry,
        sink: Box<dyn InputSink + Send>,
        screen: Arc<ScreenStreamManager>,
        files: FileTransferStore,
        port: u16,
    ) -> Arc<Self> {
        Arc::new(Self {
            pairing: Mutex::new(pairing),
            capabilities,
            sink: Mutex::new(sink),
            screen,
            files,
            peers: PeerHub::new(),
            active_sessions: Mutex::new(HashMap::new()),
            port,
        })
    }

    pub fn collect_online_peers(&self) -> Vec<OnlinePeerInfo> {
        let online_ids: Vec<String> = {
            let active = self.active_sessions.lock().expect("active_sessions lock");
            active
                .iter()
                .filter(|(_, &count)| count > 0)
                .map(|(id, _)| id.clone())
                .collect()
        };
        let store = self.pairing.lock().expect("pairing lock");
        let mut peers: Vec<OnlinePeerInfo> = online_ids
            .into_iter()
            .map(|id| {
                let label = store
                    .device_label(&id)
                    .unwrap_or_else(|| id.clone());
                OnlinePeerInfo {
                    device_id: id,
                    device_label: label,
                }
            })
            .collect();
        peers.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        peers
    }

    pub fn new_live(
        pairing: PairingStore,
        capabilities: CapabilityRegistry,
        display_rect: Arc<Mutex<Option<LogicalDisplayRect>>>,
        sink: Box<dyn InputSink + Send>,
        port: u16,
    ) -> Arc<Self> {
        let screen = Arc::new(ScreenStreamManager::new(display_rect));
        let files = FileTransferStore::new(default_transfer_dir());
        Self::with_port_screen_and_files(pairing, capabilities, sink, screen, files, port)
    }
}

pub fn is_loopback_peer(addr: SocketAddr) -> bool {
    addr.ip().is_loopback()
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
        .route("/api/peers", get(api_peers_list))
        .route("/api/peers/text", post(api_peers_send_text))
        .route("/api/device/rename", post(api_device_rename))
        .route("/api/files/list", get(api_files_list))
        .route(
            "/api/files/upload",
            post(api_files_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/files/download/{name}", get(api_files_download))
        .route("/ws", get(ws_upgrade))
        // Loopback-only Host Console & management endpoints
        .route("/host", get(serve_host_console))
        .route("/api/host/status", get(api_host_status))
        .route("/api/host/ticket", post(api_host_refresh_ticket))
        .route("/api/host/revoke", post(api_host_revoke_device))
        .route(
            "/api/host/request-screen-permission",
            post(api_host_request_screen_permission),
        )
        .route(
            "/api/host/files/upload",
            post(api_host_files_upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/host/files/reveal", post(api_host_files_reveal))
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
        "capabilities/clipboard.js" => Some(ASSET_CLIPBOARD_JS),
        "capabilities/screen.js" => Some(ASSET_SCREEN_JS),
        "capabilities/files.js" => Some(ASSET_FILES_JS),
        "capabilities/peers.js" => Some(ASSET_PEERS_JS),
        _ => None,
    };

    match asset {
        Some(js) => static_response("application/javascript; charset=utf-8", js),
        None => (StatusCode::NOT_FOUND, "asset not found").into_response(),
    }
}

async fn serve_host_console(ConnectInfo(peer): ConnectInfo<SocketAddr>) -> Response {
    if !is_loopback_peer(peer) {
        return (
            StatusCode::FORBIDDEN,
            "Host Console is restricted to 127.0.0.1 / ::1",
        )
            .into_response();
    }
    static_response("text/html; charset=utf-8", HOST_CONSOLE_HTML)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HostNicOption {
    interface_name: String,
    ip: String,
    pairing_url: String,
    qr_svg: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HostDeviceView {
    device_id: String,
    device_label: String,
    paired_at_sec: u64,
    online: bool,
    active_connections: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HostConsoleStatusResponse {
    ok: bool,
    port: u16,
    ticket_code: String,
    ticket_expires_at_sec: u64,
    permissions: PermissionStatus,
    screen_subscribers: usize,
    files_dir: String,
    files: Vec<SharedFileEntry>,
    nics: Vec<HostNicOption>,
    devices: Vec<HostDeviceView>,
}

async fn build_host_status_payload(
    state: &AppState,
    force_new_ticket: bool,
) -> HostConsoleStatusResponse {
    let now = unix_now_sec();
    let (ticket, summaries) = {
        let mut store = state.pairing.lock().expect("pairing lock");
        let t = if force_new_ticket {
            store.issue_random_ticket(now, 1800)
        } else {
            store.current_or_issue_ticket(now, 1800)
        };
        (t, store.list_devices())
    };

    let devices: Vec<HostDeviceView> = {
        let active_map = state.active_sessions.lock().expect("active_sessions lock");
        summaries
            .into_iter()
            .map(|d| {
                let count = active_map.get(&d.device_id).copied().unwrap_or(0);
                HostDeviceView {
                    device_id: d.device_id,
                    device_label: d.device_label,
                    paired_at_sec: d.paired_at_sec,
                    online: count > 0,
                    active_connections: count,
                }
            })
            .collect()
    };

    let candidates = discover_system_lan_candidates();
    let mut nics: Vec<HostNicOption> = candidates
        .into_iter()
        .map(|c| {
            let ip_str = c.ip.to_string();
            let url = format!("http://{}:{}/#ticket={}", ip_str, state.port, ticket.code);
            let svg = render_svg_qr(&url).unwrap_or_default();
            HostNicOption {
                interface_name: c.interface_name,
                ip: ip_str,
                pairing_url: url,
                qr_svg: svg,
            }
        })
        .collect();

    if nics.is_empty() {
        let url = format!("http://127.0.0.1:{}/#ticket={}", state.port, ticket.code);
        let svg = render_svg_qr(&url).unwrap_or_default();
        nics.push(HostNicOption {
            interface_name: "lo0".to_string(),
            ip: "127.0.0.1".to_string(),
            pairing_url: url,
            qr_svg: svg,
        });
    }

    let files = state.files.list_files().await.unwrap_or_default();
    let files_dir = state.files.root_dir().display().to_string();

    HostConsoleStatusResponse {
        ok: true,
        port: state.port,
        ticket_code: ticket.code,
        ticket_expires_at_sec: ticket.expires_at_sec,
        permissions: check_input_permissions(),
        screen_subscribers: state.screen.subscriber_count(),
        files_dir,
        files,
        nics,
        devices,
    }
}

async fn api_host_status(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
) -> Response {
    if !is_loopback_peer(peer) {
        return (StatusCode::FORBIDDEN, "loopback_only").into_response();
    }
    Json(build_host_status_payload(&state, false).await).into_response()
}

async fn api_host_refresh_ticket(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
) -> Response {
    if !is_loopback_peer(peer) {
        return (StatusCode::FORBIDDEN, "loopback_only").into_response();
    }
    Json(build_host_status_payload(&state, true).await).into_response()
}

async fn api_host_request_screen_permission(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
) -> Response {
    if !is_loopback_peer(peer) {
        return (StatusCode::FORBIDDEN, "loopback_only").into_response();
    }
    let _ = request_screen_capture_permission();
    Json(build_host_status_payload(&state, false).await).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeDeviceRequest {
    device_id: String,
}

async fn api_host_revoke_device(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<RevokeDeviceRequest>,
) -> Response {
    if !is_loopback_peer(peer) {
        return (StatusCode::FORBIDDEN, "loopback_only").into_response();
    }
    {
        let mut store = state.pairing.lock().expect("pairing lock");
        store.revoke_device(&req.device_id);
    }
    state
        .peers
        .notify_peers_updated(state.collect_online_peers());
    Json(build_host_status_payload(&state, false).await).into_response()
}

async fn api_host_files_upload(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    body: Body,
) -> Response {
    if !is_loopback_peer(peer) {
        return (StatusCode::FORBIDDEN, "loopback_only").into_response();
    }
    let raw_name = params.get("name").cloned().unwrap_or_default();
    match state.files.save_stream(&raw_name, body.into_data_stream()).await {
        Ok(entry) => {
            state.peers.record_and_announce_file(
                entry.clone(),
                FileShareOrigin {
                    from_device_id: "host".to_string(),
                    from_label: "💻 电脑端".to_string(),
                    target_device_id: None,
                    target_label: None,
                },
            );
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "file": entry })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": err.as_code() })),
        )
            .into_response(),
    }
}

async fn api_host_files_reveal(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    State(state): State<Arc<AppState>>,
) -> Response {
    if !is_loopback_peer(peer) {
        return (StatusCode::FORBIDDEN, "loopback_only").into_response();
    }
    let dir = state.files.root_dir().to_path_buf();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(&dir).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(&dir).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
    }
    Json(serde_json::json!({ "ok": true, "dir": dir.display().to_string() })).into_response()
}

fn resolve_authorized_device(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Option<(String, String)> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    let token = bearer.or(query_token).unwrap_or("");
    if token.is_empty() {
        return None;
    }
    let store = state.pairing.lock().expect("pairing lock");
    store
        .verify_session(token)
        .ok()
        .map(|d| (d.device_id.clone(), d.device_label.clone()))
}

async fn api_peers_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some((self_id, self_label)) = resolve_authorized_device(&state, &headers, None) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let peers = state.collect_online_peers();
    Json(serde_json::json!({
        "ok": true,
        "selfId": self_id,
        "selfLabel": self_label,
        "peers": peers,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct RenameDeviceRequest {
    label: String,
}

async fn api_device_rename(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RenameDeviceRequest>,
) -> Response {
    let Some((self_id, _)) = resolve_authorized_device(&state, &headers, None) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let updated = {
        let mut store = state.pairing.lock().expect("pairing lock");
        store.rename_device(&self_id, &req.label)
    };
    let Some(new_label) = updated else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "invalid_label" })),
        )
            .into_response();
    };
    state
        .peers
        .notify_peers_updated(state.collect_online_peers());
    Json(serde_json::json!({ "ok": true, "deviceId": self_id, "deviceLabel": new_label }))
        .into_response()
}

#[derive(Deserialize)]
struct SendPeerTextRequest {
    #[serde(default)]
    target: Option<String>,
    text: String,
}

async fn api_peers_send_text(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SendPeerTextRequest>,
) -> Response {
    let Some((from_id, from_label)) = resolve_authorized_device(&state, &headers, None) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    if req.text.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "empty_text" })),
        )
            .into_response();
    }
    state
        .peers
        .send_peer_text(from_id, from_label, req.target, req.text);
    Json(serde_json::json!({ "ok": true })).into_response()
}

async fn api_files_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let Some((viewer_id, _)) = resolve_authorized_device(&state, &headers, None) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let raw_files = state.files.list_files().await.unwrap_or_default();
    let files = state.peers.annotate_files_for_device(raw_files, &viewer_id);
    Json(serde_json::json!({ "ok": true, "files": files })).into_response()
}

async fn api_files_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    body: Body,
) -> Response {
    let Some((from_id, from_label)) =
        resolve_authorized_device(&state, &headers, params.get("token").map(String::as_str))
    else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let raw_name = params.get("name").cloned().unwrap_or_default();
    let target_param = params
        .get("target")
        .cloned()
        .filter(|t| !t.is_empty() && t != "all");
    let target_label = target_param.as_deref().and_then(|tid| {
        if tid == "host" {
            Some("💻 电脑端".to_string())
        } else {
            let store = state.pairing.lock().expect("pairing lock");
            store.device_label(tid)
        }
    });

    match state.files.save_stream(&raw_name, body.into_data_stream()).await {
        Ok(entry) => {
            state.peers.record_and_announce_file(
                entry.clone(),
                FileShareOrigin {
                    from_device_id: from_id,
                    from_label,
                    target_device_id: target_param,
                    target_label,
                },
            );
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "file": entry })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": err.as_code() })),
        )
            .into_response(),
    }
}

async fn api_files_download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some((viewer_id, _)) =
        resolve_authorized_device(&state, &headers, params.get("token").map(String::as_str))
    else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let (safe_name, file_len, file) = match state.files.open_for_download(&name).await {
        Ok(v) => v,
        Err(err) => return (StatusCode::NOT_FOUND, err.as_code()).into_response(),
    };
    if !state.peers.can_device_access_file(&safe_name, &viewer_id) {
        return (StatusCode::FORBIDDEN, "access_denied_for_device").into_response();
    }

    let reader_stream = futures_util::stream::unfold(file, |mut f| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });

    let encoded = encode_rfc5987_filename(&safe_name);
    let disposition = format!("attachment; filename*=UTF-8''{encoded}");

    let mut resp = Response::new(Body::from_stream(reader_stream));
    *resp.status_mut() = StatusCode::OK;
    let hdrs = resp.headers_mut();
    hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(len_val) = HeaderValue::from_str(&file_len.to_string()) {
        hdrs.insert(header::CONTENT_LENGTH, len_val);
    }
    if let Ok(disp_val) = HeaderValue::from_str(&disposition) {
        hdrs.insert(header::CONTENT_DISPOSITION, disp_val);
    }
    resp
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
    device_label: Option<String>,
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
        let res = store.redeem_ticket(&req.ticket, req.device_id, req.device_label, now);
        if res.is_ok() {
            // Immediately pre-issue a fresh ticket so Phone #2 / #3 can scan right away
            let _ = store.current_or_issue_ticket(now, 1800);
        }
        res
    };

    match result {
        Ok(trusted) => (
            StatusCode::OK,
            Json(PairResponse {
                ok: true,
                device_id: Some(trusted.device_id),
                device_label: Some(trusted.device_label),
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
                device_label: None,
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
    let device_id = {
        let store = state.pairing.lock().expect("pairing lock");
        store.verify_session(&token).ok().map(|d| d.device_id.clone())
    };

    let Some(device_id) = device_id else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };

    ws.max_message_size(32 * 1024 * 1024)
        .max_frame_size(32 * 1024 * 1024)
        .on_upgrade(move |socket| handle_control_session(socket, token, device_id, state))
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
    data: Option<String>,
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

struct ActiveSessionGuard {
    state: Arc<AppState>,
    device_id: String,
}

impl ActiveSessionGuard {
    fn new(state: Arc<AppState>, device_id: String) -> Self {
        {
            let mut active = state.active_sessions.lock().expect("active_sessions lock");
            *active.entry(device_id.clone()).or_insert(0) += 1;
        }
        state
            .peers
            .notify_peers_updated(state.collect_online_peers());
        Self { state, device_id }
    }
}

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        {
            let mut active = self
                .state
                .active_sessions
                .lock()
                .expect("active_sessions lock");
            if let Some(count) = active.get_mut(&self.device_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    active.remove(&self.device_id);
                }
            }
        }
        self.state
            .peers
            .notify_peers_updated(self.state.collect_online_peers());
    }
}

struct ScreenSubGuard {
    screen: Arc<ScreenStreamManager>,
    subscribed: bool,
}

impl ScreenSubGuard {
    fn new(screen: Arc<ScreenStreamManager>) -> Self {
        Self {
            screen,
            subscribed: false,
        }
    }

    fn subscribe_or_update(
        &mut self,
        cfg: ScreenStreamConfig,
        rx_slot: &mut Option<watch::Receiver<Option<Arc<ScreenFrame>>>>,
    ) {
        if !self.subscribed {
            let rx = self.screen.subscribe(cfg);
            *rx_slot = Some(rx);
            self.subscribed = true;
        } else {
            self.screen.reconfigure(cfg);
        }
    }

    fn unsubscribe(&mut self, rx_slot: &mut Option<watch::Receiver<Option<Arc<ScreenFrame>>>>) {
        if self.subscribed {
            self.screen.unsubscribe();
            self.subscribed = false;
            *rx_slot = None;
        }
    }
}

impl Drop for ScreenSubGuard {
    fn drop(&mut self) {
        if self.subscribed {
            self.screen.unsubscribe();
        }
    }
}

fn parse_screen_config(args: &std::collections::BTreeMap<String, String>) -> ScreenStreamConfig {
    let display_index = args
        .get("display")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let preset = args
        .get("preset")
        .map(|s| ScreenQualityPreset::from_name(s))
        .unwrap_or(ScreenQualityPreset::Native);
    ScreenStreamConfig {
        display_index,
        preset,
    }
}

async fn wait_for_next_screen_frame(
    rx_opt: &mut Option<watch::Receiver<Option<Arc<ScreenFrame>>>>,
) -> Option<Arc<ScreenFrame>> {
    match rx_opt {
        Some(rx) => {
            if rx.changed().await.is_ok() {
                rx.borrow_and_update().clone()
            } else {
                std::future::pending().await
            }
        }
        None => std::future::pending().await,
    }
}

async fn handle_control_session(
    mut socket: WebSocket,
    token: String,
    device_id: String,
    state: Arc<AppState>,
) {
    let mut peer_rx = state.peers.subscribe();
    let _session_guard = ActiveSessionGuard::new(state.clone(), device_id.clone());
    let mut screen_guard = ScreenSubGuard::new(state.screen.clone());
    let mut screen_rx: Option<watch::Receiver<Option<Arc<ScreenFrame>>>> = None;

    // Push initial online peer roster right on connection open
    if let Ok(init_peers) = serde_json::to_string(&PeerBusEvent::PeersUpdated {
        peers: state.collect_online_peers(),
    }) {
        let _ = socket.send(Message::Text(init_peers.into())).await;
    }

    loop {
        tokio::select! {
            maybe_msg = socket.recv() => {
                let Some(Ok(msg)) = maybe_msg else {
                    break;
                };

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

                                // Handle session-scoped screen streaming subscribe/unsubscribe
                                if cmd.cap == "screen" && (cmd.action == "subscribe" || cmd.action == "unsubscribe") {
                                    let mut initial_frame: Option<Arc<ScreenFrame>> = None;
                                    if cmd.action == "subscribe" {
                                        let cfg = parse_screen_config(&cmd.args);
                                        screen_guard.subscribe_or_update(cfg, &mut screen_rx);
                                        if let Some(rx) = &mut screen_rx {
                                            initial_frame = rx.borrow_and_update().clone();
                                        }
                                    } else {
                                        screen_guard.unsubscribe(&mut screen_rx);
                                    }

                                    let status_json = serde_json::json!({
                                        "subscribed": screen_guard.subscribed,
                                        "screenCaptureGranted": check_screen_capture_permission(),
                                    })
                                    .to_string();
                                    let ack = CommandAck {
                                        id,
                                        ok: true,
                                        data: Some(status_json),
                                        error: None,
                                    };
                                    if let Ok(json) = serde_json::to_string(&ack) {
                                        if socket.send(Message::Text(json.into())).await.is_err() {
                                            break;
                                        }
                                    }
                                    if let Some(frame) = initial_frame {
                                        if socket
                                            .send(Message::Binary(frame.wire_bytes.clone().into()))
                                            .await
                                            .is_err()
                                        {
                                            break;
                                        }
                                    }
                                    continue;
                                }

                                let dispatch_res = {
                                    let mut sink = state.sink.lock().expect("sink lock");
                                    state.capabilities.dispatch(&cmd, &mut **sink)
                                };
                                let ack = match dispatch_res {
                                    Ok(data) => CommandAck {
                                        id,
                                        ok: true,
                                        data,
                                        error: None,
                                    },
                                    Err(err) => CommandAck {
                                        id,
                                        ok: false,
                                        data: None,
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
            Some(frame) = wait_for_next_screen_frame(&mut screen_rx) => {
                if socket
                    .send(Message::Binary(frame.wire_bytes.clone().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            Ok(peer_ev) = peer_rx.recv() => {
                if peer_ev.should_deliver_to(&device_id) {
                    if let Ok(json) = serde_json::to_string(&peer_ev) {
                        if socket.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    }
}
