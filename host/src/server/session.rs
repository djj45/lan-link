//! Authenticated ephemeral handshake. The boot epoch and device identifier
//! are also included in the Noise prologue, outside the HTTP envelope.
use super::{check_freshness, AppState, AuthFailure, UNTRUSTED};
use crate::{
    crypto::{base64url_decode, base64url_encode, sha256, ServerHandshake},
    pairing::InstallError,
};
use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};
use tokio::time::{sleep_until, Instant};
use zeroize::Zeroizing;

const PENDING_LIFETIME: Duration = Duration::from_secs(30);
const BUSY: AuthFailure = (StatusCode::TOO_MANY_REQUESTS, "session_limit");
const FAILED: AuthFailure = (StatusCode::INTERNAL_SERVER_ERROR, "handshake_failed");

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct OpenRequest {
    device_id: String,
    epoch: String,
    hello: String,
}

pub(super) async fn open(
    State(state): State<Arc<AppState>>,
    Json(req): Json<OpenRequest>,
) -> Result<Response, AuthFailure> {
    if req.epoch != state.epoch {
        return Err((StatusCode::CONFLICT, "host_epoch_changed"));
    }
    let device = req.device_id;
    let hello = base64url_decode(&req.hello).map_err(|_| UNTRUSTED)?;
    let pairing = state
        .pairing
        .lock()
        .expect("pairing lock")
        .get_trusted_device(&device)
        .and_then(|d| d.master_key_bytes())
        .map(Zeroizing::new)
        .ok_or(UNTRUSTED)?;
    let request =
        ServerHandshake::read(&pairing, &device, &req.epoch, &hello).map_err(|_| UNTRUSTED)?;
    let nonce = sha256(&hello)[..12]
        .try_into()
        .expect("96-bit replay identifier");
    check_freshness(&state, &device, &req.epoch, nonce, request.timestamp_ms())?;

    // Only authenticated, fresh requests can reach the bounded DH workers.
    let permit = state
        .handshake_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| BUSY)?;
    let (reply, keys) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        request.respond()
    })
    .await
    .map_err(|_| FAILED)?
    .map_err(|_| FAILED)?;
    let expires = Instant::now() + PENDING_LIFETIME;
    let sid = keys.id().to_owned();
    state
        .pairing
        .lock()
        .expect("pairing lock")
        .install_session(&device, &pairing, keys, expires)
        .map_err(|error| match error {
            InstallError::PairingChanged => UNTRUSTED,
            InstallError::Full => BUSY,
        })?;
    let weak = Arc::downgrade(&state);
    tokio::spawn(async move {
        sleep_until(expires).await;
        if let Some(state) = weak.upgrade() {
            state
                .pairing
                .lock()
                .expect("pairing lock")
                .remove_session(&device, &sid, true);
        }
    });
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "reply": base64url_encode(&reply) })),
    )
        .into_response())
}
