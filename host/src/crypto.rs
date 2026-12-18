use std::collections::VecDeque;
use std::sync::Mutex;

pub const WS_KIND_TEXT: u8 = 0x01;
pub const WS_KIND_BINARY: u8 = 0x02;

pub const LANCRY1_MAGIC: &[u8; 8] = b"LANCRY1\0";
pub const LANCRY1_HEADER_LEN: usize = 24;
pub const LANCRY1_MAX_CHUNK_PLAIN: usize = 2 * 1024 * 1024;
pub const LANCRY1_DEFAULT_CHUNK_SIZE: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    InvalidEncoding,
    InvalidLength,
    LowOrderPublicKey,
    AuthenticationFailed,
    ReplayOrOutOfOrder,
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
            Self::MalformedStream => "malformed_encrypted_stream",
            Self::TruncatedStream => "truncated_encrypted_stream",
        }
    }
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    getrandom::getrandom(&mut out).expect("OS CSPRNG getrandom failed");
    out
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

pub fn ct_is_zero_32(buf: &[u8; 32]) -> bool {
    let mut acc: u8 = 0;
    for &b in buf {
        acc |= b;
    }
    acc == 0
}

// ============================================================================
// Hex & Base64url (RFC 4648 §5, unpadded)
// ============================================================================

pub fn hex_encode(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(data.len() * 2);
    for &b in data {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(s: &str) -> Result<Vec<u8>, CryptoError> {
    let bytes = s.as_bytes();
    if bytes.len() % 2 != 0 {
        return Err(CryptoError::InvalidEncoding);
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = decode_hex_nibble(pair[0])?;
        let lo = decode_hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

pub fn hex_decode_32(s: &str) -> Result<[u8; 32], CryptoError> {
    let raw = hex_decode(s)?;
    raw.try_into().map_err(|_| CryptoError::InvalidLength)
}

fn decode_hex_nibble(c: u8) -> Result<u8, CryptoError> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(CryptoError::InvalidEncoding),
    }
}

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn base64url_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(B64URL_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = (data[i] as u32) << 16;
        out.push(B64URL_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 63) as usize] as char);
    } else if rem == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(B64URL_ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 63) as usize] as char);
    }
    out
}

fn decode_b64url_char(c: u8) -> Result<u32, CryptoError> {
    match c {
        b'A'..=b'Z' => Ok((c - b'A') as u32),
        b'a'..=b'z' => Ok((c - b'a' + 26) as u32),
        b'0'..=b'9' => Ok((c - b'0' + 52) as u32),
        b'-' | b'+' => Ok(62),
        b'_' | b'/' => Ok(63),
        _ => Err(CryptoError::InvalidEncoding),
    }
}

pub fn base64url_decode(s: &str) -> Result<Vec<u8>, CryptoError> {
    let trimmed = s.trim_end_matches('=');
    let bytes = trimmed.as_bytes();
    if bytes.len() % 4 == 1 {
        return Err(CryptoError::InvalidEncoding);
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let n = (decode_b64url_char(bytes[i])? << 18)
            | (decode_b64url_char(bytes[i + 1])? << 12)
            | (decode_b64url_char(bytes[i + 2])? << 6)
            | decode_b64url_char(bytes[i + 3])?;
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    let rem = bytes.len() - i;
    if rem == 2 {
        let n = (decode_b64url_char(bytes[i])? << 18) | (decode_b64url_char(bytes[i + 1])? << 12);
        out.push(((n >> 16) & 0xff) as u8);
    } else if rem == 3 {
        let n = (decode_b64url_char(bytes[i])? << 18)
            | (decode_b64url_char(bytes[i + 1])? << 12)
            | (decode_b64url_char(bytes[i + 2])? << 6);
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
    }
    Ok(out)
}

// ============================================================================
// SHA-256 (FIPS 180-4), HMAC-SHA256 (RFC 2104), HKDF-SHA256 (RFC 5869)
// ============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress_block(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress_block(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            self.compress_block(&block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress_block(&block);

        let mut out = [0u8; 32];
        for (i, &word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress_block(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];
        let mut f = self.state[5];
        let mut g = self.state[6];
        let mut h = self.state[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize()
}

pub fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8], out_len: usize) -> Vec<u8> {
    assert!(out_len <= 255 * 32, "HKDF-SHA256 max length exceeded");
    let effective_salt = if salt.is_empty() {
        &[0u8; 32][..]
    } else {
        salt
    };
    let prk = hmac_sha256(effective_salt, ikm);

    let mut okm = Vec::with_capacity(out_len);
    let mut prev: Vec<u8> = Vec::new();
    let mut counter: u8 = 1;
    while okm.len() < out_len {
        let mut msg = Vec::with_capacity(prev.len() + info.len() + 1);
        msg.extend_from_slice(&prev);
        msg.extend_from_slice(info);
        msg.push(counter);
        let t = hmac_sha256(&prk, &msg);
        let take = (out_len - okm.len()).min(32);
        okm.extend_from_slice(&t[..take]);
        prev.clear();
        prev.extend_from_slice(&t);
        counter = counter.wrapping_add(1);
    }
    okm
}

pub fn hkdf_sha256_32(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; 32] {
    let raw = hkdf_sha256(salt, ikm, info, 32);
    raw.try_into().expect("32-byte HKDF output")
}

// ============================================================================
// X25519 (RFC 7748) — Constant-time Montgomery Ladder over GF(2^255 - 19)
// ============================================================================

type Fe = [i64; 16];

fn fe_carry(o: &mut Fe) {
    for i in 0..16 {
        o[i] += 1i64 << 16;
        let c = o[i] >> 16;
        if i < 15 {
            o[i + 1] += c - 1;
        } else {
            o[0] += 38 * (c - 1);
        }
        o[i] -= c << 16;
    }
}

fn fe_cswap(p: &mut Fe, q: &mut Fe, b: i64) {
    let c = !(b - 1);
    for i in 0..16 {
        let t = c & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

fn fe_add(a: &Fe, b: &Fe) -> Fe {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] + b[i];
    }
    o
}

fn fe_sub(a: &Fe, b: &Fe) -> Fe {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = a[i] - b[i];
    }
    o
}

fn fe_mul(a: &Fe, b: &Fe) -> Fe {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut o = [0i64; 16];
    o.copy_from_slice(&t[..16]);
    fe_carry(&mut o);
    fe_carry(&mut o);
    o
}

fn fe_sq(a: &Fe) -> Fe {
    fe_mul(a, a)
}

fn fe_inv(i_fe: &Fe) -> Fe {
    let mut c = *i_fe;
    for a in (0..=253).rev() {
        c = fe_sq(&c);
        if a != 2 && a != 4 {
            c = fe_mul(&c, i_fe);
        }
    }
    c
}

fn fe_unpack(n: &[u8; 32]) -> Fe {
    let mut o = [0i64; 16];
    for i in 0..16 {
        o[i] = (n[2 * i] as i64) + ((n[2 * i + 1] as i64) << 8);
    }
    // RFC 7748 §5: mask the most significant bit (bit 255) of the input u-coordinate
    o[15] &= 0x7fff;
    o
}

fn fe_pack(n: &Fe) -> [u8; 32] {
    let mut t = *n;
    fe_carry(&mut t);
    fe_carry(&mut t);
    fe_carry(&mut t);

    let mut m = [0i64; 16];
    for _ in 0..2 {
        m[0] = t[0] - 0xffed;
        for i in 1..15 {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        let b = (m[15] >> 16) & 1;
        m[14] &= 0xffff;
        fe_cswap(&mut t, &mut m, 1 - b);
    }

    let mut out = [0u8; 32];
    for i in 0..16 {
        out[2 * i] = (t[i] & 0xff) as u8;
        out[2 * i + 1] = ((t[i] >> 8) & 0xff) as u8;
    }
    out
}

pub fn x25519(scalar: &[u8; 32], point_u: &[u8; 32]) -> [u8; 32] {
    let mut z = *scalar;
    z[0] &= 248;
    z[31] = (z[31] & 127) | 64;

    let x = fe_unpack(point_u);
    let mut a = [0i64; 16];
    a[0] = 1;
    let mut b = x;
    let mut c = [0i64; 16];
    let mut d = [0i64; 16];
    d[0] = 1;

    let mut fe_121665 = [0i64; 16];
    fe_121665[0] = 0xdb41;
    fe_121665[1] = 1;

    for i in (0..=254).rev() {
        let r = ((z[i >> 3] >> (i & 7)) & 1) as i64;
        fe_cswap(&mut a, &mut b, r);
        fe_cswap(&mut c, &mut d, r);

        let e = fe_add(&a, &c);
        let a_minus_c = fe_sub(&a, &c);
        let c_new = fe_add(&b, &d);
        let b_minus_d = fe_sub(&b, &d);

        let d_sq = fe_sq(&e);
        let f_sq = fe_sq(&a_minus_c);
        let a_mul = fe_mul(&c_new, &a_minus_c);
        let c_mul = fe_mul(&b_minus_d, &e);

        let e_sum = fe_add(&a_mul, &c_mul);
        let a_diff = fe_sub(&a_mul, &c_mul);
        let b_sq = fe_sq(&a_diff);
        let c_diff = fe_sub(&d_sq, &f_sq);

        let a_121665 = fe_mul(&c_diff, &fe_121665);
        let a_sum = fe_add(&a_121665, &d_sq);

        c = fe_mul(&c_diff, &a_sum);
        a = fe_mul(&d_sq, &f_sq);
        d = fe_mul(&b_sq, &x);
        b = fe_sq(&e_sum);

        fe_cswap(&mut a, &mut b, r);
        fe_cswap(&mut c, &mut d, r);
    }

    let inv_c = fe_inv(&c);
    let res = fe_mul(&a, &inv_c);
    fe_pack(&res)
}

pub fn x25519_base(scalar: &[u8; 32]) -> [u8; 32] {
    let mut basepoint = [0u8; 32];
    basepoint[0] = 9;
    x25519(scalar, &basepoint)
}

pub fn x25519_ecdh(secret: &[u8; 32], peer_pub: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
    let shared = x25519(secret, peer_pub);
    if ct_is_zero_32(&shared) {
        return Err(CryptoError::LowOrderPublicKey);
    }
    Ok(shared)
}

// ============================================================================
// ChaCha20-Poly1305 AEAD (RFC 8439)
// ============================================================================

#[inline]
fn chacha_quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] ^= state[a];
    state[d] = state[d].rotate_left(16);

    state[c] = state[c].wrapping_add(state[d]);
    state[b] ^= state[c];
    state[b] = state[b].rotate_left(12);

    state[a] = state[a].wrapping_add(state[b]);
    state[d] ^= state[a];
    state[d] = state[d].rotate_left(8);

    state[c] = state[c].wrapping_add(state[d]);
    state[b] ^= state[c];
    state[b] = state[b].rotate_left(7);
}

pub fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut init = [0u32; 16];
    init[0] = 0x6170_7865;
    init[1] = 0x3320_646e;
    init[2] = 0x7962_2d32;
    init[3] = 0x6b20_6574;
    for i in 0..8 {
        init[4 + i] = u32::from_le_bytes([
            key[i * 4],
            key[i * 4 + 1],
            key[i * 4 + 2],
            key[i * 4 + 3],
        ]);
    }
    init[12] = counter;
    for i in 0..3 {
        init[13 + i] = u32::from_le_bytes([
            nonce[i * 4],
            nonce[i * 4 + 1],
            nonce[i * 4 + 2],
            nonce[i * 4 + 3],
        ]);
    }

    let mut w = init;
    for _ in 0..10 {
        chacha_quarter_round(&mut w, 0, 4, 8, 12);
        chacha_quarter_round(&mut w, 1, 5, 9, 13);
        chacha_quarter_round(&mut w, 2, 6, 10, 14);
        chacha_quarter_round(&mut w, 3, 7, 11, 15);

        chacha_quarter_round(&mut w, 0, 5, 10, 15);
        chacha_quarter_round(&mut w, 1, 6, 11, 12);
        chacha_quarter_round(&mut w, 2, 7, 8, 13);
        chacha_quarter_round(&mut w, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for i in 0..16 {
        let word = w[i].wrapping_add(init[i]);
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

pub fn chacha20_xor(key: &[u8; 32], initial_counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    let mut counter = initial_counter;
    for chunk in data.chunks_mut(64) {
        let ks = chacha20_block(key, counter, nonce);
        counter = counter.wrapping_add(1);
        for (b, &k) in chunk.iter_mut().zip(ks.iter()) {
            *b ^= k;
        }
    }
}

struct Poly1305 {
    r: [u64; 5],
    s_pad: u128,
    h: [u64; 5],
    buf: [u8; 16],
    buf_len: usize,
}

impl Poly1305 {
    fn new(otk: &[u8; 32]) -> Self {
        let mut r_bytes = [0u8; 16];
        r_bytes.copy_from_slice(&otk[0..16]);
        r_bytes[3] &= 15;
        r_bytes[7] &= 15;
        r_bytes[11] &= 15;
        r_bytes[15] &= 15;
        r_bytes[4] &= 252;
        r_bytes[8] &= 252;
        r_bytes[12] &= 252;

        let r_u128 = u128::from_le_bytes(r_bytes);
        let r = [
            (r_u128 & 0x3ff_ffff) as u64,
            ((r_u128 >> 26) & 0x3ff_ffff) as u64,
            ((r_u128 >> 52) & 0x3ff_ffff) as u64,
            ((r_u128 >> 78) & 0x3ff_ffff) as u64,
            ((r_u128 >> 104) & 0x3ff_ffff) as u64,
        ];

        let mut s_bytes = [0u8; 16];
        s_bytes.copy_from_slice(&otk[16..32]);
        let s_pad = u128::from_le_bytes(s_bytes);

        Self {
            r,
            s_pad,
            h: [0u64; 5],
            buf: [0u8; 16],
            buf_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        if self.buf_len > 0 {
            let take = (16 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 16 {
                let blk = self.buf;
                self.process_block(&blk, 1u64 << 24);
                self.buf_len = 0;
            }
        }
        while data.len() >= 16 {
            let mut blk = [0u8; 16];
            blk.copy_from_slice(&data[..16]);
            self.process_block(&blk, 1u64 << 24);
            data = &data[16..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn pad16(&mut self, section_len: usize) {
        let rem = section_len % 16;
        if rem != 0 {
            let zeros = [0u8; 16];
            self.update(&zeros[..(16 - rem)]);
        }
    }

    fn process_block(&mut self, blk: &[u8; 16], hibit: u64) {
        let n = u128::from_le_bytes(*blk);
        let mut h0 = self.h[0] + ((n & 0x3ff_ffff) as u64);
        let mut h1 = self.h[1] + (((n >> 26) & 0x3ff_ffff) as u64);
        let mut h2 = self.h[2] + (((n >> 52) & 0x3ff_ffff) as u64);
        let mut h3 = self.h[3] + (((n >> 78) & 0x3ff_ffff) as u64);
        let mut h4 = self.h[4] + ((n >> 104) as u64) + hibit;

        let r0 = self.r[0] as u128;
        let r1 = self.r[1] as u128;
        let r2 = self.r[2] as u128;
        let r3 = self.r[3] as u128;
        let r4 = self.r[4] as u128;

        let s1 = r1 * 5;
        let s2 = r2 * 5;
        let s3 = r3 * 5;
        let s4 = r4 * 5;

        let d0 = (h0 as u128) * r0
            + (h1 as u128) * s4
            + (h2 as u128) * s3
            + (h3 as u128) * s2
            + (h4 as u128) * s1;
        let mut d1 = (h0 as u128) * r1
            + (h1 as u128) * r0
            + (h2 as u128) * s4
            + (h3 as u128) * s3
            + (h4 as u128) * s2;
        let mut d2 = (h0 as u128) * r2
            + (h1 as u128) * r1
            + (h2 as u128) * r0
            + (h3 as u128) * s4
            + (h4 as u128) * s3;
        let mut d3 = (h0 as u128) * r3
            + (h1 as u128) * r2
            + (h2 as u128) * r1
            + (h3 as u128) * r0
            + (h4 as u128) * s4;
        let mut d4 = (h0 as u128) * r4
            + (h1 as u128) * r3
            + (h2 as u128) * r2
            + (h3 as u128) * r1
            + (h4 as u128) * r0;

        let mut c = d0 >> 26;
        h0 = (d0 as u64) & 0x3ff_ffff;
        d1 += c;
        c = d1 >> 26;
        h1 = (d1 as u64) & 0x3ff_ffff;
        d2 += c;
        c = d2 >> 26;
        h2 = (d2 as u64) & 0x3ff_ffff;
        d3 += c;
        c = d3 >> 26;
        h3 = (d3 as u64) & 0x3ff_ffff;
        d4 += c;
        c = d4 >> 26;
        h4 = (d4 as u64) & 0x3ff_ffff;
        h0 += (c as u64) * 5;
        let c0 = h0 >> 26;
        h0 &= 0x3ff_ffff;
        h1 += c0;

        self.h = [h0, h1, h2, h3, h4];
    }

    fn finalize(mut self) -> [u8; 16] {
        if self.buf_len > 0 {
            let mut blk = [0u8; 16];
            blk[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
            blk[self.buf_len] = 1;
            self.process_block(&blk, 0);
        }

        let mut h0 = self.h[0];
        let mut h1 = self.h[1];
        let mut h2 = self.h[2];
        let mut h3 = self.h[3];
        let mut h4 = self.h[4];

        let mut c = h1 >> 26;
        h1 &= 0x3ff_ffff;
        h2 += c;
        c = h2 >> 26;
        h2 &= 0x3ff_ffff;
        h3 += c;
        c = h3 >> 26;
        h3 &= 0x3ff_ffff;
        h4 += c;
        c = h4 >> 26;
        h4 &= 0x3ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x3ff_ffff;
        h1 += c;

        let mut g0 = h0.wrapping_add(5);
        c = g0 >> 26;
        g0 &= 0x3ff_ffff;
        let mut g1 = h1.wrapping_add(c);
        c = g1 >> 26;
        g1 &= 0x3ff_ffff;
        let mut g2 = h2.wrapping_add(c);
        c = g2 >> 26;
        g2 &= 0x3ff_ffff;
        let mut g3 = h3.wrapping_add(c);
        c = g3 >> 26;
        g3 &= 0x3ff_ffff;
        let g4 = h4.wrapping_add(c).wrapping_sub(1u64 << 26);

        let mask = (g4 >> 63).wrapping_sub(1);
        h0 = (h0 & !mask) | (g0 & mask);
        h1 = (h1 & !mask) | (g1 & mask);
        h2 = (h2 & !mask) | (g2 & mask);
        h3 = (h3 & !mask) | (g3 & mask);
        h4 = (h4 & !mask) | (g4 & mask);

        let acc: u128 = (h0 as u128)
            | ((h1 as u128) << 26)
            | ((h2 as u128) << 52)
            | ((h3 as u128) << 78)
            | ((h4 as u128) << 104);
        acc.wrapping_add(self.s_pad).to_le_bytes()
    }
}

fn compute_aead_tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let block0 = chacha20_block(key, 0, nonce);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&block0[..32]);

    let mut mac = Poly1305::new(&otk);
    mac.update(aad);
    mac.pad16(aad.len());
    mac.update(ciphertext);
    mac.pad16(ciphertext.len());
    mac.update(&(aad.len() as u64).to_le_bytes());
    mac.update(&(ciphertext.len() as u64).to_le_bytes());
    mac.finalize()
}

pub fn chacha20_poly1305_seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(plaintext.len() + 16);
    out.extend_from_slice(plaintext);
    chacha20_xor(key, 1, nonce, &mut out);
    let tag = compute_aead_tag(key, nonce, aad, &out);
    out.extend_from_slice(&tag);
    out
}

pub fn chacha20_poly1305_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if ciphertext_and_tag.len() < 16 {
        return Err(CryptoError::AuthenticationFailed);
    }
    let split = ciphertext_and_tag.len() - 16;
    let ciphertext = &ciphertext_and_tag[..split];
    let tag = &ciphertext_and_tag[split..];
    let expected_tag = compute_aead_tag(key, nonce, aad, ciphertext);
    if !ct_eq(tag, &expected_tag) {
        return Err(CryptoError::AuthenticationFailed);
    }
    let mut plain = ciphertext.to_vec();
    chacha20_xor(key, 1, nonce, &mut plain);
    Ok(plain)
}

// ============================================================================
// Protocol Key Schedule, Sealed Tokens, ReplayGuard & WS/File Framing
// ============================================================================

pub fn host_pubkey_fingerprint(host_pub: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"lan-control-fp-v1|");
    hasher.update(host_pub);
    let digest = hasher.finalize();
    let hex_upper = hex_encode(&digest[..4]).to_ascii_uppercase();
    format!("{}·{}", &hex_upper[..4], &hex_upper[4..8])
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

const REPLAY_WINDOW_MS: u64 = 5 * 60 * 1000;
const REPLAY_MAX_ENTRIES: usize = 4096;

#[derive(Default)]
pub struct ReplayGuard {
    seen: Mutex<VecDeque<(String, [u8; 12], u64)>>,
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
        while let Some(&(_, _, ts)) = guard.front() {
            if now_ms.saturating_sub(ts) > REPLAY_WINDOW_MS * 2 {
                guard.pop_front();
            } else {
                break;
            }
        }
        if guard
            .iter()
            .any(|(dev, n, _)| dev == device_id && *n == nonce)
        {
            return Err(CryptoError::ReplayOrOutOfOrder);
        }
        if guard.len() >= REPLAY_MAX_ENTRIES {
            guard.pop_front();
        }
        guard.push_back((device_id.to_string(), nonce, now_ms));
        Ok(())
    }
}

pub struct WsCipherSession {
    tx_key: [u8; 32],
    rx_key: [u8; 32],
    tx_seq: u64,
    rx_seq: u64,
}

impl WsCipherSession {
    pub fn new_host(master_key: &[u8; 32], conn_salt: &[u8; 16]) -> Self {
        Self {
            tx_key: derive_subkey(master_key, conn_salt, "ws-conn-s2c-v1"),
            rx_key: derive_subkey(master_key, conn_salt, "ws-conn-c2s-v1"),
            tx_seq: 0,
            rx_seq: 0,
        }
    }

    pub fn new_client(master_key: &[u8; 32], conn_salt: &[u8; 16]) -> Self {
        Self {
            tx_key: derive_subkey(master_key, conn_salt, "ws-conn-c2s-v1"),
            rx_key: derive_subkey(master_key, conn_salt, "ws-conn-s2c-v1"),
            tx_seq: 0,
            rx_seq: 0,
        }
    }

    pub fn seal_frame(&mut self, kind: u8, payload: &[u8]) -> Vec<u8> {
        let seq = self.tx_seq;
        self.tx_seq = self.tx_seq.checked_add(1).expect("ws tx_seq overflow");

        let mut nonce = [0u8; 12];
        nonce[4..12].copy_from_slice(&seq.to_be_bytes());

        let mut aad = [0u8; 9];
        aad[0] = kind;
        aad[1..9].copy_from_slice(&seq.to_be_bytes());

        let ct = chacha20_poly1305_seal(&self.tx_key, &nonce, &aad, payload);
        let mut wire = Vec::with_capacity(9 + ct.len());
        wire.extend_from_slice(&aad);
        wire.extend_from_slice(&ct);
        wire
    }

    pub fn open_frame(&mut self, wire: &[u8]) -> Result<(u8, Vec<u8>), CryptoError> {
        if wire.len() < 9 + 16 {
            return Err(CryptoError::AuthenticationFailed);
        }
        let kind = wire[0];
        if kind != WS_KIND_TEXT && kind != WS_KIND_BINARY {
            return Err(CryptoError::AuthenticationFailed);
        }
        let mut seq_bytes = [0u8; 8];
        seq_bytes.copy_from_slice(&wire[1..9]);
        let seq = u64::from_be_bytes(seq_bytes);
        if seq != self.rx_seq {
            return Err(CryptoError::ReplayOrOutOfOrder);
        }

        let mut nonce = [0u8; 12];
        nonce[4..12].copy_from_slice(&seq_bytes);
        let aad = &wire[0..9];
        let plain = chacha20_poly1305_open(&self.rx_key, &nonce, aad, &wire[9..])?;
        self.rx_seq += 1;
        Ok((kind, plain))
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
