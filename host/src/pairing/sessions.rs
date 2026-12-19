//! In-memory only. Pairing renewal and revocation drop the entire device entry.
//! Closing one socket cancels only the requests authenticated by that session.
use super::PairingStore;
use crate::crypto::TrafficKeys;
use tokio::{sync::watch, time::Instant};
use zeroize::Zeroizing;

const MAX_SESSIONS_PER_DEVICE: usize = 16;

pub(super) struct LiveSession {
    keys: TrafficKeys,
    cancel: watch::Sender<()>,
    // None once the single WebSocket has claimed this handshake.
    pending_until: Option<Instant>,
}

impl LiveSession {
    fn expired(&self) -> bool {
        self.pending_until
            .is_some_and(|expiry| Instant::now() >= expiry)
    }
}

pub(crate) enum InstallError {
    PairingChanged,
    Full,
}

impl PairingStore {
    pub(crate) fn install_session(
        &mut self,
        device: &str,
        pairing: &[u8; 32],
        keys: TrafficKeys,
        expires: Instant,
    ) -> Result<(), InstallError> {
        // The handshake ran outside the pairing lock.
        let current = self
            .get_trusted_device(device)
            .and_then(|d| d.master_key_bytes())
            .map(Zeroizing::new)
            .ok_or(InstallError::PairingChanged)?;
        if *current != *pairing {
            return Err(InstallError::PairingChanged);
        }
        let entries = self.sessions.entry(device.into()).or_default();
        entries.retain(|_, session| !session.expired());
        if entries.len() >= MAX_SESSIONS_PER_DEVICE || entries.contains_key(keys.id()) {
            return Err(InstallError::Full);
        }
        entries.insert(
            keys.id().to_owned(),
            LiveSession {
                keys,
                cancel: watch::channel(()).0,
                pending_until: Some(expires),
            },
        );
        Ok(())
    }

    pub(crate) fn session_access(
        &self,
        device: &str,
        sid: &str,
    ) -> Option<(&TrafficKeys, watch::Receiver<()>)> {
        let session = self.sessions.get(device)?.get(sid)?;
        if session.expired() {
            return None;
        }
        Some((&session.keys, session.cancel.subscribe()))
    }

    pub(crate) fn claim_control(&mut self, device: &str, sid: &str) -> bool {
        let Some(entry) = self.sessions.get_mut(device).and_then(|s| s.get_mut(sid)) else {
            return false;
        };
        !entry.expired() && entry.pending_until.take().is_some()
    }

    pub(crate) fn remove_session(&mut self, device: &str, sid: &str, only_expired: bool) {
        if let Some(entries) = self.sessions.get_mut(device) {
            if !only_expired || entries.get(sid).is_some_and(LiveSession::expired) {
                entries.remove(sid);
            }
            if entries.is_empty() {
                self.sessions.remove(device);
            }
        }
    }

    pub fn active_connections(&self, device: &str) -> usize {
        self.sessions.get(device).map_or(0, |entries| {
            entries
                .values()
                .filter(|s| s.pending_until.is_none())
                .count()
        })
    }
}
