import assert from "node:assert/strict";
import test from "node:test";

import { NoiseHandshake, WsCipherSession, WS_KIND_TEXT } from "../src/protocol/crypto.ts";
import { session } from "./support/session.ts";
import { buildEncryptedWsConnect, uploadEncryptedFileWithProgress } from "../src/protocol/session_client.ts";

test("the browser generates fresh Noise messages and discards a failed handshake", () => {
  const key = new Uint8Array(32).fill(9);
  const start = () => new NoiseHandshake(key, "phone", "A".repeat(22), 12n);
  const first = start();
  const second = start();
  try {
    assert.equal(first.message().length, 56);
    assert.notDeepEqual(first.message(), second.message());
    assert.throws(() => first.finish(new Uint8Array(80)), /handshake_failed/);
    assert.throws(() => first.finish(new Uint8Array(80)), /handshake_consumed/);
    assert.throws(() => first.message(), /handshake_consumed/);
    assert.throws(() => second.finish(new Uint8Array(79)), /handshake_failed/);
  } finally {
    first.free();
    second.free();
  }
});

test("disconnected socket ciphers cannot encrypt or decrypt again", () => {
  const key = new Uint8Array(32).fill(17);
  const salt = new Uint8Array(16);
  const cipher = WsCipherSession.newClient(key, salt);
  const wire = WsCipherSession.newHost(key, salt).sealFrame(WS_KIND_TEXT, new Uint8Array([1]));
  cipher.destroy();
  cipher.destroy();
  assert.throws(() => cipher.openFrame(wire), /session_closed/);
  assert.throws(() => cipher.sealFrame(WS_KIND_TEXT, new Uint8Array()), /session_closed/);
});

test("one negotiated session owns exactly one WebSocket cipher", () => {
  const s = session();
  const { cipher } = buildEncryptedWsConnect(s, "ws:", "lan.test");
  assert.throws(() => buildEncryptedWsConnect(s, "ws:", "lan.test"), /session_already_bound/);
  s.close();
  assert.throws(() => buildEncryptedWsConnect(s, "ws:", "lan.test"), /session_closed/);
  assert.throws(() => cipher.sealFrame(WS_KIND_TEXT, new Uint8Array([2])), /session_closed/);
});

test("closing a session interrupts an in-flight file upload", async () => {
  const s = session();
  let started!: () => void;
  const sending = new Promise<void>(resolve => { started = resolve; });
  let aborted = false;
  const old = globalThis.XMLHttpRequest;
  class Transport extends EventTarget {
    upload = new EventTarget();
    open() {}
    setRequestHeader() {}
    send() { started(); }
    abort() {
      aborted = true;
      this.dispatchEvent(new Event("abort"));
    }
  }
  try {
    globalThis.XMLHttpRequest = Transport as unknown as typeof XMLHttpRequest;
    const sent = uploadEncryptedFileWithProgress(s, new File(["hello"], "a"), "a", "host", () => {});
    await sending;
    s.close();
    assert.equal(aborted, true);
    assert.deepEqual(await sent, { ok: false });
  } finally {
    if (old) globalThis.XMLHttpRequest = old;
    else Reflect.deleteProperty(globalThis, "XMLHttpRequest");
  }
});

test("closing a session while preparing a file never starts its upload", async () => {
  const s = session();
  const sent = uploadEncryptedFileWithProgress(s, new File(["hello"], "b"), "b", "host", () => {});
  s.close();
  assert.deepEqual(await sent, { ok: false });
});

test("the socket adapter validates key and connection salt sizes before using them", () => {
  const key = new Uint8Array(32).fill(14);
  const salt = new Uint8Array(16);
  assert.throws(() => WsCipherSession.newClient(key.slice(0, 31), salt), /invalid_length/);
  assert.throws(() => WsCipherSession.newHost(key, salt.slice(1)), /invalid_length/);
});

test("a failed frame authentication leaves the receive counter unchanged", () => {
  const key = new Uint8Array(32).fill(7);
  const salt = new Uint8Array(16);
  const sender = WsCipherSession.newHost(key, salt);
  const receiver = WsCipherSession.newClient(key, salt);
  const message = new Uint8Array([1, 2, 3]);
  const wire = sender.sealFrame(WS_KIND_TEXT, message);
  const changed = wire.slice();
  changed[9]! ^= 1;
  assert.throws(() => receiver.openFrame(changed), /authentication_failed/);
  assert.deepEqual(receiver.openFrame(wire).payload, message);
  sender.destroy();
  receiver.destroy();
});
