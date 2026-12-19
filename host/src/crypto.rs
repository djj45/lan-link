use std::collections::HashMap;
use std::sync::Mutex;

pub const LANCRY1_MAGIC: &[u8; 8] = b"LANCRY1\0";
pub const LANCRY1_HEADER_LEN: usize = 24;
pub const LANCRY1_MAX_CHUNK_PLAIN: usize = 2 * 1024 * 1024;
pub const LANCRY1_DEFAULT_CHUNK_SIZE: usize = 256 * 1024;

pub use lan_crypto::*;

const REPLAY_WINDOW_MS: u64 = 5 * 60 * 1000;
const REPLAY_MAX_ENTRIES: usize = 4096;

#[derive(Default)]
pub struct ReplayGuard {
    seen: Mutex<HashMap<(String, [u8; 12]), u64>>,
}

impl ReplayGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn verify_fresh_and_record(
        &self,
        device_id: &str,
        nonce: [u8; 12],
        claim_ts_ms: u64,
        now_ms: u64,
    ) -> Result<(), CryptoError> {
        let skew = now_ms.abs_diff(claim_ts_ms);
        if skew > REPLAY_WINDOW_MS {
            return Err(CryptoError::ReplayOrOutOfOrder);
        }

        let mut guard = self.seen.lock().expect("replay guard lock");
        // Expire by the signed timestamp, including the permitted future clock skew.
        // Never evict an entry that could still pass the freshness check.
        if guard.len() >= REPLAY_MAX_ENTRIES {
            guard.retain(|_, expiry| *expiry >= now_ms);
        }
        let key = (device_id.to_owned(), nonce);
        if guard.contains_key(&key) {
            return Err(CryptoError::ReplayOrOutOfOrder);
        }
        if guard.len() >= REPLAY_MAX_ENTRIES {
            return Err(CryptoError::ReplayCacheFull);
        }
        guard.insert(key, claim_ts_ms.saturating_add(REPLAY_WINDOW_MS));
        Ok(())
    }
}

// ============================================================================
// LANCRY1 Streaming Chunked File Encryption & Incremental Decryption
// ============================================================================

pub fn derive_lancry1_key(
    http_key: &[u8; 32],
    stream_salt: &[u8; 16],
    device_id: &str,
) -> [u8; 32] {
    let info = format!("lancry1-file-v1|{device_id}");
    hkdf_sha256_32(stream_salt, http_key, info.as_bytes())
}

pub fn build_lancry1_header(stream_salt: &[u8; 16]) -> [u8; LANCRY1_HEADER_LEN] {
    let mut hdr = [0u8; LANCRY1_HEADER_LEN];
    hdr[..8].copy_from_slice(LANCRY1_MAGIC);
    hdr[8..24].copy_from_slice(stream_salt);
    hdr
}

pub fn encrypt_lancry1_chunk(
    stream_key: &[u8; 32],
    chunk_idx: u64,
    is_final: bool,
    plain: &[u8],
) -> Vec<u8> {
    assert!(plain.len() <= LANCRY1_MAX_CHUNK_PLAIN);
    let final_byte: u8 = u8::from(is_final);
    let len_be = (plain.len() as u32).to_be_bytes();
    let idx_be = chunk_idx.to_be_bytes();

    let mut nonce = [0u8; 12];
    nonce[3] = final_byte;
    nonce[4..12].copy_from_slice(&idx_be);

    let mut aad = [0u8; 13];
    aad[0] = final_byte;
    aad[1..5].copy_from_slice(&len_be);
    aad[5..13].copy_from_slice(&idx_be);

    let ct = chacha20_poly1305_seal(stream_key, &nonce, &aad, plain);
    let mut out = Vec::with_capacity(5 + ct.len());
    out.push(final_byte);
    out.extend_from_slice(&len_be);
    out.extend_from_slice(&ct);
    out
}

#[derive(zeroize::ZeroizeOnDrop)]
pub struct Lancry1StreamDecryptor {
    http_key: [u8; 32],
    device_id: String,
    stream_key: Option<[u8; 32]>,
    chunk_idx: u64,
    saw_final: bool,
    buf: Vec<u8>,
}

impl Lancry1StreamDecryptor {
    pub fn new(http_key: [u8; 32], device_id: impl Into<String>) -> Self {
        Self {
            http_key,
            device_id: device_id.into(),
            stream_key: None,
            chunk_idx: 0,
            saw_final: false,
            buf: Vec::new(),
        }
    }

    pub fn push_bytes(&mut self, incoming: &[u8]) -> Result<Vec<Vec<u8>>, CryptoError> {
        if self.saw_final && !incoming.is_empty() {
            return Err(CryptoError::MalformedStream);
        }
        self.buf.extend_from_slice(incoming);
        let mut out_chunks = Vec::new();
        let mut consumed = 0usize;

        if self.stream_key.is_none() {
            if self.buf.len() < LANCRY1_HEADER_LEN {
                return Ok(out_chunks);
            }
            if &self.buf[..8] != LANCRY1_MAGIC {
                return Err(CryptoError::MalformedStream);
            }
            let mut salt = [0u8; 16];
            salt.copy_from_slice(&self.buf[8..24]);
            self.stream_key = Some(derive_lancry1_key(&self.http_key, &salt, &self.device_id));
            consumed = LANCRY1_HEADER_LEN;
        }

        let stream_key = self.stream_key.expect("initialized stream_key");

        loop {
            let avail = self.buf.len() - consumed;
            if self.saw_final {
                if avail > 0 {
                    return Err(CryptoError::MalformedStream);
                }
                break;
            }
            if avail < 5 {
                break;
            }
            let hdr = &self.buf[consumed..consumed + 5];
            let final_byte = hdr[0];
            if final_byte != 0 && final_byte != 1 {
                return Err(CryptoError::MalformedStream);
            }
            let plain_len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if plain_len > LANCRY1_MAX_CHUNK_PLAIN {
                return Err(CryptoError::MalformedStream);
            }
            let frame_total = 5 + plain_len + 16;
            if avail < frame_total {
                break;
            }

            let idx_be = self.chunk_idx.to_be_bytes();
            let mut nonce = [0u8; 12];
            nonce[3] = final_byte;
            nonce[4..12].copy_from_slice(&idx_be);

            let mut aad = [0u8; 13];
            aad[0..5].copy_from_slice(hdr);
            aad[5..13].copy_from_slice(&idx_be);

            let ct_slice = &self.buf[consumed + 5..consumed + frame_total];
            let plain = chacha20_poly1305_open(&stream_key, &nonce, &aad, ct_slice)?;
            self.chunk_idx += 1;
            consumed += frame_total;
            if final_byte == 1 {
                self.saw_final = true;
            }
            if !plain.is_empty() {
                out_chunks.push(plain);
            }
        }

        if consumed > 0 {
            self.buf.drain(..consumed);
        }
        Ok(out_chunks)
    }

    pub fn finish(&self) -> Result<(), CryptoError> {
        if !self.saw_final || !self.buf.is_empty() {
            return Err(CryptoError::TruncatedStream);
        }
        Ok(())
    }
}
