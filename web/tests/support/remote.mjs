// Invoked by host/tests/remote_interop.rs with a private loopback test server.
import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import {
  buildEncryptedWsConnect,
  downloadEncryptedFileBlob,
  encryptedJsonFetch,
  extractPairingFromHash,
  performEncryptedPairing,
  uploadEncryptedFileWithProgress,
} from "../../dist/assets/protocol/session_client.js";

import { pairFromQr, verifyStoredSession } from "../../dist/assets/protocol/session_store.js";

const [origin, phase, storage, phoneOrigin = origin] = process.argv.slice(2);
const secure = new URL(phoneOrigin).protocol === "https:";
const timer = setTimeout(() => { throw new Error("Remote fixture timed out"); }, 15000);
const http = globalThis.fetch;
globalThis.fetch = (url, options) => {
  const management = url === "/host" || String(url).startsWith("/api/host/");
  return http(new URL(String(url), management ? origin : phoneOrigin), options);
};

// Only emulate the browser upload transport. All protocol code runs unmodified.
class Upload extends EventTarget {
  upload = new EventTarget();
  headers = new Headers();
  open(method, url) { this.method = method; this.url = url; }
  setRequestHeader(name, value) { this.headers.set(name, value); }
  async send(body) {
    assert.equal(this.method, "POST");
    assert.match(this.url, /^\/api\/files\/upload\?meta=[A-Za-z0-9_-]+$/);
    assert.ok(this.headers.has("X-Lan-Auth"));
    assert.ok(this.headers.has("X-Lan-Session"));
    const r = await fetch(this.url, { method: this.method, headers: this.headers, body });
    this.status = r.status;
    this.responseText = await r.text();
    this.dispatchEvent(new Event("load"));
  }
}
globalThis.XMLHttpRequest = Upload;

const page = await (await fetch("/host")).text();
const token = page.match(/name="console-token" content="([^"]+)"/)?.[1];
assert.ok(token);
async function consoleApi(path, body) {
  const res = await fetch("/api/host/" + path, {
    method: body ? "POST" : "GET",
    headers: { "X-Console-Token": token, Origin: origin, "Content-Type": "application/json" },
    body,
  });
  assert.equal(res.status, 200);
  return await res.json();
}

async function scan(id) {
  const status = await consoleApi("status");
  const qr = extractPairingFromHash(new URL(status.nics[0].pairingUrl).hash);
  const result = await performEncryptedPairing(qr, id, id);
  assert.ok(result.ok);
  return result.session;
}

const filename = "共享照片 你好.jpg";
const payload = new Uint8Array(270111).map((_, i) => i % 251);
const upload = async (sender, name, target) => {
  const f = new File([payload], name);
  const result = await uploadEncryptedFileWithProgress(sender, f, name, target, () => {});
  assert.equal(result.ok, true);
  assert.equal(result.savedName, name);
};

async function connect(saved, legacy = false) {
  const full = saved.hostFingerprint;
  const result = await verifyStoredSession(legacy ? { ...saved, hostFingerprint: full.slice(0, 9) } : saved);
  assert.equal(result.status, "valid");
  const active = result.session;
  assert.equal(active.hostFingerprint, full);
  assert.notEqual(active.epoch, saved.hostEpoch);
  assert.deepEqual(Object.keys(active.pairing).sort(), ["deviceId","deviceLabel","hostFingerprint","masterKeyB64"]);
  assert.throws(() => JSON.stringify(active), /ephemeral_session/);
  return active;
}

let alice, bob, carol;
if (phase === "pair") {
  alice = await scan("alice");
  const qr = extractPairingFromHash(new URL((await consoleApi("status")).nics[0].pairingUrl).hash);
  const oldAlice = alice;
  const duplicate = await performEncryptedPairing(qr, "alice", "Other");
  assert.deepEqual(duplicate, { ok: false, error: "device_id_unavailable" });
  const wrongKey = { ...alice, masterKeyB64: "A".repeat(43) };
  const unproven = await performEncryptedPairing(qr, "alice", "Other", wrongKey);
  assert.deepEqual(unproven, { ok: false, error: "device_id_unavailable" });
  const renewed = await pairFromQr(qr, alice, () => "New");
  assert.ok(renewed.ok);
  alice = renewed.session;
  assert.equal(alice.deviceId, oldAlice.deviceId);
  assert.notEqual(alice.masterKeyB64, oldAlice.masterKeyB64);
  assert.equal((await verifyStoredSession(oldAlice)).status, "revoked");
  bob = await scan("bob");
  // Only one of two concurrent redemptions may consume the same QR.
  const sharedQr = extractPairingFromHash(new URL((await consoleApi("status")).nics[0].pairingUrl).hash);
  const pairings = await Promise.all(["carol", "other"].map(id => performEncryptedPairing(sharedQr, id, id)));
  const accepted = pairings.filter(result => result.ok);
  assert.equal(accepted.length, 1);
  assert.equal((await consoleApi("status")).devices.length, 3);
  carol = accepted[0].session;
  [alice, bob, carol] = await Promise.all([alice, bob, carol].map(s => connect(s)));
  const renamed = await encryptedJsonFetch(alice, "POST", "/api/device/rename", { label: "手机 A" });
  assert.equal(renamed.data.deviceLabel, "手机 A");
  await upload(alice, filename, "bob");
  await upload(alice, "电脑.txt", "host");
  await consoleApi("files/upload?name=public.txt", "shared");
  // Simulate an old v2 browser record, including the stale public boot epoch.
  const previous = [alice, bob, carol].map(s => ({ ...s.pairing, hostEpoch: s.epoch }));
  writeFileSync(storage, JSON.stringify(previous), { mode: 0o600 });
} else {
  const previous = JSON.parse(readFileSync(storage, "utf8"));
  [alice, bob, carol] = await Promise.all(previous.map(s => connect(s, true)));
  const full = alice.hostFingerprint;
  const wrong = full.slice(0, -1) + (full.endsWith("A") ? "B" : "A");
  assert.equal((await verifyStoredSession({ ...alice.pairing, hostFingerprint: wrong })).status, "invalid");
}

const { url, cipher } = buildEncryptedWsConnect(alice, secure ? "wss:" : "ws:", new URL(phoneOrigin).host);
const ws = new WebSocket(url);
assert.equal(new URL(url).searchParams.get("sid"), alice.id);
await new Promise((resolve, reject) => {
  ws.binaryType = "arraybuffer";
  ws.onerror = reject;
  ws.onmessage = event => {
    const opened = cipher.openFrame(new Uint8Array(event.data));
    const roster = JSON.parse(new TextDecoder().decode(opened.payload));
    assert.equal(roster.peers[0].deviceLabel, "手机 A");
    resolve();
  };
});
const list = async (s) => (await encryptedJsonFetch(s, "GET", "/api/files/list")).data.files.map(f => f.name).sort();
assert.deepEqual(await list(alice), ["public.txt", filename, "电脑.txt"].sort());
assert.deepEqual(await list(bob), ["public.txt", filename].sort());
assert.deepEqual(await list(carol), ["public.txt"]);
const received = await downloadEncryptedFileBlob(bob, filename);
assert.deepEqual(new Uint8Array(await received.arrayBuffer()), payload);
assert.equal(await downloadEncryptedFileBlob(carol, filename), null);
assert.equal(await downloadEncryptedFileBlob(bob, "电脑.txt"), null);
assert.equal(await (await downloadEncryptedFileBlob(carol, "public.txt")).text(), "shared");
if (phase === "resume") {
  await consoleApi("revoke", JSON.stringify({deviceId: "bob"}));
  assert.equal((await verifyStoredSession(bob.pairing)).status, "revoked");
  const qr = extractPairingFromHash(new URL((await consoleApi("status")).nics[0].pairingUrl).hash);
  const fresh = await pairFromQr(qr, bob.pairing, () => "New phone");
  assert.ok(fresh.ok);
  assert.notEqual(fresh.session.deviceId, bob.deviceId);
  const replacement = await connect(fresh.session);
  assert.deepEqual(await list(replacement), ["public.txt"]);
  assert.equal(await downloadEncryptedFileBlob(replacement, filename), null);
  replacement.close();
}
const nextTab = await connect(alice.pairing);
assert.notEqual(alice.id, nextTab.id);
assert.deepEqual(await list(nextTab), await list(alice));
const closed = new Promise(resolve => { ws.onclose = resolve; });
if (secure && phase === "resume") await consoleApi("mode", JSON.stringify({ mode: "http" }));
else ws.close();
await closed;
if (secure && phase === "resume") {
  await consoleApi("mode", JSON.stringify({ mode: "https" }));
  assert.equal((await encryptedJsonFetch(nextTab, "GET", "/api/peers")).status, 401);
  const fresh = await connect(alice.pairing);
  assert.equal((await encryptedJsonFetch(fresh, "GET", "/api/peers")).status, 200);
  fresh.close();
} else {
  assert.equal((await encryptedJsonFetch(nextTab, "GET", "/api/peers")).status, 200);
}
assert.equal((await encryptedJsonFetch(alice, "GET", "/api/peers")).status, 401);
for (const tab of [alice, bob, carol, nextTab]) tab.close();
assert.throws(() => cipher.sealFrame(1, new Uint8Array()), /session_closed/);
clearTimeout(timer);
