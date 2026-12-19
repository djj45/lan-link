// Independent traffic keys for envelope tests. The native Host interoperability
// test exercises the complete Noise exchange with the shipped browser module.
import { base64urlEncode, deriveSubkey, FrameCipher, sealB64Token, utf8Encode } from "../../src/protocol/crypto.ts";
import { ActiveSession } from "../../src/protocol/session_client.ts";

export const http = new Uint8Array(32).fill(21);
export const ws = new Uint8Array(32).fill(34);
export function session(deviceId = "test") {
  return new ActiveSession({
    deviceId,
    deviceLabel: "Test",
    masterKeyB64: base64urlEncode(new Uint8Array(32).fill(7)),
    hostFingerprint: "AABB·CCDD",
  }, "B".repeat(22), {
    id: () => "C".repeat(22),
    sealHttp: (aad, claim) => sealB64Token(http, aad, utf8Encode(claim)),
    httpExchange: auth => deriveSubkey(http, utf8Encode(auth), "lan-http-exchange-v2"),
    sealWs: (aad, claim) => sealB64Token(deriveSubkey(ws, new Uint8Array(), "lan-ws-auth-v3"), aad, utf8Encode(claim)),
    clientCipher: salt => FrameCipher.newClient(ws, salt),
    free: () => {},
  });
}
