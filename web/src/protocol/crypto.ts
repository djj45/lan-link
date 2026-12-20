/// <reference lib="esnext.disposable" />
import initialize, {
  FrameCipher,
  base64urlDecode,
  base64urlEncode,
  chacha20Poly1305Open,
  chacha20Poly1305Seal,
  hkdfSha256 as expand,
} from "../../vendor/lan-crypto/lan_crypto.js";

// Validate a tiny function returning i8x16.splat(0). Pick the implementation
// before loading any keys. A load failure still stops pairing and control.
const simd = WebAssembly.validate(new Uint8Array([
  0, 97, 115, 109, 1, 0, 0, 0,
  1, 5, 1, 96, 0, 1, 123, 3, 2, 1, 0, 10, 8, 1, 6, 0, 65, 0, 253, 15, 11,
]));
export const wasmVariant = simd ? "simd" : "baseline";
const file = new URL(simd ? "../../vendor/lan-crypto/lan_crypto_simd.wasm" :
  "../../vendor/lan-crypto/lan_crypto_bg.wasm", import.meta.url);
if (import.meta.url.startsWith("file:")) {
  const nodeFs = "node:fs/promises";
  const { readFile } = await import(nodeFs);
  await initialize({ module_or_path: await readFile(file) });
} else {
  await initialize({ module_or_path: file });
}

export { FrameCipher, base64urlDecode, base64urlEncode, chacha20Poly1305Open, chacha20Poly1305Seal };
export {
  NoiseHandshake, type NoiseKeys, hexEncode, hexDecode, sha256, hmacSha256, x25519Base, x25519Ecdh,
  x25519Ecdh as x25519, hostPubkeyFingerprint, derivePairingMasterKey,
} from "../../vendor/lan-crypto/lan_crypto.js";

export const WS_KIND_TEXT = 0x01;
export const WS_KIND_BINARY = 0x02;

export const LANCRY1_MAGIC = new Uint8Array([0x4c, 0x41, 0x4e, 0x43, 0x52, 0x59, 0x31, 0x00]); // "LANCRY1\0"
export const LANCRY1_HEADER_LEN = 24;
export const LANCRY1_MAX_CHUNK_PLAIN = 2 * 1024 * 1024;
export const LANCRY1_DEFAULT_CHUNK_SIZE = 256 * 1024;

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

export function utf8Encode(text: string): Uint8Array {
  return textEncoder.encode(text);
}

export function utf8Decode(bytes: Uint8Array): string {
  return textDecoder.decode(bytes);
}

export function randomBytes(length: number): Uint8Array {
  const out = new Uint8Array(length);
  if (typeof globalThis.crypto !== "undefined" && typeof globalThis.crypto.getRandomValues === "function") {
    globalThis.crypto.getRandomValues(out);
    return out;
  }
  throw new Error("CSPRNG crypto.getRandomValues unavailable");
}

export function hkdfSha256(
  salt: Uint8Array,
  ikm: Uint8Array,
  info: Uint8Array,
  outLen = 32,
): Uint8Array {
  if (!Number.isSafeInteger(outLen) || outLen < 0 || outLen > 255 * 32) throw new Error("invalid_length");
  return expand(salt, ikm, info, outLen);
}

export function deriveSubkey(
  masterKey: Uint8Array,
  salt: Uint8Array,
  purpose: string,
): Uint8Array {
  return hkdfSha256(salt, masterKey, utf8Encode(purpose), 32);
}

export function sealB64Token(key: Uint8Array, aadStr: string, plaintext: Uint8Array): string {
  const nonce = randomBytes(12);
  const ct = chacha20Poly1305Seal(key, nonce, utf8Encode(aadStr), plaintext);
  const combined = new Uint8Array(12 + ct.length);
  combined.set(nonce, 0);
  combined.set(ct, 12);
  return base64urlEncode(combined);
}

export function openB64Token(key: Uint8Array, aadStr: string, tokenB64: string): Uint8Array {
  const raw = base64urlDecode(tokenB64);
  if (raw.length < 12 + 16) {
    throw new Error("authentication_failed");
  }
  const nonce = raw.subarray(0, 12);
  return chacha20Poly1305Open(key, nonce, utf8Encode(aadStr), raw.subarray(12));
}

function writeU64Be(buf: Uint8Array, offset: number, val: number): void {
  const hi = Math.floor(val / 0x100000000) >>> 0;
  const lo = val >>> 0;
  const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  dv.setUint32(offset, hi, false);
  dv.setUint32(offset + 4, lo, false);
}

export class WsCipherSession {
  #cipher: FrameCipher | null;

  constructor(cipher: FrameCipher) {
    this.#cipher = cipher;
  }

  static newClient(wsKey: Uint8Array, connSalt: Uint8Array): WsCipherSession {
    return new WsCipherSession(FrameCipher.newClient(wsKey, connSalt));
  }

  static newHost(wsKey: Uint8Array, connSalt: Uint8Array): WsCipherSession {
    return new WsCipherSession(FrameCipher.newHost(wsKey, connSalt));
  }

  destroy(): void {
    this.#cipher?.free();
    this.#cipher = null;
  }

  sealFrame(kind: number, payload: Uint8Array) {
    if (!this.#cipher) throw new Error("session_closed");
    // wasm-bindgen returns a fresh Uint8Array.slice() suitable for WebSocket.send.
    return this.#cipher.sealFrame(kind, payload) as Uint8Array<ArrayBuffer>;
  }

  // Only use for an owned WebSocket message. Large frames can overwrite
  // their authenticated ciphertext and transfer that same buffer to the page.
  openSocketFrame(buffer: ArrayBuffer): { kind: number; payload: Uint8Array } {
    if (!this.#cipher) throw new Error("session_closed");
    const wire = new Uint8Array(buffer);
    if (wire.length < 16 * 1024 || wire.length > 4 * 1024 * 1024) return this.openFrame(wire);
    const payload = this.#cipher.openReceived(wire);
    return { kind: wire[0]!, payload };
  }

  openFrame(wire: Uint8Array): { kind: number; payload: Uint8Array } {
    if (!this.#cipher) throw new Error("session_closed");
    // The shared decoder has authenticated the entire header, including kind.
    const payload = this.#cipher.openFrame(wire);
    return { kind: wire[0]!, payload };
  }
}

export function deriveLancry1Key(
  httpKey: Uint8Array,
  streamSalt: Uint8Array,
  deviceId: string,
): Uint8Array {
  return hkdfSha256(streamSalt, httpKey, utf8Encode(`lancry1-file-v1|${deviceId}`), 32);
}

export function buildLancry1Header(streamSalt: Uint8Array): Uint8Array {
  const hdr = new Uint8Array(LANCRY1_HEADER_LEN);
  hdr.set(LANCRY1_MAGIC, 0);
  hdr.set(streamSalt, 8);
  return hdr;
}

export function encryptLancry1Chunk(
  streamKey: Uint8Array,
  chunkIdx: number,
  isFinal: boolean,
  plain: Uint8Array,
): Uint8Array {
  const finalByte = isFinal ? 1 : 0;
  const nonce = new Uint8Array(12);
  nonce[3] = finalByte;
  writeU64Be(nonce, 4, chunkIdx);

  const aad = new Uint8Array(13);
  aad[0] = finalByte;
  const aadDv = new DataView(aad.buffer);
  aadDv.setUint32(1, plain.length >>> 0, false);
  writeU64Be(aad, 5, chunkIdx);

  const ct = chacha20Poly1305Seal(streamKey, nonce, aad, plain);
  const out = new Uint8Array(5 + ct.length);
  out.set(aad.subarray(0, 5), 0);
  out.set(ct, 5);
  return out;
}

export async function encryptBlobToLancry1Parts(
  blob: Blob,
  httpKey: Uint8Array,
  deviceId: string,
  chunkSize = LANCRY1_DEFAULT_CHUNK_SIZE,
  signal?: AbortSignal,
): Promise<Uint8Array[]> {
  if (!Number.isInteger(chunkSize) || chunkSize < 1 || chunkSize > LANCRY1_MAX_CHUNK_PLAIN) {
    throw new Error("invalid_chunk_size");
  }
  const streamSalt = randomBytes(16);
  const streamKey = deriveLancry1Key(httpKey, streamSalt, deviceId);
  try {
    const parts: Uint8Array[] = [buildLancry1Header(streamSalt)];

    if (blob.size === 0) {
      parts.push(encryptLancry1Chunk(streamKey, 0, true, new Uint8Array(0)));
      return parts;
    }

    let offset = 0;
    let chunkIdx = 0;
    while (offset < blob.size) {
      const end = Math.min(blob.size, offset + chunkSize);
      const isFinal = end >= blob.size;
      const ab = await blob.slice(offset, end).arrayBuffer();
      if (signal?.aborted) throw new DOMException("Session closed", "AbortError");
      parts.push(encryptLancry1Chunk(streamKey, chunkIdx, isFinal, new Uint8Array(ab)));
      offset = end;
      chunkIdx += 1;
    }
    return parts;
  } finally {
    streamKey.fill(0);
  }
}

export class Lancry1StreamDecryptor {
  readonly #httpKey: Uint8Array;
  private readonly deviceId: string;
  #streamKey: Uint8Array | null = null;
  private chunkIdx = 0;
  private sawFinal = false;
  private buf: Uint8Array = new Uint8Array(0);

  constructor(httpKey: Uint8Array, deviceId: string) {
    this.#httpKey = httpKey.slice();
    this.deviceId = deviceId;
  }

  destroy(): void {
    this.#httpKey.fill(0);
    this.#streamKey?.fill(0);
    this.#streamKey = null;
    this.sawFinal = true;
  }

  pushBytes(incoming: Uint8Array): Uint8Array[] {
    if (this.sawFinal && incoming.length > 0) {
      throw new Error("malformed_encrypted_stream");
    }
    if (incoming.length > 0) {
      const merged = new Uint8Array(this.buf.length + incoming.length);
      merged.set(this.buf, 0);
      merged.set(incoming, this.buf.length);
      this.buf = merged;
    }

    const out: Uint8Array[] = [];
    let consumed = 0;

    if (!this.#streamKey) {
      if (this.buf.length < LANCRY1_HEADER_LEN) {
        return out;
      }
      if (!LANCRY1_MAGIC.every((byte, i) => byte === this.buf[i])) {
        throw new Error("malformed_encrypted_stream");
      }
      const salt = this.buf.subarray(8, 24);
      this.#streamKey = deriveLancry1Key(this.#httpKey, salt, this.deviceId);
      this.#httpKey.fill(0);
      consumed = LANCRY1_HEADER_LEN;
    }

    while (true) {
      const avail = this.buf.length - consumed;
      if (this.sawFinal) {
        if (avail > 0) {
          throw new Error("malformed_encrypted_stream");
        }
        break;
      }
      if (avail < 5) break;

      const hdr = this.buf.subarray(consumed, consumed + 5);
      const finalByte = hdr[0]!;
      if (finalByte !== 0 && finalByte !== 1) {
        throw new Error("malformed_encrypted_stream");
      }
      const plainLen = new DataView(hdr.buffer, hdr.byteOffset, 5).getUint32(1, false);
      if (plainLen > LANCRY1_MAX_CHUNK_PLAIN) {
        throw new Error("malformed_encrypted_stream");
      }
      const frameTotal = 5 + plainLen + 16;
      if (avail < frameTotal) break;

      const nonce = new Uint8Array(12);
      nonce[3] = finalByte;
      writeU64Be(nonce, 4, this.chunkIdx);

      const aad = new Uint8Array(13);
      aad.set(hdr, 0);
      writeU64Be(aad, 5, this.chunkIdx);

      const ct = this.buf.subarray(consumed + 5, consumed + frameTotal);
      const plain = chacha20Poly1305Open(this.#streamKey, nonce, aad, ct);
      this.chunkIdx += 1;
      consumed += frameTotal;
      if (finalByte === 1) {
        this.sawFinal = true;
      }
      if (plain.length > 0) {
        out.push(plain);
      }
    }

    if (consumed > 0) {
      this.buf = this.buf.slice(consumed);
    }
    return out;
  }

  finish(): void {
    if (!this.sawFinal || this.buf.length !== 0) {
      throw new Error("truncated_encrypted_stream");
    }
  }
}
