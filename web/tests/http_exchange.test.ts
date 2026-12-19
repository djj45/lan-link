import test from "node:test";
import assert from "node:assert/strict";
import {
  deriveSubkey,
  encryptBlobToLancry1Parts,
  openB64Token,
  sealB64Token,
  utf8Decode,
  utf8Encode,
} from "../src/protocol/crypto.ts";
import {
  downloadEncryptedFileBlob,
  encryptedJsonFetch,
  type ActiveSession,
} from "../src/protocol/session_client.ts";

import { http, session } from "./support/session.ts";

function exchange(s: ActiveSession, init: RequestInit) {
  assert.equal(new Headers(init.headers).get("X-Lan-Session"), s.id);
  const auth = new Headers(init.headers).get("X-Lan-Auth")!;
  return deriveSubkey(http, utf8Encode(auth), "lan-http-exchange-v2");
}

test("each JSON reply belongs to the current request, including repeated calls to the same route", async t => {
  const s = session();
  const path = "/api/device/rename";
  let firstReply: string | undefined;
  t.mock.method(globalThis, "fetch", async (_: string, init: RequestInit) => {
    const key = exchange(s, init);
    const request = JSON.parse(String(init.body));
    const data = openB64Token(key, `http-req-v2|test|${path}`, request.sealed);
    const label = JSON.parse(utf8Decode(data)).label;
    firstReply ??= sealB64Token(key, `http-resp-v2|test|${path}`, utf8Encode(JSON.stringify({ label })));
    return Response.json({ sealed: firstReply });
  });
  const first = await encryptedJsonFetch(s, "POST", path, { label: "first" });
  assert.deepEqual(first.data, { label: "first" });
  await assert.rejects(encryptedJsonFetch(s, "POST", path, { label: "second" }), /authentication_failed/);
});

test("downloads are scoped to both the file name and the individual request", async t => {
  const s = session();
  let response: Blob | undefined;
  t.mock.method(globalThis, "fetch", async (_: string, init: RequestInit) => {
    const key = deriveSubkey(exchange(s, init), utf8Encode("one.txt"), "lan-file-download-v2");
    if (!response) {
      const parts = await encryptBlobToLancry1Parts(new Blob(["example"]), key, s.deviceId);
      response = new Blob(parts as BlobPart[]);
    }
    return new Response(response);
  });
  const first = await downloadEncryptedFileBlob(s, "one.txt");
  assert.equal(await first?.text(), "example");
  await assert.rejects(downloadEncryptedFileBlob(s, "one.txt"), /authentication_failed/);
  response = undefined;
  await assert.rejects(downloadEncryptedFileBlob(s, "two.txt"), /authentication_failed/);
});

test("closing a session cancels pending HTTP and prevents all new requests", async t => {
  const s = session();
  const mock = t.mock.method(globalThis, "fetch", (_: string, init: RequestInit) =>
    new Promise<Response>((_, reject) => init.signal!.addEventListener("abort", () => reject(init.signal!.reason))));
  const pending = encryptedJsonFetch(s, "GET", "/api/peers");
  s.close();
  s.close();
  await assert.rejects(pending, { name: "AbortError" });
  await assert.rejects(encryptedJsonFetch(s, "GET", "/api/peers"), /session_closed/);
  assert.equal(mock.mock.callCount(), 1);
});

test("file names and access credentials stay out of the download URL", async t => {
  const s = session();
  const name = "白板拍照.jpg";
  t.mock.method(globalThis, "fetch", async (url: string, init: RequestInit) => {
    assert.equal(url, "/api/files/download");
    assert.equal(init.method, "POST");
    assert.ok(new Headers(init.headers).has("X-Lan-Auth"));
    assert.ok(!String(init.body).includes(name));
    const key = exchange(s, init);
    const req = openB64Token(key, "http-req-v2|test|/api/files/download", JSON.parse(String(init.body)).sealed);
    assert.deepEqual(JSON.parse(utf8Decode(req)), { name });
    return new Response(null, { status: 404 });
  });
  assert.equal(await downloadEncryptedFileBlob(s, name), null);
});
