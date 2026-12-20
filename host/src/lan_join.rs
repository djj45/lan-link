//! Direct LAN computer-to-computer join with host approval and 6-digit SAS
//! verification. Discovery and join intake stay disabled by default and only
//! respond while the target host explicitly opens a 5-minute join window.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use hyper::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
};
use zeroize::Zeroizing;

use crate::{
    crypto::{
        base64url_decode, base64url_encode, derive_subkey, host_pubkey_fingerprint, open_b64_token,
        random_bytes, seal_b64_token, sha256, x25519_base, x25519_ecdh,
    },
    net_discovery::{rank_lan_candidates, NicCandidate},
    pairing::{sanitize_device_label, unix_now_sec, Access},
    transport::Mode,
};

pub const DISCOVERY_UDP_PORT: u16 = 9846;
pub const JOIN_WINDOW_TTL_SEC: u64 = 300;
pub const PENDING_REQUEST_TTL_SEC: u64 = 90;
pub const APPROVED_TICKET_TTL_SEC: u64 = 300;

const MAX_PENDING_REQUESTS: usize = 4;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const MAX_REQUESTS_PER_IP: usize = 4;
const MAX_RATE_TRACKED_IPS: usize = 256;
const HTTP_CLIENT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_HTTP_RESPONSE_BYTES: usize = 4096;
const DISCOVERY_LISTEN_MS: u64 = 950;

pub fn local_computer_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let clean = sanitize_device_label(&raw);
    if clean.is_empty() {
        "LAN Control PC".to_owned()
    } else {
        clean
    }
}

pub fn is_allowed_join_target(ip: IpAddr, allow_loopback: bool) -> bool {
    let IpAddr::V4(v4) = ip.to_canonical() else {
        return false;
    };
    if v4.is_loopback() {
        return allow_loopback;
    }
    if v4.is_link_local() || v4.is_multicast() || v4.is_broadcast() || v4.is_unspecified() {
        return false;
    }
    let octets = v4.octets();
    if octets[0] == 198 && (octets[1] == 18 || octets[1] == 19) {
        return false;
    }
    if octets[0] == 100 && (64..=127).contains(&octets[1]) {
        return false;
    }
    v4.is_private()
}

pub struct JoinMaterial {
    pub sas_code: String,
    pub reply_key: Zeroizing<[u8; 32]>,
    pub poll_token: Zeroizing<[u8; 32]>,
}

/// Derives the 6-digit SAS verification code, approval encryption key, and
/// poll authentication token from the ECDH shared secret and full transcript.
pub fn derive_join_material(
    shared_ecdh: &[u8; 32],
    request_id: &str,
    client_nonce: &str,
    host_pub: &[u8; 32],
    requester_pub: &[u8; 32],
) -> JoinMaterial {
    let mut transcript = Vec::with_capacity(
        "lan-join-v1|".len() + request_id.len() + 1 + client_nonce.len() + 1 + 64,
    );
    transcript.extend_from_slice(b"lan-join-v1|");
    transcript.extend_from_slice(request_id.as_bytes());
    transcript.push(b'|');
    transcript.extend_from_slice(client_nonce.as_bytes());
    transcript.push(b'|');
    transcript.extend_from_slice(host_pub);
    transcript.extend_from_slice(requester_pub);
    let hash = sha256(&transcript);

    let sas_bytes = derive_subkey(shared_ecdh, &hash, "lan-join-sas-v1");
    let code_num =
        u32::from_be_bytes([sas_bytes[0], sas_bytes[1], sas_bytes[2], sas_bytes[3]]) % 1_000_000;
    let sas_code = format!("{:03} {:03}", code_num / 1000, code_num % 1000);
    let reply_key = Zeroizing::new(derive_subkey(shared_ecdh, &hash, "lan-join-reply-v1"));
    let poll_token = Zeroizing::new(derive_subkey(shared_ecdh, &hash, "lan-join-poll-v1"));

    JoinMaterial {
        sas_code,
        reply_key,
        poll_token,
    }
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApprovedTicketPayload {
    ticket: String,
    access: Access,
    host_pub_key: String,
}

fn approve_aad(request_id: &str) -> String {
    format!("lan-join-approve-v1|{request_id}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinRejectReason {
    WindowClosed,
    RateLimited,
    QueueFull,
    InvalidRequest,
}

impl JoinRejectReason {
    pub fn as_code(&self) -> &'static str {
        match self {
            Self::WindowClosed => "join_window_closed",
            Self::RateLimited => "join_rate_limited",
            Self::QueueFull => "join_queue_full",
            Self::InvalidRequest => "invalid_join_request",
        }
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::WindowClosed => StatusCode::FORBIDDEN,
            Self::RateLimited | Self::QueueFull => StatusCode::TOO_MANY_REQUESTS,
            Self::InvalidRequest => StatusCode::BAD_REQUEST,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingJoinView {
    pub request_id: String,
    pub requester_name: String,
    pub peer_ip: String,
    pub sas_code: String,
    pub created_at_sec: u64,
    pub expires_at_sec: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinRequestAccepted {
    pub ok: bool,
    pub request_id: String,
    pub host_name: String,
    pub host_pub_key: String,
    pub host_fingerprint: String,
    pub expires_in_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    Pending,
    Approved(String),
    Rejected,
    NotFound,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredHost {
    pub host_name: String,
    pub ip: String,
    pub port: u16,
    pub mode: Mode,
    pub host_fingerprint: String,
    pub host_pub_key: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingJoinView {
    pub status: &'static str,
    pub target_ip: String,
    pub target_port: u16,
    pub host_name: String,
    pub host_fingerprint: String,
    pub sas_code: String,
    pub expires_at_sec: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<Access>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

enum IncomingStatus {
    Pending,
    Approved { sealed: String },
    Rejected,
}

struct IncomingRequest {
    request_id: String,
    requester_name: String,
    peer_ip: IpAddr,
    sas_code: String,
    created_at_sec: u64,
    expires_at_sec: u64,
    reply_key: Zeroizing<[u8; 32]>,
    poll_token: Zeroizing<[u8; 32]>,
    status: IncomingStatus,
}

enum OutgoingStatus {
    Pending {
        reply_key: Zeroizing<[u8; 32]>,
        poll_token_b64: String,
    },
    Approved {
        pairing_url: String,
        access: Access,
    },
    Rejected,
    Expired,
    Failed(String),
}

struct OutgoingRequest {
    target_ip: Ipv4Addr,
    target_port: u16,
    host_name: String,
    host_pub_b64: String,
    host_fingerprint: String,
    request_id: String,
    sas_code: String,
    expires_at_sec: u64,
    status: OutgoingStatus,
}

struct LanJoinState {
    window_expires_at: Option<u64>,
    incoming: Vec<IncomingRequest>,
    rate_limits: HashMap<IpAddr, VecDeque<Instant>>,
    outgoing: Option<OutgoingRequest>,
}

impl LanJoinState {
    fn prune(&mut self, now_sec: u64, now_inst: Instant) {
        if self.window_expires_at.is_some_and(|exp| now_sec >= exp) {
            self.window_expires_at = None;
        }
        self.incoming.retain(|r| now_sec < r.expires_at_sec);
        self.rate_limits.retain(|_, times| {
            while times
                .front()
                .is_some_and(|t| now_inst.saturating_duration_since(*t) >= RATE_LIMIT_WINDOW)
            {
                times.pop_front();
            }
            !times.is_empty()
        });
        if let Some(out) = &mut self.outgoing {
            if matches!(
                out.status,
                OutgoingStatus::Pending { .. } | OutgoingStatus::Approved { .. }
            ) && now_sec >= out.expires_at_sec
            {
                out.status = OutgoingStatus::Expired;
            }
        }
    }

    fn admit_ip(&mut self, ip: IpAddr, now_inst: Instant) -> bool {
        if self.rate_limits.len() >= MAX_RATE_TRACKED_IPS && !self.rate_limits.contains_key(&ip) {
            return false;
        }
        let entries = self.rate_limits.entry(ip).or_default();
        if entries.len() >= MAX_REQUESTS_PER_IP {
            return false;
        }
        entries.push_back(now_inst);
        true
    }
}

pub struct LanJoinHub {
    host_name: String,
    allow_loopback_targets: bool,
    state: Mutex<LanJoinState>,
}

impl LanJoinHub {
    pub fn new(allow_loopback_targets: bool) -> Self {
        Self {
            host_name: local_computer_name(),
            allow_loopback_targets,
            state: Mutex::new(LanJoinState {
                window_expires_at: None,
                incoming: Vec::new(),
                rate_limits: HashMap::new(),
                outgoing: None,
            }),
        }
    }

    pub fn host_name(&self) -> &str {
        &self.host_name
    }

    pub fn allow_loopback_targets(&self) -> bool {
        self.allow_loopback_targets
    }

    pub fn set_window(&self, open: bool, now_sec: u64) -> Option<u64> {
        let mut guard = self.state.lock().expect("lan join lock");
        guard.prune(now_sec, Instant::now());
        if open {
            let exp = now_sec.saturating_add(JOIN_WINDOW_TTL_SEC);
            guard.window_expires_at = Some(exp);
            Some(exp)
        } else {
            guard.window_expires_at = None;
            guard.incoming.clear();
            None
        }
    }

    pub fn close_window(&self) {
        let mut guard = self.state.lock().expect("lan join lock");
        guard.window_expires_at = None;
        guard.incoming.clear();
    }

    pub fn window_expires_at(&self, now_sec: u64) -> Option<u64> {
        let mut guard = self.state.lock().expect("lan join lock");
        guard.prune(now_sec, Instant::now());
        guard.window_expires_at
    }

    pub fn is_window_open(&self, now_sec: u64) -> bool {
        self.window_expires_at(now_sec).is_some()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn receive_request(
        &self,
        peer_ip: IpAddr,
        requester_name: &str,
        requester_pub_b64: &str,
        client_nonce: &str,
        host_secret: &[u8; 32],
        host_pub: &[u8; 32],
        now_sec: u64,
    ) -> Result<JoinRequestAccepted, JoinRejectReason> {
        let peer_ip = peer_ip.to_canonical();
        let now_inst = Instant::now();
        let mut guard = self.state.lock().expect("lan join lock");
        guard.prune(now_sec, now_inst);

        if guard.window_expires_at.is_none() {
            return Err(JoinRejectReason::WindowClosed);
        }
        if !guard.admit_ip(peer_ip, now_inst) {
            return Err(JoinRejectReason::RateLimited);
        }
        let pending_count = guard
            .incoming
            .iter()
            .filter(|r| matches!(r.status, IncomingStatus::Pending))
            .count();
        if pending_count >= MAX_PENDING_REQUESTS {
            return Err(JoinRejectReason::QueueFull);
        }
        if requester_pub_b64.len() != 43 || !(16..=64).contains(&client_nonce.len()) {
            return Err(JoinRejectReason::InvalidRequest);
        }
        if base64url_decode(client_nonce).is_err() {
            return Err(JoinRejectReason::InvalidRequest);
        }
        let requester_pub: [u8; 32] = base64url_decode(requester_pub_b64)
            .map_err(|_| JoinRejectReason::InvalidRequest)?
            .try_into()
            .map_err(|_| JoinRejectReason::InvalidRequest)?;
        let shared = x25519_ecdh(host_secret, &requester_pub)
            .map(Zeroizing::new)
            .map_err(|_| JoinRejectReason::InvalidRequest)?;

        let request_id = format!("jrq_{}", base64url_encode(&random_bytes::<12>()));
        let material =
            derive_join_material(&shared, &request_id, client_nonce, host_pub, &requester_pub);
        let clean_name = sanitize_device_label(requester_name);
        let requester_name = if clean_name.is_empty() {
            "LAN Computer".to_owned()
        } else {
            clean_name
        };

        println!(
            "[lan-join] incoming request {} from {} ({})",
            request_id, peer_ip, requester_name
        );
        guard.incoming.push(IncomingRequest {
            request_id: request_id.clone(),
            requester_name,
            peer_ip,
            sas_code: material.sas_code,
            created_at_sec: now_sec,
            expires_at_sec: now_sec.saturating_add(PENDING_REQUEST_TTL_SEC),
            reply_key: material.reply_key,
            poll_token: material.poll_token,
            status: IncomingStatus::Pending,
        });

        Ok(JoinRequestAccepted {
            ok: true,
            request_id,
            host_name: self.host_name.clone(),
            host_pub_key: base64url_encode(host_pub),
            host_fingerprint: host_pubkey_fingerprint(host_pub),
            expires_in_sec: PENDING_REQUEST_TTL_SEC,
        })
    }

    pub fn list_pending(&self, now_sec: u64) -> Vec<PendingJoinView> {
        let mut guard = self.state.lock().expect("lan join lock");
        guard.prune(now_sec, Instant::now());
        guard
            .incoming
            .iter()
            .filter(|r| matches!(r.status, IncomingStatus::Pending))
            .map(|r| PendingJoinView {
                request_id: r.request_id.clone(),
                requester_name: r.requester_name.clone(),
                peer_ip: r.peer_ip.to_string(),
                sas_code: r.sas_code.clone(),
                created_at_sec: r.created_at_sec,
                expires_at_sec: r.expires_at_sec,
            })
            .collect()
    }

    pub fn decide<F>(
        &self,
        request_id: &str,
        approve: bool,
        access: Access,
        now_sec: u64,
        issue_ticket: F,
    ) -> bool
    where
        F: FnOnce(Access) -> (String, String),
    {
        let mut guard = self.state.lock().expect("lan join lock");
        guard.prune(now_sec, Instant::now());
        let Some(req) = guard
            .incoming
            .iter_mut()
            .find(|r| r.request_id == request_id && matches!(r.status, IncomingStatus::Pending))
        else {
            return false;
        };
        if !approve {
            req.status = IncomingStatus::Rejected;
            req.expires_at_sec = now_sec.saturating_add(30);
            return true;
        }
        let (ticket, host_pub_key) = issue_ticket(access);
        let payload = ApprovedTicketPayload {
            ticket,
            access,
            host_pub_key,
        };
        let plain = Zeroizing::new(serde_json::to_vec(&payload).expect("serialize join approval"));
        let aad = approve_aad(request_id);
        let sealed = seal_b64_token(&req.reply_key, aad.as_bytes(), &plain);
        req.status = IncomingStatus::Approved { sealed };
        req.expires_at_sec = now_sec.saturating_add(APPROVED_TICKET_TTL_SEC);
        true
    }

    pub fn poll_incoming(
        &self,
        request_id: &str,
        poll_token_b64: &str,
        now_sec: u64,
    ) -> PollOutcome {
        if poll_token_b64.len() != 43 {
            return PollOutcome::NotFound;
        }
        let Ok(token_vec) = base64url_decode(poll_token_b64) else {
            return PollOutcome::NotFound;
        };
        let Ok(token_arr): Result<[u8; 32], _> = token_vec.try_into() else {
            return PollOutcome::NotFound;
        };

        let mut guard = self.state.lock().expect("lan join lock");
        guard.prune(now_sec, Instant::now());
        let Some(idx) = guard
            .incoming
            .iter()
            .position(|r| r.request_id == request_id && ct_eq_32(&r.poll_token, &token_arr))
        else {
            return PollOutcome::NotFound;
        };
        match &guard.incoming[idx].status {
            IncomingStatus::Pending => PollOutcome::Pending,
            IncomingStatus::Rejected => {
                guard.incoming.remove(idx);
                PollOutcome::Rejected
            }
            IncomingStatus::Approved { .. } => {
                let removed = guard.incoming.remove(idx);
                println!(
                    "[lan-join] delivered approved ticket for {} to {}",
                    removed.request_id, removed.peer_ip
                );
                match removed.status {
                    IncomingStatus::Approved { sealed } => PollOutcome::Approved(sealed),
                    _ => PollOutcome::NotFound,
                }
            }
        }
    }

    pub fn outgoing_view(&self, now_sec: u64) -> Option<OutgoingJoinView> {
        let mut guard = self.state.lock().expect("lan join lock");
        guard.prune(now_sec, Instant::now());
        guard.outgoing.as_ref().map(format_outgoing_view)
    }

    pub fn cancel_outgoing(&self) {
        self.state.lock().expect("lan join lock").outgoing = None;
    }

    /// Initiates an outgoing direct-join request from this Host (B) to another
    /// Host (A) over LAN HTTP, computing the shared 6-digit SAS locally.
    pub async fn start_outgoing(
        &self,
        target_ip: Ipv4Addr,
        target_port: u16,
        expected_pub_key: Option<&str>,
    ) -> Result<OutgoingJoinView, String> {
        if target_port == 0
            || !is_allowed_join_target(IpAddr::V4(target_ip), self.allow_loopback_targets)
        {
            return Err("invalid_target_address".to_owned());
        }
        let client_secret = Zeroizing::new(random_bytes::<32>());
        let client_pub = x25519_base(&client_secret);
        let client_pub_b64 = base64url_encode(&client_pub);
        let client_nonce = base64url_encode(&random_bytes::<16>());

        let req_body = serde_json::json!({
            "requesterName": self.host_name,
            "requesterPubKey": client_pub_b64,
            "clientNonce": client_nonce,
        });
        let (status, body) = post_lan_json(target_ip, target_port, "/api/join/request", &req_body)
            .await
            .map_err(|e| e.to_owned())?;

        if status != StatusCode::OK {
            let code = serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or_else(|| format!("http_{}", status.as_u16()));
            return Err(code);
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct AcceptedResp {
            request_id: String,
            host_name: String,
            host_pub_key: String,
            host_fingerprint: String,
            expires_in_sec: u64,
        }
        let resp: AcceptedResp =
            serde_json::from_slice(&body).map_err(|_| "malformed_join_response".to_owned())?;
        if resp.host_pub_key.len() != 43 || resp.request_id.is_empty() || resp.request_id.len() > 64
        {
            return Err("malformed_join_response".to_owned());
        }
        if let Some(expected) = expected_pub_key {
            if resp.host_pub_key != expected {
                return Err("host_key_mismatch".to_owned());
            }
        }
        let host_pub: [u8; 32] = base64url_decode(&resp.host_pub_key)
            .map_err(|_| "malformed_join_response".to_owned())?
            .try_into()
            .map_err(|_| "malformed_join_response".to_owned())?;
        let computed_fp = host_pubkey_fingerprint(&host_pub);
        if computed_fp != resp.host_fingerprint {
            return Err("host_fingerprint_mismatch".to_owned());
        }
        let shared = x25519_ecdh(&client_secret, &host_pub)
            .map(Zeroizing::new)
            .map_err(|_| "crypto_handshake_failed".to_owned())?;
        let material = derive_join_material(
            &shared,
            &resp.request_id,
            &client_nonce,
            &host_pub,
            &client_pub,
        );

        let now = unix_now_sec();
        let ttl = resp.expires_in_sec.clamp(10, PENDING_REQUEST_TTL_SEC);
        let clean_host_name = sanitize_device_label(&resp.host_name);
        let outgoing = OutgoingRequest {
            target_ip,
            target_port,
            host_name: if clean_host_name.is_empty() {
                target_ip.to_string()
            } else {
                clean_host_name
            },
            host_pub_b64: resp.host_pub_key,
            host_fingerprint: computed_fp,
            request_id: resp.request_id,
            sas_code: material.sas_code,
            expires_at_sec: now.saturating_add(ttl),
            status: OutgoingStatus::Pending {
                reply_key: material.reply_key,
                poll_token_b64: base64url_encode(&material.poll_token[..]),
            },
        };
        let view = format_outgoing_view(&outgoing);
        self.state.lock().expect("lan join lock").outgoing = Some(outgoing);
        Ok(view)
    }

    /// Polls the target Host (A) for the active outgoing join request and, once
    /// approved, decrypts the one-time pairing ticket into a browser URL.
    pub async fn poll_outgoing(&self) -> Option<OutgoingJoinView> {
        let now = unix_now_sec();
        let poll_params = {
            let mut guard = self.state.lock().expect("lan join lock");
            guard.prune(now, Instant::now());
            let out = guard.outgoing.as_ref()?;
            match &out.status {
                OutgoingStatus::Pending { poll_token_b64, .. } => Some((
                    out.target_ip,
                    out.target_port,
                    out.request_id.clone(),
                    poll_token_b64.clone(),
                )),
                _ => return Some(format_outgoing_view(out)),
            }
        };

        let (target_ip, target_port, request_id, poll_token_b64) = poll_params?;
        let req_body = serde_json::json!({
            "requestId": request_id,
            "pollToken": poll_token_b64,
        });
        let result = post_lan_json(target_ip, target_port, "/api/join/poll", &req_body).await;

        let mut guard = self.state.lock().expect("lan join lock");
        let out = guard.outgoing.as_mut()?;
        if out.request_id != request_id || !matches!(out.status, OutgoingStatus::Pending { .. }) {
            return Some(format_outgoing_view(out));
        }

        let (status, body) = match result {
            Ok(pair) => pair,
            Err(_) => return Some(format_outgoing_view(out)),
        };

        if status == StatusCode::NOT_FOUND || status == StatusCode::FORBIDDEN {
            out.status = OutgoingStatus::Expired;
            return Some(format_outgoing_view(out));
        }
        if status != StatusCode::OK {
            return Some(format_outgoing_view(out));
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct PollResp {
            status: String,
            sealed: Option<String>,
        }
        let Ok(resp) = serde_json::from_slice::<PollResp>(&body) else {
            return Some(format_outgoing_view(out));
        };
        match resp.status.as_str() {
            "pending" => {}
            "rejected" => {
                out.status = OutgoingStatus::Rejected;
            }
            "approved" => {
                let sealed = resp.sealed.unwrap_or_default();
                let reply_key = match &out.status {
                    OutgoingStatus::Pending { reply_key, .. } => reply_key.clone(),
                    _ => return Some(format_outgoing_view(out)),
                };
                let aad = approve_aad(&out.request_id);
                let decrypted = open_b64_token(&reply_key, aad.as_bytes(), &sealed)
                    .ok()
                    .and_then(|(_, plain)| {
                        serde_json::from_slice::<ApprovedTicketPayload>(&plain).ok()
                    });
                match decrypted {
                    Some(payload)
                        if payload.host_pub_key == out.host_pub_b64
                            && payload.ticket.starts_with("tkt_")
                            && payload.ticket.len() <= 64
                            && payload
                                .ticket
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
                    {
                        // Use a distinct desktop entry URL. Only the non-secret
                        // marker reaches the network; the ticket stays in the fragment.
                        let pairing_url = format!(
                            "http://{}:{}/?join=1#ticket={}&pk={}",
                            out.target_ip, out.target_port, payload.ticket, out.host_pub_b64
                        );
                        out.expires_at_sec = now.saturating_add(APPROVED_TICKET_TTL_SEC);
                        out.status = OutgoingStatus::Approved {
                            pairing_url,
                            access: payload.access,
                        };
                    }
                    _ => {
                        out.status = OutgoingStatus::Failed("approval_decrypt_failed".to_owned());
                    }
                }
            }
            _ => {}
        }

        Some(format_outgoing_view(out))
    }
}

fn format_outgoing_view(out: &OutgoingRequest) -> OutgoingJoinView {
    let (status, pairing_url, access, error) = match &out.status {
        OutgoingStatus::Pending { .. } => ("pending", None, None, None),
        OutgoingStatus::Approved {
            pairing_url,
            access,
        } => ("approved", Some(pairing_url.clone()), Some(*access), None),
        OutgoingStatus::Rejected => ("rejected", None, None, None),
        OutgoingStatus::Expired => ("expired", None, None, None),
        OutgoingStatus::Failed(code) => ("failed", None, None, Some(code.clone())),
    };
    OutgoingJoinView {
        status,
        target_ip: out.target_ip.to_string(),
        target_port: out.target_port,
        host_name: out.host_name.clone(),
        host_fingerprint: out.host_fingerprint.clone(),
        sas_code: out.sas_code.clone(),
        expires_at_sec: out.expires_at_sec,
        pairing_url,
        access,
        error,
    }
}

fn decode_chunked_body(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let line_end = raw[pos..].windows(2).position(|w| w == b"\r\n")?;
        let size_str = std::str::from_utf8(&raw[pos..pos + line_end]).ok()?;
        let size_hex = size_str.split(';').next()?.trim();
        let chunk_len = usize::from_str_radix(size_hex, 16).ok()?;
        pos += line_end + 2;
        if chunk_len == 0 {
            return Some(out);
        }
        if pos + chunk_len + 2 > raw.len()
            || out.len().saturating_add(chunk_len) > MAX_HTTP_RESPONSE_BYTES
        {
            return None;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len + 2;
    }
    None
}

async fn post_lan_json(
    ip: Ipv4Addr,
    port: u16,
    path: &str,
    payload: &serde_json::Value,
) -> Result<(StatusCode, Vec<u8>), &'static str> {
    let body_bytes = serde_json::to_vec(payload).map_err(|_| "encode_failed")?;
    let addr = SocketAddr::from((ip, port));
    let mut stream = tokio::time::timeout(HTTP_CLIENT_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| "connect_timeout")?
        .map_err(|_| "connect_failed")?;
    let _ = stream.set_nodelay(true);

    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {ip}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    tokio::time::timeout(HTTP_CLIENT_TIMEOUT, async {
        stream.write_all(req.as_bytes()).await?;
        stream.write_all(&body_bytes).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| "write_timeout")?
    .map_err(|_| "write_failed")?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let read_res = tokio::time::timeout(HTTP_CLIENT_TIMEOUT, stream.read(&mut buf))
            .await
            .map_err(|_| "response_timeout")?;
        let n = read_res.map_err(|_| "target_unreachable_or_https")?;
        if n == 0 {
            break;
        }
        if raw.len().saturating_add(n) > MAX_HTTP_RESPONSE_BYTES + 2048 {
            return Err("response_too_large");
        }
        raw.extend_from_slice(&buf[..n]);
    }

    if raw.is_empty() || raw[0] == 0x15 || raw[0] == 0x16 {
        return Err("target_unreachable_or_https");
    }
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("target_unreachable_or_https")?;
    let header_str = std::str::from_utf8(&raw[..header_end]).map_err(|_| "malformed_response")?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next().ok_or("malformed_response")?;
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("malformed_response")?;
    let status = StatusCode::from_u16(code).map_err(|_| "malformed_response")?;
    let is_chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let raw_body = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked_body(raw_body).ok_or("malformed_response")?
    } else {
        if raw_body.len() > MAX_HTTP_RESPONSE_BYTES {
            return Err("response_too_large");
        }
        raw_body.to_vec()
    };
    Ok((status, body))
}

#[derive(Deserialize)]
struct UdpProbe {
    v: u8,
    op: String,
    nonce: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UdpAnnounce {
    v: u8,
    op: String,
    nonce: String,
    host_name: String,
    port: u16,
    mode: Mode,
    host_fingerprint: String,
    host_pub_key: String,
}

/// Runs a lightweight UDP discovery responder on port 9846 that stays 100%
/// silent unless the local user explicitly opened the LAN join window.
pub fn spawn_discovery_responder(state: Arc<crate::server::AppState>) {
    tokio::spawn(async move {
        let Ok(socket) =
            UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], DISCOVERY_UDP_PORT))).await
        else {
            return;
        };
        let mut buf = [0u8; 512];
        let mut recent_replies: VecDeque<Instant> = VecDeque::new();
        loop {
            let Ok((len, peer)) = socket.recv_from(&mut buf).await else {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            };
            if !is_allowed_join_target(peer.ip(), state.lan_join.allow_loopback_targets()) {
                continue;
            }
            let now_sec = unix_now_sec();
            if !state.lan_join.is_window_open(now_sec) {
                continue;
            }
            let now_inst = Instant::now();
            while recent_replies
                .front()
                .is_some_and(|t| now_inst.saturating_duration_since(*t) >= Duration::from_secs(1))
            {
                recent_replies.pop_front();
            }
            if recent_replies.len() >= 8 {
                continue;
            }
            let Ok(probe) = serde_json::from_slice::<UdpProbe>(&buf[..len]) else {
                continue;
            };
            if probe.v != 1
                || probe.op != "discover"
                || !(16..=48).contains(&probe.nonce.len())
                || base64url_decode(&probe.nonce).is_err()
            {
                continue;
            }
            let (mode, host_fingerprint, host_pub_key) = {
                let store = state.pairing.lock().expect("pairing lock");
                (
                    store.mode(),
                    store.host_fingerprint(),
                    store.host_public_key_b64(),
                )
            };
            let reply = UdpAnnounce {
                v: 1,
                op: "announce".to_owned(),
                nonce: probe.nonce,
                host_name: state.lan_join.host_name().to_owned(),
                port: state.port,
                mode,
                host_fingerprint,
                host_pub_key,
            };
            if let Ok(bytes) = serde_json::to_vec(&reply) {
                recent_replies.push_back(now_inst);
                let _ = socket.send_to(&bytes, peer).await;
            }
        }
    });
}

/// Actively probes usable private LAN NICs for nearby LAN Control hosts that
/// currently have their join window open.
pub async fn discover_lan_hosts(
    own_pub_key: &str,
    nics: &[NicCandidate],
    udp_port: u16,
) -> Vec<DiscoveredHost> {
    let nonce = base64url_encode(&random_bytes::<16>());
    let probe = serde_json::json!({ "v": 1, "op": "discover", "nonce": nonce });
    let Ok(probe_bytes) = serde_json::to_vec(&probe) else {
        return Vec::new();
    };

    let nics = rank_lan_candidates(nics);
    let scans = nics
        .iter()
        .map(|nic| probe_interface(nic, udp_port, &probe_bytes, &nonce, own_pub_key));
    let mut found: Vec<_> = futures_util::future::join_all(scans)
        .await
        .into_iter()
        .flatten()
        .collect();
    found.sort_by(|a, b| a.ip.cmp(&b.ip).then(a.port.cmp(&b.port)));
    found.dedup_by(|a, b| a.ip == b.ip && a.port == b.port);
    found
}

async fn probe_interface(
    nic: &NicCandidate,
    udp_port: u16,
    probe: &[u8],
    nonce: &str,
    own_pub_key: &str,
) -> Vec<DiscoveredHost> {
    let Ok(sock) = UdpSocket::bind(SocketAddr::from((nic.ip, 0))).await else {
        return Vec::new();
    };
    if sock.set_broadcast(true).is_err() {
        return Vec::new();
    }
    let mut targets = vec![SocketAddr::from((Ipv4Addr::BROADCAST, udp_port))];
    if let Some(addr) = nic.subnet_broadcast() {
        targets.push(SocketAddr::from((addr, udp_port)));
    }
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    collect_discovery_replies(&sock, &targets, probe, |buf, peer| {
        if found.len() >= 64 || peer.port() != udp_port {
            return;
        }
        let IpAddr::V4(v4) = peer.ip().to_canonical() else {
            return;
        };
        if !is_allowed_join_target(IpAddr::V4(v4), false) {
            return;
        }
        let Ok(ann) = serde_json::from_slice::<UdpAnnounce>(buf) else {
            return;
        };
        if ann.v != 1
            || ann.op != "announce"
            || ann.nonce != nonce
            || ann.port == 0
            || ann.host_pub_key == own_pub_key
            || ann.host_pub_key.len() != 43
        {
            return;
        }
        let Ok(pk_bytes) = base64url_decode(&ann.host_pub_key) else {
            return;
        };
        let Ok(pk_arr): Result<[u8; 32], _> = pk_bytes.try_into() else {
            return;
        };
        let fp = host_pubkey_fingerprint(&pk_arr);
        if fp != ann.host_fingerprint {
            return;
        }
        if !seen.insert((v4, ann.port)) {
            return;
        }
        let clean_name = sanitize_device_label(&ann.host_name);
        found.push(DiscoveredHost {
            host_name: if clean_name.is_empty() {
                v4.to_string()
            } else {
                clean_name
            },
            ip: v4.to_string(),
            port: ann.port,
            mode: ann.mode,
            host_fingerprint: fp,
            host_pub_key: ann.host_pub_key,
        });
    })
    .await;
    found
}

// Each eligible interface gets its own concurrent receive window, including
// silent periods. Wi-Fi multicast/broadcast delivery may wait for a beacon.
async fn collect_discovery_replies(
    sock: &UdpSocket,
    targets: &[SocketAddr],
    probe: &[u8],
    mut handle: impl FnMut(&[u8], SocketAddr),
) {
    let start = tokio::time::Instant::now();
    let mut buf = [0u8; 1024];
    for until in [330, DISCOVERY_LISTEN_MS] {
        for target in targets {
            let _ = sock.send_to(probe, target).await;
        }
        let deadline = start + Duration::from_millis(until);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout_at(deadline, sock.recv_from(&mut buf)).await {
                Ok(Ok((len, peer))) => handle(&buf[..len], peer),
                _ => break,
            }
        }
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;

    #[tokio::test]
    async fn retries_a_lost_probe_and_accepts_a_delayed_wifi_reply() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let responder = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = responder.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let mut buf = [0; 32];
            for i in 0..2 {
                let (len, peer) = responder.recv_from(&mut buf).await.unwrap();
                assert_eq!(&buf[..len], b"probe");
                if i == 1 {
                    tokio::time::sleep(Duration::from_millis(180)).await;
                    responder.send_to(b"delayed", peer).await.unwrap();
                }
            }
        });
        let mut replies = Vec::new();
        collect_discovery_replies(&socket, &[target], b"probe", |data, peer| {
            assert_eq!(peer, target);
            replies.push(data.to_vec());
        })
        .await;
        assert_eq!(replies, [b"delayed".to_vec()]);
        task.await.unwrap();
    }
}
