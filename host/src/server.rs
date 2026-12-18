use std::collections::{HashMap, VecDeque};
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
use futures_util::StreamExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use crate::capabilities::{CapabilityError, CapabilityRegistry, Command, InputSink};
use crate::crypto::{
    base64url_decode, build_lancry1_header, derive_lancry1_key, derive_subkey,
    encrypt_lancry1_chunk, open_b64_token, random_bytes, seal_b64_token, CryptoError,
    Lancry1StreamDecryptor, ReplayGuard, WsCipherSession, LANCRY1_DEFAULT_CHUNK_SIZE,
    WS_KIND_BINARY, WS_KIND_TEXT,
};
use crate::file_transfer::{default_transfer_dir, FileTransferStore, SharedFileEntry};
use crate::net_discovery::discover_system_lan_candidates;
use crate::os_input::{check_input_permissions, PermissionStatus};
use crate::pairing::{unix_now_ms, unix_now_sec, PairingStore};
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
const ASSET_CRYPTO_JS: &str = include_str!("../../web/dist/assets/protocol/crypto.js");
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
const ASSET_TRANSFER_UI_JS: &str =
    include_str!("../../web/dist/assets/capabilities/transfer_ui.js");

pub struct AppState {
    pub pairing: Mutex<PairingStore>,
    pub capabilities: CapabilityRegistry,
    pub sink: Mutex<Box<dyn InputSink + Send>>,
    pub screen: Arc<ScreenStreamManager>,
    pub files: FileTransferStore,
    pub peers: PeerHub,
    pub replay_guard: ReplayGuard,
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
            replay_guard: ReplayGuard::new(),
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
                let label = store.device_label(&id).unwrap_or_else(|| id.clone());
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
        .route("/api/files/download", post(api_files_download))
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
        "protocol/crypto.js" => Some(ASSET_CRYPTO_JS),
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
        "capabilities/transfer_ui.js" => Some(ASSET_TRANSFER_UI_JS),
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
    e2ee_enabled: bool,
    host_fingerprint: String,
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
    let (ticket, summaries, host_fp, host_pk_b64) = {
        let mut store = state.pairing.lock().expect("pairing lock");
        let t = if force_new_ticket {
            store.issue_random_ticket(now, 1800)
        } else {
            store.current_or_issue_ticket(now, 1800)
        };
        (
            t,
            store.list_devices(),
            store.host_fingerprint(),
            store.host_public_key_b64(),
        )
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
            let url = format!(
                "http://{}:{}/#ticket={}&pk={}",
                ip_str, state.port, ticket.code, host_pk_b64
            );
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
        let url = format!(
            "http://127.0.0.1:{}/#ticket={}&pk={}",
            state.port, ticket.code, host_pk_b64
        );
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
        e2ee_enabled: true,
        host_fingerprint: host_fp,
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

// ============================================================================
// E2EE Authenticated & Encrypted Mobile HTTP Helpers
// ============================================================================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HttpAuthClaim {
    ts_ms: u64,
    method: String,
    path: String,
}

#[derive(Deserialize, Serialize)]
pub struct SealedEnvelope {
    pub sealed: String,
}

struct AuthenticatedDeviceContext {
    device_id: String,
    device_label: String,
    http_key: [u8; 32],
    host_fingerprint: String,
}

fn authenticate_http_request(
    state: &AppState,
    headers: &HeaderMap,
    expected_method: &str,
    expected_path: &str,
) -> Option<AuthenticatedDeviceContext> {
    let device_id = headers.get("x-lan-device")?.to_str().ok()?.trim();
    let auth_b64 = headers.get("x-lan-auth")?.to_str().ok()?.trim();
    if device_id.is_empty() || auth_b64.is_empty() {
        return None;
    }

    let (device_label, master_key, host_fingerprint) = {
        let store = state.pairing.lock().expect("pairing lock");
        let dev = store.get_trusted_device(device_id)?;
        let mk = dev.master_key_bytes()?;
        (dev.device_label.clone(), mk, store.host_fingerprint())
    };

    let http_key = derive_subkey(&master_key, b"", "lan-http-v1");
    let aad = format!("http-auth-v1|{device_id}");
    let (nonce, plain) = open_b64_token(&http_key, aad.as_bytes(), auth_b64).ok()?;
    let claim: HttpAuthClaim = serde_json::from_slice(&plain).ok()?;
    if claim.method != expected_method || claim.path != expected_path {
        return None;
    }
    state
        .replay_guard
        .verify_fresh_and_record(device_id, nonce, claim.ts_ms, unix_now_ms())
        .ok()?;

    Some(AuthenticatedDeviceContext {
        device_id: device_id.to_string(),
        device_label,
        http_key,
        host_fingerprint,
    })
}

fn open_sealed_http_json<T: DeserializeOwned>(
    ctx: &AuthenticatedDeviceContext,
    path: &str,
    env: &SealedEnvelope,
) -> Result<T, CryptoError> {
    let aad = format!("http-req-v1|{}|{path}", ctx.device_id);
    let (_nonce, plain) = open_b64_token(&ctx.http_key, aad.as_bytes(), &env.sealed)?;
    serde_json::from_slice(&plain).map_err(|_| CryptoError::InvalidEncoding)
}

fn seal_http_json_response<T: Serialize>(
    status: StatusCode,
    ctx: &AuthenticatedDeviceContext,
    path: &str,
    payload: &T,
) -> Response {
    let plain = serde_json::to_vec(payload).expect("serialize response");
    let aad = format!("http-resp-v1|{}|{path}", ctx.device_id);
    let sealed = seal_b64_token(&ctx.http_key, aad.as_bytes(), &plain);
    (status, Json(SealedEnvelope { sealed })).into_response()
}

async fn api_peers_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let path = "/api/peers";
    let Some(ctx) = authenticate_http_request(&state, &headers, "GET", path) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let peers = state.collect_online_peers();
    seal_http_json_response(
        StatusCode::OK,
        &ctx,
        path,
        &serde_json::json!({
            "ok": true,
            "selfId": ctx.device_id,
            "selfLabel": ctx.device_label,
            "peers": peers,
        }),
    )
}

#[derive(Deserialize)]
struct RenameDeviceRequest {
    label: String,
}

async fn api_device_rename(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(env): Json<SealedEnvelope>,
) -> Response {
    let path = "/api/device/rename";
    let Some(ctx) = authenticate_http_request(&state, &headers, "POST", path) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let Ok(req) = open_sealed_http_json::<RenameDeviceRequest>(&ctx, path, &env) else {
        return (StatusCode::BAD_REQUEST, "decryption_failed").into_response();
    };
    let updated = {
        let mut store = state.pairing.lock().expect("pairing lock");
        store.rename_device(&ctx.device_id, &req.label)
    };
    let Some(new_label) = updated else {
        return (StatusCode::BAD_REQUEST, "invalid_label").into_response();
    };
    state
        .peers
        .notify_peers_updated(state.collect_online_peers());
    seal_http_json_response(
        StatusCode::OK,
        &ctx,
        path,
        &serde_json::json!({
            "ok": true,
            "deviceId": ctx.device_id,
            "deviceLabel": new_label,
        }),
    )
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
    Json(env): Json<SealedEnvelope>,
) -> Response {
    let path = "/api/peers/text";
    let Some(ctx) = authenticate_http_request(&state, &headers, "POST", path) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let Ok(req) = open_sealed_http_json::<SendPeerTextRequest>(&ctx, path, &env) else {
        return (StatusCode::BAD_REQUEST, "decryption_failed").into_response();
    };
    if req.text.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "empty_text").into_response();
    }
    state.peers.send_peer_text(
        ctx.device_id.clone(),
        ctx.device_label.clone(),
        req.target,
        req.text,
    );
    seal_http_json_response(StatusCode::OK, &ctx, path, &serde_json::json!({ "ok": true }))
}

async fn api_files_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let path = "/api/files/list";
    let Some(ctx) = authenticate_http_request(&state, &headers, "GET", path) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let raw_files = state.files.list_files().await.unwrap_or_default();
    let files = state
        .peers
        .annotate_files_for_device(raw_files, &ctx.device_id);
    seal_http_json_response(
        StatusCode::OK,
        &ctx,
        path,
        &serde_json::json!({ "ok": true, "files": files }),
    )
}

#[derive(Deserialize)]
struct EncryptedUploadMeta {
    name: String,
    #[serde(default)]
    target: Option<String>,
}

async fn api_files_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    body: Body,
) -> Response {
    let path = "/api/files/upload";
    let Some(ctx) = authenticate_http_request(&state, &headers, "POST", path) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let Some(meta_b64) = params.get("meta") else {
        return (StatusCode::BAD_REQUEST, "missing_encrypted_meta").into_response();
    };
    let meta_aad = format!("file-upload-meta-v1|{}", ctx.device_id);
    let Ok((_meta_nonce, meta_plain)) =
        open_b64_token(&ctx.http_key, meta_aad.as_bytes(), meta_b64)
    else {
        return (StatusCode::BAD_REQUEST, "invalid_encrypted_meta").into_response();
    };
    let Ok(upload_meta) = serde_json::from_slice::<EncryptedUploadMeta>(&meta_plain) else {
        return (StatusCode::BAD_REQUEST, "malformed_upload_meta").into_response();
    };

    let target_param = upload_meta
        .target
        .filter(|t| !t.is_empty() && t != "all");
    let target_label = target_param.as_deref().and_then(|tid| {
        if tid == "host" {
            Some("💻 电脑端".to_string())
        } else {
            let store = state.pairing.lock().expect("pairing lock");
            store.device_label(tid)
        }
    });

    let raw_stream = body.into_data_stream();
    let decryptor = Lancry1StreamDecryptor::new(ctx.http_key, ctx.device_id.clone());
    let decrypted_stream = futures_util::stream::unfold(
        (raw_stream, decryptor, VecDeque::<Bytes>::new(), false),
        |(mut net_stream, mut dec, mut pending, mut done)| async move {
            loop {
                if let Some(front) = pending.pop_front() {
                    return Some((Ok::<Bytes, String>(front), (net_stream, dec, pending, done)));
                }
                if done {
                    return None;
                }
                match net_stream.next().await {
                    Some(Ok(net_chunk)) => match dec.push_bytes(&net_chunk) {
                        Ok(plain_chunks) => {
                            for p in plain_chunks {
                                pending.push_back(Bytes::from(p));
                            }
                        }
                        Err(err) => {
                            done = true;
                            return Some((
                                Err(err.as_code().to_string()),
                                (net_stream, dec, pending, done),
                            ));
                        }
                    },
                    Some(Err(net_err)) => {
                        done = true;
                        return Some((
                            Err(net_err.to_string()),
                            (net_stream, dec, pending, done),
                        ));
                    }
                    None => {
                        done = true;
                        if let Err(err) = dec.finish() {
                            return Some((
                                Err(err.as_code().to_string()),
                                (net_stream, dec, pending, done),
                            ));
                        }
                        return None;
                    }
                }
            }
        },
    );

    match state
        .files
        .save_stream(&upload_meta.name, Box::pin(decrypted_stream))
        .await
    {
        Ok(entry) => {
            state.peers.record_and_announce_file(
                entry.clone(),
                FileShareOrigin {
                    from_device_id: ctx.device_id.clone(),
                    from_label: ctx.device_label.clone(),
                    target_device_id: target_param,
                    target_label,
                },
            );
            seal_http_json_response(
                StatusCode::OK,
                &ctx,
                path,
                &serde_json::json!({ "ok": true, "file": entry }),
            )
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": err.as_code() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct EncryptedDownloadRequest {
    name: String,
}

async fn api_files_download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(env): Json<SealedEnvelope>,
) -> Response {
    let path = "/api/files/download";
    let Some(ctx) = authenticate_http_request(&state, &headers, "POST", path) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let Ok(req) = open_sealed_http_json::<EncryptedDownloadRequest>(&ctx, path, &env) else {
        return (StatusCode::BAD_REQUEST, "decryption_failed").into_response();
    };

    let (safe_name, _file_len, file) = match state.files.open_for_download(&req.name).await {
        Ok(v) => v,
        Err(err) => return (StatusCode::NOT_FOUND, err.as_code()).into_response(),
    };
    if !state
        .peers
        .can_device_access_file(&safe_name, &ctx.device_id)
    {
        return (StatusCode::FORBIDDEN, "access_denied_for_device").into_response();
    }

    let stream_salt = random_bytes::<16>();
    let stream_key = derive_lancry1_key(&ctx.http_key, &stream_salt, &ctx.device_id);

    let encrypted_stream = futures_util::stream::unfold(
        (file, stream_key, stream_salt, 0u64, 0u8),
        |(mut f, skey, salt, mut chunk_idx, phase)| async move {
            if phase == 0 {
                let hdr = build_lancry1_header(&salt);
                return Some((
                    Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&hdr)),
                    (f, skey, salt, chunk_idx, 1),
                ));
            }
            if phase >= 2 {
                return None;
            }

            let mut buf = vec![0u8; LANCRY1_DEFAULT_CHUNK_SIZE];
            let mut filled = 0usize;
            while filled < buf.len() {
                match f.read(&mut buf[filled..]).await {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) => {
                        return Some((Err(e), (f, skey, salt, chunk_idx, 2)));
                    }
                }
            }

            if filled == 0 {
                let trailer = encrypt_lancry1_chunk(&skey, chunk_idx, true, &[]);
                Some((Ok(Bytes::from(trailer)), (f, skey, salt, chunk_idx, 2)))
            } else {
                let frame = encrypt_lancry1_chunk(&skey, chunk_idx, false, &buf[..filled]);
                chunk_idx += 1;
                Some((Ok(Bytes::from(frame)), (f, skey, salt, chunk_idx, 1)))
            }
        },
    );

    let mut resp = Response::new(Body::from_stream(encrypted_stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    resp
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HealthResponse {
    ok: bool,
    e2ee: bool,
    capabilities: Vec<&'static str>,
    permissions: PermissionStatus,
}

async fn api_health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        e2ee: true,
        capabilities: state.capabilities.registered_names(),
        permissions: check_input_permissions(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EncryptedPairRequest {
    device_id: String,
    client_pub_key: String,
    sealed: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EncryptedPairResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sealed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

async fn api_pair(
    State(state): State<Arc<AppState>>,
    Json(req): Json<EncryptedPairRequest>,
) -> (StatusCode, Json<EncryptedPairResponse>) {
    let now = unix_now_sec();
    let result = {
        let mut store = state.pairing.lock().expect("pairing lock");
        let host_fp = store.host_fingerprint();
        let res = store.redeem_encrypted_pair_request(
            &req.device_id,
            &req.client_pub_key,
            &req.sealed,
            now,
        );
        if res.is_ok() {
            // Immediately pre-issue a fresh ticket so Phone #2 / #3 can scan right away
            let _ = store.current_or_issue_ticket(now, 1800);
        }
        res.map(|(trusted, master_key)| (trusted, master_key, host_fp))
    };

    match result {
        Ok((trusted, master_key, host_fp)) => {
            let pair_s2c = derive_subkey(&master_key, b"", "lan-pair-s2c-v1");
            let inner = serde_json::json!({
                "deviceId": trusted.device_id,
                "deviceLabel": trusted.device_label,
                "hostFingerprint": host_fp,
                "capabilities": state.capabilities.registered_names(),
            });
            let plain = serde_json::to_vec(&inner).expect("pair resp json");
            let aad = format!("pair-resp-v1|{}", trusted.device_id);
            let sealed = seal_b64_token(&pair_s2c, aad.as_bytes(), &plain);
            (
                StatusCode::OK,
                Json(EncryptedPairResponse {
                    ok: true,
                    sealed: Some(sealed),
                    error: None,
                }),
            )
        }
        Err(err) => (
            StatusCode::UNAUTHORIZED,
            Json(EncryptedPairResponse {
                ok: false,
                sealed: None,
                error: Some(err.as_code()),
            }),
        ),
    }
}

async fn api_verify_session(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let path = "/api/session/verify";
    let Some(ctx) = authenticate_http_request(&state, &headers, "GET", path) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    seal_http_json_response(
        StatusCode::OK,
        &ctx,
        path,
        &serde_json::json!({
            "ok": true,
            "deviceId": ctx.device_id,
            "deviceLabel": ctx.device_label,
            "hostFingerprint": ctx.host_fingerprint,
            "capabilities": state.capabilities.registered_names(),
        }),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WsHandshakeAuthClaim {
    ts_ms: u64,
    conn_salt: String,
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let device_id = params.get("device").cloned().unwrap_or_default();
    let auth_b64 = params.get("auth").cloned().unwrap_or_default();
    if device_id.is_empty() || auth_b64.is_empty() {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    }

    let master_key = {
        let store = state.pairing.lock().expect("pairing lock");
        store
            .get_trusted_device(&device_id)
            .and_then(|d| d.master_key_bytes())
    };
    let Some(master_key) = master_key else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };

    let http_key = derive_subkey(&master_key, b"", "lan-http-v1");
    let aad = format!("ws-auth-v1|{device_id}");
    let Ok((nonce, plain)) = open_b64_token(&http_key, aad.as_bytes(), &auth_b64) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    let Ok(claim) = serde_json::from_slice::<WsHandshakeAuthClaim>(&plain) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    if state
        .replay_guard
        .verify_fresh_and_record(&device_id, nonce, claim.ts_ms, unix_now_ms())
        .is_err()
    {
        return (StatusCode::UNAUTHORIZED, "replayed_ws_handshake").into_response();
    }
    let Ok(salt_vec) = base64url_decode(&claim.conn_salt) else {
        return (StatusCode::UNAUTHORIZED, "invalid_conn_salt").into_response();
    };
    let Ok(conn_salt): Result<[u8; 16], _> = salt_vec.try_into() else {
        return (StatusCode::UNAUTHORIZED, "invalid_conn_salt").into_response();
    };

    let cipher = WsCipherSession::new_host(&master_key, &conn_salt);

    ws.max_message_size(32 * 1024 * 1024)
        .max_frame_size(32 * 1024 * 1024)
        .on_upgrade(move |socket| handle_control_session(socket, device_id, cipher, state))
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

async fn send_encrypted_ws(
    socket: &mut WebSocket,
    cipher: &mut WsCipherSession,
    kind: u8,
    payload: &[u8],
) -> bool {
    let wire = cipher.seal_frame(kind, payload);
    socket.send(Message::Binary(wire.into())).await.is_ok()
}

async fn handle_control_session(
    mut socket: WebSocket,
    device_id: String,
    mut cipher: WsCipherSession,
    state: Arc<AppState>,
) {
    let mut peer_rx = state.peers.subscribe();
    let _session_guard = ActiveSessionGuard::new(state.clone(), device_id.clone());
    let mut screen_guard = ScreenSubGuard::new(state.screen.clone());
    let mut screen_rx: Option<watch::Receiver<Option<Arc<ScreenFrame>>>> = None;

    // Push initial online peer roster over encrypted WS channel right on connection open
    if let Ok(init_peers) = serde_json::to_string(&PeerBusEvent::PeersUpdated {
        peers: state.collect_online_peers(),
    }) {
        if !send_encrypted_ws(&mut socket, &mut cipher, WS_KIND_TEXT, init_peers.as_bytes()).await {
            return;
        }
    }

    loop {
        tokio::select! {
            maybe_msg = socket.recv() => {
                let Some(Ok(msg)) = maybe_msg else {
                    break;
                };

                let still_trusted = {
                    let store = state.pairing.lock().expect("pairing lock");
                    store
                        .get_trusted_device(&device_id)
                        .and_then(|d| d.master_key_bytes())
                        .is_some()
                };
                if !still_trusted {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }

                match msg {
                    Message::Binary(wire_bytes) => {
                        let Ok((kind, plain)) = cipher.open_frame(&wire_bytes) else {
                            // Immediately drop session on tampered or replayed ciphertext
                            let _ = socket.send(Message::Close(None)).await;
                            break;
                        };

                        if kind == WS_KIND_BINARY {
                            let mut sink = state.sink.lock().expect("sink lock");
                            let _ = state.capabilities.handle_pointer_bytes(&plain, &mut **sink);
                        } else if kind == WS_KIND_TEXT {
                            let Ok(text) = std::str::from_utf8(&plain) else {
                                break;
                            };
                            match serde_json::from_str::<IncomingTextEnvelope>(text) {
                                Ok(IncomingTextEnvelope::Ping { r#type, ts }) if r#type == "ping" => {
                                    let pong = serde_json::json!({ "type": "pong", "ts": ts }).to_string();
                                    if !send_encrypted_ws(&mut socket, &mut cipher, WS_KIND_TEXT, pong.as_bytes()).await {
                                        break;
                                    }
                                }
                                Ok(IncomingTextEnvelope::Command(cmd)) => {
                                    let id = cmd.id.clone();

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
                                            if !send_encrypted_ws(&mut socket, &mut cipher, WS_KIND_TEXT, json.as_bytes()).await {
                                                break;
                                            }
                                        }
                                        if let Some(frame) = initial_frame {
                                            if !send_encrypted_ws(&mut socket, &mut cipher, WS_KIND_BINARY, &frame.wire_bytes).await {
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
                                        if !send_encrypted_ws(&mut socket, &mut cipher, WS_KIND_TEXT, json.as_bytes()).await {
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
                                    let _ = send_encrypted_ws(&mut socket, &mut cipher, WS_KIND_TEXT, err_msg.as_bytes()).await;
                                }
                            }
                        }
                    }
                    Message::Text(_) => {
                        // Unencrypted plaintext WS frames are strictly prohibited under E2EE
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            Some(frame) = wait_for_next_screen_frame(&mut screen_rx) => {
                if !send_encrypted_ws(&mut socket, &mut cipher, WS_KIND_BINARY, &frame.wire_bytes).await {
                    break;
                }
            }
            Ok(peer_ev) = peer_rx.recv() => {
                if peer_ev.should_deliver_to(&device_id) {
                    if let Ok(json) = serde_json::to_string(&peer_ev) {
                        if !send_encrypted_ws(&mut socket, &mut cipher, WS_KIND_TEXT, json.as_bytes()).await {
                            break;
                        }
                    }
                }
            }
        }
    }
}
