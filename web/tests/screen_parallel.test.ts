import test from "node:test";
import assert from "node:assert/strict";
import { ScreenDecoder, decodeScreenFrame } from "../src/capabilities/screen.ts";
import { BitmapDecoder } from "../src/capabilities/screen_surface.ts";
import { Diagnostics } from "../src/capabilities/diagnostics.ts";

function packet(seq: number, type = 3, width = 2880, height = 1620) {
  const bytes = new Uint8Array(80).subarray(9);
  const view = new DataView(bytes.buffer, bytes.byteOffset);
  bytes.set([16, 0, 1, type === 0 ? 0 : 1]);
  view.setUint16(4, width);
  view.setUint16(6, height);
  view.setUint32(8, seq);
  bytes[12 + 25] = type;
  return bytes;
}

function controlled(overlap = true) {
  const pending = new Map<number, (ok: boolean) => void>();
  const drawn: number[] = [], closed: number[] = [], events: string[] = [];
  const acks: Array<[number, boolean]> = [];
  const costs: number[] = [];
  const stats = new Diagnostics();
  stats.count = key => { events.push(key); };
  stats.decoded = (...args) => { costs.push(args[6]?.decryptMs ?? 0); };
  const decoder = new ScreenDecoder(
    frame => drawn.push(frame.seq),
    ({ seq }) => new Promise<ImageBitmap>((resolve, reject) => {
      pending.set(seq, ok => {
        pending.delete(seq);
        if (ok) resolve({ close: () => closed.push(seq) } as ImageBitmap);
        else reject(new Error("invalid image"));
      });
    }),
    (seq, ok) => acks.push([seq, ok]), stats, () => overlap,
  );
  return { decoder, drawn, closed, acks, events, costs,
    outstanding: () => [...pending.keys()],
    async finish(seq: number, ok = true) {
      pending.get(seq)!(ok);
      await Promise.resolve();
    },
  };
}

test("overlapping Retina palettes have two decodes and one latest queued packet", async () => {
  const t = controlled();
  for (const seq of [1, 2, 3, 4]) t.decoder.push(packet(seq), seq + 0.5);
  assert.deepEqual(t.outstanding(), [1, 2]);
  await t.finish(2);
  assert.deepEqual(t.outstanding(), [1, 4]);
  await t.finish(1);
  await t.finish(4);
  assert.deepEqual(t.drawn, [2, 4]);
  assert.deepEqual(t.costs, [2.5, 4.5]);
  assert.deepEqual(t.acks, [[2, true], [4, true]]);
  assert.deepEqual(t.closed, [1]);
  assert.deepEqual(t.events, ["parallelDecodes", "skipped", "parallelDecodes", "skipped"]);
});

test("in-order decodes make progress and late decodes never roll back across u32 wrap", async () => {
  const t = controlled();
  for (const seq of [0xfffffffe, 0xffffffff, 0]) t.decoder.push(packet(seq));
  await t.finish(0xfffffffe);
  await t.finish(0);
  await t.finish(0xffffffff);
  t.decoder.push(packet(1));
  await t.finish(1, false);
  t.decoder.push(packet(1, 0));
  await t.finish(1);
  assert.deepEqual(t.drawn, [0xfffffffe, 0, 1]);
  assert.deepEqual(t.closed, [0xffffffff]);
  assert.deepEqual(t.acks, [[0xfffffffe, true], [0, true], [1, false], [1, true]]);
});

test("switching desktops invalidates both slots and their ACKs without blocking the new desktop", async () => {
  const t = controlled();
  for (const seq of [1, 2, 3]) t.decoder.push(packet(seq));
  t.decoder.clear();
  t.decoder.push(packet(4));
  await t.finish(1);
  await t.finish(2);
  assert.deepEqual(t.outstanding(), [4]);
  await t.finish(4);
  assert.deepEqual(t.acks, [[4, true]]);
  assert.deepEqual(t.drawn, [4]);
  assert.deepEqual(t.closed, [1, 2]);
});

test("touch JPEG and small palettes overlap even at 720p and suppress late frames", async () => {
  for (const [width, height] of [[2800,1575], [2560,1440], [1920,1080], [1280,720]]) {
    for (const [first, second] of [[0,0], [0,3], [3,0], [3,3]]) {
      const t = controlled();
      t.decoder.push(packet(1, first, width, height));
      t.decoder.push(packet(2, second, width, height));
      assert.deepEqual(t.outstanding(), [1, 2]);
      await t.finish(2);
      await t.finish(1);
      assert.deepEqual(t.acks, [[2, true]]);
      assert.deepEqual(t.drawn, [2]);
      assert.deepEqual(t.closed, [1]);
      assert.deepEqual(t.events, ["parallelDecodes", "skipped"]);
    }
  }
});

test("true-colour refreshes, detail and regions serialize on both sides", async () => {
  const region = packet(2);
  region.set([3], 3);
  region.set([0,0,0,1,0,8,0,4,0,40,0,40,
    137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82,0,0,0,40,0,0,0,40,8,3], 12);
  assert.ok(decodeScreenFrame(region)?.region);
  const detail = packet(2, 3, 3840, 2160);
  detail[3] = 5;
  const header = new DataView(detail.buffer, detail.byteOffset);
  [10, 20, 1120, 704, 480, 270].forEach((value, i) => header.setUint16(12 + 2 * i, value));
  detail.set(region.subarray(24), 24);
  header.setUint32(40, 1120);
  header.setUint32(44, 974);
  assert.ok(decodeScreenFrame(detail)?.detail);
  const jpegDetail = detail.slice();
  jpegDetail[3] = 4;
  jpegDetail.set([0xff,0xd8,0xff,0xc0,0,8,8,3,206,4,96,1], 24);
  assert.ok(decodeScreenFrame(jpegDetail)?.detail);
  for (const barrier of [packet(2, 2), region, detail, jpegDetail]) {
    const t = controlled();
    t.decoder.push(packet(1, 0));
    t.decoder.push(barrier);
    assert.deepEqual(t.outstanding(), [1]);
    await t.finish(1);
    t.decoder.push(packet(3));
    assert.deepEqual(t.outstanding(), [2]);
    await t.finish(2);
    await t.finish(3);
    assert.deepEqual(t.drawn, [1, 2, 3]);
    assert.deepEqual(t.events, []);
  }
  const serial = controlled(false);
  serial.decoder.push(packet(1));
  serial.decoder.push(packet(2));
  assert.deepEqual(serial.outstanding(), [1]);
  await serial.finish(1);
  await serial.finish(2);
  assert.deepEqual(serial.drawn, [1, 2]);
});

test("bitmap workers start lazily, fail independently and cancel without a page retry", async t => {
  const workers: MockWorker[] = [];
  class MockWorker {
    onmessage?: (ev: { data: ImageBitmap | null }) => void;
    stopped = false;
    constructor() { workers.push(this); }
    postMessage(data: Blob) { assert.equal(data.type, "image/png"); }
    terminate() { this.stopped = true; }
  }
  let retries = 0;
  const decoded = {} as ImageBitmap;
  const pageImage = {} as ImageBitmap;
  for (const [key, value] of [
    ["Worker", MockWorker],
    ["createImageBitmap", async () => { retries++; return pageImage; }],
  ] as const) {
    const original = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => {
      if (original) Object.defineProperty(globalThis, key, original);
      else Reflect.deleteProperty(globalThis, key);
    });
  }
  const frame = decodeScreenFrame(packet(1))!;
  const decoder = new BitmapDecoder();
  assert.equal(decoder.workers, 0);
  const first = decoder.decode(frame);
  assert.equal(decoder.workers, 1);
  assert.equal(decoder.canOverlap, true);
  const second = decoder.decode(frame);
  assert.equal(decoder.workers, 2);
  await assert.rejects(decoder.decode(frame), /busy/);
  workers[1].onmessage!({ data: null });
  assert.equal(await second, pageImage);
  assert.equal(decoder.canOverlap, false);
  assert.equal(decoder.workers, 1);
  workers[0].onmessage!({ data: decoded });
  assert.equal(await first, decoded);
  decoder.clear();

  const fresh = new BitmapDecoder(true);
  const inflight = [fresh.decode(frame), fresh.decode(frame)];
  fresh.clear();
  await Promise.all(inflight.map(result => assert.rejects(result, /worker_decode_failed/)));
  assert.ok(workers.every(worker => worker.stopped));
  assert.equal(fresh.workers, 0);
  assert.equal(retries, 1);
});
