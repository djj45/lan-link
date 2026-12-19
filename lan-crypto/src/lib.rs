//! Same RustCrypto and Dalek operations on the Host and the Remote.
//! Both targets use the same handshake, key schedule and socket framing.
#![forbid(unsafe_code)]
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305,
};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

mod frames;
mod noise;
pub use frames::*;
pub use noise::{ClientHandshake, ServerHandshake, TrafficKeys};

#[cfg(target_arch = "wasm32")]
mod browser;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    InvalidEncoding,
    InvalidLength,
    LowOrderPublicKey,
    AuthenticationFailed,
    ReplayOrOutOfOrder,
    ReplayCacheFull,
    MalformedStream,
    TruncatedStream,
}

impl CryptoError {
    pub fn as_code(self) -> &'static str {
        match self {
            Self::InvalidEncoding => "invalid_encoding",
            Self::InvalidLength => "invalid_length",
            Self::LowOrderPublicKey => "low_order_public_key",
            Self::AuthenticationFailed => "authentication_failed",
            Self::ReplayOrOutOfOrder => "replay_or_out_of_order",
            Self::ReplayCacheFull => "replay_cache_full",
            Self::MalformedStream => "malformed_encrypted_stream",
            Self::TruncatedStream => "truncated_encrypted_stream",
        }
    }
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut output = [0; N];
    getrandom::fill(&mut output).expect("OS CSPRNG unavailable");
    output
}

pub fn hex_encode(data: &[u8]) -> String {
    hex::encode(data)
}

pub fn hex_decode(s: &str) -> Result<Vec<u8>, CryptoError> {
    hex::decode(s).map_err(|_| CryptoError::InvalidEncoding)
}

pub fn hex_decode_32(s: &str) -> Result<[u8; 32], CryptoError> {
    let mut output = [0; 32];
    hex::decode_to_slice(s, &mut output).map_err(|_| CryptoError::InvalidEncoding)?;
    Ok(output)
}

pub fn base64url_encode(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

pub fn base64url_decode(s: &str) -> Result<Vec<u8>, CryptoError> {
    URL_SAFE_NO_PAD
        .decode(s)
        .map_err(|_| CryptoError::InvalidEncoding)
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

pub fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8], out_len: usize) -> Vec<u8> {
    assert!(out_len <= 255 * 32, "HKDF-SHA256 max length exceeded");
    let mut out = vec![0; out_len];
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, &mut out)
        .expect("bounded HKDF length");
    out
}

pub fn hkdf_sha256_32(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, &mut out)
        .expect("32-byte HKDF output");
    out
}

pub fn x25519(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    x25519_dalek::x25519(*scalar, *point)
}

pub fn x25519_base(scalar: &[u8; 32]) -> [u8; 32] {
    PublicKey::from(&StaticSecret::from(*scalar)).to_bytes()
}

pub fn x25519_ecdh(secret: &[u8; 32], peer: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
    let shared = StaticSecret::from(*secret).diffie_hellman(&PublicKey::from(*peer));
    if !shared.was_contributory() {
        return Err(CryptoError::LowOrderPublicKey);
    }
    Ok(shared.to_bytes())
}

pub fn chacha20_poly1305_seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], msg: &[u8]) -> Vec<u8> {
    ChaCha20Poly1305::new(key.into())
        .encrypt(nonce.into(), Payload { msg, aad })
        .expect("bounded LAN Control payload")
}

pub fn chacha20_poly1305_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    msg: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    ChaCha20Poly1305::new(key.into())
        .decrypt(nonce.into(), Payload { msg, aad })
        .map_err(|_| CryptoError::AuthenticationFailed)
}

pub fn host_pubkey_fingerprint(host_pub: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"lan-control-fp-v1|");
    hasher.update(host_pub);
    let digest = hasher.finalize();
    let hex = hex_encode(&digest[..8]).to_ascii_uppercase();
    format!(
        "{}·{}·{}·{}",
        &hex[..4],
        &hex[4..8],
        &hex[8..12],
        &hex[12..]
    )
}

pub fn derive_pairing_master_key(
    ecdh_shared: &[u8; 32],
    ticket_code: &str,
    device_id: &str,
    client_pub: &[u8; 32],
    host_pub: &[u8; 32],
) -> [u8; 32] {
    let mut salt_hasher = Sha256::new();
    salt_hasher.update(b"lan-control-pair-salt-v1|");
    salt_hasher.update(ticket_code.as_bytes());
    let salt = salt_hasher.finalize();

    let mut info = Vec::with_capacity(64 + device_id.len() + 64);
    info.extend_from_slice(b"lan-control-master-v1|");
    info.extend_from_slice(device_id.as_bytes());
    info.push(b'|');
    info.extend_from_slice(client_pub);
    info.push(b'|');
    info.extend_from_slice(host_pub);

    hkdf_sha256_32(&salt, ecdh_shared, &info)
}

pub fn derive_subkey(master_key: &[u8; 32], salt: &[u8], purpose: &str) -> [u8; 32] {
    hkdf_sha256_32(salt, master_key, purpose.as_bytes())
}
