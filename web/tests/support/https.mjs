// Bootstrap only the test process with the publicly exported certificate.
// The Remote uses ordinary browser-style certificate checks for HTTPS and WSS.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { X509Certificate } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const [origin, phase, storage] = process.argv.slice(2);
const page = await (await fetch(origin + "/host")).text();
const token = page.match(/name="console-token" content="([^"]+)"/)?.[1];
assert.ok(token);
const headers = { "X-Console-Token": token, Origin: origin, "Content-Type": "application/json" };
const status = phase === "pair"
  ? await fetch(origin + "/api/host/mode", { method: "POST", headers, body: '{"mode":"https"}' })
  : await fetch(origin + "/api/host/status", { headers });
assert.equal(status.status, 200);
const data = await status.json();
assert.equal(data.mode, "https");
assert.equal(data.tls.source, "local");
assert.ok(data.nics.every(nic => nic.pairingUrl.startsWith("https://")));
const cert = await fetch(origin + "/api/host/ca", { headers });
assert.equal(cert.status, 200);
const root = new X509Certificate(new Uint8Array(await cert.arrayBuffer()));
assert.equal(root.fingerprint256.replaceAll(":", ""), data.tls.caSha256);
const path = storage + ".pem";
if (phase === "pair") writeFileSync(path, root.toString(), { mode: 0o600, flag: "wx" });
else assert.equal(readFileSync(path, "utf8"), root.toString());
const secure = origin.replace("http:", "https:");
await assert.rejects(fetch(secure), TypeError);
const test = fileURLToPath(new URL("./remote.mjs", import.meta.url));
const result = spawnSync(process.execPath, [test, origin, phase, storage, secure], {
  env: { ...process.env, NODE_EXTRA_CA_CERTS: path }, stdio: "inherit", timeout: 25000,
});
assert.equal(result.status, 0);
