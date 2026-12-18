import test from "node:test";
import assert from "node:assert/strict";

import {
  base64urlEncode,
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
  type StoredSession,
} from "../src/protocol/session_client.ts";

test("extracts single-use Pairing Ticket and Host X25519 Public Key from URL hash fragment", () => {
  assert.equal(extractTicketFromHash("#ticket=tkt_991a2b"), "tkt_991a2b");
  assert.equal(extractTicketFromHash("#foo=1&ticket=tkt_abc&bar=2"), "tkt_abc");
  assert.equal(extractTicketFromHash(""), null);
  assert.equal(extractTicketFromHash("#ticket="), null);

  assert.equal(extractPairingFromHash("#ticket=tkt_only_legacy"), null);
  assert.deepEqual(
    extractPairingFromHash("#ticket=tkt_e2ee_1&pk=3p7bfXt9wbTTW2HC7OQ1Nz-DQ8hbeGdNrfx-FG-IK08"),
    {
      ticket: "tkt_e2ee_1",
      hostPubKeyB64: "3p7bfXt9wbTTW2HC7OQ1Nz-DQ8hbeGdNrfx-FG-IK08",
    },
  );
});

test("builds AEAD-authenticated HTTP headers and directional WebSocket cipher handshakes", () => {
  const masterKey = new Uint8Array(32).fill(0x5a);
  const session: StoredSession = {
    deviceId: "rem_phone1",
    deviceLabel: "iPhone · 1234",
    masterKeyB64: base64urlEncode(masterKey),
    hostFingerprint: "A1B2·C3D4",
  };

  const headers = buildEncryptedAuthHeaders(session, "POST", "/api/peers/text");
  assert.equal(headers["X-Lan-Device"], "rem_phone1");
  const httpKey = deriveSubkey(masterKey, new Uint8Array(0), "lan-http-v1");
  const authPlain = JSON.parse(
    utf8Decode(openB64Token(httpKey, "http-auth-v1|rem_phone1", headers["X-Lan-Auth"]!)),
  ) as { tsMs: number; method: string; path: string };
  assert.equal(authPlain.method, "POST");
  assert.equal(authPlain.path, "/api/peers/text");

  const { url, cipher: clientCipher } = buildEncryptedWsConnect(
    session,
    "ws:",
    "192.168.1.10:9845",
  );
  const parsedUrl = new URL(url);
  assert.equal(parsedUrl.searchParams.get("device"), "rem_phone1");
  const wsAuth = parsedUrl.searchParams.get("auth")!;
  const wsClaim = JSON.parse(
    utf8Decode(openB64Token(httpKey, "ws-auth-v1|rem_phone1", wsAuth)),
  ) as { tsMs: number; connSalt: string };
  const hostCipher = WsCipherSession.newHost(masterKey, base64urlDecode(wsClaim.connSalt));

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
