mod console;
mod listener;
pub use listener::serve;
mod pair;
mod session;

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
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
use tokio::sync::{watch, Semaphore};
use zeroize::Zeroizing;

use crate::capabilities::{
    CapabilityError, CapabilityRegistry, Command, InputSink, MouseButton, PointerOp,
};
use crate::crypto::{
    base64url_decode, build_lancry1_header, derive_lancry1_key, derive_subkey,
    encrypt_lancry1_chunk, http_exchange_key, open_b64_token, random_bytes, seal_b64_token,
    ws_auth_key, CryptoError, Lancry1StreamDecryptor, ReplayGuard, WsCipherSession,
    LANCRY1_DEFAULT_CHUNK_SIZE, WS_KIND_BINARY, WS_KIND_TEXT,
};
use crate::file_transfer::{default_transfer_dir, FileTransferStore};
use crate::lan_join::{LanJoinHub, PollOutcome};
use crate::pairing::{unix_now_ms, unix_now_sec, Access, PairingStore};
use crate::peer_hub::{FileShareOrigin, OnlinePeerInfo, PeerBusEvent, PeerHub};
use crate::screen_stream::{
    check_screen_capture_permission, LogicalDisplayRect, ScreenFrame, ScreenQualityPreset,
    ScreenStreamConfig, ScreenStreamManager, TargetViewport,
};
use crate::transport::Mode;

macro_rules! web_asset {
    ($file:literal) => {
        include_str!(concat!(env!("OUT_DIR"), "/remote/", $file))
    };
}

const INDEX_HTML: &str = web_asset!("index.html");
const STYLES_CSS: &str = web_asset!("styles.css");
const MANIFEST_JSON: &str = web_asset!("manifest.webmanifest");

const CRYPTO_NOTICES: &str = web_asset!("vendor/lan-crypto/LICENSES.txt");
const CRYPTO_MODULE_JS: &str = web_asset!("vendor/lan-crypto/lan_crypto.js");
const CRYPTO_MODULE_WASM: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/remote/vendor/lan-crypto/lan_crypto_bg.wasm"
));

const ASSET_BOOTSTRAP_JS: &str = web_asset!("assets/bootstrap.js");
const ASSET_APP_JS: &str = web_asset!("assets/app.js");
const ASSET_CRYPTO_JS: &str = web_asset!("assets/protocol/crypto.js");
const ASSET_FRAMES_JS: &str = web_asset!("assets/protocol/frames.js");
const ASSET_SESSION_CLIENT_JS: &str = web_asset!("assets/protocol/session_client.js");
const ASSET_SESSION_STORE_JS: &str = web_asset!("assets/protocol/session_store.js");
const ASSET_REGISTRY_JS: &str = web_asset!("assets/capabilities/registry.js");
const ASSET_TOUCHPAD_JS: &str = web_asset!("assets/capabilities/touchpad.js");
const ASSET_KEYBOARD_JS: &str = web_asset!("assets/capabilities/keyboard.js");
const ASSET_DECK_JS: &str = web_asset!("assets/capabilities/deck.js");
const ASSET_CLIPBOARD_JS: &str = web_asset!("assets/capabilities/clipboard.js");
const ASSET_SCREEN_JS: &str = web_asset!("assets/capabilities/screen.js");
const ASSET_SCREEN_GESTURES_JS: &str = web_asset!("assets/capabilities/screen_gestures.js");
const ASSET_IMAGE_TRANSFER_JS: &str = web_asset!("assets/capabilities/image_transfer.js");
const ASSET_FILES_JS: &str = web_asset!("assets/capabilities/files.js");
const ASSET_PEERS_JS: &str = web_asset!("assets/capabilities/peers.js");
const ASSET_COMPUTERS_JS: &str = web_asset!("assets/capabilities/computers.js");
const ASSET_TRANSFER_UI_JS: &str = web_asset!("assets/capabilities/transfer_ui.js");

pub struct AppState {
    pub pairing: Mutex<PairingStore>,
    pub capabilities: CapabilityRegistry,
    pub sink: Mutex<Box<dyn InputSink + Send>>,
    // Updated only while holding the sink lock. A disconnection may only
    // release a button still held by that particular control session.
    drag_owner: Mutex<Option<String>>,
    pub screen: Arc<ScreenStreamManager>,
    pub files: FileTransferStore,
    pub peers: PeerHub,
    pub lan_join: LanJoinHub,
    pub replay_guard: ReplayGuard,
    pub epoch: String,
    pub port: u16,
    console_token: String,
    pairing_limits: pair::PairingLimits,
    handshake_slots: Arc<Semaphore>,
}

impl AppState {
    fn granted_capabilities(&self, access: Access) -> Vec<&'static str> {
        match access {
            Access::Control => self.capabilities.registered_names(),
            Access::Transfer => Vec::new(),
        }
    }

    pub fn new(
        pairing: PairingStore,
        capabilities: CapabilityRegistry,
        sink: Box<dyn InputSink + Send>,
    ) -> Arc<Self> {
        let rect = Arc::new(Mutex::new(None));
        let screen = Arc::new(ScreenStreamManager::new_headless_for_test(rect));
        let test_dir = std::env::temp_dir().join(format!(
            "lan_control_test_files_{}_{}",
            std::process::id(),
            crate::crypto::hex_encode(&random_bytes::<8>())
        ));
        Self::with_port_screen_and_files_inner(
            pairing,
            capabilities,
            sink,
            screen,
            FileTransferStore::new(test_dir),
            9845,
            true,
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
        Self::with_port_screen_and_files_inner(
            pairing,
            capabilities,
            sink,
            screen,
            files,
            port,
            false,
        )
    }

    fn with_port_screen_and_files_inner(
        mut pairing: PairingStore,
        capabilities: CapabilityRegistry,
        sink: Box<dyn InputSink + Send>,
        screen: Arc<ScreenStreamManager>,
        files: FileTransferStore,
        port: u16,
        allow_loopback_join: bool,
    ) -> Arc<Self> {
        let peers = PeerHub::with_directory(files.root_dir());
        pairing.reserve_unpaired_ids(peers.file_grant_participants());
        Arc::new(Self {
            pairing: Mutex::new(pairing),
            pairing_limits: pair::PairingLimits::new(),
            handshake_slots: Arc::new(Semaphore::new(4)),
            capabilities,
            sink: Mutex::new(sink),
            drag_owner: Mutex::new(None),
            screen,
            peers,
            lan_join: LanJoinHub::new(allow_loopback_join),
            files,
            replay_guard: ReplayGuard::new(),
            epoch: crate::crypto::base64url_encode(&random_bytes::<16>()),
            console_token: crate::crypto::base64url_encode(&random_bytes::<32>()),
            port,
        })
    }

    pub fn collect_online_peers(&self) -> Vec<OnlinePeerInfo> {
        let store = self.pairing.lock().expect("pairing lock");
        let mut peers: Vec<OnlinePeerInfo> = store
            .list_devices()
            .into_iter()
            .filter(|d| store.active_connections(&d.device_id) > 0)
            .map(|d| OnlinePeerInfo {
                device_id: d.device_id,
                device_label: d.device_label,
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
    addr.ip() == std::net::Ipv4Addr::LOCALHOST || addr.ip() == std::net::Ipv6Addr::LOCALHOST
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/styles.css", get(serve_styles))
        .route("/manifest.webmanifest", get(serve_manifest))
        .route("/assets/{*path}", get(serve_js_asset))
        .route(
            "/vendor/lan-crypto/LICENSES.txt",
            get(async || static_response("text/plain; charset=utf-8", CRYPTO_NOTICES)),
        )
        .route(
            "/vendor/lan-crypto/lan_crypto.js",
            get(async || {
                static_response("application/javascript; charset=utf-8", CRYPTO_MODULE_JS)
            }),
        )
        .route(
            "/vendor/lan-crypto/lan_crypto_bg.wasm",
            get(async || static_response("application/wasm", CRYPTO_MODULE_WASM)),
        )
        .route("/api/health", get(api_health))
        .route(
            "/api/pair",
            post(pair::api_pair).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/join/request",
            post(api_join_request).layer(DefaultBodyLimit::max(2048)),
        )
        .route(
            "/api/join/poll",
            post(api_join_poll).layer(DefaultBodyLimit::max(1024)),
        )
        .route("/api/session/epoch", get(api_session_epoch))
        .route(
            "/api/session/open",
            post(session::open).layer(DefaultBodyLimit::max(1024)),
        )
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
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            listener::guard,
        ))
        .merge(console::routes(state.clone()))
        .with_state(state)
}

fn static_response(content_type: &'static str, body: impl IntoResponse) -> Response {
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
        "bootstrap.js" => Some(ASSET_BOOTSTRAP_JS),
        "app.js" => Some(ASSET_APP_JS),
        "protocol/crypto.js" => Some(ASSET_CRYPTO_JS),
        "protocol/frames.js" => Some(ASSET_FRAMES_JS),
        "protocol/session_client.js" => Some(ASSET_SESSION_CLIENT_JS),
        "protocol/session_store.js" => Some(ASSET_SESSION_STORE_JS),
        "capabilities/registry.js" => Some(ASSET_REGISTRY_JS),
        "capabilities/touchpad.js" => Some(ASSET_TOUCHPAD_JS),
        "capabilities/keyboard.js" => Some(ASSET_KEYBOARD_JS),
        "capabilities/native_keyboard.js" => {
            Some(web_asset!("assets/capabilities/native_keyboard.js"))
        }
        "capabilities/deck.js" => Some(ASSET_DECK_JS),
        "capabilities/clipboard.js" => Some(ASSET_CLIPBOARD_JS),
        "capabilities/screen.js" => Some(ASSET_SCREEN_JS),
        "capabilities/diagnostics.js" => Some(web_asset!("assets/capabilities/diagnostics.js")),
        "capabilities/screen_gestures.js" => Some(ASSET_SCREEN_GESTURES_JS),
        "capabilities/files.js" => Some(ASSET_FILES_JS),
        "capabilities/image_transfer.js" => Some(ASSET_IMAGE_TRANSFER_JS),
        "capabilities/peers.js" => Some(ASSET_PEERS_JS),
        "capabilities/computers.js" => Some(ASSET_COMPUTERS_JS),
        "capabilities/transfer_ui.js" => Some(ASSET_TRANSFER_UI_JS),
        _ => None,
    };

    match asset {
        Some(js) => static_response("application/javascript; charset=utf-8", js),
        None => (StatusCode::NOT_FOUND, "asset not found").into_response(),
    }
}

// ============================================================================
// E2EE Authenticated & Encrypted Mobile HTTP Helpers
// ============================================================================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HttpAuthClaim {
    #[serde(default)]
    epoch: String,
    ts_ms: u64,
    method: String,
    path: String,
}

#[derive(Deserialize, Serialize)]
pub struct SealedEnvelope {
    pub sealed: String,
}

struct AuthenticatedDeviceContext {
    access: Access,
    device_id: String,
    device_label: String,
    exchange_key: Zeroizing<[u8; 32]>,
    revoked: watch::Receiver<()>,
    host_fingerprint: String,
}

type AuthFailure = (StatusCode, &'static str);
const UNTRUSTED: AuthFailure = (StatusCode::UNAUTHORIZED, "untrusted_session");

fn check_freshness(
    state: &AppState,
    device_id: &str,
    epoch: &str,
    nonce: [u8; 12],
    ts_ms: u64,
) -> Result<(), AuthFailure> {
    if epoch != state.epoch {
        return Err((StatusCode::CONFLICT, "host_epoch_changed"));
    }
    state
        .replay_guard
        .verify_fresh_and_record(device_id, nonce, ts_ms, unix_now_ms())
        .map_err(|e| match e {
            CryptoError::ReplayCacheFull => (StatusCode::TOO_MANY_REQUESTS, e.as_code()),
            _ => (StatusCode::CONFLICT, e.as_code()),
        })
}

fn authenticate_http_request(
    state: &AppState,
    headers: &HeaderMap,
    expected_method: &str,
    expected_path: &str,
) -> Result<AuthenticatedDeviceContext, AuthFailure> {
    let read = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(UNTRUSTED)
    };
    let device_id = read("x-lan-device")?;
    let auth_b64 = read("x-lan-auth")?;
    let sid = read("x-lan-session")?;
    let (access, device_label, http_key, host_fingerprint, revoked) = {
        let store = state.pairing.lock().expect("pairing lock");
        let dev = store.get_trusted_device(device_id).ok_or(UNTRUSTED)?;
        let (keys, revoked) = store.session_access(device_id, sid).ok_or(UNTRUSTED)?;
        (
            dev.access,
            dev.device_label.clone(),
            Zeroizing::new(*keys.http_key()),
            store.host_fingerprint(),
            revoked,
        )
    };
    let aad = format!("http-auth-v3|{device_id}|{sid}");
    let (nonce, plain) =
        open_b64_token(&http_key, aad.as_bytes(), auth_b64).map_err(|_| UNTRUSTED)?;
    let claim: HttpAuthClaim = serde_json::from_slice(&plain).map_err(|_| UNTRUSTED)?;
    if claim.method != expected_method || claim.path != expected_path {
        return Err(UNTRUSTED);
    }
    check_freshness(state, device_id, &claim.epoch, nonce, claim.ts_ms)?;

    // The authenticated header includes the unique request nonce, boot epoch,
    // timestamp, method and path. Both directions use this exchange only.
    let exchange_key = Zeroizing::new(http_exchange_key(&http_key, auth_b64));
    if revoked.has_changed().is_err() {
        return Err(UNTRUSTED);
    }
    Ok(AuthenticatedDeviceContext {
        access,
        revoked,
        device_id: device_id.to_owned(),
        device_label,
        exchange_key,
        host_fingerprint,
    })
}

fn open_sealed_http_json<T: DeserializeOwned>(
    ctx: &AuthenticatedDeviceContext,
    path: &str,
    env: &SealedEnvelope,
) -> Result<T, CryptoError> {
    let aad = format!("http-req-v2|{}|{path}", ctx.device_id);
    let (_nonce, plain) = open_b64_token(&ctx.exchange_key, aad.as_bytes(), &env.sealed)?;
    serde_json::from_slice(&plain).map_err(|_| CryptoError::InvalidEncoding)
}

fn seal_http_json_response<T: Serialize>(
    status: StatusCode,
    ctx: &AuthenticatedDeviceContext,
    path: &str,
    payload: &T,
) -> Response {
    if ctx.revoked.has_changed().is_err() {
        return UNTRUSTED.into_response();
    }
    let plain = serde_json::to_vec(payload).expect("serialize response");
    let aad = format!("http-resp-v2|{}|{path}", ctx.device_id);
    let sealed = seal_b64_token(&ctx.exchange_key, aad.as_bytes(), &plain);
    (status, Json(SealedEnvelope { sealed })).into_response()
}

async fn api_peers_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let path = "/api/peers";
    let ctx = match authenticate_http_request(&state, &headers, "GET", path) {
        Ok(ctx) => ctx,
        Err(err) => return err.into_response(),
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
    let ctx = match authenticate_http_request(&state, &headers, "POST", path) {
        Ok(ctx) => ctx,
        Err(err) => return err.into_response(),
    };
    let Ok(req) = open_sealed_http_json::<RenameDeviceRequest>(&ctx, path, &env) else {
        return (StatusCode::BAD_REQUEST, "decryption_failed").into_response();
    };
    let updated = {
        let mut store = state.pairing.lock().expect("pairing lock");
        if ctx.revoked.has_changed().is_err() {
            return UNTRUSTED.into_response();
        }
        store.rename_device(&ctx.device_id, &req.label)
    };
    let new_label = match updated {
        Ok(Some(label)) => label,
        Ok(None) => return (StatusCode::BAD_REQUEST, "invalid_label").into_response(),
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "state_save_failed").into_response(),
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
    target: String,
    text: String,
}

async fn api_peers_send_text(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(env): Json<SealedEnvelope>,
) -> Response {
    let path = "/api/peers/text";
    let ctx = match authenticate_http_request(&state, &headers, "POST", path) {
        Ok(ctx) => ctx,
        Err(err) => return err.into_response(),
    };
    let Ok(req) = open_sealed_http_json::<SendPeerTextRequest>(&ctx, path, &env) else {
        return (StatusCode::BAD_REQUEST, "decryption_failed").into_response();
    };
    if req.text.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "empty_text").into_response();
    }
    if ctx.revoked.has_changed().is_err() {
        return UNTRUSTED.into_response();
    }
    if req.target != "all"
        && (req.target == "host"
            || req.target == ctx.device_id
            || state
                .pairing
                .lock()
                .expect("pairing lock")
                .active_connections(&req.target)
                == 0)
    {
        return (StatusCode::BAD_REQUEST, "invalid_recipient").into_response();
    }
    state.peers.send_peer_text(
        ctx.device_id.clone(),
        ctx.device_label.clone(),
        Some(req.target),
        req.text,
    );
    seal_http_json_response(
        StatusCode::OK,
        &ctx,
        path,
        &serde_json::json!({ "ok": true }),
    )
}

async fn api_files_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let path = "/api/files/list";
    let ctx = match authenticate_http_request(&state, &headers, "GET", path) {
        Ok(ctx) => ctx,
        Err(err) => return err.into_response(),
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
    target: String,
}

async fn api_files_upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
    body: Body,
) -> Response {
    let path = "/api/files/upload";
    let ctx = match authenticate_http_request(&state, &headers, "POST", path) {
        Ok(ctx) => ctx,
        Err(err) => return err.into_response(),
    };
    let Some(meta_b64) = params.get("meta") else {
        return (StatusCode::BAD_REQUEST, "missing_encrypted_meta").into_response();
    };
    let meta_aad = format!("file-upload-meta-v2|{}", ctx.device_id);
    let Ok((_meta_nonce, meta_plain)) =
        open_b64_token(&ctx.exchange_key, meta_aad.as_bytes(), meta_b64)
    else {
        return (StatusCode::BAD_REQUEST, "invalid_encrypted_meta").into_response();
    };
    let Ok(upload_meta) = serde_json::from_slice::<EncryptedUploadMeta>(&meta_plain) else {
        return (StatusCode::BAD_REQUEST, "malformed_upload_meta").into_response();
    };

    // Only the explicit "all" destination grants access to every phone.
    let (target_param, target_label) = match upload_meta.target.as_str() {
        "all" => (None, None),
        "host" => (Some(upload_meta.target), Some("💻 电脑端".to_string())),
        id => {
            let store = state.pairing.lock().expect("pairing lock");
            let Some(label) = store.device_label(id) else {
                return (StatusCode::BAD_REQUEST, "invalid_recipient").into_response();
            };
            (Some(upload_meta.target), Some(label))
        }
    };

    let raw_stream = body.into_data_stream();
    let upload_key = derive_subkey(&ctx.exchange_key, meta_b64.as_bytes(), "lan-file-upload-v2");
    let decryptor = Lancry1StreamDecryptor::new(upload_key, ctx.device_id.clone());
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
                        return Some((Err(net_err.to_string()), (net_stream, dec, pending, done)));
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

    let mut revoked = ctx.revoked.clone();
    let saved = tokio::select! {
        biased;
        _ = revoked.changed() => return UNTRUSTED.into_response(),
        result = state.files.save_stream(&upload_meta.name, Box::pin(decrypted_stream)) => result,
    };
    match saved {
        Ok(entry) => {
            if revoked.has_changed().is_err() {
                return UNTRUSTED.into_response();
            }
            if state
                .peers
                .record_and_announce_file(
                    entry.clone(),
                    FileShareOrigin {
                        from_device_id: ctx.device_id.clone(),
                        from_label: ctx.device_label.clone(),
                        target_device_id: target_param,
                        target_label,
                    },
                )
                .is_err()
            {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "file_permissions_unavailable",
                )
                    .into_response();
            }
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
    let ctx = match authenticate_http_request(&state, &headers, "POST", path) {
        Ok(ctx) => ctx,
        Err(err) => return err.into_response(),
    };
    let Ok(req) = open_sealed_http_json::<EncryptedDownloadRequest>(&ctx, path, &env) else {
        return (StatusCode::BAD_REQUEST, "decryption_failed").into_response();
    };

    let missing = || (StatusCode::NOT_FOUND, "file_not_found").into_response();
    if !state
        .peers
        .can_device_access_file(&req.name, &ctx.device_id)
    {
        return missing();
    }
    let Ok((safe_name, _, file)) = state.files.open_for_download(&req.name).await else {
        return missing();
    };
    let Ok(meta) = file.metadata().await else {
        return missing();
    };
    if !state
        .peers
        .permits_open_file(&safe_name, &ctx.device_id, &meta, &file)
    {
        return missing();
    }

    let stream_salt = random_bytes::<16>();
    let download_key = Zeroizing::new(derive_subkey(
        &ctx.exchange_key,
        req.name.as_bytes(),
        "lan-file-download-v2",
    ));
    let stream_key = Zeroizing::new(derive_lancry1_key(
        &download_key,
        &stream_salt,
        &ctx.device_id,
    ));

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

    let mut revoked = ctx.revoked;
    let encrypted_stream = encrypted_stream.take_until(async move {
        let _ = revoked.changed().await;
    });
    let mut resp = Response::new(Body::from_stream(encrypted_stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    resp
}

async fn api_health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true, "e2ee": true }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IncomingJoinRequestBody {
    requester_name: String,
    requester_pub_key: String,
    client_nonce: String,
}

async fn api_join_request(
    State(state): State<Arc<AppState>>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    Json(req): Json<IncomingJoinRequestBody>,
) -> Response {
    let (mode, host_secret, host_pub) = {
        let store = state.pairing.lock().expect("pairing lock");
        (
            store.mode(),
            store.host_secret_key_copy(),
            store.host_public_key(),
        )
    };
    if mode != Mode::Http {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "ok": false, "error": "https_mode_unsupported" })),
        )
            .into_response();
    }
    let now = unix_now_sec();
    match state.lan_join.receive_request(
        peer.ip(),
        &req.requester_name,
        &req.requester_pub_key,
        &req.client_nonce,
        &host_secret,
        &host_pub,
        now,
    ) {
        Ok(accepted) => ([(header::CACHE_CONTROL, "no-store")], Json(accepted)).into_response(),
        Err(reason) => (
            reason.status_code(),
            Json(serde_json::json!({ "ok": false, "error": reason.as_code() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IncomingJoinPollBody {
    request_id: String,
    poll_token: String,
}

async fn api_join_poll(
    State(state): State<Arc<AppState>>,
    Json(req): Json<IncomingJoinPollBody>,
) -> Response {
    let now = unix_now_sec();
    match state
        .lan_join
        .poll_incoming(&req.request_id, &req.poll_token, now)
    {
        PollOutcome::Pending => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({ "ok": true, "status": "pending" })),
        )
            .into_response(),
        PollOutcome::Rejected => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({ "ok": true, "status": "rejected" })),
        )
            .into_response(),
        PollOutcome::Approved(sealed) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({ "ok": true, "status": "approved", "sealed": sealed })),
        )
            .into_response(),
        PollOutcome::NotFound => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "request_not_found" })),
        )
            .into_response(),
    }
}

async fn api_session_epoch(State(state): State<Arc<AppState>>) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], state.epoch.clone()).into_response()
}

async fn api_verify_session(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    // A still-open v2 page treats 401 as revocation and deletes the stored
    // pairing before the user can refresh. Never accept a legacy token.
    if !headers.contains_key("x-lan-session")
        && headers.contains_key("x-lan-device")
        && headers.contains_key("x-lan-auth")
    {
        return (
            StatusCode::UPGRADE_REQUIRED,
            [
                (header::UPGRADE, "lan-control/3"),
                (header::CONNECTION, "Upgrade"),
            ],
            "reload_required",
        )
            .into_response();
    }
    let path = "/api/session/verify";
    let ctx = match authenticate_http_request(&state, &headers, "GET", path) {
        Ok(ctx) => ctx,
        Err(err) => return err.into_response(),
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
            "hostPlatform": std::env::consts::OS,
            "access": ctx.access,
            "capabilities": state.granted_capabilities(ctx.access),
        }),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WsHandshakeAuthClaim {
    epoch: String,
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

    let Some(sid) = params.get("sid") else {
        return UNTRUSTED.into_response();
    };
    let (ws_key, revoked, access) = {
        let store = state.pairing.lock().expect("pairing lock");
        let Some(device) = store.get_trusted_device(&device_id) else {
            return UNTRUSTED.into_response();
        };
        let Some((keys, revoked)) = store.session_access(&device_id, sid) else {
            return UNTRUSTED.into_response();
        };
        (Zeroizing::new(*keys.ws_key()), revoked, device.access)
    };
    let auth_key = Zeroizing::new(ws_auth_key(&ws_key));
    let aad = format!("ws-auth-v3|{device_id}|{sid}");
    let Ok((nonce, plain)) = open_b64_token(&auth_key, aad.as_bytes(), &auth_b64) else {
        return UNTRUSTED.into_response();
    };
    let Ok(claim) = serde_json::from_slice::<WsHandshakeAuthClaim>(&plain) else {
        return (StatusCode::UNAUTHORIZED, "untrusted_session").into_response();
    };
    if let Err(err) = check_freshness(&state, &device_id, &claim.epoch, nonce, claim.ts_ms) {
        return err.into_response();
    }
    let Ok(salt_vec) = base64url_decode(&claim.conn_salt) else {
        return (StatusCode::UNAUTHORIZED, "invalid_conn_salt").into_response();
    };
    let Ok(conn_salt): Result<[u8; 16], _> = salt_vec.try_into() else {
        return (StatusCode::UNAUTHORIZED, "invalid_conn_salt").into_response();
    };

    if !state
        .pairing
        .lock()
        .expect("pairing lock")
        .claim_control(&device_id, sid)
    {
        return UNTRUSTED.into_response();
    }
    let presence = PresenceGuard {
        state: state.clone(),
        device: device_id.clone(),
        sid: sid.clone(),
    };
    let cipher = WsCipherSession::new_host(&ws_key, &conn_salt);

    ws.max_message_size(32 * 1024 * 1024)
        .max_frame_size(32 * 1024 * 1024)
        .on_upgrade(move |socket| {
            handle_control_session(socket, device_id, cipher, state, revoked, presence, access)
        })
}

#[derive(Deserialize)]
#[serde(untagged)]
enum IncomingTextEnvelope {
    Ping { r#type: String, ts: u64 },
    ScreenAck { r#type: String, seq: u32 },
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
        CapabilityError::Unavailable(resource) => format!("unavailable:{resource}"),
        CapabilityError::InvalidArgument(msg) => format!("invalid_argument:{msg}"),
    }
}

// Also released if the WebSocket upgrade itself fails.
struct PresenceGuard {
    state: Arc<AppState>,
    device: String,
    sid: String,
}

impl PresenceGuard {
    fn track_drag(&self, cmd: &Command) {
        if cmd.cap != "pointer" {
            return;
        }
        let held = match cmd.action.as_str() {
            "drag_lock" => cmd.args.get("active").is_some_and(|value| value == "true"),
            "drag_norm" => match cmd.args.get("phase").map(String::as_str) {
                Some("start") => true,
                Some("end") => false,
                _ => return,
            },
            "click" | "tap_norm" if cmd.args.get("button").is_none_or(|value| value == "left") => {
                false
            }
            _ => return,
        };
        *self.state.drag_owner.lock().expect("drag lock") = held.then(|| self.sid.clone());
    }
}

impl Drop for PresenceGuard {
    fn drop(&mut self) {
        {
            let mut sink = self.state.sink.lock().expect("sink lock");
            let mut owner = self.state.drag_owner.lock().expect("drag lock");
            if owner.as_ref() == Some(&self.sid) {
                sink.set_mouse_button(MouseButton::Left, false);
                *owner = None;
            }
        }
        self.state
            .pairing
            .lock()
            .expect("pairing lock")
            .remove_session(&self.device, &self.sid, false);
        self.state
            .peers
            .notify_peers_updated(self.state.collect_online_peers());
    }
}

struct ScreenSubGuard {
    screen: Arc<ScreenStreamManager>,
    viewer: Option<u64>,
}

impl ScreenSubGuard {
    fn new(screen: Arc<ScreenStreamManager>) -> Self {
        Self {
            screen,
            viewer: None,
        }
    }

    fn subscribe_or_update(
        &mut self,
        cfg: ScreenStreamConfig,
        viewport: Option<TargetViewport>,
        rx_slot: &mut Option<watch::Receiver<Option<Arc<ScreenFrame>>>>,
    ) {
        if let Some(id) = self.viewer {
            self.screen.update_viewer(Some(id), cfg, viewport);
        } else {
            let (id, rx) = self.screen.subscribe_viewer(cfg, viewport);
            *rx_slot = Some(rx);
            self.viewer = Some(id);
        }
    }

    fn unsubscribe(&mut self, rx_slot: &mut Option<watch::Receiver<Option<Arc<ScreenFrame>>>>) {
        self.release();
        *rx_slot = None;
    }

    fn release(&mut self) {
        if let Some(id) = self.viewer.take() {
            self.screen.remove_viewer(Some(id));
        }
    }
}

impl Drop for ScreenSubGuard {
    fn drop(&mut self) {
        self.release();
    }
}

const SCREEN_MAX_IN_FLIGHT_NATIVE: usize = 2;
const SCREEN_MAX_IN_FLIGHT_SCALED: usize = 3;
const SCREEN_ACK_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1200);

struct ScreenFlowControl {
    enabled: bool,
    max_in_flight: usize,
    pending: VecDeque<(u32, std::time::Instant)>,
}

impl Default for ScreenFlowControl {
    fn default() -> Self {
        Self {
            enabled: false,
            max_in_flight: SCREEN_MAX_IN_FLIGHT_NATIVE,
            pending: VecDeque::new(),
        }
    }
}

impl ScreenFlowControl {
    fn reset(&mut self, enabled: bool, preset: ScreenQualityPreset) {
        self.enabled = enabled;
        self.max_in_flight = match preset {
            ScreenQualityPreset::Native => SCREEN_MAX_IN_FLIGHT_NATIVE,
            ScreenQualityPreset::Hd | ScreenQualityPreset::Balanced | ScreenQualityPreset::Eco => {
                SCREEN_MAX_IN_FLIGHT_SCALED
            }
        };
        self.pending.clear();
    }

    fn can_send(&self, now: std::time::Instant) -> bool {
        !self.enabled
            || self.pending.len() < self.max_in_flight
            || self.pending.front().is_some_and(|(_, sent_at)| {
                now.saturating_duration_since(*sent_at) >= SCREEN_ACK_STALL_TIMEOUT
            })
    }

    fn stall_deadline(&self) -> Option<tokio::time::Instant> {
        if !self.enabled || self.pending.len() < self.max_in_flight {
            return None;
        }
        self.pending
            .front()
            .map(|(_, sent_at)| tokio::time::Instant::from_std(*sent_at + SCREEN_ACK_STALL_TIMEOUT))
    }

    fn on_sent(&mut self, seq: u32, now: std::time::Instant) {
        if !self.enabled {
            return;
        }
        while self.pending.len() >= self.max_in_flight {
            self.pending.pop_front();
        }
        self.pending.push_back((seq, now));
    }

    fn on_ack(&mut self, seq: u32) {
        if !self.enabled {
            return;
        }
        if let Some(pos) = self.pending.iter().position(|(s, _)| *s == seq) {
            self.pending.drain(..=pos);
        }
    }
}

async fn wait_for_next_screen_frame(
    rx_opt: &mut Option<watch::Receiver<Option<Arc<ScreenFrame>>>>,
    flow: &ScreenFlowControl,
) -> Option<Arc<ScreenFrame>> {
    let Some(rx) = rx_opt else {
        return std::future::pending().await;
    };
    if !flow.can_send(std::time::Instant::now()) {
        if let Some(deadline) = flow.stall_deadline() {
            tokio::time::sleep_until(deadline).await;
        }
    }
    if rx.changed().await.is_ok() {
        rx.borrow_and_update().clone()
    } else {
        std::future::pending().await
    }
}

async fn send_encrypted_ws(
    revoked: &mut watch::Receiver<()>,
    socket: &mut WebSocket,
    cipher: &mut WsCipherSession,
    kind: u8,
    payload: &[u8],
) -> bool {
    let wire = cipher.seal_frame(kind, payload);
    tokio::select! {
        biased;
        _ = revoked.changed() => false,
        result = tokio::time::timeout(std::time::Duration::from_secs(30),
            socket.send(Message::Binary(wire.into()))) => matches!(result, Ok(Ok(()))),
    }
}

async fn handle_control_session(
    mut socket: WebSocket,
    device_id: String,
    mut cipher: WsCipherSession,
    state: Arc<AppState>,
    mut revoked: watch::Receiver<()>,
    presence: PresenceGuard,
    access: Access,
) {
    state
        .peers
        .notify_peers_updated(state.collect_online_peers());
    let mut peer_rx = state.peers.subscribe();
    let mut screen_guard = ScreenSubGuard::new(state.screen.clone());
    let mut screen_rx: Option<watch::Receiver<Option<Arc<ScreenFrame>>>> = None;
    let mut screen_flow = ScreenFlowControl::default();

    // Push initial online peer roster over encrypted WS channel right on connection open
    if let Ok(init_peers) = serde_json::to_string(&PeerBusEvent::PeersUpdated {
        peers: state.collect_online_peers(),
    }) {
        if !send_encrypted_ws(
            &mut revoked,
            &mut socket,
            &mut cipher,
            WS_KIND_TEXT,
            init_peers.as_bytes(),
        )
        .await
        {
            return;
        }
    }

    // Sleeping phones can lose connectivity without a TCP close. Reconnect
    // with a fresh handshake after 90 seconds without authenticated input.
    const IDLE: std::time::Duration = std::time::Duration::from_secs(90);
    let idle = tokio::time::sleep(IDLE);
    tokio::pin!(idle);
    loop {
        tokio::select! {
            biased;
            _ = &mut idle => break,
            _ = revoked.changed() => break,
            maybe_msg = socket.recv() => {
                let Some(Ok(msg)) = maybe_msg else {
                    break;
                };

                if revoked.has_changed().is_err() { break; }

                match msg {
                    Message::Binary(wire_bytes) => {
                        let Ok((kind, plain)) = cipher.open_frame(&wire_bytes) else {
                            // Immediately drop session on tampered or replayed ciphertext
                            let _ = socket.send(Message::Close(None)).await;
                            break;
                        };

                        idle.as_mut().reset(tokio::time::Instant::now() + IDLE);
                        if kind == WS_KIND_BINARY {
                            if access != Access::Control { continue; }
                            if plain.first() == Some(&(PointerOp::MoveAbsolute as u8))
                                && !screen_rx.as_ref().is_some_and(|rx| rx.borrow().is_some()) {
                                continue;
                            }
                            let mut sink = state.sink.lock().expect("sink lock");
                            if revoked.has_changed().is_err() { break; }
                            let _ = state.capabilities.handle_pointer_bytes(&plain, &mut **sink);
                        } else if kind == WS_KIND_TEXT {
                            let Ok(text) = std::str::from_utf8(&plain) else {
                                break;
                            };
                            match serde_json::from_str::<IncomingTextEnvelope>(text) {
                                Ok(IncomingTextEnvelope::Ping { r#type, ts }) if r#type == "ping" => {
                                    let pong = serde_json::json!({ "type": "pong", "ts": ts }).to_string();
                                    if !send_encrypted_ws(&mut revoked, &mut socket, &mut cipher, WS_KIND_TEXT, pong.as_bytes()).await {
                                        break;
                                    }
                                }
                                Ok(IncomingTextEnvelope::ScreenAck { r#type, seq }) if r#type == "screen_ack" => {
                                    screen_flow.on_ack(seq);
                                }
                                Ok(IncomingTextEnvelope::Command(cmd)) => {
                                    let id = cmd.id.clone();
                                    // Guard every command, including screen subscriptions
                                    // which bypass the capability registry.
                                    if access != Access::Control {
                                        let denied = serde_json::json!({
                                            "id":id, "ok":false, "error":"transfer_only"
                                        }).to_string();
                                        if !send_encrypted_ws(&mut revoked, &mut socket, &mut cipher, WS_KIND_TEXT, denied.as_bytes()).await {
                                            break;
                                        }
                                        continue;
                                    }

                                    if cmd.cap == "screen" && (cmd.action == "subscribe" || cmd.action == "unsubscribe") {
                                        let mut initial_frame: Option<Arc<ScreenFrame>> = None;
                                        if cmd.action == "subscribe" {
                                            let was_subscribed = screen_guard.viewer.is_some();
                                            let (cfg, vp, flow_ack) = ScreenStreamConfig::from_subscribe_args(&cmd.args);
                                            screen_flow.reset(flow_ack, cfg.preset);
                                            if cmd.args.get("queue").is_some_and(|v| v == "latest") {
                                                screen_flow.max_in_flight = 1;
                                            }
                                            screen_guard.subscribe_or_update(cfg, vp, &mut screen_rx);
                                            if !was_subscribed {
                                                if let Some(rx) = &mut screen_rx {
                                                    initial_frame = rx.borrow_and_update().clone();
                                                }
                                            }
                                        } else {
                                            screen_flow.reset(false, ScreenQualityPreset::Native);
                                            screen_guard.unsubscribe(&mut screen_rx);
                                        }

                                        let status_json = serde_json::json!({
                                            "subscribed": screen_guard.viewer.is_some(),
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
                                            if !send_encrypted_ws(&mut revoked, &mut socket, &mut cipher, WS_KIND_TEXT, json.as_bytes()).await {
                                                break;
                                            }
                                        }
                                        if let Some(frame) = initial_frame {
                                            screen_flow.on_sent(frame.seq, std::time::Instant::now());
                                            if !send_encrypted_ws(&mut revoked, &mut socket, &mut cipher, WS_KIND_BINARY, &frame.wire_bytes).await {
                                                break;
                                            }
                                        }
                                        continue;
                                    }

                                    let dispatch_res = {
                                        let mut sink = state.sink.lock().expect("sink lock");
                                        if revoked.has_changed().is_err() { break; }
                                        let result = state.capabilities.dispatch(&cmd, &mut **sink);
                                        if result.is_ok() { presence.track_drag(&cmd); }
                                        result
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
                                        if !send_encrypted_ws(&mut revoked, &mut socket, &mut cipher, WS_KIND_TEXT, json.as_bytes()).await {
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
                                    let _ = send_encrypted_ws(&mut revoked, &mut socket, &mut cipher, WS_KIND_TEXT, err_msg.as_bytes()).await;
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
            Ok(peer_ev) = peer_rx.recv() => {
                if peer_ev.should_deliver_to(&device_id) {
                    if let Ok(json) = serde_json::to_string(&peer_ev) {
                        if !send_encrypted_ws(&mut revoked, &mut socket, &mut cipher, WS_KIND_TEXT, json.as_bytes()).await {
                            break;
                        }
                    }
                }
            }
            frame = wait_for_next_screen_frame(&mut screen_rx, &screen_flow) => {
                let (kind, bytes, sent_seq) = match &frame {
                    Some(frame) => (WS_KIND_BINARY, frame.wire_bytes.as_slice(), Some(frame.seq)),
                    None if cfg!(windows) => {
                        screen_flow.pending.clear();
                        (WS_KIND_TEXT, br#"{"type":"screen_unavailable"}"#.as_slice(), None)
                    }
                    None => continue,
                };
                if let Some(seq) = sent_seq {
                    screen_flow.on_sent(seq, std::time::Instant::now());
                }
                if !send_encrypted_ws(&mut revoked, &mut socket, &mut cipher, kind, bytes).await {
                    break;
                }
            }
        }
    }
    if revoked.has_changed().is_err() {
        drop(screen_guard);
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(250),
            socket.send(Message::Close(None)),
        )
        .await;
    }
}
