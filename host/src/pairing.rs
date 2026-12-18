use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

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
    active_ticket: Option<PairingTicket>,
    persistence_path: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, Default)]
struct PersistedPairingData {
    devices: Vec<TrustedDevice>,
    next_token_seq: u64,
}

impl PairingStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_with_persistence(path: impl AsRef<Path>) -> Self {
        let path_buf = path.as_ref().to_path_buf();
        let mut store = Self {
            persistence_path: Some(path_buf.clone()),
            ..Self::default()
        };
        if let Ok(raw) = fs::read_to_string(&path_buf) {
            if let Ok(parsed) = serde_json::from_str::<PersistedPairingData>(&raw) {
                store.next_token_seq = parsed.next_token_seq;
                for dev in parsed.devices {
                    store.trusted_devices.insert(dev.device_id.clone(), dev);
                }
            }
        }
        store
    }

    fn save_if_configured(&self) {
        let Some(path) = &self.persistence_path else {
            return;
        };
        let payload = PersistedPairingData {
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
        let code_str = code.into();
        let ticket = PairingTicket {
            code: code_str.clone(),
            expires_at_sec: now_sec.saturating_add(ttl_sec),
        };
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
        if self.active_ticket.as_ref().map(|t| t.code.as_str()) == Some(code) {
            self.active_ticket = None;
        }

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
        self.save_if_configured();
        Ok(trusted)
    }

    pub fn verify_session(&self, session_token: &str) -> Result<&TrustedDevice, PairingError> {
        self.trusted_devices
            .values()
            .find(|d| d.session_token == session_token)
            .ok_or(PairingError::UntrustedSession)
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
