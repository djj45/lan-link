use super::{is_loopback_peer, AppState};
use crate::{
    crypto::{base64url_encode, random_bytes},
    file_transfer::SharedFileEntry,
    lan_join::{
        discover_lan_hosts, OutgoingJoinView, PendingJoinView, APPROVED_TICKET_TTL_SEC,
        DISCOVERY_UDP_PORT,
    },
    net_discovery::discover_system_lan_candidates,
    os_input::{check_input_permissions, PermissionStatus},
    pairing::{unix_now_sec, Access},
    peer_hub::FileShareOrigin,
    qr::render_svg_qr,
    screen_stream::request_screen_capture_permission,
    transport::{Mode, TlsDetails},
};
use axum::{
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, Query, Request, State},
    http::{header, Method, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, sync::Arc};

pub(super) fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/host", get(serve_host_console))
        .route("/api/host/status", get(api_host_status))
        .route("/api/host/ticket", post(api_host_refresh_ticket))
        .route(
            "/api/host/mode",
            post(api_host_mode).layer(DefaultBodyLimit::max(128)),
        )
        .route("/api/host/ca", get(api_host_ca))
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
        .route(
            "/api/host/files/image",
            post(api_host_image).layer(DefaultBodyLimit::max(2048)),
        )
        .route(
            "/api/host/lan-join/window",
            post(api_host_lan_join_window).layer(DefaultBodyLimit::max(128)),
        )
        .route(
            "/api/host/lan-join/decision",
            post(api_host_lan_join_decision).layer(DefaultBodyLimit::max(512)),
        )
        .route(
            "/api/host/lan-join/discover",
            post(api_host_lan_join_discover),
        )
        .route(
            "/api/host/lan-join/request",
            post(api_host_lan_join_request).layer(DefaultBodyLimit::max(512)),
        )
        .route(
            "/api/host/lan-join/outgoing",
            get(api_host_lan_join_outgoing),
        )
        .route("/api/host/lan-join/cancel", post(api_host_lan_join_cancel))
        .route_layer(middleware::from_fn_with_state(state, guard))
}

async fn guard(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    let deny = || (StatusCode::FORBIDDEN, "console_access_denied").into_response();
    if !is_loopback_peer(peer)
        || headers.get_all(header::HOST).iter().count() != 1
        || headers.get_all(header::ORIGIN).iter().count() > 1
        || headers.get_all("x-console-token").iter().count() > 1
        || headers.get_all("sec-fetch-site").iter().count() > 1
        || request
            .extensions()
            .get::<super::listener::TlsAuthority>()
            .is_some()
    {
        return deny();
    }
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return deny();
    };
    let allowed = ["127.0.0.1", "localhost", "[::1]"].iter().any(|name| {
        host.eq_ignore_ascii_case(&format!("{name}:{}", state.port))
            || (state.port == 80 && host.eq_ignore_ascii_case(name))
    });
    if !allowed {
        return deny();
    }
    let page = request.uri().path() == "/host";
    let origin = format!("http://{host}");
    match headers.get(header::ORIGIN) {
        Some(value) if value != origin.as_str() => return deny(),
        None if request.method() == Method::POST => return deny(),
        _ => {}
    }
    if let Some(site) = headers.get("sec-fetch-site") {
        if site != "same-origin" && !(page && site == "none") {
            return deny();
        }
    }
    if !page {
        let Some(token) = headers.get("x-console-token") else {
            return deny();
        };
        if token != state.console_token.as_str() {
            return (StatusCode::FORBIDDEN, "console_token_expired").into_response();
        }
    }
    let mut response = next.run(request).await;
    let h = response.headers_mut();
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    h.insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
    h.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    h.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    response
}

async fn serve_host_console(State(state): State<Arc<AppState>>) -> Response {
    let nonce = base64url_encode(&random_bytes::<18>());
    let html = include_str!("../host_console.html")
        .replace(
            "__IMAGE_TRANSFER_JS__",
            super::assets::ASSET_IMAGE_TRANSFER_JS,
        )
        .replace("__CONSOLE_TOKEN__", &state.console_token)
        .replace("__SCRIPT_NONCE__", &nonce);
    let csp = format!("default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data: blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'");
    ([(header::CONTENT_SECURITY_POLICY, csp)], Html(html)).into_response()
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
    access: Access,
    mode: Mode,
    device_id: String,
    device_label: String,
    paired_at_sec: u64,
    online: bool,
    active_connections: usize,
    screen_connections: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HostConsoleStatusResponse {
    mode: Mode,
    tls: Option<TlsDetails>,
    ok: bool,
    port: u16,
    e2ee_enabled: bool,
    host_fingerprint: String,
    ticket_code: String,
    ticket_access: Access,
    ticket_expires_at_sec: u64,
    permissions: PermissionStatus,
    screen_subscribers: usize,
    #[cfg(windows)]
    screen_motion: crate::screen_stream::MotionStats,
    files_dir: String,
    files: Vec<SharedFileEntry>,
    nics: Vec<HostNicOption>,
    devices: Vec<HostDeviceView>,
    host_name: String,
    lan_join_open: bool,
    lan_join_expires_at_sec: Option<u64>,
    pending_join_requests: Vec<PendingJoinView>,
    outgoing_join: Option<OutgoingJoinView>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshTicket {
    access: Option<Access>,
}

async fn build_host_status_payload(
    state: &AppState,
    refresh: Option<RefreshTicket>,
) -> HostConsoleStatusResponse {
    let now = unix_now_sec();
    let (screen_subscribers, viewers) = state.screen.viewer_counts();
    let (ticket, devices, host_fp, links, policy) = {
        let mut store = state.pairing.lock().expect("pairing lock");
        let t = if let Some(refresh) = refresh {
            if let Some(access) = refresh.access {
                store.set_ticket_access(access);
            }
            store.issue_random_ticket(now, 1800)
        } else {
            store.current_or_issue_ticket(now, 1800)
        };
        let devices = store
            .list_devices()
            .into_iter()
            .map(|d| {
                let count = store.active_connections(&d.device_id);
                HostDeviceView {
                    access: d.access,
                    mode: d.mode,
                    screen_connections: viewers.get(&d.device_id).copied().unwrap_or_default(),
                    device_id: d.device_id,
                    device_label: d.device_label,
                    paired_at_sec: d.paired_at_sec,
                    online: count > 0,
                    active_connections: count,
                }
            })
            .collect();
        let links = store.pairing_links(state.port, &t.code);
        (
            t,
            devices,
            store.host_fingerprint(),
            links,
            store.transport.current(),
        )
    };

    let nics = links
        .into_iter()
        .map(|(interface_name, ip, url)| HostNicOption {
            interface_name,
            ip,
            qr_svg: render_svg_qr(&url).unwrap_or_default(),
            pairing_url: url,
        })
        .collect();

    let files = state.files.list_files().await.unwrap_or_default();
    let files_dir = state.files.root_dir().display().to_string();

    let lan_join_expires_at_sec = state.lan_join.window_expires_at(now);
    let pending_join_requests = state.lan_join.list_pending(now);
    let outgoing_join = state.lan_join.outgoing_view(now);

    HostConsoleStatusResponse {
        mode: policy.mode(),
        tls: policy.details(),
        ok: true,
        port: state.port,
        e2ee_enabled: true,
        host_fingerprint: host_fp,
        ticket_code: ticket.code,
        ticket_access: ticket.access,
        ticket_expires_at_sec: ticket.expires_at_sec,
        permissions: check_input_permissions(),
        screen_subscribers,
        #[cfg(windows)]
        screen_motion: state.screen.motion_stats(),
        files_dir,
        files,
        nics,
        devices,
        host_name: state.lan_join.host_name().to_owned(),
        lan_join_open: lan_join_expires_at_sec.is_some(),
        lan_join_expires_at_sec,
        pending_join_requests,
        outgoing_join,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModeChange {
    mode: Mode,
}

async fn api_host_mode(
    State(state): State<Arc<AppState>>,
    Json(change): Json<ModeChange>,
) -> Response {
    let shared = state.clone();
    let updated = tokio::task::spawn_blocking(move || {
        shared
            .pairing
            .lock()
            .expect("pairing lock")
            .switch_mode(change.mode)
    })
    .await;
    match updated {
        Ok(Ok(changed)) => {
            if changed {
                state.lan_join.close_window();
                state
                    .peers
                    .notify_peers_updated(state.collect_online_peers());
            }
            Json(build_host_status_payload(&state, None).await).into_response()
        }
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "transport_change_failed").into_response(),
    }
}

async fn api_host_ca(State(state): State<Arc<AppState>>) -> Response {
    let policy = state
        .pairing
        .lock()
        .expect("pairing lock")
        .transport
        .current();
    let Some(root) = policy.root() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [
            (header::CONTENT_TYPE, "application/pkix-cert"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=lan-control-root.cer",
            ),
        ],
        root.to_vec(),
    )
        .into_response()
}

async fn api_host_status(State(state): State<Arc<AppState>>) -> Response {
    Json(build_host_status_payload(&state, None).await).into_response()
}

async fn api_host_refresh_ticket(
    State(state): State<Arc<AppState>>,
    Query(options): Query<RefreshTicket>,
) -> Response {
    Json(build_host_status_payload(&state, Some(options)).await).into_response()
}

async fn api_host_request_screen_permission(State(state): State<Arc<AppState>>) -> Response {
    let _ = request_screen_capture_permission();
    Json(build_host_status_payload(&state, None).await).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeDeviceRequest {
    device_id: String,
}

async fn api_host_revoke_device(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RevokeDeviceRequest>,
) -> Response {
    {
        let mut store = state.pairing.lock().expect("pairing lock");
        if store.revoke_device(&req.device_id).is_err() {
            return (StatusCode::INTERNAL_SERVER_ERROR, "state_save_failed").into_response();
        }
    }
    state
        .peers
        .notify_peers_updated(state.collect_online_peers());
    Json(build_host_status_payload(&state, None).await).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsoleUpload {
    name: String,
    target: Option<String>,
}

async fn api_host_files_upload(
    State(state): State<Arc<AppState>>,
    Query(params): Query<ConsoleUpload>,
    body: Body,
) -> Response {
    // Old consoles omitted the target to explicitly share with all devices.
    // Never broaden a targeted upload if its recipient disappears.
    let (target_device_id, target_label) = match params.target.as_deref() {
        None | Some("all") => (None, None),
        Some(id) => {
            let store = state.pairing.lock().expect("pairing lock");
            let Some(label) = store.device_label(id) else {
                return (StatusCode::BAD_REQUEST, "invalid_recipient").into_response();
            };
            (Some(id.to_owned()), Some(label))
        }
    };
    match state
        .files
        .save_stream(&params.name, body.into_data_stream())
        .await
    {
        Ok(entry) => {
            if state
                .peers
                .record_and_announce_file(
                    entry.clone(),
                    FileShareOrigin {
                        from_device_id: "host".to_string(),
                        from_label: "💻 电脑端".to_string(),
                        target_device_id,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsoleImage {
    name: String,
}

// A loopback-only, token-guarded preview. Keep filenames out of access
// URLs, refuse paths and links via the store, and never serve active content.
async fn api_host_image(
    State(state): State<Arc<AppState>>,
    Json(request): Json<ConsoleImage>,
) -> Response {
    use tokio::io::AsyncReadExt;
    const LIMIT: u64 = 25 * 1024 * 1024;
    let missing = || StatusCode::NOT_FOUND.into_response();
    let Ok((name, size, file)) = state.files.open_for_download(&request.name).await else {
        return missing();
    };
    if size > LIMIT || size == 0 {
        return missing();
    }
    let mut data = Vec::with_capacity(size as usize);
    if file.take(LIMIT + 1).read_to_end(&mut data).await.is_err() || data.len() as u64 != size {
        return missing();
    }
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    let mime = match ext.to_ascii_lowercase().as_str() {
        "png" if data.starts_with(b"\x89PNG\r\n\x1a\n") => "image/png",
        "jpg" | "jpeg" if data.starts_with(&[0xff, 0xd8, 0xff]) => "image/jpeg",
        "gif" if data.starts_with(b"GIF8") => "image/gif",
        "bmp" if data.starts_with(b"BM") => "image/bmp",
        "webp" if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") => "image/webp",
        _ => return missing(),
    };
    ([(header::CONTENT_TYPE, mime)], data).into_response()
}

async fn api_host_files_reveal(State(state): State<Arc<AppState>>) -> Response {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LanJoinWindowReq {
    open: bool,
}

async fn api_host_lan_join_window(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LanJoinWindowReq>,
) -> Response {
    if req.open && state.pairing.lock().expect("pairing lock").mode() != Mode::Http {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "https_mode_unsupported" })),
        )
            .into_response();
    }
    state.lan_join.set_window(req.open, unix_now_sec());
    Json(build_host_status_payload(&state, None).await).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LanJoinDecisionReq {
    request_id: String,
    decision: String,
    access: Option<Access>,
}

async fn api_host_lan_join_decision(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LanJoinDecisionReq>,
) -> Response {
    let approve = match req.decision.as_str() {
        "approve" => true,
        "reject" => false,
        _ => return (StatusCode::BAD_REQUEST, "invalid_decision").into_response(),
    };
    // Default to least-privilege transfer-only access unless host explicitly picks control.
    let access = req.access.unwrap_or(Access::Transfer);
    let now = unix_now_sec();
    let handled = state
        .lan_join
        .decide(&req.request_id, approve, access, now, |granted| {
            let mut store = state.pairing.lock().expect("pairing lock");
            let ticket = store.issue_direct_join_ticket(granted, now, APPROVED_TICKET_TTL_SEC);
            (ticket.code, store.host_public_key_b64())
        });
    if !handled {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "ok": false, "error": "request_not_found" })),
        )
            .into_response();
    }
    println!(
        "[lan-join] decision={} request_id={} access={:?}",
        req.decision, req.request_id, access
    );
    Json(build_host_status_payload(&state, None).await).into_response()
}

async fn api_host_lan_join_discover(State(state): State<Arc<AppState>>) -> Response {
    let own_pub = state
        .pairing
        .lock()
        .expect("pairing lock")
        .host_public_key_b64();
    let nics = discover_system_lan_candidates();
    let hosts = discover_lan_hosts(&own_pub, &nics, DISCOVERY_UDP_PORT).await;
    Json(serde_json::json!({ "ok": true, "hosts": hosts })).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LanJoinOutgoingReq {
    target_ip: String,
    target_port: Option<u16>,
    expected_pub_key: Option<String>,
}

async fn api_host_lan_join_request(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LanJoinOutgoingReq>,
) -> Response {
    let Ok(ip) = req.target_ip.trim().parse::<std::net::Ipv4Addr>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": "invalid_target_address" })),
        )
            .into_response();
    };
    let port = req.target_port.unwrap_or(9845);
    match state
        .lan_join
        .start_outgoing(ip, port, req.expected_pub_key.as_deref())
        .await
    {
        Ok(outgoing) => {
            Json(serde_json::json!({ "ok": true, "outgoing": outgoing })).into_response()
        }
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "ok": false, "error": error })),
        )
            .into_response(),
    }
}

async fn api_host_lan_join_outgoing(State(state): State<Arc<AppState>>) -> Response {
    let outgoing = state.lan_join.poll_outgoing().await;
    Json(serde_json::json!({ "ok": true, "outgoing": outgoing })).into_response()
}

async fn api_host_lan_join_cancel(State(state): State<Arc<AppState>>) -> Response {
    state.lan_join.cancel_outgoing();
    Json(serde_json::json!({ "ok": true })).into_response()
}
