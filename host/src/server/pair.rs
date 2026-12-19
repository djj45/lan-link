use super::AppState;
use crate::crypto::{derive_subkey, seal_b64_token};
use crate::pairing::{unix_now_sec, PairingError};
use axum::{
    extract::{ConnectInfo, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zeroize::Zeroizing;

const WINDOW: Duration = Duration::from_secs(10);
const MAX_ATTEMPTS: usize = 12;
const MAX_PEERS: usize = 256;

pub(super) struct PairingLimits {
    attempts: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    workers: Arc<Semaphore>,
}

impl PairingLimits {
    pub(super) fn new() -> Self {
        Self {
            attempts: Mutex::new(HashMap::new()),
            workers: Arc::new(Semaphore::new(2)),
        }
    }

    fn admit(&self, ip: IpAddr, now: Instant) -> Option<OwnedSemaphorePermit> {
        let mut attempts = self.attempts.lock().expect("pairing rate limit");
        attempts.retain(|_, times| {
            while times
                .front()
                .is_some_and(|t| now.duration_since(*t) >= WINDOW)
            {
                times.pop_front();
            }
            !times.is_empty()
        });
        if attempts.len() >= MAX_PEERS && !attempts.contains_key(&ip) {
            return None;
        }
        let times = attempts.entry(ip).or_default();
        if times.len() >= MAX_ATTEMPTS {
            return None;
        }
        times.push_back(now);
        self.workers.clone().try_acquire_owned().ok()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct EncryptedPairRequest {
    device_id: String,
    client_pub_key: String,
    sealed: String,
}

fn error(err: PairingError) -> Response {
    let status = match err {
        PairingError::CryptoHandshakeFailed => StatusCode::BAD_REQUEST,
        PairingError::DeviceIdUnavailable => StatusCode::CONFLICT,
        PairingError::PersistenceFailed => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::UNAUTHORIZED,
    };
    (status, Json(json!({"ok": false, "error": err.as_code()}))).into_response()
}

pub(super) async fn api_pair(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<EncryptedPairRequest>,
) -> Response {
    let Some(permit) = state
        .pairing_limits
        .admit(peer.ip().to_canonical(), Instant::now())
    else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, WINDOW.as_secs().to_string())],
            Json(json!({"ok": false, "error": "pairing_busy"})),
        )
            .into_response();
    };
    let challenge = match state
        .pairing
        .lock()
        .expect("pairing lock")
        .challenge(unix_now_sec())
    {
        Ok(challenge) => challenge,
        Err(err) => return error(err),
    };
    // Keep the permit until the work ends, even if the request is cancelled.
    let verified = match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        challenge.verify(&req.device_id, &req.client_pub_key, &req.sealed)
    })
    .await
    {
        Ok(Ok(verified)) => verified,
        Ok(Err(err)) => {
            eprintln!(
                "[pair] rejected from {}: {}",
                peer.ip().to_canonical(),
                err.as_code()
            );
            return error(err);
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let (trusted, master_key, host_fp) = {
        let mut store = state.pairing.lock().expect("pairing lock");
        let now = unix_now_sec();
        let (trusted, key) = match store.commit_pairing(verified, now) {
            Ok(pairing) => pairing,
            Err(err) => {
                eprintln!(
                    "[pair] commit failed from {}: {}",
                    peer.ip().to_canonical(),
                    err.as_code()
                );
                return error(err);
            }
        };
        store.current_or_issue_ticket(now, 1800);
        (trusted, key, store.host_fingerprint())
    };
    println!(
        "[pair] paired {} ({}) from {} [access={:?}]",
        trusted.device_label,
        trusted.device_id,
        peer.ip().to_canonical(),
        trusted.access
    );
    let pair_s2c = Zeroizing::new(derive_subkey(&master_key, b"", "lan-pair-s2c-v1"));
    let inner = json!({
        "deviceId": trusted.device_id,
        "deviceLabel": trusted.device_label,
        "hostFingerprint": host_fp,
        "epoch": state.epoch,
        "access": trusted.access,
        "capabilities": state.granted_capabilities(trusted.access),
    });
    let plain = serde_json::to_vec(&inner).expect("pair resp json");
    let aad = format!("pair-resp-v1|{}", trusted.device_id);
    let sealed = seal_b64_token(&pair_s2c, aad.as_bytes(), &plain);
    Json(json!({"ok": true, "sealed": sealed})).into_response()
}
