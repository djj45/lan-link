import {
  base64urlDecode,
  base64urlEncode,
  derivePairingMasterKey,
  deriveSubkey,
  encryptBlobToLancry1Parts,
  hostPubkeyFingerprint,
  Lancry1StreamDecryptor,
  openB64Token,
  type NoiseKeys,
  randomBytes,
  sealB64Token,
  utf8Decode,
  utf8Encode,
  WsCipherSession,
  x25519Base,
  x25519Ecdh,
} from "./crypto.ts";

export interface StoredSession {
  deviceId: string;
  deviceLabel: string;
  masterKeyB64: string;
  hostFingerprint: string;
}

// Only the four fields above may survive reloads. The Wasm object owns the
// negotiated keys for this tab and is released on every connection teardown.
type SessionKeys = Pick<NoiseKeys, "id" | "sealHttp" | "httpExchange" | "sealWs" | "clientCipher" | "free">;
export class ActiveSession {
  access: "control" | "transfer" = "control";
  hostPlatform = "macos"; // Previous Host versions only offered macOS desktop control.
  readonly pairing: StoredSession;
  readonly epoch: string;
  readonly id: string;
  #keys: SessionKeys | null;
  #lifetime = new AbortController();
  #socketClaimed = false;

  constructor(pairing: StoredSession, epoch: string, keys: SessionKeys) {
    this.pairing = pairing;
    this.epoch = epoch;
    this.id = keys.id();
    this.#keys = keys;
  }

  get deviceId(): string { return this.pairing.deviceId; }
  get deviceLabel(): string { return this.pairing.deviceLabel; }
  get hostFingerprint(): string { return this.pairing.hostFingerprint; }
  get signal(): AbortSignal { return this.#lifetime.signal; }

  beginExchange(method: string, path: string) {
    if (!this.#keys) throw new Error("session_closed");
    const claim = JSON.stringify({ epoch: this.epoch, tsMs: Date.now(), method: method.toUpperCase(), path });
    const auth = this.#keys.sealHttp(`http-auth-v3|${this.deviceId}|${this.id}`, claim);
    const headers: Record<string, string> = {
      "X-Lan-Device": this.deviceId,
      "X-Lan-Session": this.id,
      "X-Lan-Auth": auth,
    };
    return { headers, key: this.#keys.httpExchange(auth) };
  }

  bindSocket() {
    if (!this.#keys) throw new Error("session_closed");
    if (this.#socketClaimed) throw new Error("session_already_bound");
    this.#socketClaimed = true;
    const salt = randomBytes(16);
    const claim = JSON.stringify({ epoch: this.epoch, tsMs: Date.now(), connSalt: base64urlEncode(salt) });
    const auth = this.#keys.sealWs(`ws-auth-v3|${this.deviceId}|${this.id}`, claim);
    const cipher = new WsCipherSession(this.#keys.clientCipher(salt));
    this.signal.addEventListener("abort", () => cipher.destroy(), { once: true });
    return { auth, cipher };
  }

  close(): void {
    if (!this.#keys) return;
    this.#keys.free();
    this.#keys = null;
    this.#lifetime.abort();
  }

  toJSON(): never { throw new Error("ephemeral_session"); }
}

export type Exchange = ReturnType<ActiveSession["beginExchange"]>;

// A worker keeps its negotiated keys inside its own Wasm instance. File and
// JSON callers only need the short-lived key for one authenticated request.
export type RemoteSession = Pick<ActiveSession,
  "access" | "hostPlatform" | "pairing" | "deviceId" | "deviceLabel" | "hostFingerprint" | "signal" | "close"
> & { beginExchange(method: string, path: string): Exchange | Promise<Exchange> };

export interface QrPairingFragment {
  ticket: string;
  hostPubKeyB64: string;
}

export function extractTicketFromHash(hash: string): string | null {
  const trimmed = hash.startsWith("#") ? hash.slice(1) : hash;
  if (!trimmed) {
    return null;
  }
  const params = new URLSearchParams(trimmed);
  const ticket = params.get("ticket");
  return ticket && ticket.trim().length > 0 ? ticket.trim() : null;
}

export function extractPairingFromHash(hash: string): QrPairingFragment | null {
  const trimmed = hash.startsWith("#") ? hash.slice(1) : hash;
  if (!trimmed) {
    return null;
  }
  const params = new URLSearchParams(trimmed);
  const ticket = params.get("ticket")?.trim() ?? "";
  const pk = params.get("pk")?.trim() ?? "";
  if (!ticket || !pk || params.getAll("ticket").length !== 1 || params.getAll("pk").length !== 1) {
    return null;
  }
  return { ticket, hostPubKeyB64: pk };
}

// A pasted URL supplies only a fragment. Never navigate to it or send a
// credential to a different origin, even if it is another trusted computer.
export function pairingForCurrentHost(input: string, origin: string): QrPairingFragment | null {
  const value = input.trim();
  if (value.length > 1024 || !/^https?:\/\/[^/?#@\\\s]+\/(?:\?(?:join|test)=1)?#/i.test(value)) return null;
  try {
    const url = new URL(value);
    if (url.origin !== origin || url.username || url.password || url.pathname !== "/") return null;
    const pair = extractPairingFromHash(url.hash);
    if (!pair || !/^tkt_[A-Za-z0-9_-]{22}$/.test(pair.ticket)
        || !/^[A-Za-z0-9_-]{43}$/.test(pair.hostPubKeyB64)) return null;
    if (url.hash !== `#ticket=${pair.ticket}&pk=${pair.hostPubKeyB64}`) return null;
    return pair;
  } catch {
    return null;
  }
}

export function computeReconnectDelayMs(attempt: number): number {
  const clamped = Math.max(0, Math.min(attempt, 5));
  return Math.min(8000, 400 * Math.pow(2, clamped));
}

export function detectMobileDeviceLabel(userAgent: string): string {
  if (/iPhone/i.test(userAgent)) return "iPhone Safari";
  if (/iPad/i.test(userAgent)) return "iPad Safari";
  if (/Android/i.test(userAgent)) return "Android Browser";
  if (/Windows NT/i.test(userAgent)) return "Windows 电脑";
  if (/Macintosh/i.test(userAgent)) return /Mobile/i.test(userAgent) ? "iPad Safari" : "Mac";
  if (/CrOS/i.test(userAgent)) return "Chromebook";
  if (/Linux/i.test(userAgent)) return "Linux 电脑";
  return "Mobile Browser";
}

export function createDeviceId(): string {
  return `rem_${base64urlEncode(randomBytes(16))}`;
}

export function matchesHostFingerprint(saved: string, current: string): boolean {
  return /^[A-F0-9]{4}(?:·[A-F0-9]{4}){3}$/.test(current) &&
    (saved === current || saved === current.slice(0, 9));
}

export function sessionMasterKey(session: StoredSession): Uint8Array {
  if (typeof session.masterKeyB64 !== "string" || session.masterKeyB64.length !== 43) {
    throw new Error("invalid_master_key_length");
  }
  const raw = base64urlDecode(session.masterKeyB64);
  if (raw.length !== 32) {
    throw new Error("invalid_master_key_length");
  }
  return raw;
}

export async function performEncryptedPairing(
  frag: QrPairingFragment,
  deviceId: string,
  deviceLabel: string,
  previous?: StoredSession,
): Promise<{ ok: true; session: StoredSession } | { ok: false; error: string }> {
  if (!/^[A-Za-z0-9_-]{1,64}$/.test(frag.ticket) || frag.hostPubKeyB64.length !== 43) {
    return { ok: false, error: "invalid_qr" };
  }
  let hostPub: Uint8Array;
  try {
    hostPub = base64urlDecode(frag.hostPubKeyB64);
    if (hostPub.length !== 32) {
      return { ok: false, error: "invalid_host_public_key" };
    }
  } catch {
    return { ok: false, error: "invalid_host_public_key" };
  }

  const clientSecret = randomBytes(32);
  const clientPub = x25519Base(clientSecret);
  let ecdh: Uint8Array;
  try {
    ecdh = x25519Ecdh(clientSecret, hostPub);
  } catch {
    return { ok: false, error: "low_order_public_key" };
  } finally {
    clientSecret.fill(0);
  }

  const masterKey = derivePairingMasterKey(ecdh, frag.ticket, deviceId, clientPub, hostPub);
  ecdh.fill(0);
  const pairC2s = deriveSubkey(masterKey, new Uint8Array(0), "lan-pair-c2s-v1");
  const pairS2c = deriveSubkey(masterKey, new Uint8Array(0), "lan-pair-s2c-v1");
  try {
    const expectedFp = hostPubkeyFingerprint(hostPub);

    let previousProof: string | undefined;
    if (previous?.deviceId === deviceId && matchesHostFingerprint(previous.hostFingerprint, expectedFp)) {
      const prior = sessionMasterKey(previous);
      const proofKey = deriveSubkey(prior, masterKey, "lan-pair-renew-v1");
      prior.fill(0);
      try {
        previousProof = sealB64Token(proofKey, deviceId, new Uint8Array());
      } finally {
        proofKey.fill(0);
      }
    }
    const innerReq = JSON.stringify({
      ticket: frag.ticket,
      deviceLabel,
      previousProof,
    });
    const sealedReq = sealB64Token(pairC2s, `pair-req-v1|${deviceId}`, utf8Encode(innerReq));

    const resp = await fetch("/api/pair", {
      method: "POST",
      cache: "no-store",
      redirect: "error",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        deviceId,
        clientPubKey: base64urlEncode(clientPub),
        sealed: sealedReq,
      }),
    });

    if (resp.status === 429) return { ok: false, error: "pairing_busy" };
    if (resp.status === 413) return { ok: false, error: "invalid_qr" };
    const body = (await resp.json()) as {
      ok?: boolean;
      sealed?: string;
      error?: string;
    };
    if (resp.status === 409 && body?.error === "device_id_unavailable") {
      return { ok: false, error: "device_id_unavailable" };
    }
    if (!resp.ok || !body?.ok || typeof body.sealed !== "string") {
      return { ok: false, error: body?.error === "state_save_failed" ? body.error : "unauthorized" };
    }

    try {
      const plainBytes = openB64Token(pairS2c, `pair-resp-v1|${deviceId}`, body.sealed);
      const verified = JSON.parse(utf8Decode(plainBytes)) as {
        deviceId?: string;
        deviceLabel?: string;
        hostFingerprint?: string;
        epoch?: string;
      };
      if (verified.deviceId !== deviceId || verified.hostFingerprint !== expectedFp ||
          typeof verified.epoch !== "string" || !/^[A-Za-z0-9_-]{22}$/.test(verified.epoch) ||
          typeof verified.deviceLabel !== "string" || !verified.deviceLabel.trim()) {
        return { ok: false, error: "mitm_verification_failed" };
      }
      return {
        ok: true,
        session: {
          deviceId,
          deviceLabel: verified.deviceLabel,
          masterKeyB64: base64urlEncode(masterKey),
          hostFingerprint: expectedFp,
        },
      };
    } catch {
      return { ok: false, error: "mitm_verification_failed" };
    }
  } finally {
    pairC2s.fill(0);
    pairS2c.fill(0);
    masterKey.fill(0);
  }
}

export function buildEncryptedAuthHeaders(
  session: ActiveSession,
  method: string,
  path: string,
): Record<string, string> {
  const { headers, key } = session.beginExchange(method, path);
  key.fill(0);
  return headers;
}

export async function encryptedJsonFetch<T>(
  session: RemoteSession,
  method: "GET" | "POST",
  path: string,
  bodyObj?: unknown,
): Promise<{ status: number; ok: boolean; data?: T }> {
  const exchange = session.beginExchange(method, path);
  const { headers, key } = exchange instanceof Promise ? await exchange : exchange;
  try {
    if (session.signal.aborted) throw session.signal.reason;
    let body: string | undefined;
    if (bodyObj !== undefined) {
      headers["Content-Type"] = "application/json";
      const sealed = sealB64Token(
        key, `http-req-v2|${session.deviceId}|${path}`, utf8Encode(JSON.stringify(bodyObj)),
      );
      body = JSON.stringify({ sealed });
    }
    const resp = await fetch(path, { method, headers, body, signal: session.signal, cache: "no-store" });
    if (!resp.ok) return { status: resp.status, ok: false };
    const envelope = (await resp.json()) as { sealed?: string };
    if (typeof envelope?.sealed !== "string" || !envelope.sealed) {
      return { status: resp.status, ok: false };
    }
    const plain = openB64Token(key, `http-resp-v2|${session.deviceId}|${path}`, envelope.sealed);
    return { status: resp.status, ok: true, data: JSON.parse(utf8Decode(plain)) as T };
  } finally {
    key.fill(0);
  }
}

export function buildEncryptedWsConnect(
  session: ActiveSession,
  wsProto: string,
  host: string,
): { url: string; cipher: WsCipherSession } {
  const { auth, cipher } = session.bindSocket();
  const params = new URLSearchParams({ device: session.deviceId, sid: session.id, auth });
  return { url: `${wsProto}//${host}/ws?${params}`, cipher };
}

export async function uploadEncryptedFileWithProgress(
  session: RemoteSession,
  file: File,
  targetName: string,
  targetRecipient: string,
  onProgress: (loaded: number, total: number) => void,
): Promise<{ ok: boolean; savedName?: string }> {
  if (!targetRecipient.trim()) return { ok: false };
  const path = "/api/files/upload";
  const { headers: authHeaders, key } = await session.beginExchange("POST", path);
  let cancel: (() => void) | undefined;
  try {
    if (session.signal.aborted) return { ok: false };
    const sealedMeta = sealB64Token(
      key,
      `file-upload-meta-v2|${session.deviceId}`,
      utf8Encode(JSON.stringify({ name: targetName, target: targetRecipient })),
    );
    const uploadKey = deriveSubkey(key, utf8Encode(sealedMeta), "lan-file-upload-v2");
    const encryptedParts = await encryptBlobToLancry1Parts(file, uploadKey, session.deviceId, undefined, session.signal)
      .finally(() => uploadKey.fill(0));
    if (session.signal.aborted) return { ok: false };
    const encryptedBlob = new Blob(encryptedParts as BlobPart[], {
      type: "application/octet-stream",
    });
    const url = `${path}?meta=${encodeURIComponent(sealedMeta)}`;

    return await new Promise<{ ok: boolean; savedName?: string }>((resolve) => {
      const xhr = new XMLHttpRequest();
      xhr.open("POST", url, true);
      for (const [k, v] of Object.entries(authHeaders)) {
        xhr.setRequestHeader(k, v);
      }

      xhr.upload.addEventListener("progress", (ev) => {
        if (ev.lengthComputable) {
          onProgress(ev.loaded, ev.total);
        }
      });

      xhr.addEventListener("load", () => {
        if (xhr.status >= 200 && xhr.status < 300) {
          try {
            const envelope = JSON.parse(xhr.responseText) as { sealed?: string };
            if (envelope.sealed) {
              const plain = openB64Token(
                key,
                `http-resp-v2|${session.deviceId}|${path}`,
                envelope.sealed,
              );
              const parsed = JSON.parse(utf8Decode(plain)) as {
                ok?: boolean;
                file?: { name?: string };
              };
              resolve({ ok: Boolean(parsed.ok), savedName: parsed.file?.name });
              return;
            }
          } catch {
            // Fallthrough
          }
        }
        resolve({ ok: false });
      });

      xhr.addEventListener("error", () => resolve({ ok: false }));
      xhr.addEventListener("abort", () => resolve({ ok: false }));
      cancel = () => xhr.abort();
      session.signal.addEventListener("abort", cancel, { once: true });
      xhr.send(encryptedBlob);
    });
  } catch (error) {
    if (session.signal.aborted) return { ok: false };
    throw error;
  } finally {
    if (cancel) session.signal.removeEventListener("abort", cancel);
    key.fill(0);
  }
}

export async function downloadEncryptedFileBlob(
  session: RemoteSession,
  fileName: string,
  mimeType = "application/octet-stream",
  maxBytes = Infinity,
): Promise<Blob | null> {
  const path = "/api/files/download";
  const { headers, key } = await session.beginExchange("POST", path);
  let decryptor: Lancry1StreamDecryptor | undefined;
  try {
    if (session.signal.aborted) return null;
    headers["Content-Type"] = "application/json";
    const sealedBody = sealB64Token(
      key,
      `http-req-v2|${session.deviceId}|${path}`,
      utf8Encode(JSON.stringify({ name: fileName })),
    );

    const resp = await fetch(path, {
      method: "POST",
      signal: session.signal,
      cache: "no-store",
      headers,
      body: JSON.stringify({ sealed: sealedBody }),
    });
    if (!resp.ok) {
      return null;
    }

    const downloadKey = deriveSubkey(key, utf8Encode(fileName), "lan-file-download-v2");
    decryptor = new Lancry1StreamDecryptor(downloadKey, session.deviceId);
    downloadKey.fill(0);
    const plainChunks: Uint8Array[] = [];
    let received = 0;

    if (resp.body && typeof resp.body.getReader === "function") {
      const reader = resp.body.getReader();
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value && value.length > 0) {
          const chunks = decryptor.pushBytes(value);
          for (const chunk of chunks) received += chunk.byteLength;
          if (received > maxBytes) {
            await reader.cancel();
            return null;
          }
          plainChunks.push(...chunks);
        }
      }
    } else {
      const ab = await resp.arrayBuffer();
      plainChunks.push(...decryptor.pushBytes(new Uint8Array(ab)));
      if (plainChunks.reduce((n, chunk) => n + chunk.byteLength, 0) > maxBytes) return null;
    }

    decryptor.finish();
    return new Blob(plainChunks as BlobPart[], { type: mimeType });
  } finally {
    decryptor?.destroy();
    key.fill(0);
  }
}
