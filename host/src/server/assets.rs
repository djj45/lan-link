use super::AppState;
use axum::{
    extract::Path,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use std::sync::Arc;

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

const CRYPTO_MODULE_SIMD: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/remote/vendor/lan-crypto/lan_crypto_simd.wasm"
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
pub(super) const ASSET_IMAGE_TRANSFER_JS: &str =
    web_asset!("assets/capabilities/image_transfer.js");
const ASSET_FILES_JS: &str = web_asset!("assets/capabilities/files.js");
const ASSET_PEERS_JS: &str = web_asset!("assets/capabilities/peers.js");
const ASSET_COMPUTERS_JS: &str = web_asset!("assets/capabilities/computers.js");
const ASSET_TRANSFER_UI_JS: &str = web_asset!("assets/capabilities/transfer_ui.js");

pub(super) fn routes() -> Router<Arc<AppState>> {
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
        .route(
            "/vendor/lan-crypto/lan_crypto_simd.wasm",
            get(async || static_response("application/wasm", CRYPTO_MODULE_SIMD)),
        )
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
        "protocol/device.js" => Some(web_asset!("assets/protocol/device.js")),
        "protocol/session_client.js" => Some(ASSET_SESSION_CLIENT_JS),
        "protocol/session_store.js" => Some(ASSET_SESSION_STORE_JS),
        "protocol/channel.js" => Some(web_asset!("assets/protocol/channel.js")),
        "protocol/background_session.js" => {
            Some(web_asset!("assets/protocol/background_session.js"))
        }
        "protocol/session_worker.js" => Some(web_asset!("assets/protocol/session_worker.js")),
        "capabilities/registry.js" => Some(ASSET_REGISTRY_JS),
        "capabilities/touchpad.js" => Some(ASSET_TOUCHPAD_JS),
        "capabilities/keyboard.js" => Some(ASSET_KEYBOARD_JS),
        "capabilities/native_keyboard.js" => {
            Some(web_asset!("assets/capabilities/native_keyboard.js"))
        }
        "capabilities/deck.js" => Some(ASSET_DECK_JS),
        "capabilities/clipboard.js" => Some(ASSET_CLIPBOARD_JS),
        "capabilities/screen.js" => Some(ASSET_SCREEN_JS),
        "capabilities/screen_detail.js" => Some(web_asset!("assets/capabilities/screen_detail.js")),
        "capabilities/screen_magnifier.js" => {
            Some(web_asset!("assets/capabilities/screen_magnifier.js"))
        }
        "capabilities/bitmap_worker.js" => Some(web_asset!("assets/capabilities/bitmap_worker.js")),
        "capabilities/screen_surface.js" => {
            Some(web_asset!("assets/capabilities/screen_surface.js"))
        }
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
