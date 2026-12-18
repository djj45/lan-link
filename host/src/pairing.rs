use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::crypto::{
    base64url_decode, base64url_encode, derive_pairing_master_key, derive_subkey, hex_decode_32,
    hex_encode, host_pubkey_fingerprint, open_b64_token, random_bytes, x25519_base, x25519_ecdh,
};

const MAX_ACTIVE_TICKETS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairingTicket {
    pub code: String,
    pub expires_at_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub device_id: String,
    pub device_label: String,
    pub session_token: String,
    #[serde(default)]
    pub master_key_hex: String,
    pub paired_at_sec: u64,
}

impl TrustedDevice {
    pub fn master_key_bytes(&self) -> Option<[u8; 32]> {
        hex_decode_32(&self.master_key_hex).ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedDeviceSummary {
    pub device_id: String,
    pub device_label: String,
    pub paired_at_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    InvalidOrUsedTicket,
    ExpiredTicket,
    UntrustedSession,
    CryptoHandshakeFailed,
}

impl PairingError {
    pub fn as_code(&self) -> &'static str {
        match self {
            Self::InvalidOrUsedTicket => "invalid_or_used_ticket",
            Self::ExpiredTicket => "expired_ticket",
            Self::UntrustedSession => "untrusted_session",
            Self::CryptoHandshakeFailed => "crypto_handshake_failed",
        }
    }
}

pub fn unix_now_sec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn sanitize_device_label(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(36)
        .collect();
    if clean.is_empty() {
        "Mobile Browser".to_string()
    } else {
        clean
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EncryptedPairInnerPayload {
    ticket: String,
    device_label: String,
}

pub struct PairingStore {
    host_secret_key: [u8; 32],
    tickets: HashMap<String, PairingTicket>,
    ticket_order: Vec<String>,
    trusted_devices: HashMap<String, TrustedDevice>,
    next_token_seq: u64,
    active_ticket: Option<PairingTicket>,
    persistence_path: Option<PathBuf>,
}

impl Default for PairingStore {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Serialize, Deserialize, Default)]
struct PersistedPairingData {
    #[serde(default)]
    host_secret_key_hex: String,
    devices: Vec<TrustedDevice>,
    next_token_seq: u64,
}

impl PairingStore {
    pub fn new() -> Self {
        Self {
            host_secret_key: random_bytes::<32>(),
            tickets: HashMap::new(),
            ticket_order: Vec::new(),
            trusted_devices: HashMap::new(),
            next_token_seq: 0,
            active_ticket: None,
            persistence_path: None,
        }
    }

    pub fn load_with_persistence(path: impl AsRef<Path>) -> Self {
        let path_buf = path.as_ref().to_path_buf();
        let mut store = Self {
            persistence_path: Some(path_buf.clone()),
            ..Self::new()
        };
        let mut needs_resave = true;
        if let Ok(raw) = fs::read_to_string(&path_buf) {
            if let Ok(parsed) = serde_json::from_str::<PersistedPairingData>(&raw) {
                store.next_token_seq = parsed.next_token_seq;
                if let Ok(sk) = hex_decode_32(&parsed.host_secret_key_hex) {
                    store.host_secret_key = sk;
                    needs_resave = false;
                }
                for dev in parsed.devices {
                    // Enforce E2EE invariant: only load devices possessing a valid 256-bit master key
                    if dev.master_key_bytes().is_some() {
                        store.trusted_devices.insert(dev.device_id.clone(), dev);
                    } else {
                        needs_resave = true;
                    }
                }
            }
        }
        if needs_resave {
            store.save_if_configured();
        }
        store
    }

    pub fn host_public_key(&self) -> [u8; 32] {
        x25519_base(&self.host_secret_key)
    }

    pub fn host_public_key_b64(&self) -> String {
        base64url_encode(&self.host_public_key())
    }

    pub fn host_fingerprint(&self) -> String {
        host_pubkey_fingerprint(&self.host_public_key())
    }

    pub fn build_pairing_url(&self, host_ip: &str, port: u16, ticket_code: &str) -> String {
        format!(
            "http://{host_ip}:{port}/#ticket={ticket_code}&pk={}",
            self.host_public_key_b64()
        )
    }

    fn save_if_configured(&self) {
        let Some(path) = &self.persistence_path else {
            return;
        };
        let payload = PersistedPairingData {
            host_secret_key_hex: hex_encode(&self.host_secret_key),
            devices: self.trusted_devices.values().cloned().collect(),
            next_token_seq: self.next_token_seq,
        };
        let Ok(serialized) = serde_json::to_string_pretty(&payload) else {
            return;
        };
        if fs::write(path, serialized).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            }
        }
    }

    pub fn issue_ticket(
        &mut self,
        code: impl Into<String>,
        now_sec: u64,
        ttl_sec: u64,
    ) -> PairingTicket {
        // Prune expired tickets & cap active ticket pool so encrypted handshake stays O(1)
        self.tickets.retain(|_, t| now_sec <= t.expires_at_sec);
        self.ticket_order
            .retain(|k| self.tickets.contains_key(k.as_str()));
        while self.ticket_order.len() >= MAX_ACTIVE_TICKETS {
            let oldest = self.ticket_order.remove(0);
            self.tickets.remove(&oldest);
        }

        let code_str = code.into();
        let ticket = PairingTicket {
            code: code_str.clone(),
            expires_at_sec: now_sec.saturating_add(ttl_sec),
        };
        self.ticket_order.retain(|k| k != &code_str);
        self.ticket_order.push(code_str.clone());
        self.tickets.insert(code_str, ticket.clone());
        self.active_ticket = Some(ticket.clone());
        ticket
    }

    pub fn current_or_issue_ticket(&mut self, now_sec: u64, ttl_sec: u64) -> PairingTicket {
        if let Some(existing) = &self.active_ticket {
            if self.tickets.contains_key(&existing.code) && now_sec < existing.expires_at_sec {
                return existing.clone();
            }
        }
        self.issue_random_ticket(now_sec, ttl_sec)
    }

    pub fn issue_random_ticket(&mut self, now_sec: u64, ttl_sec: u64) -> PairingTicket {
        let code = format!("tkt_{}", base64url_encode(&random_bytes::<16>()));
        self.issue_ticket(code, now_sec, ttl_sec)
    }

    /// Low-level direct ticket redemption helper (used in unit tests).
    pub fn redeem_ticket(
        &mut self,
        code: &str,
        device_id: impl Into<String>,
        device_label: impl Into<String>,
        now_sec: u64,
    ) -> Result<TrustedDevice, PairingError> {
        let master_key = random_bytes::<32>();
        self.redeem_ticket_with_key(code, device_id.into(), device_label.into(), master_key, now_sec)
    }

    fn redeem_ticket_with_key(
        &mut self,
        code: &str,
        device_id_str: String,
        raw_label: String,
        master_key: [u8; 32],
        now_sec: u64,
    ) -> Result<TrustedDevice, PairingError> {
        let ticket = self
            .tickets
            .remove(code)
            .ok_or(PairingError::InvalidOrUsedTicket)?;
        self.ticket_order.retain(|k| k != code);
        if self.active_ticket.as_ref().map(|t| t.code.as_str()) == Some(code) {
            self.active_ticket = None;
        }

        if now_sec > ticket.expires_at_sec {
            return Err(PairingError::ExpiredTicket);
        }

        self.next_token_seq += 1;
        let session_token = format!("tok_{}_{}", self.next_token_seq, hex_encode(&random_bytes::<24>()));
        let trusted = TrustedDevice {
            device_id: device_id_str.clone(),
            device_label: sanitize_device_label(&raw_label),
            session_token,
            master_key_hex: hex_encode(&master_key),
            paired_at_sec: now_sec,
        };
        self.trusted_devices
            .insert(device_id_str, trusted.clone());
        self.save_if_configured();
        Ok(trusted)
    }

    /// Zero-plaintext QR-bound X25519 + ChaCha20-Poly1305 pairing handshake.
    /// Neither the pairing ticket nor the derived 256-bit master key is ever transmitted in cleartext.
    pub fn redeem_encrypted_pair_request(
        &mut self,
        device_id: &str,
        client_pub_b64: &str,
        sealed_b64: &str,
        now_sec: u64,
    ) -> Result<(TrustedDevice, [u8; 32]), PairingError> {
        let trimmed_id = device_id.trim();
        if trimmed_id.is_empty() || trimmed_id.len() > 64 {
            return Err(PairingError::CryptoHandshakeFailed);
        }
        let client_pub_vec =
            base64url_decode(client_pub_b64).map_err(|_| PairingError::CryptoHandshakeFailed)?;
        let client_pub: [u8; 32] = client_pub_vec
            .try_into()
            .map_err(|_| PairingError::CryptoHandshakeFailed)?;

        let ecdh = x25519_ecdh(&self.host_secret_key, &client_pub)
            .map_err(|_| PairingError::CryptoHandshakeFailed)?;
        let host_pub = self.host_public_key();
        let aad_req = format!("pair-req-v1|{trimmed_id}");

        let mut matched: Option<(String, String, [u8; 32])> = None;
        for candidate in self.tickets.values() {
            let master = derive_pairing_master_key(
                &ecdh,
                &candidate.code,
                trimmed_id,
                &client_pub,
                &host_pub,
            );
            let pair_c2s = derive_subkey(&master, b"", "lan-pair-c2s-v1");
            if let Ok((_nonce, plain)) = open_b64_token(&pair_c2s, aad_req.as_bytes(), sealed_b64) {
                if let Ok(inner) = serde_json::from_slice::<EncryptedPairInnerPayload>(&plain) {
                    if inner.ticket == candidate.code {
                        matched = Some((candidate.code.clone(), inner.device_label, master));
                        break;
                    }
                }
            }
        }

        let Some((matched_code, device_label, master_key)) = matched else {
            return Err(PairingError::InvalidOrUsedTicket);
        };

        let trusted = self.redeem_ticket_with_key(
            &matched_code,
            trimmed_id.to_string(),
            device_label,
            master_key,
            now_sec,
        )?;
        Ok((trusted, master_key))
    }

    pub fn verify_session(&self, session_token: &str) -> Result<&TrustedDevice, PairingError> {
        self.trusted_devices
            .values()
            .find(|d| d.session_token == session_token)
            .ok_or(PairingError::UntrustedSession)
    }

    pub fn get_trusted_device(&self, device_id: &str) -> Option<&TrustedDevice> {
        self.trusted_devices.get(device_id)
    }

    pub fn revoke_device(&mut self, device_id: &str) -> bool {
        let removed = self.trusted_devices.remove(device_id).is_some();
        if removed {
            self.save_if_configured();
        }
        removed
    }

    pub fn rename_device(&mut self, device_id: &str, new_label: &str) -> Option<String> {
        let trimmed = new_label.trim();
        if trimmed.is_empty() {
            return None;
        }
        let clean_label: String = trimmed
            .chars()
            .filter(|c| !c.is_control())
            .take(36)
            .collect();
        if clean_label.is_empty() {
            return None;
        }
        let dev = self.trusted_devices.get_mut(device_id)?;
        dev.device_label = clean_label.clone();
        self.save_if_configured();
        Some(clean_label)
    }

    pub fn device_label(&self, device_id: &str) -> Option<String> {
        self.trusted_devices
            .get(device_id)
            .map(|d| d.device_label.clone())
    }

    pub fn list_devices(&self) -> Vec<TrustedDeviceSummary> {
        let mut list: Vec<TrustedDeviceSummary> = self
            .trusted_devices
            .values()
            .map(|d| TrustedDeviceSummary {
                device_id: d.device_id.clone(),
                device_label: d.device_label.clone(),
                paired_at_sec: d.paired_at_sec,
            })
            .collect();
        list.sort_by_key(|d| d.paired_at_sec);
        list
    }
}
