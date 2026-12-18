use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairingTicket {
    pub code: String,
    pub expires_at_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDevice {
    pub device_id: String,
    pub device_label: String,
    pub session_token: String,
    pub paired_at_sec: u64,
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
}

impl PairingError {
    pub fn as_code(&self) -> &'static str {
        match self {
            Self::InvalidOrUsedTicket => "invalid_or_used_ticket",
            Self::ExpiredTicket => "expired_ticket",
            Self::UntrustedSession => "untrusted_session",
        }
    }
}

pub fn unix_now_sec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_hex(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    if getrandom::getrandom(&mut bytes).is_err() {
        let fallback = unix_now_sec().to_be_bytes();
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = fallback[i % fallback.len()] ^ ((i as u8).wrapping_mul(37));
        }
    }
    let mut out = String::with_capacity(num_bytes * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[derive(Default)]
pub struct PairingStore {
    tickets: HashMap<String, PairingTicket>,
    trusted_devices: HashMap<String, TrustedDevice>,
    next_token_seq: u64,
}

impl PairingStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue_ticket(
        &mut self,
        code: impl Into<String>,
        now_sec: u64,
        ttl_sec: u64,
    ) -> PairingTicket {
        let code_str = code.into();
        let ticket = PairingTicket {
            code: code_str.clone(),
            expires_at_sec: now_sec.saturating_add(ttl_sec),
        };
        self.tickets.insert(code_str, ticket.clone());
        ticket
    }

    pub fn issue_random_ticket(&mut self, now_sec: u64, ttl_sec: u64) -> PairingTicket {
        let code = format!("tkt_{}", random_hex(16));
        self.issue_ticket(code, now_sec, ttl_sec)
    }

    pub fn redeem_ticket(
        &mut self,
        code: &str,
        device_id: impl Into<String>,
        device_label: impl Into<String>,
        now_sec: u64,
    ) -> Result<TrustedDevice, PairingError> {
        let ticket = self
            .tickets
            .remove(code)
            .ok_or(PairingError::InvalidOrUsedTicket)?;

        if now_sec > ticket.expires_at_sec {
            return Err(PairingError::ExpiredTicket);
        }

        self.next_token_seq += 1;
        let device_id_str = device_id.into();
        let session_token = format!("tok_{}_{}", self.next_token_seq, random_hex(24));
        let trusted = TrustedDevice {
            device_id: device_id_str.clone(),
            device_label: device_label.into(),
            session_token,
            paired_at_sec: now_sec,
        };
        self.trusted_devices
            .insert(device_id_str, trusted.clone());
        Ok(trusted)
    }

    pub fn verify_session(&self, session_token: &str) -> Result<&TrustedDevice, PairingError> {
        self.trusted_devices
            .values()
            .find(|d| d.session_token == session_token)
            .ok_or(PairingError::UntrustedSession)
    }

    pub fn revoke_device(&mut self, device_id: &str) -> bool {
        self.trusted_devices.remove(device_id).is_some()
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
