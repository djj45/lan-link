import { base64urlDecode, base64urlEncode, hostPubkeyFingerprint, NoiseHandshake } from "./crypto.ts";
import {
  ActiveSession,
  createDeviceId,
  encryptedJsonFetch,
  matchesHostFingerprint,
  performEncryptedPairing,
  sessionMasterKey,
  type QrPairingFragment,
  type StoredSession,
} from "./session_client.ts";

const LEGACY_KEY = "lan_control_session_v1";
const STORAGE_KEY = "lan_control_session_v2";
type SessionStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;
type LoadResult = { session: StoredSession | null; reason?: "invalid" | "legacy" };

function validSession(value: unknown): value is StoredSession {
  if (!value || typeof value !== "object") return false;
  const s = value as Partial<StoredSession>;
  if (typeof s.deviceId !== "string" || !/^[a-zA-Z0-9_-]{1,64}$/.test(s.deviceId) ||
      s.deviceId === "host" || s.deviceId === "all" ||
      typeof s.deviceLabel !== "string" || !s.deviceLabel.trim() || s.deviceLabel.length > 72 ||
      typeof s.hostFingerprint !== "string" ||
      !/^[A-F0-9]{4}·[A-F0-9]{4}(?:·[A-F0-9]{4}·[A-F0-9]{4})?$/.test(s.hostFingerprint)) {
    return false;
  }
  try {
    sessionMasterKey(s as StoredSession).fill(0);
    return true;
  } catch {
    return false;
  }
}

function pairingRecord({ deviceId, deviceLabel, masterKeyB64, hostFingerprint }: StoredSession): StoredSession {
  return { deviceId, deviceLabel, masterKeyB64, hostFingerprint };
}

export function loadStoredSession(storage?: SessionStorage): LoadResult {
  try {
    const db = storage ?? globalThis.localStorage;
    const legacy = db.getItem(LEGACY_KEY) !== null;
    if (legacy) db.removeItem(LEGACY_KEY);
    const raw = db.getItem(STORAGE_KEY);
    if (raw === null) return legacy ? { session: null, reason: "legacy" } : { session: null };
    try {
      const parsed: unknown = JSON.parse(raw);
      if (validSession(parsed)) return { session: pairingRecord(parsed) };
    } catch {
      // A malformed entry must never reach the WebSocket handshake.
    }
    if (db.getItem(STORAGE_KEY) === raw) db.removeItem(STORAGE_KEY);
    return { session: null, reason: "invalid" };
  } catch {
    // Browsers may disable storage. A scan still works in memory.
    return { session: null };
  }
}

export function saveStoredSession(session: StoredSession, storage?: SessionStorage): void {
  try {
    (storage ?? globalThis.localStorage).setItem(STORAGE_KEY, JSON.stringify(pairingRecord(session)));
  } catch {
    // Pairing does not require persistent storage.
  }
}

// A stale tab receiving a late reply or a revocation cannot replace a fresh pairing.
function isCurrent(session: StoredSession, storage?: SessionStorage): boolean {
  const saved = loadStoredSession(storage).session;
  return saved?.deviceId === session.deviceId && saved.masterKeyB64 === session.masterKeyB64;
}

export function updateStoredSession(session: StoredSession, storage?: SessionStorage): void {
  if (isCurrent(session, storage)) saveStoredSession(session, storage);
}

export function clearStoredSession(session: StoredSession, storage?: SessionStorage): void {
  if (!isCurrent(session, storage)) return;
  try {
    (storage ?? globalThis.localStorage).removeItem(STORAGE_KEY);
  } catch {
    // Storage can be unavailable in private browsing.
  }
}

// Only recover a credential newly saved by a concurrent scan for this Host.
// It must still pass the normal session handshake before enabling any input.
export function concurrentQrPairing(
  frag: QrPairingFragment,
  before: StoredSession | null,
  storage?: SessionStorage,
): StoredSession | null {
  const current = loadStoredSession(storage).session;
  if (!current || current.masterKeyB64 === before?.masterKeyB64 || frag.hostPubKeyB64.length !== 43) {
    return null;
  }
  try {
    const fingerprint = hostPubkeyFingerprint(base64urlDecode(frag.hostPubKeyB64));
    return current.hostFingerprint === fingerprint ? current : null;
  } catch {
    return null;
  }
}

export async function pairFromQr(
  frag: QrPairingFragment,
  saved: StoredSession | null,
  labelFor: (id: string) => string,
) {
  let previous: StoredSession | undefined;
  if (saved && validSession(saved) && frag.hostPubKeyB64.length === 43) {
    let fp: string;
    try {
      fp = hostPubkeyFingerprint(base64urlDecode(frag.hostPubKeyB64));
    } catch {
      return { ok: false as const, error: "invalid_qr" };
    }
    if (matchesHostFingerprint(saved.hostFingerprint, fp)) previous = saved;
  }
  const id = previous?.deviceId ?? createDeviceId();
  const result = await performEncryptedPairing(frag, id, previous?.deviceLabel ?? labelFor(id), previous);
  if (result.ok || result.error !== "device_id_unavailable") return result;
  // Only an explicit conflict leaves the same QR available for a retry.
  // A retired identity cannot inherit its former file grants.
  const freshId = createDeviceId();
  return performEncryptedPairing(frag, freshId, labelFor(freshId));
}

type Verification =
  | { status: "valid"; session: ActiveSession }
  | { status: "retry" | "revoked" | "invalid" };

function rejected(code: number): Verification {
  if (code === 401 || code === 403) return { status: "revoked" };
  if (code === 409 || code === 429 || code >= 500) return { status: "retry" };
  return { status: "invalid" };
}

async function negotiate(saved: StoredSession, signal: AbortSignal): Promise<Verification> {
  const options = { signal, cache: "no-store" as const, redirect: "error" as const };
  const boot = await fetch("/api/session/epoch", options);
  // The public epoch request carries no identity. A listener changing
  // protocol can reject it, but cannot revoke this particular pairing here.
  if (!boot.ok) return { status: "retry" };
  const epoch = await boot.text();
  if (!/^[A-Za-z0-9_-]{22}$/.test(epoch)) return { status: "invalid" };
  const credential = sessionMasterKey(saved);
  let handshake: NoiseHandshake | undefined;
  try {
    handshake = new NoiseHandshake(credential, saved.deviceId, epoch, BigInt(Date.now()));
    const hello = base64urlEncode(handshake.message());
    const result = await fetch("/api/session/open", {
      ...options,
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ deviceId: saved.deviceId, epoch, hello }),
    });
    if (result.status === 403 && await result.text() === "wrong_transport") return { status: "retry" };
    if (!result.ok) return rejected(result.status);
    const data = await result.json() as {reply?: string};
    if (typeof data?.reply !== "string" || data.reply.length !== 107) return { status: "invalid" };
    const keys = handshake.finish(base64urlDecode(data.reply));
    return { status: "valid", session: new ActiveSession(pairingRecord(saved), epoch, keys) };
  } finally {
    credential.fill(0);
    handshake?.free();
  }
}

export async function verifyStoredSession(saved: StoredSession): Promise<Verification> {
  if (!validSession(saved)) return { status: "invalid" };
  const controller = new AbortController();
  let pending: ActiveSession | undefined;
  const deadline = setTimeout(() => {
    controller.abort();
    pending?.close();
  }, 15000);
  try {
    const opened = await negotiate(saved, controller.signal);
    if (opened.status !== "valid") return opened;
    pending = opened.session;
    if (controller.signal.aborted) return { status: "retry" };
    const result = await encryptedJsonFetch<{
      ok: boolean; deviceId: string; deviceLabel: string; hostFingerprint: string;
      access?: "control" | "transfer";
      hostPlatform?: string;
    }>(pending, "GET", "/api/session/verify");
    // After a successful handshake a missing session can mean the Host
    // restarted. Recheck the pairing on the next fresh handshake.
    if (result.status === 401 || result.status === 403) return { status: "retry" };
    if (!result.ok) return rejected(result.status);
    const data = result.data;
    if (data?.ok !== true || data.deviceId !== saved.deviceId ||
        typeof data.hostFingerprint !== "string" ||
        !matchesHostFingerprint(saved.hostFingerprint, data.hostFingerprint) ||
        typeof data.deviceLabel !== "string" || !data.deviceLabel.trim()) {
      return { status: "invalid" };
    }
    if (data.access !== undefined && data.access !== "control" && data.access !== "transfer") {
      return { status: "invalid" };
    }
    pending.access = data.access ?? "control";
    if (typeof data.hostPlatform === "string") pending.hostPlatform = data.hostPlatform;
    pending.pairing.hostFingerprint = data.hostFingerprint;
    pending.pairing.deviceLabel = data.deviceLabel;
    pending = undefined;
    return opened;
  } catch (error) {
    return { status: controller.signal.aborted || error instanceof TypeError ? "retry" : "invalid" };
  } finally {
    clearTimeout(deadline);
    pending?.close();
  }
}
