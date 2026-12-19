import test from "node:test";
import assert from "node:assert/strict";

import {
  buildNormDragCommand,
  buildNormTapCommand,
  decodeScreenFrame,
  FullscreenStateController,
  physicalDeltaToLogical,
  resolveEffectiveRotation,
  SCREEN_FRAME_OPCODE,
  SCREEN_QUALITY_OPTIONS,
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

test("projects portrait-locked iPhone fullscreen into 90/270-deg landscape and avoids double-rotating OS landscape", () => {
  // Unlocked phone already in OS landscape (800x400) -> 0 deg
  assert.equal(resolveEffectiveRotation(true, 800, 400, 90), 0);
  // Portrait-locked phone in immersive fullscreen (400x800) -> 90 or 270 deg
  assert.equal(resolveEffectiveRotation(true, 400, 800, 90), 90);
  assert.equal(resolveEffectiveRotation(true, 400, 800, 270), 270);
  // Normal non-immersive mode -> 0 deg
  assert.equal(resolveEffectiveRotation(false, 400, 800, 90), 0);

  const transform = new ScreenViewportTransform();
  // Portrait container 400x800 rotated 90 deg -> logical landscape 800x400!
  // Desktop 1600x800 (2:1) fits 100% edge-to-edge inside 800x400 with ZERO black bars!
  // In 90-deg (notch-left): landscape top-left is physical (px=400, py=0), bottom-right is physical (px=0, py=800)
  const topLeft90 = transform.physicalClientToNormalized(400, 0, 400, 800, 1600, 800, 90);
  const bottomRight90 = transform.physicalClientToNormalized(0, 800, 400, 800, 1600, 800, 90);
  assert.deepEqual(topLeft90, { x: 0, y: 0 });
  assert.deepEqual(bottomRight90, { x: 1, y: 1 });

  // In 270-deg (notch-right): landscape top-left is physical (px=0, py=800), bottom-right is physical (px=400, py=0)
  const topLeft270 = transform.physicalClientToNormalized(0, 800, 400, 800, 1600, 800, 270);
  const bottomRight270 = transform.physicalClientToNormalized(400, 0, 400, 800, 1600, 800, 270);
  assert.deepEqual(topLeft270, { x: 0, y: 0 });
  assert.deepEqual(bottomRight270, { x: 1, y: 1 });

  // Trackpad movement toward charging port in 90-deg (pdy = +20) maps to desktop rightward dx = +20
  assert.deepEqual(physicalDeltaToLogical(0, 20, 90), { dx: 20, dy: 0 });
});

test("Android regression: exiting fullscreen while holding phone in landscape must NOT bounce back into fullscreen on resize", () => {
  const ctrl = new FullscreenStateController();

  // 1. User taps ⛶ 横屏全屏 on Android -> phone locks to landscape (852x393)
  ctrl.enterManual();
  assert.equal(ctrl.immersive, true);
  ctrl.onViewportResize(852, 393, true);
  assert.equal(ctrl.immersive, true);

  // 2. User taps ✕ 退出全屏 while still holding Android phone horizontally:
  //    document.exitFullscreen() restores Chrome address bar -> fires window resize (852x325, still landscape!)
  ctrl.exitManual();
  assert.equal(ctrl.immersive, false);
  const afterExitResize = ctrl.onViewportResize(852, 325, true);
  assert.equal(
    afterExitResize,
    false,
    "resize after manual exit in landscape must NOT trap user back in fullscreen",
  );

  // 3. Opening Android soft keyboard in portrait shrinks innerHeight (393x310) while device orientation is still portrait (false)
  const ctrl2 = new FullscreenStateController();
  assert.equal(
    ctrl2.onViewportResize(393, 310, false),
    false,
    "soft keyboard shrinking portrait height must NOT trigger false landscape fullscreen",
  );
  assert.deepEqual(
    SCREEN_QUALITY_OPTIONS.map((o) => o.key),
    ["native", "hd", "balanced", "eco"],
  );
});

test("a locked desktop or monitor change discards queued and in-flight decoded frames", async () => {
  const { ScreenDecoder } = await import("../src/capabilities/screen.ts");
  const closed: number[] = [];
  const rendered: number[] = [];
  const release: Array<() => void> = [];
  const decoder = new ScreenDecoder(
    frame => rendered.push(frame.seq),
    frame => new Promise<ImageBitmap>(resolve => {
      release.push(() => resolve({ close: () => closed.push(frame.seq) } as ImageBitmap));
    }),
  );
  const frame = (seq: number) => new Uint8Array([16,0,1,0,0,1,0,1,0,0,0,seq,255,216,255,217]);
  decoder.push(frame(1));
  decoder.push(frame(2));
  decoder.clear();
  decoder.push(frame(3));
  release.shift()!();
  await Promise.resolve();
  release.shift()!();
  await Promise.resolve();
  assert.deepEqual(rendered, [3]);
  assert.deepEqual(closed, [1]);
});
