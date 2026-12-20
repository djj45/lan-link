//! wasm-bindgen validates the JS boundary. Cryptographic operations live in
//! the same crate used by the native Host.
use wasm_bindgen::prelude::*;
use zeroize::Zeroizing;

fn fixed<const N: usize>(input: &[u8]) -> Result<&[u8; N], JsError> {
    input.try_into().map_err(|_| JsError::new("invalid_length"))
}

#[wasm_bindgen(js_name = hexEncode)]
pub fn hex_encode(data: &[u8]) -> String {
    crate::hex_encode(data)
}

#[wasm_bindgen(js_name = hexDecode)]
pub fn hex_decode(text: &str) -> Result<Vec<u8>, JsError> {
    crate::hex_decode(text).map_err(|_| JsError::new("invalid_hex"))
}

#[wasm_bindgen(js_name = base64urlEncode)]
pub fn base64url_encode(data: &[u8]) -> String {
    crate::base64url_encode(data)
}

#[wasm_bindgen(js_name = base64urlDecode)]
pub fn base64url_decode(text: &str) -> Result<Vec<u8>, JsError> {
    crate::base64url_decode(text).map_err(|_| JsError::new("invalid_base64url"))
}

#[wasm_bindgen]
pub fn sha256(data: &[u8]) -> Vec<u8> {
    crate::sha256(data).to_vec()
}

#[wasm_bindgen(js_name = hmacSha256)]
pub fn hmac_sha256(key: Vec<u8>, data: &[u8]) -> Vec<u8> {
    crate::hmac_sha256(&Zeroizing::new(key), data).to_vec()
}

#[wasm_bindgen(js_name = hkdfSha256)]
pub fn hkdf_sha256(salt: &[u8], ikm: Vec<u8>, info: &[u8], len: usize) -> Result<Vec<u8>, JsError> {
    let ikm = Zeroizing::new(ikm);
    if len > 255 * 32 {
        return Err(JsError::new("invalid_length"));
    }
    Ok(crate::hkdf_sha256(salt, &ikm, info, len))
}

#[wasm_bindgen(js_name = x25519Base)]
pub fn x25519_base(secret: Vec<u8>) -> Result<Vec<u8>, JsError> {
    let secret = Zeroizing::new(secret);
    Ok(crate::x25519_base(fixed(&secret)?).to_vec())
}

#[wasm_bindgen(js_name = x25519Ecdh)]
pub fn x25519_ecdh(secret: Vec<u8>, peer: &[u8]) -> Result<Vec<u8>, JsError> {
    let secret = Zeroizing::new(secret);
    crate::x25519_ecdh(fixed(&secret)?, fixed(peer)?)
        .map(|key| key.to_vec())
        .map_err(|_| JsError::new("low_order_public_key"))
}

#[wasm_bindgen(js_name = chacha20Poly1305Seal)]
pub fn seal(key: Vec<u8>, nonce: &[u8], aad: &[u8], data: &[u8]) -> Result<Vec<u8>, JsError> {
    let key = Zeroizing::new(key);
    Ok(crate::chacha20_poly1305_seal(
        fixed(&key)?,
        fixed(nonce)?,
        aad,
        data,
    ))
}

#[wasm_bindgen(js_name = chacha20Poly1305Open)]
pub fn open(key: Vec<u8>, nonce: &[u8], aad: &[u8], data: &[u8]) -> Result<Vec<u8>, JsError> {
    let key = Zeroizing::new(key);
    crate::chacha20_poly1305_open(fixed(&key)?, fixed(nonce)?, aad, data)
        .map_err(|_| JsError::new("authentication_failed"))
}

#[wasm_bindgen(js_name = hostPubkeyFingerprint)]
pub fn fingerprint(public: &[u8]) -> Result<String, JsError> {
    Ok(crate::host_pubkey_fingerprint(fixed(public)?))
}

#[wasm_bindgen(js_name = derivePairingMasterKey)]
pub fn pairing_key(
    shared: Vec<u8>,
    ticket: &str,
    device: &str,
    client: &[u8],
    host: &[u8],
) -> Result<Vec<u8>, JsError> {
    let shared = Zeroizing::new(shared);
    Ok(crate::derive_pairing_master_key(
        fixed(&shared)?,
        ticket,
        device,
        fixed(client)?,
        fixed(host)?,
    )
    .to_vec())
}

/// One initiator per connection. Consumes the ephemeral secret on success
/// or failure, including when a caller retries finish with another message.
#[wasm_bindgen]
pub struct NoiseHandshake(Option<crate::ClientHandshake>);

#[wasm_bindgen]
impl NoiseHandshake {
    #[wasm_bindgen(constructor)]
    pub fn new(
        pairing: Vec<u8>,
        device: &str,
        epoch: &str,
        timestamp: u64,
    ) -> Result<Self, JsError> {
        let pairing = Zeroizing::new(pairing);
        let state = crate::ClientHandshake::start(fixed(&pairing)?, device, epoch, timestamp)
            .map_err(|_| JsError::new("handshake_failed"))?;
        Ok(Self(Some(state)))
    }

    pub fn message(&self) -> Result<Vec<u8>, JsError> {
        let state = self
            .0
            .as_ref()
            .ok_or_else(|| JsError::new("handshake_consumed"))?;
        Ok(state.message().to_vec())
    }

    pub fn finish(&mut self, reply: &[u8]) -> Result<NoiseKeys, JsError> {
        let state = self
            .0
            .take()
            .ok_or_else(|| JsError::new("handshake_consumed"))?;
        state
            .finish(reply)
            .map(NoiseKeys)
            .map_err(|_| JsError::new("handshake_failed"))
    }
}

#[wasm_bindgen]
pub struct NoiseKeys(crate::TrafficKeys);

#[wasm_bindgen]
impl NoiseKeys {
    pub fn id(&self) -> String {
        self.0.id().to_owned()
    }

    // Do not copy either session root into the JavaScript heap. The file
    // and JSON adapters only receive a per-request exchange key.
    #[wasm_bindgen(js_name = sealHttp)]
    pub fn seal_http(&self, aad: &str, claim: &str) -> String {
        crate::seal_b64_token(self.0.http_key(), aad.as_bytes(), claim.as_bytes())
    }

    #[wasm_bindgen(js_name = httpExchange)]
    pub fn http_exchange(&self, auth: &str) -> Vec<u8> {
        crate::http_exchange_key(self.0.http_key(), auth).to_vec()
    }

    #[wasm_bindgen(js_name = sealWs)]
    pub fn seal_ws(&self, aad: &str, claim: &str) -> String {
        let auth_key = Zeroizing::new(crate::ws_auth_key(self.0.ws_key()));
        crate::seal_b64_token(&auth_key, aad.as_bytes(), claim.as_bytes())
    }

    #[wasm_bindgen(js_name = clientCipher)]
    pub fn client_cipher(&self, salt: &[u8]) -> Result<FrameCipher, JsError> {
        Ok(FrameCipher::from(crate::WsCipherSession::new_client(
            self.0.ws_key(),
            fixed(salt)?,
        )))
    }
}

#[wasm_bindgen]
pub struct FrameCipher {
    session: crate::WsCipherSession,
    scratch: Zeroizing<Vec<u8>>,
}

impl From<crate::WsCipherSession> for FrameCipher {
    fn from(session: crate::WsCipherSession) -> Self {
        Self {
            session,
            scratch: Zeroizing::new(Vec::new()),
        }
    }
}

fn frame_error(err: crate::CryptoError) -> JsError {
    match err {
        crate::CryptoError::ReplayOrOutOfOrder => JsError::new("ws_replay_or_out_of_order"),
        _ => JsError::new(err.as_code()),
    }
}

#[wasm_bindgen]
impl FrameCipher {
    #[wasm_bindgen(js_name = newClient)]
    pub fn new_client(key: Vec<u8>, salt: &[u8]) -> Result<Self, JsError> {
        let key = Zeroizing::new(key);
        Ok(Self::from(crate::WsCipherSession::new_client(
            fixed(&key)?,
            fixed(salt)?,
        )))
    }

    #[wasm_bindgen(js_name = newHost)]
    pub fn new_host(key: Vec<u8>, salt: &[u8]) -> Result<Self, JsError> {
        let key = Zeroizing::new(key);
        Ok(Self::from(crate::WsCipherSession::new_host(
            fixed(&key)?,
            fixed(salt)?,
        )))
    }

    #[wasm_bindgen(js_name = sealFrame)]
    pub fn seal_frame(&mut self, kind: u8, payload: &[u8]) -> Vec<u8> {
        self.session.seal_frame(kind, payload)
    }

    #[wasm_bindgen(js_name = openFrame)]
    pub fn open_frame(&mut self, wire: &[u8]) -> Result<Vec<u8>, JsError> {
        self.session
            .open_frame(wire)
            .map(|(_, plaintext)| plaintext)
            .map_err(frame_error)
    }

    // The WebSocket owns this ArrayBuffer. Reuse it as the output only after
    // authentication, so the socket worker can transfer it without a JS slice.
    #[wasm_bindgen(js_name = openReceived)]
    pub fn open_received(
        &mut self,
        wire: &js_sys::Uint8Array,
    ) -> Result<js_sys::Uint8Array, JsError> {
        const LIMIT: usize = 4 * 1024 * 1024;
        let len = wire.length() as usize;
        if !(crate::WS_AAD..=LIMIT).contains(&len) {
            return Err(JsError::new("invalid_length"));
        }
        if self.scratch.len() < len {
            self.scratch.resize(len.next_power_of_two(), 0);
        }
        let buf = &mut self.scratch[..len];
        wire.copy_to(buf);
        let (header, body) = buf.split_at_mut(crate::WS_AAD);
        let result = self.session.open_body(header, body);
        let payload = result.map(|count| {
            let view = wire.subarray(crate::WS_AAD as u32, (crate::WS_AAD + count) as u32);
            view.copy_from(&body[..count]);
            view
        });
        buf.fill(0);
        payload.map_err(frame_error)
    }
}
