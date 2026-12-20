import test from "node:test";
import assert from "node:assert/strict";

import {
  absoluteAxis,
  decodePointerFrame,
  encodePointerFrame,
  POINTER_FRAME_BYTES,
  POINTER_OP,
} from "../src/protocol/frames.ts";

test("desktop absolute frames encode endpoints without wraparound or negative offsets", () => {
  const bytes = encodePointerFrame({ op: POINTER_OP.ABSOLUTE, dx: absoluteAxis(0), dy: absoluteAxis(1), dtMs: 0 });
  assert.deepEqual([...bytes], [3, 0, 0, 127, 255, 0, 0, 0, 0]);
  assert.equal(decodePointerFrame(bytes).dy, 32767);
  assert.equal(absoluteAxis(0.5), 16384);
  assert.equal(absoluteAxis(-0.01), 0);
  assert.throws(() => absoluteAxis(Infinity), RangeError);
  bytes[1] = 255;
  assert.throws(() => decodePointerFrame(bytes), RangeError);
});

test("encodes and decodes 9-byte big-endian PointerFrame matching Rust wire layout", () => {
  const bytes = encodePointerFrame({
    op: POINTER_OP.MOVE,
    dx: -18,
    dy: 42,
    dtMs: 8,
  });

  assert.equal(bytes.byteLength, POINTER_FRAME_BYTES);
  assert.deepEqual(
    Array.from(bytes),
    [0x01, 0xff, 0xee, 0x00, 0x2a, 0x00, 0x00, 0x00, 0x08],
  );

  const roundTrip = decodePointerFrame(bytes);
  assert.deepEqual(roundTrip, {
    op: POINTER_OP.MOVE,
    dx: -18,
    dy: 42,
    dtMs: 8,
  });
});
