import test from "node:test";
import { createCipheriv, createHash, createHmac, hkdfSync } from "node:crypto";
import assert from "node:assert/strict";

import {
  base64urlDecode,
  base64urlEncode,
  buildLancry1Header,
  chacha20Poly1305Open,
  chacha20Poly1305Seal,
  deriveLancry1Key,
  derivePairingMasterKey,
  encryptLancry1Chunk,
  hexDecode,
  hexEncode,
  hkdfSha256,
  hmacSha256,
  sha256,
  hostPubkeyFingerprint,
  Lancry1StreamDecryptor,
  utf8Decode,
  utf8Encode,
  WS_KIND_BINARY,
  WS_KIND_TEXT,
  WsCipherSession,
  x25519,
  x25519Base,
  x25519Ecdh,
} from "../src/protocol/crypto.ts";

test("matches RFC 5869 HKDF-SHA256 Test Case 1", () => {
  const ikm = hexDecode("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b");
  const salt = hexDecode("000102030405060708090a0b0c");
  const info = hexDecode("f0f1f2f3f4f5f6f7f8f9");
  const okm = hkdfSha256(salt, ikm, info, 42);
  assert.equal(
    hexEncode(okm),
    "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865",
  );
});

test("matches RFC 7748 X25519 test vectors and rejects low-order all-zero keys", () => {
  const scalar = hexDecode("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4");
  const uCoord = hexDecode("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c");
  assert.equal(
    hexEncode(x25519(scalar, uCoord)),
    "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
  );

  const alicePriv = hexDecode("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
  const alicePub = x25519Base(alicePriv);
  assert.equal(
    hexEncode(alicePub),
    "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
  );

  const bobPriv = hexDecode("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
  const bobPub = x25519Base(bobPriv);
  assert.equal(
    hexEncode(bobPub),
    "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f",
  );

  const sharedA = x25519Ecdh(alicePriv, bobPub);
  const sharedB = x25519Ecdh(bobPriv, alicePub);
  assert.equal(hexEncode(sharedA), hexEncode(sharedB));
  assert.equal(
    hexEncode(sharedA),
    "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742",
  );

  assert.throws(() => x25519Ecdh(alicePriv, new Uint8Array(32)), /low_order_public_key/);
});

test("matches RFC 8439 ChaCha20-Poly1305 sunscreen vector and rejects tampered ciphertext", () => {
  const plaintext = utf8Encode(
    "Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.",
  );
  const aad = hexDecode("50515253c0c1c2c3c4c5c6c7");
  const key = hexDecode("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
  const nonce = hexDecode("070000004041424344454647");

  const sealed = chacha20Poly1305Seal(key, nonce, aad, plaintext);
  const ct = sealed.subarray(0, plaintext.length);
  const tag = sealed.subarray(plaintext.length);

  assert.equal(
    hexEncode(ct),
    "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b6116",
  );
  assert.equal(hexEncode(tag), "1ae10b594f09e26a7e902ecbd0600691");

  const opened = chacha20Poly1305Open(key, nonce, aad, sealed);
  assert.equal(utf8Decode(opened), utf8Decode(plaintext));

  const tampered = new Uint8Array(sealed);
  tampered[12]! ^= 0x04;
  assert.throws(() => chacha20Poly1305Open(key, nonce, aad, tampered), /authentication_failed/);
});

test("owned socket buffers are reused only after ordered authentication, including across size changes", () => {
  const key = new Uint8Array(32).fill(53), salt = new Uint8Array(16).fill(81);
  const host = WsCipherSession.newHost(key, salt), viewer = WsCipherSession.newClient(key, salt);
  const payload = new Uint8Array(312_291).fill(79);
  const first = host.sealFrame(WS_KIND_BINARY, payload);
  const replay = first.slice();
  const second = host.sealFrame(WS_KIND_TEXT, utf8Encode("text"));
  assert.throws(() => viewer.openSocketFrame(second.buffer), /ws_replay_or_out_of_order/);
  for (const offset of [0, 400, first.length - 1]) {
    const bad = first.slice();
    bad[offset] ^= offset === 0 ? 3 : 1;
    const saved = bad.slice();
    assert.throws(() => viewer.openSocketFrame(bad.buffer), /authentication_failed/);
    assert.deepEqual(bad, saved);
  }
  const opened = viewer.openSocketFrame(first.buffer);
  assert.equal(opened.kind, WS_KIND_BINARY);
  assert.equal(opened.payload.buffer, first.buffer);
  assert.deepEqual(opened.payload, payload);
  const copy = structuredClone(opened.payload, {transfer:[first.buffer]});
  assert.equal(first.byteLength, 0);
  assert.throws(() => viewer.openSocketFrame(replay.buffer), /ws_replay_or_out_of_order/);
  assert.equal(utf8Decode(viewer.openSocketFrame(second.buffer).payload), "text");
  for (const n of [32768, 524288, 20000, 4*1024*1024-25, 4*1024*1024, 20]) {
    const data = new Uint8Array(n).fill(n % 251);
    const wire = host.sealFrame(WS_KIND_BINARY, data);
    const result = viewer.openSocketFrame(wire.buffer);
    assert.equal(result.payload.buffer === wire.buffer, wire.length >= 16384 && wire.length <= 4*1024*1024);
    assert.deepEqual(result.payload, data);
  }
  assert.deepEqual(copy, payload);
  host.destroy();
  viewer.destroy();
  assert.throws(() => viewer.openSocketFrame(new ArrayBuffer(40000)), /session_closed/);
});

test("matches Rust protocol framing, anti-replay sequence numbers, and LANCRY1 chunked streaming", () => {
  const ecdh = hexDecode("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
  const clientPub = hexDecode("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
  const hostPub = hexDecode("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");

  const fp = hostPubkeyFingerprint(hostPub);
  assert.equal(fp, "3EA8·D1A3·796D·D8A7");

  const master = derivePairingMasterKey(ecdh, "tkt_interop_01", "rem_test1", clientPub, hostPub);
  const connSalt = utf8Encode("0123456789abcdef");

  const clientWs = WsCipherSession.newClient(master, connSalt);
  const hostWs = WsCipherSession.newHost(master, connSalt);

  const f0 = clientWs.sealFrame(WS_KIND_TEXT, utf8Encode('{"type":"ping","ts":123}'));
  const f1 = clientWs.sealFrame(WS_KIND_BINARY, new Uint8Array([1, 0, 10, 255, 250, 0, 0, 0, 8]));

  // Out-of-order rejected
  assert.throws(() => hostWs.openFrame(f1), /ws_replay_or_out_of_order/);

  const opened0 = hostWs.openFrame(f0);
  assert.equal(opened0.kind, WS_KIND_TEXT);
  assert.equal(utf8Decode(opened0.payload), '{"type":"ping","ts":123}');

  // Replay rejected
  assert.throws(() => hostWs.openFrame(f0), /ws_replay_or_out_of_order/);

  const opened1 = hostWs.openFrame(f1);
  assert.equal(opened1.kind, WS_KIND_BINARY);
  assert.equal(opened1.payload.length, 9);

  // LANCRY1 streaming reassembly & truncation guard
  const httpKey = new Uint8Array(32).fill(0x42);
  const streamSalt = new Uint8Array(16).fill(0x99);
  const streamKey = deriveLancry1Key(httpKey, streamSalt, "rem_test1");
  const hdr = buildLancry1Header(streamSalt);
  const c0 = encryptLancry1Chunk(streamKey, 0, false, utf8Encode("Hello encrypted "));
  const c1 = encryptLancry1Chunk(streamKey, 1, true, utf8Encode("LAN world!"));

  const wire = new Uint8Array(hdr.length + c0.length + c1.length);
  wire.set(hdr, 0);
  wire.set(c0, hdr.length);
  wire.set(c1, hdr.length + c0.length);

  const truncDec = new Lancry1StreamDecryptor(httpKey, "rem_test1");
  truncDec.pushBytes(wire.subarray(0, 45));
  assert.throws(() => truncDec.finish(), /truncated_encrypted_stream/);

  const dec = new Lancry1StreamDecryptor(httpKey, "rem_test1");
  const pieces: Uint8Array[] = [];
  for (let i = 0; i < wire.length; i += 7) {
    pieces.push(...dec.pushBytes(wire.subarray(i, Math.min(wire.length, i + 7))));
  }
  dec.finish();
  const combined = new Uint8Array(pieces.reduce((s, p) => s + p.length, 0));
  let pos = 0;
  for (const p of pieces) {
    combined.set(p, pos);
    pos += p.length;
  }
  assert.equal(utf8Decode(combined), "Hello encrypted LAN world!");

  for (let len = 0; len <= 35; len += 1) {
    const sample = new Uint8Array(len);
    for (let i = 0; i < len; i += 1) sample[i] = (i * 37) & 0xff;
    const b64 = base64urlEncode(sample);
    assert.ok(!b64.includes("="));
    assert.deepEqual(base64urlDecode(b64), sample);
  }
});

test("rejects padded, non-URL and non-canonical Base64url values", () => {
  for (const raw of ["+w", "/w", "AA=", "AA==", "AB", "AAB", "a", "A A", "=="]) {
    assert.throws(() => base64urlDecode(raw), /invalid_base64url/);
  }
  assert.deepEqual(base64urlDecode("-w"), Uint8Array.of(251));
  assert.deepEqual(base64urlDecode("_w"), Uint8Array.of(255));
});

test("the browser crypto adapter rejects invalid byte lengths before invoking an algorithm", () => {
  const bytes = new Uint8Array(32);
  const empty = new Uint8Array();
  assert.throws(() => chacha20Poly1305Seal(bytes.subarray(1), new Uint8Array(12), empty, bytes), /invalid_length/);
  assert.throws(() => chacha20Poly1305Open(bytes, new Uint8Array(11), empty, bytes), /invalid_length/);
  assert.throws(() => x25519Base(bytes.subarray(1)), /invalid_length/);
  assert.throws(() => hkdfSha256(empty, bytes, empty, 255 * 32 + 1), /invalid_length/);
});

test("the shipped Wasm agrees with Node crypto on empty, partial and multi-block inputs", () => {
  const key = Uint8Array.from({ length: 32 }, (_, i) => i);
  for (const size of [0, 1, 15, 16, 17, 63, 64, 65, 4097, 256 * 1024]) {
    const message = Uint8Array.from({ length: size }, (_, i) => i % 251);
    assert.deepEqual(sha256(message), new Uint8Array(createHash("sha256").update(message).digest()));
    assert.deepEqual(hmacSha256(key, message), new Uint8Array(createHmac("sha256", key).update(message).digest()));
    const info = utf8Encode("设备配对");
    assert.deepEqual(hkdfSha256(key, message, info, 48), new Uint8Array(hkdfSync("sha256", message, key, info, 48)));
    for (const aadSize of [0, 9, 16, 33]) {
      const nonce = new Uint8Array(12);
      new DataView(nonce.buffer).setUint32(0, size);
      nonce[11] = aadSize;
      const aad = new Uint8Array(aadSize).fill(0x5c);
      const cipher = createCipheriv("chacha20-poly1305", key, nonce, { authTagLength: 16 });
      cipher.setAAD(aad, { plaintextLength: message.length });
      const expected = new Uint8Array(Buffer.concat([cipher.update(message), cipher.final(), cipher.getAuthTag()]));
      assert.deepEqual(chacha20Poly1305Seal(key, nonce, aad, message), expected);
      assert.deepEqual(chacha20Poly1305Open(key, nonce, aad, expected), message);
    }
  }
});
