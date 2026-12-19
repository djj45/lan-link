use lan_control_host::crypto::{
    base64url_decode, base64url_encode, build_lancry1_header, chacha20_poly1305_open,
    chacha20_poly1305_seal, derive_lancry1_key, derive_pairing_master_key, encrypt_lancry1_chunk,
    hex_decode, hex_decode_32, hex_encode, hkdf_sha256, host_pubkey_fingerprint, x25519,
    x25519_base, x25519_ecdh, CryptoError, Lancry1StreamDecryptor, ReplayGuard, WsCipherSession,
    WS_KIND_BINARY, WS_KIND_TEXT,
};

#[test]
fn matches_rfc_5869_hkdf_sha256_test_case_1() {
    let ikm = hex_decode("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b").unwrap();
    let salt = hex_decode("000102030405060708090a0b0c").unwrap();
    let info = hex_decode("f0f1f2f3f4f5f6f7f8f9").unwrap();
    let okm = hkdf_sha256(&salt, &ikm, &info, 42);
    assert_eq!(
        hex_encode(&okm),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
    );
}

#[test]
fn matches_rfc_7748_x25519_vectors_and_rejects_low_order_points() {
    // RFC 7748 §5.2 test vector 1
    let scalar =
        hex_decode_32("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4").unwrap();
    let u_coord =
        hex_decode_32("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c").unwrap();
    let out = x25519(&scalar, &u_coord);
    assert_eq!(
        hex_encode(&out),
        "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"
    );

    // RFC 7748 §6.1 Alice & Bob ECDH
    let alice_priv =
        hex_decode_32("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a").unwrap();
    let alice_pub = x25519_base(&alice_priv);
    assert_eq!(
        hex_encode(&alice_pub),
        "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
    );

    let bob_priv =
        hex_decode_32("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb").unwrap();
    let bob_pub = x25519_base(&bob_priv);
    assert_eq!(
        hex_encode(&bob_pub),
        "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"
    );

    let shared_a = x25519_ecdh(&alice_priv, &bob_pub).unwrap();
    let shared_b = x25519_ecdh(&bob_priv, &alice_pub).unwrap();
    assert_eq!(shared_a, shared_b);
    assert_eq!(
        hex_encode(&shared_a),
        "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742"
    );

    // All-zero low-order point must be rejected
    assert_eq!(
        x25519_ecdh(&alice_priv, &[0u8; 32]),
        Err(CryptoError::LowOrderPublicKey)
    );
}

#[test]
fn matches_rfc_8439_chacha20_poly1305_sunscreen_vector_and_rejects_tampering() {
    let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let aad = hex_decode("50515253c0c1c2c3c4c5c6c7").unwrap();
    let key =
        hex_decode_32("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f").unwrap();
    let nonce: [u8; 12] = hex_decode("070000004041424344454647")
        .unwrap()
        .try_into()
        .unwrap();

    let sealed = chacha20_poly1305_seal(&key, &nonce, &aad, plaintext);
    let (ct, tag) = sealed.split_at(plaintext.len());

    assert_eq!(
        hex_encode(ct),
        "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b6116"
    );
    // Let's check exact RFC 8439 §2.8.2 tag:
    assert_eq!(hex_encode(tag), "1ae10b594f09e26a7e902ecbd0600691");

    let opened = chacha20_poly1305_open(&key, &nonce, &aad, &sealed).unwrap();
    assert_eq!(opened, plaintext);

    // Flipping 1 bit in ciphertext or AAD must fail authentication
    let mut tampered = sealed.clone();
    tampered[10] ^= 0x01;
    assert_eq!(
        chacha20_poly1305_open(&key, &nonce, &aad, &tampered),
        Err(CryptoError::AuthenticationFailed)
    );

    let mut bad_aad = aad.clone();
    bad_aad[0] ^= 0x80;
    assert_eq!(
        chacha20_poly1305_open(&key, &nonce, &bad_aad, &sealed),
        Err(CryptoError::AuthenticationFailed)
    );
}

#[test]
fn matches_cross_language_protocol_vectors_and_enforces_replay_and_truncation_guards() {
    // Fixed cross-language interop vector (must match web/tests/crypto.test.ts byte-for-byte)
    let ecdh =
        hex_decode_32("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742").unwrap();
    let client_pub =
        hex_decode_32("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a").unwrap();
    let host_pub =
        hex_decode_32("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f").unwrap();

    let fp = host_pubkey_fingerprint(&host_pub);
    assert_eq!(fp, "3EA8·D1A3·796D·D8A7");

    let master =
        derive_pairing_master_key(&ecdh, "tkt_interop_01", "rem_test1", &client_pub, &host_pub);
    let conn_salt: [u8; 16] = *b"0123456789abcdef";

    let mut client_ws = WsCipherSession::new_client(&master, &conn_salt);
    let mut host_ws = WsCipherSession::new_host(&master, &conn_salt);

    let f0 = client_ws.seal_frame(WS_KIND_TEXT, br#"{"type":"ping","ts":123}"#);
    let f1 = client_ws.seal_frame(WS_KIND_BINARY, &[0x01, 0, 10, 255, 250, 0, 0, 0, 8]);

    // Out-of-order delivery (f1 before f0) must fail
    assert_eq!(
        host_ws.open_frame(&f1),
        Err(CryptoError::ReplayOrOutOfOrder)
    );
    let (k0, p0) = host_ws.open_frame(&f0).unwrap();
    assert_eq!(k0, WS_KIND_TEXT);
    assert_eq!(p0, br#"{"type":"ping","ts":123}"#);

    // Replay of f0 must fail
    assert_eq!(
        host_ws.open_frame(&f0),
        Err(CryptoError::ReplayOrOutOfOrder)
    );
    let (k1, p1) = host_ws.open_frame(&f1).unwrap();
    assert_eq!(k1, WS_KIND_BINARY);
    assert_eq!(p1.len(), 9);

    // ReplayGuard rejects duplicate nonces and stale timestamps
    let guard = ReplayGuard::new();
    let n1 = [7u8; 12];
    assert!(guard
        .verify_fresh_and_record("rem_test1", n1, 100_000, 100_500)
        .is_ok());
    assert_eq!(
        guard.verify_fresh_and_record("rem_test1", n1, 100_000, 100_600),
        Err(CryptoError::ReplayOrOutOfOrder)
    );
    assert_eq!(
        guard.verify_fresh_and_record("rem_test1", [8u8; 12], 100_000, 900_000),
        Err(CryptoError::ReplayOrOutOfOrder)
    );

    // LANCRY1 streaming file cipher reassembles arbitrary 7-byte TCP fragments and detects truncation
    let http_key = [0x42u8; 32];
    let stream_salt = [0x99u8; 16];
    let stream_key = derive_lancry1_key(&http_key, &stream_salt, "rem_test1");
    let mut wire_stream = Vec::new();
    wire_stream.extend_from_slice(&build_lancry1_header(&stream_salt));
    wire_stream.extend_from_slice(&encrypt_lancry1_chunk(
        &stream_key,
        0,
        false,
        b"Hello encrypted ",
    ));
    wire_stream.extend_from_slice(&encrypt_lancry1_chunk(&stream_key, 1, true, b"LAN world!"));

    // Truncated stream (missing last chunk) must be rejected at finish()
    let mut truncated_dec = Lancry1StreamDecryptor::new(http_key, "rem_test1");
    let _ = truncated_dec.push_bytes(&wire_stream[..45]).unwrap();
    assert_eq!(truncated_dec.finish(), Err(CryptoError::TruncatedStream));

    // Full stream pushed in tiny 7-byte fragments
    let mut dec = Lancry1StreamDecryptor::new(http_key, "rem_test1");
    let mut recovered = Vec::new();
    for piece in wire_stream.chunks(7) {
        for plain_chunk in dec.push_bytes(piece).unwrap() {
            recovered.extend_from_slice(&plain_chunk);
        }
    }
    dec.finish().unwrap();
    assert_eq!(recovered, b"Hello encrypted LAN world!");

    // Base64url round-trip for 0..=35 byte lengths
    for len in 0..=35 {
        let sample: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
        let enc = base64url_encode(&sample);
        assert!(!enc.contains('='));
        assert_eq!(base64url_decode(&enc).unwrap(), sample);
    }
}

#[test]
fn replay_cache_never_discards_a_live_request_when_full() {
    let guard = ReplayGuard::new();
    for n in 0u32..4096 {
        let mut nonce = [0; 12];
        nonce[..4].copy_from_slice(&n.to_be_bytes());
        guard
            .verify_fresh_and_record("phone", nonce, 500_000, 500_000)
            .unwrap();
    }
    assert_eq!(
        guard.verify_fresh_and_record("phone", [255; 12], 500_000, 500_000),
        Err(CryptoError::ReplayCacheFull)
    );
    assert_eq!(
        guard.verify_fresh_and_record("phone", [0; 12], 500_000, 500_000),
        Err(CryptoError::ReplayOrOutOfOrder)
    );
    assert!(guard
        .verify_fresh_and_record("phone", [255; 12], 800_001, 800_001)
        .is_ok());
}

#[test]
fn accepts_only_canonical_unpadded_base64url() {
    for raw in ["+w", "/w", "AA=", "AA==", "AB", "AAB", "a", "A A", "=="] {
        assert!(base64url_decode(raw).is_err(), "{raw}");
    }
    assert_eq!(base64url_decode("-w").unwrap(), [251]);
    assert_eq!(base64url_decode("_w").unwrap(), [255]);
}
