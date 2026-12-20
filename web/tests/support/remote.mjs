// Invoked by host/tests/remote_interop.rs with a private loopback test server.
import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";
const loadProtocol = name => import(pathToFileURL(path.join(
  process.env.LAN_CONTROL_TEST_DIST, "assets", "protocol", name + ".js",
)).href);
const {
  buildEncryptedWsConnect,
  downloadEncryptedFileBlob,
  encryptedJsonFetch,
  extractPairingFromHash,
  performEncryptedPairing,
  uploadEncryptedFileWithProgress,
} = await loadProtocol("session_client");

const { pairFromQr, verifyStoredSession } = await loadProtocol("session_store");
const { encodePointerFrame, POINTER_OP } = await loadProtocol("frames");
const { WS_KIND_BINARY, WS_KIND_TEXT } = await loadProtocol("crypto");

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
  assert.equal(active.hostPlatform, (await consoleApi("status")).permissions.platform);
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
  const invitation = await consoleApi("ticket?access=transfer", "{}");
  assert.equal(invitation.ticketAccess, "transfer");
  const sharedQr = extractPairingFromHash(new URL(invitation.nics[0].pairingUrl).hash);
  const pairings = await Promise.all(["carol", "other"].map(id => performEncryptedPairing(sharedQr, id, id)));
  const accepted = pairings.filter(result => result.ok);
  assert.equal(accepted.length, 1);
  assert.equal((await consoleApi("status")).devices.length, 3);
  carol = accepted[0].session;
  await consoleApi("ticket?access=control", "{}");
  [alice, bob, carol] = await Promise.all([alice, bob, carol].map(s => connect(s)));
  const renamed = await encryptedJsonFetch(alice, "POST", "/api/device/rename", { label: "手机 A" });
  assert.equal(renamed.data.deviceLabel, "手机 A");
  const stale = await encryptedJsonFetch(alice, "POST", "/api/device/rename",
    { label: "安卓平板", expectedLabel: "Linux 电脑" });
  assert.equal(stale.status, 409);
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

assert.equal(alice.access, "control");
assert.equal(carol.access, "transfer");
assert.equal((await consoleApi("status")).devices.find(d => d.deviceId === carol.deviceId).access, "transfer");
const openSocket = active => buildEncryptedWsConnect(active, secure ? "wss:" : "ws:", new URL(phoneOrigin).host);
const { url, cipher } = openSocket(alice);
const ws = new WebSocket(url);
const drops = [];
assert.equal(new URL(url).searchParams.get("sid"), alice.id);
await new Promise((resolve, reject) => {
  ws.binaryType = "arraybuffer";
  ws.onerror = reject;
  ws.onmessage = event => {
    const opened = cipher.openFrame(new Uint8Array(event.data));
    const roster = JSON.parse(new TextDecoder().decode(opened.payload));
    if (roster.type === "peer_file_drop") {
      drops.push(roster.file.name);
      return;
    }
    assert.equal(roster.peers.find(peer => peer.deviceId === alice.deviceId).deviceLabel, "手机 A");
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
  // A second computer can exchange files with the Host and the phone
  // without any input, clipboard or screen capability.
  const pc = openSocket(carol);
  const desktop = new WebSocket(pc.url);
  desktop.binaryType = "arraybuffer";
  const denied = [];
  await new Promise((resolve, reject) => {
    desktop.onerror = reject;
    desktop.onopen = () => {
      const move = encodePointerFrame({ op: POINTER_OP.MOVE, dx: 4, dy: 3, dtMs: 2 });
      desktop.send(pc.cipher.sealFrame(WS_KIND_BINARY, move));
      const send = msg => desktop.send(pc.cipher.sealFrame(WS_KIND_TEXT, new TextEncoder().encode(JSON.stringify(msg))));
      for (const [cap, action] of [["screen","subscribe"],["clipboard","pull"],["pointer","click"],["keyboard","text"]]) {
        send({ id: cap, cap, action, args: {} });
      }
      send({ type: "ping", ts: 1 });
    };
    desktop.onmessage = event => {
      try {
        const data = JSON.parse(new TextDecoder().decode(pc.cipher.openFrame(new Uint8Array(event.data)).payload));
        if (data.type === "pong") resolve();
        else if (data.id) {
          assert.equal(data.ok, false);
          assert.equal(data.error, "transfer_only");
          denied.push(data.id);
        }
      } catch (error) { reject(error); }
    };
  });
  assert.deepEqual(denied, ["screen","clipboard","pointer","keyboard"]);
  assert.equal((await consoleApi("status")).screenSubscribers, 0);
  await consoleApi("files/upload?name=pc-only.txt&target=" + carol.deviceId, "only for PC B");
  assert.equal(await downloadEncryptedFileBlob(alice, "pc-only.txt"), null);
  assert.equal(await (await downloadEncryptedFileBlob(carol, "pc-only.txt")).text(), "only for PC B");
  await upload(carol, "to-phone.bin", alice.deviceId);
  assert.deepEqual(new Uint8Array(await (await downloadEncryptedFileBlob(alice, "to-phone.bin")).arrayBuffer()), payload);
  assert.equal(await downloadEncryptedFileBlob(bob, "to-phone.bin"), null);
  await upload(alice, "to-pc.bin", carol.deviceId);
  assert.deepEqual(new Uint8Array(await (await downloadEncryptedFileBlob(carol, "to-pc.bin")).arrayBuffer()), payload);
  assert.equal(await downloadEncryptedFileBlob(bob, "to-pc.bin"), null);
  const pcClosed = new Promise(resolve => { desktop.onclose = resolve; });
  desktop.close();
  await pcClosed;
  assert.deepEqual(drops, ["to-phone.bin"]);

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
