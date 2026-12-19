use lan_control_host::{
    crypto::{
        base64url_encode, derive_pairing_master_key, derive_subkey, random_bytes, seal_b64_token,
        x25519_base, x25519_ecdh,
    },
    pairing::{PairingStore, TrustedDevice},
};

// Renew through the actual handshake so the old key is required even in tests.
pub fn renew_pairing(db: &mut PairingStore, id: &str) -> TrustedDevice {
    let old = db
        .get_trusted_device(id)
        .unwrap()
        .master_key_bytes()
        .unwrap();
    let ticket = db.issue_random_ticket(100, 60);
    let client_secret = random_bytes();
    let client_pub = x25519_base(&client_secret);
    let host_pub = db.host_public_key();
    let master = derive_pairing_master_key(
        &x25519_ecdh(&client_secret, &host_pub).unwrap(),
        &ticket.code,
        id,
        &client_pub,
        &host_pub,
    );
    let proof_key = derive_subkey(&old, &master, "lan-pair-renew-v1");
    let req = serde_json::json!({
        "ticket": ticket.code,
        "deviceLabel": "Phone",
        "previousProof": seal_b64_token(&proof_key, id.as_bytes(), b""),
    });
    let sealed = seal_b64_token(
        &derive_subkey(&master, b"", "lan-pair-c2s-v1"),
        format!("pair-req-v1|{id}").as_bytes(),
        req.to_string().as_bytes(),
    );
    db.redeem_encrypted_pair_request(id, &base64url_encode(&client_pub), &sealed, 101)
        .unwrap()
        .0
}
