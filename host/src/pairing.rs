mod sessions;
pub(crate) use sessions::InstallError;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fs, io};

use serde::{Deserialize, Serialize};
use zeroize::{ZeroizeOnDrop, Zeroizing};

use crate::net_discovery::{rank_lan_candidates, system_ipv4_interfaces, NicCandidate};
use crate::storage::write_private_json;
use crate::transport::{Mode, Transport};

use crate::crypto::{
    base64url_decode, base64url_encode, derive_pairing_master_key, derive_subkey, hex_decode_32,
    hex_encode, host_pubkey_fingerprint, open_b64_token, random_bytes, x25519_base, x25519_ecdh,
};

/// Chosen on the issuing computer. No field supplied by the Remote can
/// grant more authority than the live, single-use ticket permits.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    #[default]
    Control,
    Transfer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairingTicket {
    pub access: Access,
    pub code: String,
    pub expires_at_sec: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    #[serde(default)]
    pub access: Access,
    #[serde(default)]
    pub mode: Mode,
    pub device_id: String,
    pub device_label: String,
    #[serde(default)]
    pub master_key_hex: String,
    pub paired_at_sec: u64,
}

impl std::fmt::Debug for TrustedDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrustedDevice")
            .field("device_id", &self.device_id)
            .field("device_label", &self.device_label)
            .field("paired_at_sec", &self.paired_at_sec)
            .finish_non_exhaustive()
    }
}

impl TrustedDevice {
    pub fn master_key_bytes(&self) -> Option<[u8; 32]> {
        hex_decode_32(&self.master_key_hex).ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedDeviceSummary {
    pub access: Access,
    pub mode: Mode,
    pub device_id: String,
    pub device_label: String,
    pub paired_at_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    InvalidOrUsedTicket,
    ExpiredTicket,
    DeviceIdUnavailable,
    CryptoHandshakeFailed,
    PersistenceFailed,
}

impl PairingError {
    pub fn as_code(&self) -> &'static str {
        match self {
            Self::InvalidOrUsedTicket => "invalid_or_used_ticket",
            Self::ExpiredTicket => "expired_ticket",
            Self::DeviceIdUnavailable => "device_id_unavailable",
            Self::CryptoHandshakeFailed => "crypto_handshake_failed",
            Self::PersistenceFailed => "state_save_failed",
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

fn valid_device_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && !matches!(id, "host" | "all")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn sanitize_device_label(raw: &str) -> String {
    // Strip direction overrides, marks and isolates while preserving normal
    // international labels (including emoji joined by a zero-width joiner).
    raw.trim()
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{206f}'
                )
        })
        .take(36)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn initial_label(raw: &str) -> String {
    let label = sanitize_device_label(raw);
    if label.is_empty() {
        "Mobile Browser".into()
    } else {
        label
    }
}

#[derive(Deserialize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EncryptedPairInnerPayload {
    ticket: String,
    device_label: String,
    previous_proof: Option<String>,
}

// Copy only the handshake inputs so the CPU work does not hold the store lock.
#[derive(ZeroizeOnDrop)]
pub(crate) struct PairingChallenge {
    secret: [u8; 32],
    host_pub: [u8; 32],
    tickets: Vec<String>,
}

pub(crate) struct VerifiedPairing {
    inner: EncryptedPairInnerPayload,
    id: String,
    master: Zeroizing<[u8; 32]>,
}

impl PairingChallenge {
    pub(crate) fn verify(
        &self,
        device_id: &str,
        client_pub_b64: &str,
        sealed: &str,
    ) -> Result<VerifiedPairing, PairingError> {
        if !valid_device_id(device_id)
            || client_pub_b64.len() != 43
            || !(38..=2048).contains(&sealed.len())
        {
            return Err(PairingError::CryptoHandshakeFailed);
        }
        let client_pub: [u8; 32] = base64url_decode(client_pub_b64)
            .map_err(|_| PairingError::CryptoHandshakeFailed)?
            .try_into()
            .map_err(|_| PairingError::CryptoHandshakeFailed)?;
        let ecdh = x25519_ecdh(&self.secret, &client_pub)
            .map(Zeroizing::new)
            .map_err(|_| PairingError::CryptoHandshakeFailed)?;
        let aad = format!("pair-req-v1|{device_id}");
        for ticket in &self.tickets {
            let master = Zeroizing::new(derive_pairing_master_key(
                &ecdh,
                ticket,
                device_id,
                &client_pub,
                &self.host_pub,
            ));
            let key = Zeroizing::new(derive_subkey(&master, b"", "lan-pair-c2s-v1"));
            let Ok((_, plain)) = open_b64_token(&key, aad.as_bytes(), sealed) else {
                continue;
            };
            let plain = Zeroizing::new(plain);
            let Ok(inner) = serde_json::from_slice::<EncryptedPairInnerPayload>(&plain) else {
                continue;
            };
            if inner.ticket == *ticket {
                return Ok(VerifiedPairing {
                    inner,
                    id: device_id.to_owned(),
                    master,
                });
            }
        }
        Err(PairingError::InvalidOrUsedTicket)
    }
}

pub struct PairingStore {
    pub(crate) transport: Transport,
    lan_interfaces: fn() -> Vec<NicCandidate>,
    host_secret_key: [u8; 32],
    host_public_key: OnceLock<[u8; 32]>,
    trusted_devices: HashMap<String, TrustedDevice>,
    sessions: HashMap<String, HashMap<String, sessions::LiveSession>>,
    retired_ids: BTreeSet<String>,
    active_ticket: Option<PairingTicket>,
    ephemeral_tickets: Vec<PairingTicket>,
    ticket_access: Access,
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
    host_secret_key_hex: Option<String>,
    devices: Vec<TrustedDevice>,
    #[serde(default)]
    retired_ids: BTreeSet<String>,
}

impl PairingStore {
    pub fn new() -> Self {
        Self {
            transport: Transport::default(),
            lan_interfaces: system_ipv4_interfaces,
            host_secret_key: random_bytes::<32>(),
            host_public_key: OnceLock::new(),
            trusted_devices: HashMap::new(),
            sessions: HashMap::new(),
            retired_ids: BTreeSet::new(),
            active_ticket: None,
            ephemeral_tickets: Vec::new(),
            ticket_access: Access::default(),
            persistence_path: None,
        }
    }

    pub fn load_with_persistence(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let mut store = Self {
            persistence_path: Some(path.to_owned()),
            ..Self::new()
        };
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                store.save_devices(&store.trusted_devices, &store.retired_ids)?;
                return Ok(store);
            }
            Err(e) => return Err(e),
            Ok(meta) if !meta.is_file() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected a regular pairing state file",
                ))
            }
            Ok(_) => {}
        }
        let file = crate::storage::open_private(path)?;
        let parsed: PersistedPairingData = serde_json::from_reader(file)?;
        store.retired_ids = parsed.retired_ids;
        // Pre-encryption state has no key fields at all. Only these devices need a new scan.
        if parsed.host_secret_key_hex.is_none()
            && parsed.devices.iter().all(|d| d.master_key_hex.is_empty())
        {
            store.save_devices(&store.trusted_devices, &store.retired_ids)?;
            return Ok(store);
        }
        store.host_secret_key =
            hex_decode_32(parsed.host_secret_key_hex.as_deref().unwrap_or_default())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid Host key"))?;
        for mut dev in parsed.devices {
            dev.device_label = initial_label(&dev.device_label);
            if !valid_device_id(&dev.device_id)
                || store.retired_ids.contains(&dev.device_id)
                || dev.master_key_bytes().is_none()
                || store.trusted_devices.contains_key(&dev.device_id)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid trusted device state",
                ));
            }
            store.trusted_devices.insert(dev.device_id.clone(), dev);
        }
        Ok(store)
    }

    pub fn with_transport(mut self, transport: Transport) -> Self {
        self.sessions.clear();
        self.active_ticket = None;
        self.ephemeral_tickets.clear();
        self.transport = transport;
        self
    }

    pub fn mode(&self) -> Mode {
        self.transport.mode()
    }

    pub fn switch_mode(&mut self, mode: Mode) -> io::Result<bool> {
        // All session and ticket operations share the pairing lock. A failed
        // TLS configuration or disk write leaves the previous mode intact.
        if !self.transport.switch(mode)? {
            return Ok(false);
        }
        self.sessions.clear();
        self.active_ticket = None;
        self.ephemeral_tickets.clear();
        Ok(true)
    }

    pub(crate) fn host_secret_key_copy(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.host_secret_key)
    }

    pub fn host_public_key(&self) -> [u8; 32] {
        *self
            .host_public_key
            .get_or_init(|| x25519_base(&self.host_secret_key))
    }

    pub fn host_public_key_b64(&self) -> String {
        base64url_encode(&self.host_public_key())
    }

    pub fn host_fingerprint(&self) -> String {
        host_pubkey_fingerprint(&self.host_public_key())
    }

    pub fn build_pairing_url(&self, host_ip: &str, port: u16, ticket_code: &str) -> String {
        let policy = self.transport.current();
        let host = policy.external_host().unwrap_or(host_ip);
        format!(
            "{}://{host}:{port}/#ticket={ticket_code}&pk={}",
            self.mode().scheme(),
            self.host_public_key_b64()
        )
    }

    pub fn with_lan_discovery(mut self, interfaces: fn() -> Vec<NicCandidate>) -> Self {
        self.lan_interfaces = interfaces;
        self
    }

    /// Refresh interfaces for each poll, including hotspot address changes.
    /// Do not advertise a loopback QR when the computer is offline.
    pub fn pairing_links(&self, port: u16, ticket_code: &str) -> Vec<(String, String, String)> {
        let policy = self.transport.current();
        let addresses = if let Some(domain) = policy.external_host() {
            vec![("TLS".to_owned(), domain.to_owned())]
        } else {
            rank_lan_candidates(&(self.lan_interfaces)())
                .into_iter()
                .map(|c| (c.interface_name, c.ip.to_string()))
                .collect::<Vec<_>>()
        };
        addresses
            .into_iter()
            .map(|(name, address)| {
                let url = self.build_pairing_url(&address, port, ticket_code);
                (name, address, url)
            })
            .collect()
    }

    fn save_devices(
        &self,
        devices: &HashMap<String, TrustedDevice>,
        retired_ids: &BTreeSet<String>,
    ) -> io::Result<()> {
        let Some(path) = &self.persistence_path else {
            return Ok(());
        };
        write_private_json(
            path,
            &PersistedPairingData {
                host_secret_key_hex: Some(hex_encode(&self.host_secret_key)),
                devices: devices.values().cloned().collect(),
                retired_ids: retired_ids.clone(),
            },
        )
    }

    pub fn set_ticket_access(&mut self, access: Access) {
        if self.ticket_access != access {
            self.active_ticket = None;
            self.ticket_access = access;
        }
    }

    pub fn issue_ticket(
        &mut self,
        code: impl Into<String>,
        now_sec: u64,
        ttl_sec: u64,
    ) -> PairingTicket {
        // An explicit refresh retires the previous QR even if it was never scanned.
        let ticket = PairingTicket {
            access: self.ticket_access,
            code: code.into(),
            expires_at_sec: now_sec.saturating_add(ttl_sec),
        };
        self.active_ticket = Some(ticket.clone());
        ticket
    }

    pub fn current_or_issue_ticket(&mut self, now_sec: u64, ttl_sec: u64) -> PairingTicket {
        if let Some(existing) = &self.active_ticket {
            if now_sec < existing.expires_at_sec {
                return existing.clone();
            }
        }
        self.issue_random_ticket(now_sec, ttl_sec)
    }

    pub fn issue_random_ticket(&mut self, now_sec: u64, ttl_sec: u64) -> PairingTicket {
        let code = format!("tkt_{}", base64url_encode(&random_bytes::<16>()));
        self.issue_ticket(code, now_sec, ttl_sec)
    }

    /// Issues an independent, short-lived, single-use ticket for an approved LAN
    /// computer direct-join request with the exact access chosen by the host user.
    pub fn issue_direct_join_ticket(
        &mut self,
        access: Access,
        now_sec: u64,
        ttl_sec: u64,
    ) -> PairingTicket {
        self.ephemeral_tickets
            .retain(|t| now_sec < t.expires_at_sec);
        while self.ephemeral_tickets.len() >= 4 {
            self.ephemeral_tickets.remove(0);
        }
        let ticket = PairingTicket {
            access,
            code: format!("tkt_{}", base64url_encode(&random_bytes::<16>())),
            expires_at_sec: now_sec.saturating_add(ttl_sec),
        };
        self.ephemeral_tickets.push(ticket.clone());
        ticket
    }

    /// Low-level direct ticket redemption helper (used in unit tests).
    pub fn redeem_ticket(
        &mut self,
        code: &str,
        device_id: impl Into<String>,
        device_label: impl Into<String>,
        now_sec: u64,
    ) -> Result<TrustedDevice, PairingError> {
        self.commit_pairing(
            VerifiedPairing {
                inner: EncryptedPairInnerPayload {
                    ticket: code.to_owned(),
                    device_label: device_label.into(),
                    previous_proof: None,
                },
                id: device_id.into(),
                master: Zeroizing::new(random_bytes()),
            },
            now_sec,
        )
        .map(|(dev, _)| dev)
    }

    pub(crate) fn challenge(&self, now_sec: u64) -> Result<PairingChallenge, PairingError> {
        let mut tickets = Vec::with_capacity(1 + self.ephemeral_tickets.len());
        let mut saw_expired = false;
        if let Some(ticket) = &self.active_ticket {
            if now_sec < ticket.expires_at_sec {
                tickets.push(ticket.code.clone());
            } else {
                saw_expired = true;
            }
        }
        for ticket in &self.ephemeral_tickets {
            if now_sec < ticket.expires_at_sec {
                tickets.push(ticket.code.clone());
            } else {
                saw_expired = true;
            }
        }
        if tickets.is_empty() {
            return Err(if saw_expired {
                PairingError::ExpiredTicket
            } else {
                PairingError::InvalidOrUsedTicket
            });
        }
        Ok(PairingChallenge {
            secret: self.host_secret_key,
            host_pub: self.host_public_key(),
            tickets,
        })
    }

    pub(crate) fn commit_pairing(
        &mut self,
        verified: VerifiedPairing,
        now_sec: u64,
    ) -> Result<(TrustedDevice, Zeroizing<[u8; 32]>), PairingError> {
        let VerifiedPairing { inner, id, master } = verified;
        // Recheck the live ticket after verification. A refresh, another
        // phone's redemption or a revocation may have happened in the meantime.
        let (ticket_access, matched_ephemeral_idx) = if let Some(t) = self
            .active_ticket
            .as_ref()
            .filter(|t| t.code == inner.ticket)
        {
            if now_sec >= t.expires_at_sec {
                return Err(PairingError::ExpiredTicket);
            }
            (t.access, None)
        } else if let Some(idx) = self
            .ephemeral_tickets
            .iter()
            .position(|t| t.code == inner.ticket)
        {
            let t = &self.ephemeral_tickets[idx];
            if now_sec >= t.expires_at_sec {
                self.ephemeral_tickets.remove(idx);
                return Err(PairingError::ExpiredTicket);
            }
            (t.access, Some(idx))
        } else {
            return Err(PairingError::InvalidOrUsedTicket);
        };
        if !valid_device_id(&id) {
            return Err(PairingError::CryptoHandshakeFailed);
        }
        if self.retired_ids.contains(&id) {
            return Err(PairingError::DeviceIdUnavailable);
        }
        if let Some(previous) = self.trusted_devices.get(&id) {
            if previous.mode != self.mode() {
                return Err(PairingError::DeviceIdUnavailable);
            }
            // A fresh QR authorizes a new device. Keeping a previous identity
            // also requires its old key, bound to this new handshake.
            let old = previous
                .master_key_bytes()
                .map(Zeroizing::new)
                .ok_or(PairingError::DeviceIdUnavailable)?;
            let proof = inner
                .previous_proof
                .as_deref()
                .ok_or(PairingError::DeviceIdUnavailable)?;
            let key = Zeroizing::new(derive_subkey(&old, &master[..], "lan-pair-renew-v1"));
            let (_, plain) = open_b64_token(&key, id.as_bytes(), proof)
                .map_err(|_| PairingError::DeviceIdUnavailable)?;
            if !plain.is_empty() {
                return Err(PairingError::DeviceIdUnavailable);
            }
        }
        let trusted = TrustedDevice {
            access: ticket_access,
            mode: self.mode(),
            device_id: id.clone(),
            device_label: initial_label(&inner.device_label),
            master_key_hex: hex_encode(&master[..]),
            paired_at_sec: now_sec,
        };
        let mut updated = self.trusted_devices.clone();
        updated.insert(id.clone(), trusted.clone());
        self.save_devices(&updated, &self.retired_ids)
            .map_err(|_| PairingError::PersistenceFailed)?;
        self.trusted_devices = updated;
        self.sessions.remove(&id);
        if let Some(idx) = matched_ephemeral_idx {
            self.ephemeral_tickets.remove(idx);
        } else {
            self.active_ticket = None;
        }
        self.ephemeral_tickets
            .retain(|t| now_sec < t.expires_at_sec);
        Ok((trusted, master))
    }

    pub fn redeem_encrypted_pair_request(
        &mut self,
        device_id: &str,
        client_pub_b64: &str,
        sealed_b64: &str,
        now_sec: u64,
    ) -> Result<(TrustedDevice, [u8; 32]), PairingError> {
        let verified = self
            .challenge(now_sec)?
            .verify(device_id, client_pub_b64, sealed_b64)?;
        self.commit_pairing(verified, now_sec)
            .map(|(device, key)| (device, *key))
    }

    // The share directory can outlive a pairing database (for example when
    // starting the Host in another working directory). Old grants must not
    // become claimable by a new phone which happens to submit the same ID.
    pub(crate) fn reserve_unpaired_ids(&mut self, ids: impl IntoIterator<Item = String>) {
        for id in ids {
            if valid_device_id(&id) && !self.trusted_devices.contains_key(&id) {
                self.retired_ids.insert(id);
            }
        }
    }

    pub fn get_trusted_device(&self, device_id: &str) -> Option<&TrustedDevice> {
        self.trusted_devices
            .get(device_id)
            .filter(|d| d.mode == self.mode())
    }

    pub fn revoke_device(&mut self, device_id: &str) -> io::Result<bool> {
        let mut updated = self.trusted_devices.clone();
        if updated.remove(device_id).is_none() {
            return Ok(false);
        }
        // File grants refer to device IDs. Never assign a revoked ID to a new phone.
        let mut retired = self.retired_ids.clone();
        retired.insert(device_id.to_owned());
        self.save_devices(&updated, &retired)?;
        self.retired_ids = retired;
        self.trusted_devices = updated;
        self.sessions.remove(device_id);
        Ok(true)
    }

    pub fn rename_device(
        &mut self,
        device_id: &str,
        new_label: &str,
    ) -> io::Result<Option<String>> {
        let clean_label = sanitize_device_label(new_label);
        if clean_label.is_empty() {
            return Ok(None);
        }
        let mut updated = self.trusted_devices.clone();
        let Some(dev) = updated.get_mut(device_id) else {
            return Ok(None);
        };
        dev.device_label = clean_label.clone();
        self.save_devices(&updated, &self.retired_ids)?;
        self.trusted_devices = updated;
        Ok(Some(clean_label))
    }

    pub fn device_label(&self, device_id: &str) -> Option<String> {
        self.get_trusted_device(device_id)
            .map(|d| d.device_label.clone())
    }

    pub fn list_devices(&self) -> Vec<TrustedDeviceSummary> {
        let mut list: Vec<TrustedDeviceSummary> = self
            .trusted_devices
            .values()
            .map(|d| TrustedDeviceSummary {
                access: d.access,
                mode: d.mode,
                device_id: d.device_id.clone(),
                device_label: d.device_label.clone(),
                paired_at_sec: d.paired_at_sec,
            })
            .collect();
        list.sort_by_key(|d| d.paired_at_sec);
        list
    }
}
