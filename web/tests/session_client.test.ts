import test from "node:test";
import { session as active, http, ws } from "./support/session.ts";
import assert from "node:assert/strict";

import {
  openB64Token,
  utf8Decode,
  utf8Encode,
  WS_KIND_TEXT,
  WsCipherSession,
  base64urlDecode,
  deriveSubkey,
} from "../src/protocol/crypto.ts";
import {
  buildEncryptedAuthHeaders,
  buildEncryptedWsConnect,
  computeReconnectDelayMs,
  detectMobileDeviceLabel,
  extractPairingFromHash,
  extractTicketFromHash,
  pairingForCurrentHost,
} from "../src/protocol/session_client.ts";

test("manual pairing accepts only the complete fragment for this exact host", () => {
  const origin = "http://192.168.1.15:9845";
  const ticket = "tkt_" + "v".repeat(22);
  const hostPubKeyB64 = "p".repeat(43);
  const fragment = `#ticket=${ticket}&pk=${hostPubKeyB64}`;
  for (const base of [origin, "https://remote.example"]) {
    for (const query of ["", "?join=1", "?test=1"]) {
      assert.deepEqual(pairingForCurrentHost(" " + base + "/" + query + fragment + " ", base),
        { ticket, hostPubKeyB64 });
    }
  }
  for (const prefix of [
    "http://192.168.1.16:9845/", "https://192.168.1.15:9845/", "http://192.168.1.15:9846/",
    "http://other@192.168.1.15:9845/", "http://192.168.1.15:9845@other/",
    "javascript:ignored", "blob:" + origin + "/", "/", origin + "/host", origin + "/?ticket=wrong",
    origin + "/a/../", origin + "/?join=1&unexpected=2",
  ]) assert.equal(pairingForCurrentHost(prefix + fragment, origin), null);
  for (const invalid of [
    "", "#ticket=" + ticket, fragment + "&pk=other", fragment + "&ticket=extra",
    fragment.slice(0,-1), fragment.replace("tkt_", "temp_"), fragment + "&from=other",
  ]) assert.equal(pairingForCurrentHost(origin + "/" + invalid, origin), null);
});

test("extracts single-use Pairing Ticket and Host X25519 Public Key from URL hash fragment", () => {
  assert.equal(extractTicketFromHash("#ticket=tkt_991a2b"), "tkt_991a2b");
  assert.equal(extractTicketFromHash("#foo=1&ticket=tkt_abc&bar=2"), "tkt_abc");
  assert.equal(extractTicketFromHash(""), null);
  assert.equal(extractTicketFromHash("#ticket="), null);

  assert.equal(extractPairingFromHash("#ticket=tkt_only_legacy"), null);
  assert.equal(extractPairingFromHash("#ticket=a&ticket=b&pk=p"), null);
  assert.equal(extractPairingFromHash("#ticket=a&pk=p&pk=q"), null);
  assert.deepEqual(
    extractPairingFromHash("#ticket=tkt_e2ee_1&pk=3p7bfXt9wbTTW2HC7OQ1Nz-DQ8hbeGdNrfx-FG-IK08"),
    {
      ticket: "tkt_e2ee_1",
      hostPubKeyB64: "3p7bfXt9wbTTW2HC7OQ1Nz-DQ8hbeGdNrfx-FG-IK08",
    },
  );
});

test("builds AEAD-authenticated HTTP headers and directional WebSocket cipher handshakes", () => {
  const session = active("rem_phone1");

  const headers = buildEncryptedAuthHeaders(session, "POST", "/api/peers/text");
  assert.equal(headers["X-Lan-Device"], "rem_phone1");
  assert.equal(headers["X-Lan-Session"], session.id);
  const authPlain = JSON.parse(
    utf8Decode(openB64Token(http, `http-auth-v3|rem_phone1|${session.id}`, headers["X-Lan-Auth"]!)),
  ) as { epoch: string; tsMs: number; method: string; path: string };
  assert.equal(authPlain.epoch, session.epoch);
  assert.equal(authPlain.method, "POST");
  assert.equal(authPlain.path, "/api/peers/text");

  const { url, cipher: clientCipher } = buildEncryptedWsConnect(
    session,
    "ws:",
    "192.168.1.10:9845",
  );
  const parsedUrl = new URL(url);
  assert.equal(parsedUrl.searchParams.get("device"), "rem_phone1");
  assert.equal(parsedUrl.searchParams.get("sid"), session.id);
  const wsAuthKey = deriveSubkey(ws, new Uint8Array(), "lan-ws-auth-v3");
  const wsAuth = parsedUrl.searchParams.get("auth")!;
  const wsClaim = JSON.parse(
    utf8Decode(openB64Token(wsAuthKey, `ws-auth-v3|rem_phone1|${session.id}`, wsAuth)),
  ) as { epoch: string; tsMs: number; connSalt: string };
  assert.equal(wsClaim.epoch, session.epoch);
  const hostCipher = WsCipherSession.newHost(ws, base64urlDecode(wsClaim.connSalt));

  const wire = clientCipher.sealFrame(WS_KIND_TEXT, utf8Encode('{"type":"ping","ts":99}'));
  const opened = hostCipher.openFrame(wire);
  assert.equal(opened.kind, WS_KIND_TEXT);
  assert.equal(utf8Decode(opened.payload), '{"type":"ping","ts":99}');
});

test("computes bounded exponential backoff and detects mobile labels", () => {
  assert.equal(computeReconnectDelayMs(0), 400);
  assert.equal(computeReconnectDelayMs(1), 800);
  assert.equal(computeReconnectDelayMs(20), 8000);
  assert.equal(
    detectMobileDeviceLabel("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)"),
    "iPhone Safari",
  );
});
