//! One Noise NNpsk0 handshake per connection, including reconnects.
//! Only the freshness timestamp precedes ee. The responder's second payload
//! carries fresh key material inside Noise, never a raw Noise transport key.
use crate::{base64url_encode, derive_subkey, x25519_base, x25519_ecdh};
use snow::{
    params::{CipherChoice, DHChoice, HashChoice},
    resolvers::{CryptoResolver, DefaultResolver},
    types::{Cipher, Dh, Hash, Random},
    Builder, Error, HandshakeState,
};
use zeroize::{ZeroizeOnDrop, Zeroizing};

const PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";
const HELLO_LEN: usize = 32 + 8 + 16;
const REPLY_LEN: usize = 32 + 32 + 16;

// Snow owns the handshake. Use the same Dalek adapter as QR pairing to
// enforce contributory DH and erase the private scalar on every exit.
#[derive(Default, ZeroizeOnDrop)]
struct DalekKey {
    secret: [u8; 32],
    public: [u8; 32],
}

impl Dh for DalekKey {
    fn name(&self) -> &'static str {
        "25519"
    }
    fn pub_len(&self) -> usize {
        32
    }
    fn priv_len(&self) -> usize {
        32
    }
    fn set(&mut self, secret: &[u8]) {
        self.secret.copy_from_slice(secret);
        self.public = x25519_base(&self.secret);
    }
    fn generate(&mut self, rng: &mut dyn Random) -> Result<(), Error> {
        rng.try_fill_bytes(&mut self.secret)?;
        self.public = x25519_base(&self.secret);
        Ok(())
    }
    fn pubkey(&self) -> &[u8] {
        &self.public
    }
    fn privkey(&self) -> &[u8] {
        &self.secret
    }
    fn dh(&self, peer: &[u8], out: &mut [u8]) -> Result<(), Error> {
        let peer = peer
            .get(..32)
            .ok_or(Error::Input)?
            .try_into()
            .map_err(|_| Error::Input)?;
        let shared = Zeroizing::new(x25519_ecdh(&self.secret, peer).map_err(|_| Error::Dh)?);
        out.get_mut(..32)
            .ok_or(Error::Input)?
            .copy_from_slice(&*shared);
        Ok(())
    }
}

struct Resolver;
impl CryptoResolver for Resolver {
    fn resolve_rng(&self) -> Option<Box<dyn Random>> {
        DefaultResolver.resolve_rng()
    }
    fn resolve_dh(&self, choice: &DHChoice) -> Option<Box<dyn Dh>> {
        match choice {
            DHChoice::Curve25519 => Some(Box::<DalekKey>::default()),
            _ => None,
        }
    }
    fn resolve_hash(&self, choice: &HashChoice) -> Option<Box<dyn Hash>> {
        DefaultResolver.resolve_hash(choice)
    }
    fn resolve_cipher(&self, choice: &CipherChoice) -> Option<Box<dyn Cipher>> {
        DefaultResolver.resolve_cipher(choice)
    }
}

fn handshake(
    pairing: &[u8; 32],
    device: &str,
    epoch: &str,
    initiator: bool,
) -> Result<HandshakeState, Error> {
    let psk = Zeroizing::new(derive_subkey(pairing, b"", "lan-noise-psk-v3"));
    let prologue = format!("lan-control-v3|{epoch}|{device}");
    let builder = Builder::with_resolver(PATTERN.parse()?, Box::new(Resolver))
        .psk(0, &psk)?
        .prologue(prologue.as_bytes())?;
    if initiator {
        builder.build_initiator()
    } else {
        builder.build_responder()
    }
}

/// Kept in memory only. No Debug, Serialize or Clone.
#[derive(ZeroizeOnDrop)]
pub struct TrafficKeys {
    id: String,
    http: [u8; 32],
    ws: [u8; 32],
}

impl TrafficKeys {
    fn derive(seed: &[u8; 32], handshake: &HandshakeState) -> Result<Self, Error> {
        if !handshake.is_handshake_finished() {
            return Err(Error::Input);
        }
        let transcript = handshake.get_handshake_hash();
        Ok(Self {
            id: base64url_encode(&transcript[..16]),
            http: derive_subkey(seed, transcript, "lan-http-v3"),
            ws: derive_subkey(seed, transcript, "lan-ws-v3"),
        })
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn http_key(&self) -> &[u8; 32] {
        &self.http
    }
    pub fn ws_key(&self) -> &[u8; 32] {
        &self.ws
    }
}

pub struct ClientHandshake {
    state: HandshakeState,
    message: [u8; HELLO_LEN],
}

impl ClientHandshake {
    pub fn start(
        pairing: &[u8; 32],
        device: &str,
        epoch: &str,
        timestamp_ms: u64,
    ) -> Result<Self, Error> {
        let mut state = handshake(pairing, device, epoch, true)?;
        let mut message = [0; HELLO_LEN];
        if state.write_message(&timestamp_ms.to_be_bytes(), &mut message)? != HELLO_LEN {
            return Err(Error::Input);
        }
        Ok(Self { state, message })
    }

    pub fn message(&self) -> &[u8] {
        &self.message
    }

    pub fn finish(mut self, reply: &[u8]) -> Result<TrafficKeys, Error> {
        let mut seed = Zeroizing::new([0; 32]);
        if reply.len() != REPLY_LEN || self.state.read_message(reply, &mut *seed)? != seed.len() {
            return Err(Error::Input);
        }
        TrafficKeys::derive(&seed, &self.state)
    }
}

pub struct ServerHandshake {
    state: HandshakeState,
    timestamp_ms: u64,
}

impl ServerHandshake {
    pub fn read(
        pairing: &[u8; 32],
        device: &str,
        epoch: &str,
        message: &[u8],
    ) -> Result<Self, Error> {
        if message.len() != HELLO_LEN {
            return Err(Error::Input);
        }
        let mut state = handshake(pairing, device, epoch, false)?;
        let mut timestamp = [0; 8];
        if state.read_message(message, &mut timestamp)? != timestamp.len() {
            return Err(Error::Input);
        }
        Ok(Self {
            state,
            timestamp_ms: u64::from_be_bytes(timestamp),
        })
    }

    pub fn timestamp_ms(&self) -> u64 {
        self.timestamp_ms
    }

    /// Call only after the authenticated timestamp and replay check pass.
    pub fn respond(mut self) -> Result<([u8; REPLY_LEN], TrafficKeys), Error> {
        let mut seed = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *seed).map_err(|_| Error::Rng)?;
        let mut reply = [0; REPLY_LEN];
        if self.state.write_message(&*seed, &mut reply)? != REPLY_LEN {
            return Err(Error::Input);
        }
        let keys = TrafficKeys::derive(&seed, &self.state)?;
        Ok((reply, keys))
    }
}
