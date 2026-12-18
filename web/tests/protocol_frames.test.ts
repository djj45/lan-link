import test from "node:test";
import assert from "node:assert/strict";

import {
  decodePointerFrame,
  encodePointerFrame,
  POINTER_FRAME_BYTES,
  POINTER_OP,
} from "../src/protocol/frames.ts";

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
