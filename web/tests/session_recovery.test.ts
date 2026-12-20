import test from "node:test";
import assert from "node:assert/strict";
import { base64urlDecode, base64urlEncode, hostPubkeyFingerprint } from "../src/protocol/crypto.ts";
import { createDeviceId, performEncryptedPairing, matchesHostFingerprint, type StoredSession } from "../src/protocol/session_client.ts";
import {
  clearStoredSession, concurrentQrPairing, loadStoredSession, pairFromQr, saveStoredSession, updateStoredSession, verifyStoredSession,
} from "../src/protocol/session_store.ts";

const fingerprint = "1234·5678·9ABC·DEF0";
function phone(): StoredSession {
  return {
    deviceId: "rem_1234",
    deviceLabel: "手机",
    masterKeyB64: base64urlEncode(new Uint8Array(32).fill(7)),
    hostFingerprint: fingerprint,
  };
}

function storage(raw: string | null = null) {
  const data = new Map<string, string>();
  if (raw !== null) data.set("lan_control_session_v2", raw);
  return {
    getItem: (key: string) => data.get(key) ?? null,
    removeItem: (key: string) => { data.delete(key); },
    setItem: (key: string, value: string) => { data.set(key, value); },
  };
}

test("a fresh device ID uses 16 cryptographically random bytes", t => {
  t.mock.method(globalThis.crypto, "getRandomValues", (out: Uint8Array) => out.fill(0xfe));
  const id = createDeviceId();
  assert.match(id, /^rem_[a-zA-Z0-9_-]{22}$/);
  assert.deepEqual(base64urlDecode(id.slice(4)), new Uint8Array(16).fill(0xfe));
});

test("corrupt sessions are removed, plaintext IDs are discarded and unavailable storage is optional", () => {
  for (const raw of [
    "{", "null", JSON.stringify({ ...phone(), masterKeyB64: "AAAA" }),
    JSON.stringify({ ...phone(), masterKeyB64: "A".repeat(42) + "B" }),
    JSON.stringify({ ...phone(), deviceId: "host" }),
    JSON.stringify({ ...phone(), deviceId: "a|b" }),
    JSON.stringify({ ...phone(), deviceLabel: 123 }),
    JSON.stringify({ ...phone(), hostFingerprint: "1234·5678·bad" }),
  ]) {
    const db = storage(raw);
    assert.deepEqual(loadStoredSession(db), { session: null, reason: "invalid" });
    assert.equal(db.getItem("lan_control_session_v2"), null);
  }
  const db = storage();
  db.setItem("lan_control_session_v1", JSON.stringify({deviceId: "plaintext"}));
  assert.deepEqual(loadStoredSession(db), { session: null, reason: "legacy" });
  assert.equal(db.getItem("lan_control_session_v1"), null);
  const blocked = () => { throw new Error("storage disabled"); };
  const unavailable = {getItem: blocked, setItem: blocked, removeItem: blocked};
  assert.equal(loadStoredSession(unavailable).session, null);
  assert.doesNotThrow(() => saveStoredSession(phone(), unavailable));
});

test("a stale tab cannot erase or overwrite a newer pairing", () => {
  const db = storage();
  const newer = { ...phone(), masterKeyB64: base64urlEncode(new Uint8Array(32).fill(8)) };
  saveStoredSession(newer, db);
  updateStoredSession(phone(), db);
  clearStoredSession(phone(), db);
  assert.deepEqual(loadStoredSession(db).session, newer);
  clearStoredSession(newer, db);
  assert.equal(loadStoredSession(db).session, null);
});

test("a failed scan only recovers a newly saved credential with the full QR fingerprint", () => {
  const db = storage();
  const key = new Uint8Array(32).fill(3);
  const qr = { ticket: "ticket", hostPubKeyB64: base64urlEncode(key) };
  const saved = { ...phone(), hostFingerprint: hostPubkeyFingerprint(key) };
  saveStoredSession(saved, db);
  assert.equal(concurrentQrPairing(qr, saved, db), null);
  assert.equal(concurrentQrPairing({ ...qr, hostPubKeyB64: "x".repeat(42) + "?" }, null, db), null);
  const newer = { ...saved, masterKeyB64: base64urlEncode(new Uint8Array(32).fill(9)) };
  for (const hostFingerprint of [fingerprint, newer.hostFingerprint.slice(0, 9)]) {
    saveStoredSession({ ...newer, hostFingerprint }, db);
    assert.equal(concurrentQrPairing(qr, saved, db), null);
  }
  saveStoredSession(newer, db);
  assert.deepEqual(concurrentQrPairing(qr, saved, db), newer);
  assert.deepEqual(concurrentQrPairing(qr, null, db), newer);
});

test("only the full matching fingerprint can upgrade a legacy prefix, with no downgrade", () => {
  const old = fingerprint.slice(0, 9);
  assert.ok(matchesHostFingerprint(old, fingerprint));
  assert.ok(matchesHostFingerprint(fingerprint, fingerprint));
  assert.ok(!matchesHostFingerprint(fingerprint, "1234·5678·FFFF·FFFF"));
  assert.ok(!matchesHostFingerprint(fingerprint, old));
  assert.ok(!matchesHostFingerprint(old, "ABCD·FFFF·0000·0000"));
});

test("storage accepts old pairings and never persists an epoch or any traffic material", () => {
  const extra = { ...phone(), hostEpoch: "stale", sid: "transient", wsKey: "secret", httpKey: "secret" };
  const db = storage(JSON.stringify(extra));
  assert.deepEqual(loadStoredSession(db).session, phone());
  saveStoredSession(extra, db);
  assert.deepEqual(JSON.parse(db.getItem("lan_control_session_v2")!), phone());
});

test("a malformed Noise reply never prompts a static-key retry or leaks a saved credential", async t => {
  const paths: string[] = [];
  t.mock.method(globalThis, "fetch", async (path: string, init: RequestInit) => {
    paths.push(path);
    if (path === "/api/session/epoch") {
      assert.equal(init.cache, "no-store");
      return new Response("A".repeat(22));
    }
    assert.equal(path, "/api/session/open");
    assert.equal(init.method, "POST");
    assert.equal(init.cache, "no-store");
    const req = JSON.parse(String(init.body));
    assert.deepEqual(Object.keys(req).sort(), ["deviceId","epoch","hello"]);
    assert.equal(base64urlDecode(req.hello).length, 56);
    assert.equal(req.epoch, "A".repeat(22));
    assert.ok(!String(init.body).includes(phone().masterKeyB64));
    return Response.json({ reply: base64urlEncode(new Uint8Array(80)) });
  });
  assert.equal((await verifyStoredSession(phone())).status, "invalid");
  assert.deepEqual(paths, ["/api/session/epoch", "/api/session/open"]);
});

test("a transport switch before authentication does not revoke the saved device", async t => {
  let beforeOpen = true;
  t.mock.method(globalThis, "fetch", async (url: string) => {
    if (url === "/api/session/epoch" && !beforeOpen) return new Response("A".repeat(22));
    return new Response("wrong_transport", { status: 403 });
  });
  assert.equal((await verifyStoredSession(phone())).status, "retry");
  beforeOpen = false;
  assert.equal((await verifyStoredSession(phone())).status, "retry");
});

test("verification separates offline, revoked, malformed and unauthenticated sessions", async t => {
  let code = 0;
  const mock = t.mock.method(globalThis, "fetch", async (path: string) => {
    if (!code) throw new TypeError("offline");
    if (path === "/api/session/epoch") return new Response("A".repeat(22));
    return Response.json({ sealed: "invalid" }, {status: code});
  });
  assert.equal((await verifyStoredSession({ ...phone(), masterKeyB64: "oops" })).status, "invalid");
  assert.equal(mock.mock.callCount(), 0);
  assert.equal((await verifyStoredSession(phone())).status, "retry");
  for (code of [500, 429, 409]) assert.equal((await verifyStoredSession(phone())).status, "retry");
  for (code of [401, 403]) assert.equal((await verifyStoredSession(phone())).status, "revoked");
  code = 200;
  assert.equal((await verifyStoredSession(phone())).status, "invalid");
});

test("malformed QR input fails locally and a busy Host returns an actionable error", async t => {
  const mock = t.mock.method(globalThis, "fetch", async () => new Response("", { status: 429 }));
  const qr = { ticket: "tkt_test", hostPubKeyB64: "3p7bfXt9wbTTW2HC7OQ1Nz-DQ8hbeGdNrfx-FG-IK08" };
  assert.equal((await performEncryptedPairing({ ...qr, ticket: "x".repeat(1000) }, "phone", "A")).ok, false);
  assert.equal((await performEncryptedPairing({ ...qr, hostPubKeyB64: "x".repeat(1000) }, "phone", "A")).ok, false);
  assert.equal(mock.mock.callCount(), 0);
  assert.deepEqual(await performEncryptedPairing(qr, "phone", "A"), { ok: false, error: "pairing_busy" });
});

test("an explicit ID conflict retries once with a fresh ID, never on expired tickets", async t => {
  const qr = { ticket: "tkt_test", hostPubKeyB64: "3p7bfXt9wbTTW2HC7OQ1Nz-DQ8hbeGdNrfx-FG-IK08" };
  const ids: string[] = [];
  let status = 409;
  t.mock.method(globalThis, "fetch", async (_url: string, init: RequestInit) => {
    ids.push(JSON.parse(String(init.body)).deviceId);
    const error = status === 409 ? "device_id_unavailable" : "invalid_or_used_ticket";
    return Response.json({ ok: false, error }, { status });
  });
  assert.equal((await pairFromQr(qr, null, id => id)).ok, false);
  assert.equal(ids.length, 2);
  assert.notEqual(ids[0], ids[1]);
  status = 401;
  assert.equal((await pairFromQr(qr, null, id => id)).ok, false);
  assert.equal(ids.length, 3);
});
