import {
  base64urlDecode,
  base64urlEncode,
  derivePairingMasterKey,
  deriveSubkey,
  encryptBlobToLancry1Parts,
  hostPubkeyFingerprint,
  Lancry1StreamDecryptor,
  openB64Token,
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
  if (!ticket || !pk) {
    return null;
  }
  return { ticket, hostPubKeyB64: pk };
}

export function computeReconnectDelayMs(attempt: number): number {
  const clamped = Math.max(0, Math.min(attempt, 5));
  return Math.min(8000, 400 * Math.pow(2, clamped));
}

export function detectMobileDeviceLabel(userAgent: string): string {
  if (/iPhone/i.test(userAgent)) return "iPhone Safari";
  if (/iPad/i.test(userAgent)) return "iPad Safari";
  if (/Android/i.test(userAgent)) return "Android Browser";
  return "Mobile Browser";
}

export function sessionMasterKey(session: StoredSession): Uint8Array {
  const raw = base64urlDecode(session.masterKeyB64);
  if (raw.length !== 32) {
    throw new Error("invalid_master_key_length");
  }
  return raw;
}

export function sessionHttpKey(session: StoredSession): Uint8Array {
  return deriveSubkey(sessionMasterKey(session), new Uint8Array(0), "lan-http-v1");
}

export async function performEncryptedPairing(
  frag: QrPairingFragment,
  deviceId: string,
  deviceLabel: string,
): Promise<{ ok: true; session: StoredSession } | { ok: false; error: string }> {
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
  }

  const masterKey = derivePairingMasterKey(ecdh, frag.ticket, deviceId, clientPub, hostPub);
  const pairC2s = deriveSubkey(masterKey, new Uint8Array(0), "lan-pair-c2s-v1");
  const pairS2c = deriveSubkey(masterKey, new Uint8Array(0), "lan-pair-s2c-v1");
  const expectedFp = hostPubkeyFingerprint(hostPub);

  const innerReq = JSON.stringify({
    ticket: frag.ticket,
    deviceLabel,
  });
  const sealedReq = sealB64Token(pairC2s, `pair-req-v1|${deviceId}`, utf8Encode(innerReq));

  const resp = await fetch("/api/pair", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      deviceId,
      clientPubKey: base64urlEncode(clientPub),
      sealed: sealedReq,
    }),
  });

  const body = (await resp.json()) as {
    ok?: boolean;
    sealed?: string;
    error?: string;
  };
  if (!resp.ok || !body.ok || !body.sealed) {
    return { ok: false, error: body.error ?? "unauthorized" };
  }

  try {
    const plainBytes = openB64Token(pairS2c, `pair-resp-v1|${deviceId}`, body.sealed);
    const verified = JSON.parse(utf8Decode(plainBytes)) as {
      deviceId?: string;
      deviceLabel?: string;
      hostFingerprint?: string;
    };
    if (verified.deviceId !== deviceId || verified.hostFingerprint !== expectedFp) {
      return { ok: false, error: "mitm_verification_failed" };
    }
    return {
      ok: true,
      session: {
        deviceId,
        deviceLabel: verified.deviceLabel ?? deviceLabel,
        masterKeyB64: base64urlEncode(masterKey),
        hostFingerprint: expectedFp,
      },
    };
  } catch {
    return { ok: false, error: "mitm_verification_failed" };
  }
}

export function buildEncryptedAuthHeaders(
  session: StoredSession,
  method: string,
  path: string,
): Record<string, string> {
  const httpKey = sessionHttpKey(session);
  const claim = JSON.stringify({
    tsMs: Date.now(),
    method: method.toUpperCase(),
    path,
  });
  const authToken = sealB64Token(httpKey, `http-auth-v1|${session.deviceId}`, utf8Encode(claim));
  return {
    "X-Lan-Device": session.deviceId,
    "X-Lan-Auth": authToken,
  };
}

export async function encryptedJsonFetch<T>(
  session: StoredSession,
  method: "GET" | "POST",
  path: string,
  bodyObj?: unknown,
): Promise<{ status: number; ok: boolean; data?: T }> {
  const httpKey = sessionHttpKey(session);
  const headers: Record<string, string> = buildEncryptedAuthHeaders(session, method, path);
  let bodyStr: string | undefined;

  if (bodyObj !== undefined) {
    headers["Content-Type"] = "application/json";
    const sealedReq = sealB64Token(
      httpKey,
      `http-req-v1|${session.deviceId}|${path}`,
      utf8Encode(JSON.stringify(bodyObj)),
    );
    bodyStr = JSON.stringify({ sealed: sealedReq });
  }

  const resp = await fetch(path, {
    method,
    headers,
    body: bodyStr,
  });

  if (!resp.ok) {
    return { status: resp.status, ok: false };
  }

  const envelope = (await resp.json()) as { sealed?: string };
  if (!envelope.sealed) {
    return { status: resp.status, ok: false };
  }

  const plainBytes = openB64Token(
    httpKey,
    `http-resp-v1|${session.deviceId}|${path}`,
    envelope.sealed,
  );
  const parsed = JSON.parse(utf8Decode(plainBytes)) as T;
  return { status: resp.status, ok: true, data: parsed };
}

export function buildEncryptedWsConnect(
  session: StoredSession,
  wsProto: string,
  host: string,
): { url: string; cipher: WsCipherSession } {
  const masterKey = sessionMasterKey(session);
  const httpKey = deriveSubkey(masterKey, new Uint8Array(0), "lan-http-v1");
  const connSalt = randomBytes(16);
  const claim = JSON.stringify({
    tsMs: Date.now(),
    connSalt: base64urlEncode(connSalt),
  });
  const auth = sealB64Token(httpKey, `ws-auth-v1|${session.deviceId}`, utf8Encode(claim));
  const url = `${wsProto}//${host}/ws?device=${encodeURIComponent(session.deviceId)}&auth=${encodeURIComponent(auth)}`;
  return {
    url,
    cipher: WsCipherSession.newClient(masterKey, connSalt),
  };
}

export async function uploadEncryptedFileWithProgress(
  session: StoredSession,
  file: File,
  targetName: string,
  targetRecipient: string,
  onProgress: (loaded: number, total: number) => void,
): Promise<{ ok: boolean; savedName?: string }> {
  const httpKey = sessionHttpKey(session);
  const encryptedParts = await encryptBlobToLancry1Parts(file, httpKey, session.deviceId);
  const encryptedBlob = new Blob(encryptedParts as BlobPart[], {
    type: "application/octet-stream",
  });

  const cleanTarget =
    targetRecipient && targetRecipient.trim().length > 0 ? targetRecipient.trim() : "all";
  const sealedMeta = sealB64Token(
    httpKey,
    `file-upload-meta-v1|${session.deviceId}`,
    utf8Encode(JSON.stringify({ name: targetName, target: cleanTarget })),
  );

  const path = "/api/files/upload";
  const authHeaders = buildEncryptedAuthHeaders(session, "POST", path);
  const url = `${path}?meta=${encodeURIComponent(sealedMeta)}`;

  return new Promise((resolve) => {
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
              httpKey,
              `http-resp-v1|${session.deviceId}|${path}`,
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
    xhr.send(encryptedBlob);
  });
}

export async function downloadEncryptedFileBlob(
  session: StoredSession,
  fileName: string,
  mimeType = "application/octet-stream",
): Promise<Blob | null> {
  const path = "/api/files/download";
  const httpKey = sessionHttpKey(session);
  const headers: Record<string, string> = {
    ...buildEncryptedAuthHeaders(session, "POST", path),
    "Content-Type": "application/json",
  };
  const sealedBody = sealB64Token(
    httpKey,
    `http-req-v1|${session.deviceId}|${path}`,
    utf8Encode(JSON.stringify({ name: fileName })),
  );

  const resp = await fetch(path, {
    method: "POST",
    headers,
    body: JSON.stringify({ sealed: sealedBody }),
  });
  if (!resp.ok) {
    return null;
  }

  const decryptor = new Lancry1StreamDecryptor(httpKey, session.deviceId);
  const plainChunks: Uint8Array[] = [];

  if (resp.body && typeof resp.body.getReader === "function") {
    const reader = resp.body.getReader();
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      if (value && value.length > 0) {
        plainChunks.push(...decryptor.pushBytes(value));
      }
    }
  } else {
    const ab = await resp.arrayBuffer();
    plainChunks.push(...decryptor.pushBytes(new Uint8Array(ab)));
  }

  decryptor.finish();
  return new Blob(plainChunks as BlobPart[], { type: mimeType });
}
