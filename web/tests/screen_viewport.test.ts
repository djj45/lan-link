import test from "node:test";
import assert from "node:assert/strict";

import {
  buildNormDragCommand,
  buildNormTapCommand,
  decodeScreenFrame,
  SCREEN_FRAME_OPCODE,
  ScreenViewportTransform,
} from "../src/capabilities/screen.ts";

test("decodes 12-byte big-endian ScreenFrame header and JPEG payload", () => {
  const packet = new Uint8Array([
    SCREEN_FRAME_OPCODE,
    0x00, // displayIndex = 0
    0x02, // displayCount = 2
    0x00, // reserved
    0x05,
    0x50, // width = 1360
    0x03,
    0x74, // height = 884
    0x00,
    0x00,
    0x00,
    0x2a, // seq = 42
    0xff,
    0xd8,
    0xff,
    0xd9, // sample JPEG SOI/EOI markers
  ]);

  const decoded = decodeScreenFrame(packet);
  assert.ok(decoded);
  assert.equal(decoded.displayIndex, 0);
  assert.equal(decoded.displayCount, 2);
  assert.equal(decoded.width, 1360);
  assert.equal(decoded.height, 884);
  assert.equal(decoded.seq, 42);
  assert.deepEqual(Array.from(decoded.jpegBytes), [0xff, 0xd8, 0xff, 0xd9]);
});

test("maps letterboxed and zoomed touches accurately to normalized [0..1] desktop coordinates", () => {
  const transform = new ScreenViewportTransform();
  // Phone container: 400x600 portrait; Desktop stream: 1600x1000 (16:10 -> fitted to 400x250 centered at top=175..425)
  const center = transform.clientToNormalized(200, 300, 400, 600, 1600, 1000);
  assert.ok(center);
  assert.ok(Math.abs(center.x - 0.5) < 1e-4);
  assert.ok(Math.abs(center.y - 0.5) < 1e-4);

  // Far outside letterbox black bars returns null
  assert.equal(transform.clientToNormalized(200, 50, 400, 600, 1600, 1000), null);

  // 2x pinch-zoom centered still maps container center to desktop (0.5, 0.5)
  transform.applyPinchAndPan(2.0, 0, 0, 400, 600, 1600, 1000);
  assert.equal(transform.zoom, 2.0);
  const zoomedCenter = transform.clientToNormalized(200, 300, 400, 600, 1600, 1000);
  assert.ok(zoomedCenter);
  assert.ok(Math.abs(zoomedCenter.x - 0.5) < 1e-4);
  assert.ok(Math.abs(zoomedCenter.y - 0.5) < 1e-4);

  assert.deepEqual(buildNormTapCommand("t1", 0.25, 0.75, "left", 2), {
    id: "t1",
    cap: "pointer",
    action: "tap_norm",
    args: { x: "0.2500", y: "0.7500", button: "left", clicks: "2" },
  });
  assert.deepEqual(buildNormDragCommand("d1", "start", 0.1, 0.2), {
    id: "d1",
    cap: "pointer",
    action: "drag_norm",
    args: { phase: "start", x: "0.1000", y: "0.2000" },
  });
});
