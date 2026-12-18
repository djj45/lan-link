use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    InvalidOrUsedTicket,
    ExpiredTicket,
    UntrustedSession,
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
        let session_token = format!("tok_{}_{}", device_id_str, self.next_token_seq);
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
}
