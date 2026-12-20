//! Authenticated envelopes and WebSocket framing shared by the Host and Remote.
use crate::{
    base64url_decode, base64url_encode, chacha20_poly1305_open, chacha20_poly1305_seal,
    derive_subkey, random_bytes, CryptoError,
};

pub(crate) const WS_AAD: usize = 9;
const WS_TAG: usize = 16;

pub const WS_KIND_TEXT: u8 = 0x01;
pub const WS_KIND_BINARY: u8 = 0x02;

pub fn seal_b64_token(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> String {
    let nonce = random_bytes::<12>();
    let ct = chacha20_poly1305_seal(key, &nonce, aad, plaintext);
    let mut combined = Vec::with_capacity(12 + ct.len());
    combined.extend_from_slice(&nonce);
    combined.extend_from_slice(&ct);
    base64url_encode(&combined)
}

pub fn open_b64_token(
    key: &[u8; 32],
    aad: &[u8],
    token_b64: &str,
) -> Result<([u8; 12], Vec<u8>), CryptoError> {
    let raw = base64url_decode(token_b64)?;
    if raw.len() < 12 + 16 {
        return Err(CryptoError::AuthenticationFailed);
    }
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&raw[..12]);
    let plain = chacha20_poly1305_open(key, &nonce, aad, &raw[12..])?;
    Ok((nonce, plain))
}

pub fn http_exchange_key(http_key: &[u8; 32], auth: &str) -> [u8; 32] {
    derive_subkey(http_key, auth.as_bytes(), "lan-http-exchange-v2")
}

pub fn ws_auth_key(ws_key: &[u8; 32]) -> [u8; 32] {
    derive_subkey(ws_key, b"", "lan-ws-auth-v3")
}

#[derive(zeroize::ZeroizeOnDrop)]
pub struct WsCipherSession {
    tx_key: [u8; 32],
    rx_key: [u8; 32],
    tx_seq: u64,
    rx_seq: u64,
}

impl WsCipherSession {
    pub fn new_host(ws_key: &[u8; 32], conn_salt: &[u8; 16]) -> Self {
        Self {
            tx_key: derive_subkey(ws_key, conn_salt, "ws-conn-s2c-v1"),
            rx_key: derive_subkey(ws_key, conn_salt, "ws-conn-c2s-v1"),
            tx_seq: 0,
            rx_seq: 0,
        }
    }

    pub fn new_client(ws_key: &[u8; 32], conn_salt: &[u8; 16]) -> Self {
        Self {
            tx_key: derive_subkey(ws_key, conn_salt, "ws-conn-c2s-v1"),
            rx_key: derive_subkey(ws_key, conn_salt, "ws-conn-s2c-v1"),
            tx_seq: 0,
            rx_seq: 0,
        }
    }

    pub fn seal_frame(&mut self, kind: u8, payload: &[u8]) -> Vec<u8> {
        let seq = self.tx_seq;
        self.tx_seq = self.tx_seq.checked_add(1).expect("ws tx_seq overflow");

        let mut nonce = [0u8; 12];
        nonce[4..12].copy_from_slice(&seq.to_be_bytes());

        let mut aad = [0u8; WS_AAD];
        aad[0] = kind;
        aad[1..].copy_from_slice(&seq.to_be_bytes());

        let ct = chacha20_poly1305_seal(&self.tx_key, &nonce, &aad, payload);
        let mut wire = Vec::with_capacity(WS_AAD + ct.len());
        wire.extend_from_slice(&aad);
        wire.extend_from_slice(&ct);
        wire
    }

    pub fn open_frame(&mut self, wire: &[u8]) -> Result<(u8, Vec<u8>), CryptoError> {
        let (header, body) = wire
            .split_at_checked(WS_AAD)
            .ok_or(CryptoError::AuthenticationFailed)?;
        let (nonce, next) = self.check_header(header, body.len())?;
        let plain = chacha20_poly1305_open(&self.rx_key, &nonce, header, body)?;
        self.rx_seq = next;
        Ok((header[0], plain))
    }

    // Validate the shape and sequence before allocating a plaintext buffer.
    // Only commit the new sequence after successful authentication.
    fn check_header(&self, header: &[u8], body_len: usize) -> Result<([u8; 12], u64), CryptoError> {
        if header.len() != WS_AAD || body_len < WS_TAG {
            return Err(CryptoError::AuthenticationFailed);
        }
        let kind = header[0];
        if kind != WS_KIND_TEXT && kind != WS_KIND_BINARY {
            return Err(CryptoError::AuthenticationFailed);
        }
        let mut seq_bytes = [0u8; 8];
        seq_bytes.copy_from_slice(&header[1..]);
        let seq = u64::from_be_bytes(seq_bytes);
        if seq != self.rx_seq {
            return Err(CryptoError::ReplayOrOutOfOrder);
        }

        let mut nonce = [0u8; 12];
        nonce[4..12].copy_from_slice(&seq_bytes);
        let next = seq.checked_add(1).ok_or(CryptoError::ReplayOrOutOfOrder)?;
        Ok((nonce, next))
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn open_body(
        &mut self,
        header: &[u8],
        body: &mut [u8],
    ) -> Result<usize, CryptoError> {
        use chacha20poly1305::{
            aead::{AeadInOut, KeyInit},
            ChaCha20Poly1305, Tag,
        };
        let (nonce, next) = self.check_header(header, body.len())?;
        let (message, tag) = body.split_at_mut(body.len() - WS_TAG);
        let tag = Tag::try_from(&*tag).map_err(|_| CryptoError::AuthenticationFailed)?;
        ChaCha20Poly1305::new((&self.rx_key).into())
            .decrypt_inout_detached((&nonce).into(), header, message.into(), &tag)
            .map_err(|_| CryptoError::AuthenticationFailed)?;
        self.rx_seq = next;
        Ok(message.len())
    }
}
