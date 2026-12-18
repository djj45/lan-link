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

export function ctEq(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i += 1) {
    diff |= a[i]! ^ b[i]!;
  }
  return diff === 0;
}

export function ctIsZero32(buf: Uint8Array): boolean {
  let acc = 0;
  for (let i = 0; i < 32; i += 1) {
    acc |= buf[i]!;
  }
  return acc === 0;
}

// ============================================================================
// Hex & Base64url (RFC 4648 §5, unpadded)
// ============================================================================

export function hexEncode(data: Uint8Array): string {
  let out = "";
  for (let i = 0; i < data.length; i += 1) {
    out += data[i]!.toString(16).padStart(2, "0");
  }
  return out;
}

export function hexDecode(hex: string): Uint8Array {
  if (hex.length % 2 !== 0) {
    throw new Error("invalid_hex_length");
  }
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i += 1) {
    const byte = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
    if (Number.isNaN(byte)) {
      throw new Error("invalid_hex_char");
    }
    out[i] = byte;
  }
  return out;
}

const B64URL_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

export function base64urlEncode(data: Uint8Array): string {
  let out = "";
  let i = 0;
  while (i + 3 <= data.length) {
    const n = (data[i]! << 16) | (data[i + 1]! << 8) | data[i + 2]!;
    out +=
      B64URL_CHARS[(n >>> 18) & 63]! +
      B64URL_CHARS[(n >>> 12) & 63]! +
      B64URL_CHARS[(n >>> 6) & 63]! +
      B64URL_CHARS[n & 63]!;
    i += 3;
  }
  const rem = data.length - i;
  if (rem === 1) {
    const n = data[i]! << 16;
    out += B64URL_CHARS[(n >>> 18) & 63]! + B64URL_CHARS[(n >>> 12) & 63]!;
  } else if (rem === 2) {
    const n = (data[i]! << 16) | (data[i + 1]! << 8);
    out +=
      B64URL_CHARS[(n >>> 18) & 63]! +
      B64URL_CHARS[(n >>> 12) & 63]! +
      B64URL_CHARS[(n >>> 6) & 63]!;
  }
  return out;
}

function decodeB64UrlChar(code: number): number {
  if (code >= 65 && code <= 90) return code - 65; // A-Z
  if (code >= 97 && code <= 122) return code - 97 + 26; // a-z
  if (code >= 48 && code <= 57) return code - 48 + 52; // 0-9
  if (code === 45 || code === 43) return 62; // - or +
  if (code === 95 || code === 47) return 63; // _ or /
  throw new Error("invalid_base64url");
}

export function base64urlDecode(str: string): Uint8Array {
  const trimmed = str.replace(/=+$/, "");
  if (trimmed.length % 4 === 1) {
    throw new Error("invalid_base64url_length");
  }
  const out = new Uint8Array(Math.floor((trimmed.length * 3) / 4));
  let i = 0;
  let o = 0;
  while (i + 4 <= trimmed.length) {
    const n =
      (decodeB64UrlChar(trimmed.charCodeAt(i)) << 18) |
      (decodeB64UrlChar(trimmed.charCodeAt(i + 1)) << 12) |
      (decodeB64UrlChar(trimmed.charCodeAt(i + 2)) << 6) |
      decodeB64UrlChar(trimmed.charCodeAt(i + 3));
    out[o++] = (n >>> 16) & 0xff;
    out[o++] = (n >>> 8) & 0xff;
    out[o++] = n & 0xff;
    i += 4;
  }
  const rem = trimmed.length - i;
  if (rem === 2) {
    const n =
      (decodeB64UrlChar(trimmed.charCodeAt(i)) << 18) |
      (decodeB64UrlChar(trimmed.charCodeAt(i + 1)) << 12);
    out[o++] = (n >>> 16) & 0xff;
  } else if (rem === 3) {
    const n =
      (decodeB64UrlChar(trimmed.charCodeAt(i)) << 18) |
      (decodeB64UrlChar(trimmed.charCodeAt(i + 1)) << 12) |
      (decodeB64UrlChar(trimmed.charCodeAt(i + 2)) << 6);
    out[o++] = (n >>> 16) & 0xff;
    out[o++] = (n >>> 8) & 0xff;
  }
  return out;
}

// ============================================================================
// SHA-256, HMAC-SHA256, HKDF-SHA256 (Works in non-SecureContext plain LAN HTTP)
// ============================================================================

const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function rotr32(x: number, n: number): number {
  return (x >>> n) | (x << (32 - n));
}

export function sha256(data: Uint8Array): Uint8Array {
  let h0 = 0x6a09e667;
  let h1 = 0xbb67ae85;
  let h2 = 0x3c6ef372;
  let h3 = 0xa54ff53a;
  let h4 = 0x510e527f;
  let h5 = 0x9b05688c;
  let h6 = 0x1f83d9ab;
  let h7 = 0x5be0cd19;

  const bitLenHi = Math.floor((data.length * 8) / 0x100000000);
  const bitLenLo = (data.length * 8) >>> 0;
  const padLen = ((data.length + 9 + 63) & ~63);
  const msg = new Uint8Array(padLen);
  msg.set(data);
  msg[data.length] = 0x80;
  const dv = new DataView(msg.buffer);
  dv.setUint32(padLen - 8, bitLenHi, false);
  dv.setUint32(padLen - 4, bitLenLo, false);

  const w = new Uint32Array(64);
  for (let off = 0; off < padLen; off += 64) {
    for (let i = 0; i < 16; i += 1) {
      w[i] = dv.getUint32(off + i * 4, false);
    }
    for (let i = 16; i < 64; i += 1) {
      const w15 = w[i - 15]!;
      const w2 = w[i - 2]!;
      const s0 = rotr32(w15, 7) ^ rotr32(w15, 18) ^ (w15 >>> 3);
      const s1 = rotr32(w2, 17) ^ rotr32(w2, 19) ^ (w2 >>> 10);
      w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) >>> 0;
    }

    let a = h0;
    let b = h1;
    let c = h2;
    let d = h3;
    let e = h4;
    let f = h5;
    let g = h6;
    let h = h7;

    for (let i = 0; i < 64; i += 1) {
      const s1 = rotr32(e, 6) ^ rotr32(e, 11) ^ rotr32(e, 25);
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + s1 + ch + SHA256_K[i]! + w[i]!) | 0;
      const s0 = rotr32(a, 2) ^ rotr32(a, 13) ^ rotr32(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (s0 + maj) | 0;

      h = g;
      g = f;
      f = e;
      e = (d + temp1) | 0;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) | 0;
    }

    h0 = (h0 + a) >>> 0;
    h1 = (h1 + b) >>> 0;
    h2 = (h2 + c) >>> 0;
    h3 = (h3 + d) >>> 0;
    h4 = (h4 + e) >>> 0;
    h5 = (h5 + f) >>> 0;
    h6 = (h6 + g) >>> 0;
    h7 = (h7 + h) >>> 0;
  }

  const out = new Uint8Array(32);
  const outDv = new DataView(out.buffer);
  outDv.setUint32(0, h0, false);
  outDv.setUint32(4, h1, false);
  outDv.setUint32(8, h2, false);
  outDv.setUint32(12, h3, false);
  outDv.setUint32(16, h4, false);
  outDv.setUint32(20, h5, false);
  outDv.setUint32(24, h6, false);
  outDv.setUint32(28, h7, false);
  return out;
}

export function hmacSha256(key: Uint8Array, data: Uint8Array): Uint8Array {
  const keyBlock = new Uint8Array(64);
  if (key.length > 64) {
    keyBlock.set(sha256(key));
  } else {
    keyBlock.set(key);
  }
  const inner = new Uint8Array(64 + data.length);
  const outer = new Uint8Array(64 + 32);
  for (let i = 0; i < 64; i += 1) {
    inner[i] = keyBlock[i]! ^ 0x36;
    outer[i] = keyBlock[i]! ^ 0x5c;
  }
  inner.set(data, 64);
  outer.set(sha256(inner), 64);
  return sha256(outer);
}

export function hkdfSha256(
  salt: Uint8Array,
  ikm: Uint8Array,
  info: Uint8Array,
  outLen = 32,
): Uint8Array {
  const effectiveSalt = salt.length > 0 ? salt : new Uint8Array(32);
  const prk = hmacSha256(effectiveSalt, ikm);

  const okm = new Uint8Array(outLen);
  let prev: Uint8Array = new Uint8Array(0);
  let offset = 0;
  let counter = 1;
  while (offset < outLen) {
    const blockIn = new Uint8Array(prev.length + info.length + 1);
    blockIn.set(prev, 0);
    blockIn.set(info, prev.length);
    blockIn[prev.length + info.length] = counter;
    const t = hmacSha256(prk, blockIn);
    const take = Math.min(32, outLen - offset);
    okm.set(t.subarray(0, take), offset);
    offset += take;
    prev = t;
    counter += 1;
  }
  return okm;
}

// ============================================================================
// X25519 (RFC 7748) — 16x16-bit limb GF(2^255 - 19) Montgomery Ladder
// ============================================================================

type Fe = Float64Array;

function feNew(): Fe {
  return new Float64Array(16);
}

function feCarry(o: Fe): void {
  for (let i = 0; i < 16; i += 1) {
    o[i]! += 65536;
    const c = Math.floor(o[i]! / 65536);
    if (i < 15) {
      o[i + 1]! += c - 1;
    } else {
      o[0]! += 38 * (c - 1);
    }
    o[i]! -= c * 65536;
  }
}

function feCswap(p: Fe, q: Fe, b: number): void {
  const mask = ~(b - 1);
  for (let i = 0; i < 16; i += 1) {
    const t = mask & (p[i]! ^ q[i]!);
    p[i]! ^= t;
    q[i]! ^= t;
  }
}

function feAdd(o: Fe, a: Fe, b: Fe): void {
  for (let i = 0; i < 16; i += 1) o[i] = a[i]! + b[i]!;
}

function feSub(o: Fe, a: Fe, b: Fe): void {
  for (let i = 0; i < 16; i += 1) o[i] = a[i]! - b[i]!;
}

function feMul(o: Fe, a: Fe, b: Fe): void {
  const t = new Float64Array(31);
  for (let i = 0; i < 16; i += 1) {
    const ai = a[i]!;
    for (let j = 0; j < 16; j += 1) {
      t[i + j]! += ai * b[j]!;
    }
  }
  for (let i = 0; i < 15; i += 1) {
    t[i]! += 38 * t[i + 16]!;
  }
  for (let i = 0; i < 16; i += 1) {
    o[i] = t[i]!;
  }
  feCarry(o);
  feCarry(o);
}

function feSq(o: Fe, a: Fe): void {
  feMul(o, a, a);
}

function feInv(o: Fe, inp: Fe): void {
  const c = feNew();
  c.set(inp);
  for (let a = 253; a >= 0; a -= 1) {
    feSq(c, c);
    if (a !== 2 && a !== 4) {
      feMul(c, c, inp);
    }
  }
  o.set(c);
}

function feUnpack(o: Fe, n: Uint8Array): void {
  for (let i = 0; i < 16; i += 1) {
    o[i] = n[2 * i]! + (n[2 * i + 1]! << 8);
  }
  o[15]! &= 0x7fff;
}

function fePack(o: Uint8Array, n: Fe): void {
  const m = feNew();
  const t = feNew();
  t.set(n);
  feCarry(t);
  feCarry(t);
  feCarry(t);

  for (let j = 0; j < 2; j += 1) {
    m[0] = t[0]! - 0xffed;
    for (let i = 1; i < 15; i += 1) {
      m[i] = t[i]! - 0xffff - ((m[i - 1]! >> 16) & 1);
      m[i - 1]! &= 0xffff;
    }
    m[15] = t[15]! - 0x7fff - ((m[14]! >> 16) & 1);
    const b = (m[15]! >> 16) & 1;
    m[14]! &= 0xffff;
    feCswap(t, m, 1 - b);
  }
  for (let i = 0; i < 16; i += 1) {
    o[2 * i] = t[i]! & 0xff;
    o[2 * i + 1] = (t[i]! >> 8) & 0xff;
  }
}

export function x25519(scalar: Uint8Array, pointU: Uint8Array): Uint8Array {
  if (scalar.length !== 32 || pointU.length !== 32) {
    throw new Error("x25519_invalid_length");
  }
  const z = new Uint8Array(scalar);
  z[0]! &= 248;
  z[31] = (z[31]! & 127) | 64;

  const x = feNew();
  const a = feNew();
  const b = feNew();
  const c = feNew();
  const d = feNew();
  const e = feNew();
  const f = feNew();
  const fe121665 = feNew();
  fe121665[0] = 0xdb41;
  fe121665[1] = 1;

  feUnpack(x, pointU);
  b.set(x);
  a[0] = 1;
  d[0] = 1;

  for (let i = 254; i >= 0; i -= 1) {
    const r = (z[i >>> 3]! >>> (i & 7)) & 1;
    feCswap(a, b, r);
    feCswap(c, d, r);

    feAdd(e, a, c);
    feSub(a, a, c);
    feAdd(c, b, d);
    feSub(b, b, d);

    feSq(d, e);
    feSq(f, a);
    feMul(a, c, a);
    feMul(c, b, e);

    feAdd(e, a, c);
    feSub(a, a, c);
    feSq(b, a);
    feSub(c, d, f);

    feMul(a, c, fe121665);
    feAdd(a, a, d);
    feMul(c, c, a);
    feMul(a, d, f);
    feMul(d, b, x);
    feSq(b, e);

    feCswap(a, b, r);
    feCswap(c, d, r);
  }

  feInv(c, c);
  feMul(a, a, c);
  const out = new Uint8Array(32);
  fePack(out, a);
  return out;
}

export function x25519Base(scalar: Uint8Array): Uint8Array {
  const basepoint = new Uint8Array(32);
  basepoint[0] = 9;
  return x25519(scalar, basepoint);
}

export function x25519Ecdh(secret: Uint8Array, peerPub: Uint8Array): Uint8Array {
  const shared = x25519(secret, peerPub);
  if (ctIsZero32(shared)) {
    throw new Error("low_order_public_key");
  }
  return shared;
}

// ============================================================================
// ChaCha20-Poly1305 AEAD (RFC 8439)
// ============================================================================

function rotl32(x: number, n: number): number {
  return (x << n) | (x >>> (32 - n));
}

function quarterRound(s: Uint32Array, a: number, b: number, c: number, d: number): void {
  s[a] = (s[a]! + s[b]!) >>> 0;
  s[d] = rotl32(s[d]! ^ s[a]!, 16) >>> 0;

  s[c] = (s[c]! + s[d]!) >>> 0;
  s[b] = rotl32(s[b]! ^ s[c]!, 12) >>> 0;

  s[a] = (s[a]! + s[b]!) >>> 0;
  s[d] = rotl32(s[d]! ^ s[a]!, 8) >>> 0;

  s[c] = (s[c]! + s[d]!) >>> 0;
  s[b] = rotl32(s[b]! ^ s[c]!, 7) >>> 0;
}

export function chacha20Block(key: Uint8Array, counter: number, nonce: Uint8Array): Uint8Array {
  const init = new Uint32Array(16);
  init[0] = 0x61707865;
  init[1] = 0x3320646e;
  init[2] = 0x79622d32;
  init[3] = 0x6b206574;

  const keyDv = new DataView(key.buffer, key.byteOffset, key.byteLength);
  for (let i = 0; i < 8; i += 1) {
    init[4 + i] = keyDv.getUint32(i * 4, true);
  }
  init[12] = counter >>> 0;
  const nonceDv = new DataView(nonce.buffer, nonce.byteOffset, nonce.byteLength);
  for (let i = 0; i < 3; i += 1) {
    init[13 + i] = nonceDv.getUint32(i * 4, true);
  }

  const w = new Uint32Array(init);
  for (let round = 0; round < 10; round += 1) {
    quarterRound(w, 0, 4, 8, 12);
    quarterRound(w, 1, 5, 9, 13);
    quarterRound(w, 2, 6, 10, 14);
    quarterRound(w, 3, 7, 11, 15);

    quarterRound(w, 0, 5, 10, 15);
    quarterRound(w, 1, 6, 11, 12);
    quarterRound(w, 2, 7, 8, 13);
    quarterRound(w, 3, 4, 9, 14);
  }

  const out = new Uint8Array(64);
  const outDv = new DataView(out.buffer);
  for (let i = 0; i < 16; i += 1) {
    outDv.setUint32(i * 4, (w[i]! + init[i]!) >>> 0, true);
  }
  return out;
}

export function chacha20Xor(
  key: Uint8Array,
  initialCounter: number,
  nonce: Uint8Array,
  data: Uint8Array,
): Uint8Array {
  const out = new Uint8Array(data.length);
  let counter = initialCounter >>> 0;
  for (let off = 0; off < data.length; off += 64) {
    const ks = chacha20Block(key, counter, nonce);
    counter = (counter + 1) >>> 0;
    const end = Math.min(64, data.length - off);
    for (let i = 0; i < end; i += 1) {
      out[off + i] = data[off + i]! ^ ks[i]!;
    }
  }
  return out;
}

/**
 * Constant-time 10x13-bit limb Poly1305 (every product fits cleanly inside 31-bit Math.imul).
 */
class Poly1305 {
  private readonly r = new Int32Array(10);
  private readonly pad = new Int32Array(8);
  private readonly h = new Int32Array(10);
  private readonly buf = new Uint8Array(16);
  private bufLen = 0;

  constructor(otk: Uint8Array) {
    const r0 = otk[0]! | (otk[1]! << 8);
    const r1 = otk[2]! | (otk[3]! << 8);
    const r2 = otk[4]! | (otk[5]! << 8);
    const r3 = otk[6]! | (otk[7]! << 8);
    const r4 = otk[8]! | (otk[9]! << 8);
    const r5 = otk[10]! | (otk[11]! << 8);
    const r6 = otk[12]! | (otk[13]! << 8);
    const r7 = otk[14]! | (otk[15]! << 8);

    this.r[0] = r0 & 0x1fff;
    this.r[1] = ((r0 >>> 13) | (r1 << 3)) & 0x1fff;
    this.r[2] = ((r1 >>> 10) | (r2 << 6)) & 0x1f03;
    this.r[3] = ((r2 >>> 7) | (r3 << 9)) & 0x1fff;
    this.r[4] = ((r3 >>> 4) | (r4 << 12)) & 0x00ff;
    this.r[5] = (r4 >>> 1) & 0x1ffe;
    this.r[6] = ((r4 >>> 14) | (r5 << 2)) & 0x1fff;
    this.r[7] = ((r5 >>> 11) | (r6 << 5)) & 0x1f81;
    this.r[8] = ((r6 >>> 8) | (r7 << 8)) & 0x1fff;
    this.r[9] = (r7 >>> 5) & 0x007f;

    for (let i = 0; i < 8; i += 1) {
      this.pad[i] = otk[16 + 2 * i]! | (otk[16 + 2 * i + 1]! << 8);
    }
  }

  update(data: Uint8Array): void {
    let off = 0;
    if (this.bufLen > 0) {
      const take = Math.min(16 - this.bufLen, data.length);
      this.buf.set(data.subarray(0, take), this.bufLen);
      this.bufLen += take;
      off += take;
      if (this.bufLen === 16) {
        this.processBlock(this.buf, 0, 1);
        this.bufLen = 0;
      }
    }
    while (off + 16 <= data.length) {
      this.processBlock(data, off, 1);
      off += 16;
    }
    if (off < data.length) {
      this.buf.set(data.subarray(off), 0);
      this.bufLen = data.length - off;
    }
  }

  pad16(sectionLen: number): void {
    const rem = sectionLen % 16;
    if (rem !== 0) {
      this.update(new Uint8Array(16 - rem));
    }
  }

  private processBlock(m: Uint8Array, pos: number, hibit: number): void {
    const t0 = m[pos + 0]! | (m[pos + 1]! << 8);
    const t1 = m[pos + 2]! | (m[pos + 3]! << 8);
    const t2 = m[pos + 4]! | (m[pos + 5]! << 8);
    const t3 = m[pos + 6]! | (m[pos + 7]! << 8);
    const t4 = m[pos + 8]! | (m[pos + 9]! << 8);
    const t5 = m[pos + 10]! | (m[pos + 11]! << 8);
    const t6 = m[pos + 12]! | (m[pos + 13]! << 8);
    const t7 = m[pos + 14]! | (m[pos + 15]! << 8);

    const h = this.h;
    const r = this.r;

    h[0]! += t0 & 0x1fff;
    h[1]! += ((t0 >>> 13) | (t1 << 3)) & 0x1fff;
    h[2]! += ((t1 >>> 10) | (t2 << 6)) & 0x1fff;
    h[3]! += ((t2 >>> 7) | (t3 << 9)) & 0x1fff;
    h[4]! += ((t3 >>> 4) | (t4 << 12)) & 0x1fff;
    h[5]! += (t4 >>> 1) & 0x1fff;
    h[6]! += ((t4 >>> 14) | (t5 << 2)) & 0x1fff;
    h[7]! += ((t5 >>> 11) | (t6 << 5)) & 0x1fff;
    h[8]! += ((t6 >>> 8) | (t7 << 8)) & 0x1fff;
    h[9]! += (t7 >>> 5) | (hibit << 11);

    const d = new Int32Array(10);
    for (let i = 0; i < 10; i += 1) {
      let acc = 0;
      for (let j = 0; j < 10; j += 1) {
        const rTerm = i >= j ? r[i - j]! : 5 * r[i + 10 - j]!;
        acc += Math.imul(h[j]!, rTerm);
      }
      d[i] = acc;
    }

    let c = 0;
    for (let i = 0; i < 9; i += 1) {
      d[i]! += c;
      c = d[i]! >>> 13;
      h[i] = d[i]! & 0x1fff;
    }
    d[9]! += c;
    c = d[9]! >>> 13;
    h[9] = d[9]! & 0x1fff;
    h[0]! += c * 5;
    c = h[0]! >>> 13;
    h[0]! &= 0x1fff;
    h[1]! += c;
  }

  finalize(): Uint8Array {
    if (this.bufLen > 0) {
      const last = new Uint8Array(16);
      last.set(this.buf.subarray(0, this.bufLen));
      last[this.bufLen] = 1;
      this.processBlock(last, 0, 0);
    }

    const h = this.h;
    let c = h[1]! >>> 13;
    h[1]! &= 0x1fff;
    for (let i = 2; i < 10; i += 1) {
      h[i]! += c;
      c = h[i]! >>> 13;
      h[i]! &= 0x1fff;
    }
    h[0]! += c * 5;
    c = h[0]! >>> 13;
    h[0]! &= 0x1fff;
    h[1]! += c;
    c = h[1]! >>> 13;
    h[1]! &= 0x1fff;
    h[2]! += c;

    const g = new Int32Array(10);
    g[0] = h[0]! + 5;
    c = g[0]! >>> 13;
    g[0]! &= 0x1fff;
    for (let i = 1; i < 10; i += 1) {
      g[i] = h[i]! + c;
      c = g[i]! >>> 13;
      g[i]! &= 0x1fff;
    }

    const mask = (c ^ 1) - 1;
    for (let i = 0; i < 10; i += 1) {
      g[i]! &= mask;
    }
    const invMask = ~mask;
    for (let i = 0; i < 10; i += 1) {
      h[i] = (h[i]! & invMask) | g[i]!;
    }

    h[0] = (h[0]! | (h[1]! << 13)) & 0xffff;
    h[1] = ((h[1]! >>> 3) | (h[2]! << 10)) & 0xffff;
    h[2] = ((h[2]! >>> 6) | (h[3]! << 7)) & 0xffff;
    h[3] = ((h[3]! >>> 9) | (h[4]! << 4)) & 0xffff;
    h[4] = ((h[4]! >>> 12) | (h[5]! << 1) | (h[6]! << 14)) & 0xffff;
    h[5] = ((h[6]! >>> 2) | (h[7]! << 11)) & 0xffff;
    h[6] = ((h[7]! >>> 5) | (h[8]! << 8)) & 0xffff;
    h[7] = ((h[8]! >>> 8) | (h[9]! << 5)) & 0xffff;

    let f = h[0]! + this.pad[0]!;
    h[0] = f & 0xffff;
    for (let i = 1; i < 8; i += 1) {
      f = h[i]! + this.pad[i]! + (f >>> 16);
      h[i] = f & 0xffff;
    }

    const tag = new Uint8Array(16);
    for (let i = 0; i < 8; i += 1) {
      tag[2 * i] = h[i]! & 0xff;
      tag[2 * i + 1] = (h[i]! >>> 8) & 0xff;
    }
    return tag;
  }
}

function writeU64Le(len: number): Uint8Array {
  const out = new Uint8Array(8);
  const dv = new DataView(out.buffer);
  dv.setUint32(0, len >>> 0, true);
  dv.setUint32(4, Math.floor(len / 0x100000000) >>> 0, true);
  return out;
}

function computeAeadTag(
  key: Uint8Array,
  nonce: Uint8Array,
  aad: Uint8Array,
  ciphertext: Uint8Array,
): Uint8Array {
  const block0 = chacha20Block(key, 0, nonce);
  const mac = new Poly1305(block0.subarray(0, 32));
  mac.update(aad);
  mac.pad16(aad.length);
  mac.update(ciphertext);
  mac.pad16(ciphertext.length);
  mac.update(writeU64Le(aad.length));
  mac.update(writeU64Le(ciphertext.length));
  return mac.finalize();
}

export function chacha20Poly1305Seal(
  key: Uint8Array,
  nonce: Uint8Array,
  aad: Uint8Array,
  plaintext: Uint8Array,
): Uint8Array {
  const ct = chacha20Xor(key, 1, nonce, plaintext);
  const tag = computeAeadTag(key, nonce, aad, ct);
  const out = new Uint8Array(ct.length + 16);
  out.set(ct, 0);
  out.set(tag, ct.length);
  return out;
}

export function chacha20Poly1305Open(
  key: Uint8Array,
  nonce: Uint8Array,
  aad: Uint8Array,
  ciphertextAndTag: Uint8Array,
): Uint8Array {
  if (ciphertextAndTag.length < 16) {
    throw new Error("authentication_failed");
  }
  const split = ciphertextAndTag.length - 16;
  const ct = ciphertextAndTag.subarray(0, split);
  const tag = ciphertextAndTag.subarray(split);
  const expected = computeAeadTag(key, nonce, aad, ct);
  if (!ctEq(tag, expected)) {
    throw new Error("authentication_failed");
  }
  return chacha20Xor(key, 1, nonce, ct);
}

// ============================================================================
// Protocol Key Schedule, Sealed Tokens, WS Framing & LANCRY1 File Stream
// ============================================================================

export function hostPubkeyFingerprint(hostPub: Uint8Array): string {
  const prefix = utf8Encode("lan-control-fp-v1|");
  const msg = new Uint8Array(prefix.length + hostPub.length);
  msg.set(prefix, 0);
  msg.set(hostPub, prefix.length);
  const digest = sha256(msg);
  const hex = hexEncode(digest.subarray(0, 4)).toUpperCase();
  return `${hex.slice(0, 4)}·${hex.slice(4, 8)}`;
}

export function derivePairingMasterKey(
  ecdhShared: Uint8Array,
  ticketCode: string,
  deviceId: string,
  clientPub: Uint8Array,
  hostPub: Uint8Array,
): Uint8Array {
  const salt = sha256(utf8Encode(`lan-control-pair-salt-v1|${ticketCode}`));
  const head = utf8Encode(`lan-control-master-v1|${deviceId}|`);
  const info = new Uint8Array(head.length + 32 + 1 + 32);
  info.set(head, 0);
  info.set(clientPub, head.length);
  info[head.length + 32] = 0x7c; // '|'
  info.set(hostPub, head.length + 33);
  return hkdfSha256(salt, ecdhShared, info, 32);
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

function readU64Be(buf: Uint8Array, offset: number): number {
  const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  const hi = dv.getUint32(offset, false);
  const lo = dv.getUint32(offset + 4, false);
  return hi * 0x100000000 + lo;
}

export class WsCipherSession {
  private readonly txKey: Uint8Array;
  private readonly rxKey: Uint8Array;
  private txSeq = 0;
  private rxSeq = 0;

  private constructor(txKey: Uint8Array, rxKey: Uint8Array) {
    this.txKey = txKey;
    this.rxKey = rxKey;
  }

  static newClient(masterKey: Uint8Array, connSalt: Uint8Array): WsCipherSession {
    return new WsCipherSession(
      deriveSubkey(masterKey, connSalt, "ws-conn-c2s-v1"),
      deriveSubkey(masterKey, connSalt, "ws-conn-s2c-v1"),
    );
  }

  static newHost(masterKey: Uint8Array, connSalt: Uint8Array): WsCipherSession {
    return new WsCipherSession(
      deriveSubkey(masterKey, connSalt, "ws-conn-s2c-v1"),
      deriveSubkey(masterKey, connSalt, "ws-conn-c2s-v1"),
    );
  }

  sealFrame(kind: number, payload: Uint8Array): Uint8Array {
    const seq = this.txSeq;
    this.txSeq += 1;

    const nonce = new Uint8Array(12);
    writeU64Be(nonce, 4, seq);

    const aad = new Uint8Array(9);
    aad[0] = kind;
    writeU64Be(aad, 1, seq);

    const ct = chacha20Poly1305Seal(this.txKey, nonce, aad, payload);
    const wire = new Uint8Array(9 + ct.length);
    wire.set(aad, 0);
    wire.set(ct, 9);
    return wire;
  }

  openFrame(wire: Uint8Array): { kind: number; payload: Uint8Array } {
    if (wire.length < 9 + 16) {
      throw new Error("ws_frame_too_short");
    }
    const kind = wire[0]!;
    if (kind !== WS_KIND_TEXT && kind !== WS_KIND_BINARY) {
      throw new Error("ws_invalid_kind");
    }
    const seq = readU64Be(wire, 1);
    if (seq !== this.rxSeq) {
      throw new Error("ws_replay_or_out_of_order");
    }
    const nonce = new Uint8Array(12);
    nonce.set(wire.subarray(1, 9), 4);
    const aad = wire.subarray(0, 9);
    const payload = chacha20Poly1305Open(this.rxKey, nonce, aad, wire.subarray(9));
    this.rxSeq += 1;
    return { kind, payload };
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
): Promise<Uint8Array[]> {
  const streamSalt = randomBytes(16);
  const streamKey = deriveLancry1Key(httpKey, streamSalt, deviceId);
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
    parts.push(encryptLancry1Chunk(streamKey, chunkIdx, isFinal, new Uint8Array(ab)));
    offset = end;
    chunkIdx += 1;
  }
  return parts;
}

export class Lancry1StreamDecryptor {
  private readonly httpKey: Uint8Array;
  private readonly deviceId: string;
  private streamKey: Uint8Array | null = null;
  private chunkIdx = 0;
  private sawFinal = false;
  private buf: Uint8Array = new Uint8Array(0);

  constructor(httpKey: Uint8Array, deviceId: string) {
    this.httpKey = httpKey;
    this.deviceId = deviceId;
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

    if (!this.streamKey) {
      if (this.buf.length < LANCRY1_HEADER_LEN) {
        return out;
      }
      if (!ctEq(this.buf.subarray(0, 8), LANCRY1_MAGIC)) {
        throw new Error("malformed_encrypted_stream");
      }
      const salt = this.buf.subarray(8, 24);
      this.streamKey = deriveLancry1Key(this.httpKey, salt, this.deviceId);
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
      const plain = chacha20Poly1305Open(this.streamKey, nonce, aad, ct);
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
