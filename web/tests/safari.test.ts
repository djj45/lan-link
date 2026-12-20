import test from "node:test";
import assert from "node:assert/strict";
import { decodeScreenFrame, ScreenDecoder } from "../src/capabilities/screen.ts";
import { ScreenSurface } from "../src/capabilities/screen_surface.ts";
import { BackgroundSession } from "../src/protocol/background_session.ts";
import { session } from "./support/session.ts";

function regionPacket() {
  // 2880x1620 canvas, sequence 12 over 11, 40x40 at (100,64).
  return Uint8Array.from([
    16,0,1,3,11,64,6,84,0,0,0,12, 0,0,0,11,0,100,0,64,0,40,0,40,
    137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82,0,0,0,40,0,0,0,40,
  ]);
}

test("regional PNG validates cropped bounds, dimensions, payload offset and encoding", () => {
  const bytes = regionPacket();
  const frame = decodeScreenFrame(bytes)!;
  assert.deepEqual(frame.region, { base:11, x:100, y:64, width:40, height:40 });
  assert.equal(frame.width,2880);
  assert.equal(frame.seq,12);
  assert.deepEqual(frame.jpegBytes,bytes.subarray(24));
  for (const [index,value] of [[3,2],[3,7],[16,255],[18,255],[21,0],[23,0],[24,0],[36,0],[43,12],[47,10]]) {
    const altered = bytes.slice();
    altered[index] = value;
    assert.equal(decodeScreenFrame(altered),null);
  }
  assert.equal(decodeScreenFrame(bytes.subarray(0,47)),null);
});

test("a missing or changed base returns a negative ACK and never edits the old image", async () => {
  const surface = new ScreenSurface();
  const closed: number[] = [];
  const bitmap = (id: number, width: number, height: number) =>
    ({width, height, close() { closed.push(id); }}) as ImageBitmap;
  const acks: Array<[number,boolean]> = [];
  const decoder = new ScreenDecoder((frame, image) => surface.apply(frame, image),
    async f => bitmap(f.seq,40,40), (seq,ok) => acks.push([seq,ok]));
  const bytes = regionPacket();
  const old = bitmap(5,2880,1620);
  surface.apply({ ...decodeScreenFrame(bytes)!, region: undefined, seq:5 }, old);
  decoder.push(bytes);
  await Promise.resolve();
  assert.equal(surface.image, old);
  assert.deepEqual(acks, [[12,false]]);
  surface.clear();
  decoder.push(bytes.subarray(0,25));
  decoder.push(bytes);
  await Promise.resolve();
  assert.deepEqual(acks, [[12,false],[12,false],[12,false]]);
  assert.deepEqual(closed,[12,5,12]);
  assert.equal(surface.image,null);
});

test("a stopped worker rejects pending file exchanges and stale frames without reconnecting twice", async () => {
  const sent: string[] = [];
  const mock = {
    onmessage: null as null | ((event: {data: unknown}) => void),
    postMessage(data: {type:string}) { sent.push(data.type); },
    terminate() { sent.push("terminate"); },
  };
  const saved = session();
  const remote = new BackgroundSession(mock as unknown as Worker, saved.pairing, "simd", {
    type:"verified", access:"transfer", hostPlatform:"windows", deviceLabel:"New label",
    hostFingerprint:"AABB·CCDD·EEFF·0000",
  });
  saved.close();
  assert.equal(remote.access,"transfer");
  assert.equal(remote.deviceLabel,"New label");
  assert.equal(remote.hostFingerprint,"AABB·CCDD·EEFF·0000");
  assert.throws(() => JSON.stringify(remote), /ephemeral_session/);
  const events: string[] = [];
  const handlers = { open:()=>events.push("open"), frame:()=>events.push("frame"),
    close:()=>events.push("close"), error:()=>events.push("error") };
  remote.connect(handlers);
  assert.throws(()=>remote.connect(handlers), /session_unavailable/);
  mock.onmessage!({data:{type:"open"}});
  const pending = remote.beginExchange("POST","/api/files/download");
  remote.close();
  remote.close();
  assert.equal(remote.signal.aborted,true);
  mock.onmessage!({data:{type:"frame",kind:2,payload:regionPacket()}});
  await assert.rejects(pending,/session_closed/);
  await assert.rejects(remote.beginExchange("GET","/api/peers"),/session_closed/);
  assert.deepEqual(events,["open","close"]);
  assert.deepEqual(sent,["open","exchange","terminate"]);
});
