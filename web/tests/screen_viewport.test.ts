import test from "node:test";
import assert from "node:assert/strict";

import {
  buildNormDragCommand,
  buildNormMoveCommand,
  buildNormTapCommand,
  buildProbeCaretCommand,
  buildScreenSubscribeCommand,
  coverZoom,
  decodeScreenFrame,
  DirectTouchGestureEngine,
  FullscreenStateController,
  nativeScreenViewport,
  parseCaretProbe,
  physicalDeltaToLogical,
  resolveEffectiveRotation,
  resolveStageDeviceSize,
  SCREEN_FRAME_OPCODE,
  SCREEN_QUALITY_OPTIONS,
  ScreenMiniKbState,
  ScreenViewportTransform,
  snapRectToDevicePixels,
  sourcePixelZoom,
  VisualViewportTracker,
} from "../src/capabilities/screen.ts";

test("1:1 pixels requests an unscaled frame and maps physical pixels exactly on a Retina display", () => {
  const viewer = { desktop: true, macSafari: false };
  const target = { width: 2880, height: 1806, stretch: true };
  assert.deepEqual(buildScreenSubscribeCommand("s", "pixel", 0, target, viewer).args,
    { preset: "native", display: "0", flow: "ack", cursor: "local", still: "png" });
  assert.equal(sourcePixelZoom(2880, 1806, 3840, 2160), 4 / 3);
  assert.equal(sourcePixelZoom(0, 1806, 3840, 2160), 1);
  for (const [w, h] of [[3840, 2160], [1920, 1080], [2160, 3840], [2800, 1575]]) {
    const view = new ScreenViewportTransform();
    view.zoom = sourcePixelZoom(2880, 1806, w, h);
    const rect = view.computeImageRect(1440, 903, w, h);
    const pixels = snapRectToDevicePixels(rect, 1440, 903, 2880, 1806);
    assert.equal(pixels.width, w);
    assert.equal(pixels.height, h);
    assert.ok(Number.isInteger(pixels.left) && Number.isInteger(pixels.top));
    assert.deepEqual(view.clientToNormalized(720, 451.5, 1440, 903, w, h), { x: 0.5, y: 0.5 });
  }
});

test("a one-row Retina height discrepancy keeps 1929x1085 native pixels without hiding edges", () => {
  const transform = new ScreenViewportTransform();
  const source = { width: 1929, height: 1085 };
  const rect = transform.computeImageRect(1414, 543, 1929, 1085);
  const projected = snapRectToDevicePixels(rect, 1414, 543, 2828, 1086);
  assert.equal(projected.width, 1931);
  const exact = snapRectToDevicePixels(rect, 1414, 543, 2828, 1086, source);
  assert.deepEqual(exact, {left: projected.left + 1, top: 0, ...source});
  for (const width of [1920, 1933]) {
    assert.deepEqual(snapRectToDevicePixels(rect, 1414, 543, 2828, 1086, {...source, width}), projected);
  }
});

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
    ["native", "pixel", "auto", "hd", "balanced", "eco"],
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

test("screen subscribe enables ack flow control and decoder acks active frames only", async () => {
  assert.deepEqual(buildScreenSubscribeCommand("s1", "native", 1), {
    id: "s1",
    cap: "screen",
    action: "subscribe",
    args: { preset: "native", display: "1", flow: "ack" },
  });
  assert.deepEqual(
    buildScreenSubscribeCommand("s2", "native", 0, {
      width: 2800,
      height: 1840,
      stretch: true,
    }),
    {
      id: "s2",
      cap: "screen",
      action: "subscribe",
      args: { preset: "native", display: "0", flow: "ack", vw: "2800", vh: "1840", fit: "stretch" },
    },
  );

  const { ScreenDecoder } = await import("../src/capabilities/screen.ts");
  const acked: number[] = [];
  const release: Array<() => void> = [];
  const decoder = new ScreenDecoder(
    () => {},
    frame => new Promise<ImageBitmap>((resolve, reject) => {
      release.push(() => {
        if (frame.seq === 2) reject(new Error("corrupt"));
        else resolve({ close: () => {} } as ImageBitmap);
      });
    }),
    seq => acked.push(seq),
  );
  const frame = (seq: number) => new Uint8Array([16,0,1,0,0,1,0,1,0,0,0,seq,255,216,255,217]);
  decoder.push(frame(1));
  decoder.push(frame(2));
  release.shift()!();
  await Promise.resolve();
  await Promise.resolve();
  release.shift()!();
  await Promise.resolve();
  await Promise.resolve();
  assert.deepEqual(acked, [1, 2]);
});

test("snaps 4K desktop on 2800x1840 tablet to integer physical pixels and toggles full-screen stretchFill", () => {
  const transform = new ScreenViewportTransform();
  // Tablet physical screen: 2800x1840, dpr = 2.5 -> CSS viewport: 1120x736
  const cssW = 1120;
  const cssH = 736;
  const devW = 2800;
  const devH = 1840;

  // Aspect-preserving default snaps cleanly to integer physical pixels (no 132.5 half-pixel blur).
  const fitCss = transform.computeImageRect(cssW, cssH, 3840, 2160);
  const fitDev = snapRectToDevicePixels(fitCss, cssW, cssH, devW, devH);
  assert.deepEqual(fitDev, { left: 0, top: 133, width: 2800, height: 1575 });

  // Toggling `铺满` (`stretchFill`) fills the entire 2800x1840 tablet screen with zero black bars
  // and maps corners and center accurately to normalized [0..1] desktop coordinates.
  assert.equal(transform.toggleStretchOrResetZoom(), true);
  assert.equal(transform.stretchFill, true);
  const fillCss = transform.computeImageRect(cssW, cssH, 3840, 2160);
  const fillDev = snapRectToDevicePixels(fillCss, cssW, cssH, devW, devH);
  assert.deepEqual(fillDev, { left: 0, top: 0, width: 2800, height: 1840 });
  assert.deepEqual(transform.clientToNormalized(0, 0, cssW, cssH, 3840, 2160), { x: 0, y: 0 });
  assert.deepEqual(transform.clientToNormalized(cssW / 2, cssH / 2, cssW, cssH, 3840, 2160), {
    x: 0.5,
    y: 0.5,
  });
  assert.deepEqual(transform.clientToNormalized(cssW, cssH, cssW, cssH, 3840, 2160), { x: 1, y: 1 });

  // When pinched-zoomed in, tapping resets zoom back to 100% first while keeping stretchFill;
  // tapping again returns to aspect-preserving mode.
  transform.applyPinchAndPan(1.8, 20, -15, cssW, cssH, 3840, 2160);
  assert.equal(transform.toggleStretchOrResetZoom(), true);
  assert.equal(transform.zoom, 1);
  assert.equal(transform.stretchFill, true);
  assert.equal(transform.toggleStretchOrResetZoom(), false);
  assert.equal(transform.stretchFill, false);

  // Fractional DPR rounding tolerance keeps hardware devicePixelContentBoxSize (2800 vs 2799),
  // while rejecting stale portrait dimensions (1280x2592) right after rotating to landscape (2772x1280).
  assert.deepEqual(resolveStageDeviceSize(1244, 818, 2.25, 2800, 1840), {
    devW: 2800,
    devH: 1840,
  });
  assert.deepEqual(resolveStageDeviceSize(924, 427, 3, 1280, 2592), {
    devW: 2772,
    devH: 1281,
  });
});

test("the tablet can fill both bars at natural aspect, pan to either edge and request matching pixels", () => {
  const transform = new ScreenViewportTransform();
  const viewport = [1120, 736, 2800, 1575] as const;
  const factor = coverZoom(...viewport);
  assert.equal(Math.round(factor * 100), 117);
  assert.equal(coverZoom(736, 1120, 1575, 2800), factor);
  transform.zoom = factor;
  const rect = transform.computeImageRect(...viewport);
  assert.ok(Math.abs(rect.height - 736) < 1e-9);
  assert.equal(Math.round(rect.width * 2.5), 3271);
  assert.equal(transform.stretchFill, false);
  assert.deepEqual(nativeScreenViewport(2800, 1840, factor, false), {
    width: 3271, height: 2150, stretch: false,
  });
  // The Host fits that window to 16:9. The returned bitmap needs no second resize.
  const refit = transform.computeImageRect(1120, 736, 3271, 1840);
  const rendered = snapRectToDevicePixels(refit, 1120, 736, 2800, 1840);
  assert.equal(rendered.width, 3271);
  assert.equal(rendered.height, 1840);
  transform.applyPinchAndPan(1, 1000, 0, ...viewport);
  assert.equal(transform.clientToNormalized(0, 368, ...viewport)?.x, 0);
  transform.applyPinchAndPan(1, -1000, 0, ...viewport);
  assert.equal(transform.clientToNormalized(1120, 368, ...viewport)?.x, 1);
  assert.equal(transform.toggleStretchOrResetZoom(), false);
  assert.equal(transform.zoom, 1);
  assert.equal(transform.clientToNormalized(300, 51, ...viewport), null);
  assert.equal(nativeScreenViewport(2800, 1840, 2, false), undefined);
});

test("direct-touch engine scrolls on immediate 1-finger swipe and drags only after long-press or double-tap", () => {
  const engine = new DirectTouchGestureEngine();
  const toNorm = (x: number, y: number) => ({
    x: Math.max(0, Math.min(1, x / 1000)),
    y: Math.max(0, Math.min(1, y / 600)),
  });

  assert.deepEqual(buildNormMoveCommand("m1", 0.5, 0.25), {
    id: "m1",
    cap: "pointer",
    action: "move_norm",
    args: { x: "0.5000", y: "0.2500" },
  });

  // 1. Immediate downward finger swipe ("下滑") moves cursor to touch point and scrolls up (+dy) without dragging.
  assert.deepEqual(engine.onPointerDown(1, 500, 200, "touch", 100, toNorm), []);
  const swipeDown = engine.onPointerMove(1, 500, 240, 140, 0, 1, true, toNorm);
  assert.equal(swipeDown.length, 2);
  assert.deepEqual(swipeDown[0], { kind: "move_norm", normX: 0.5, normY: 200 / 600 });
  assert.equal(swipeDown[1]?.kind, "scroll");
  if (swipeDown[1]?.kind === "scroll") {
    assert.ok(swipeDown[1].dy > 0, "downward touch swipe scrolls content down (+dy)");
  }
  assert.deepEqual(engine.onPointerUp(1, 500, 240, false, 180, toNorm), []);

  // 2. Stationary hold >= 260ms + move triggers left-button desktop drag (start -> move -> end).
  engine.onPointerDown(2, 300, 300, "touch", 500, toNorm);
  assert.equal(engine.onDragHoldTimer(), true);
  const dragMove = engine.onPointerMove(2, 340, 330, 800, 0, 1, true, toNorm);
  assert.deepEqual(dragMove, [
    { kind: "drag", phase: "start", normX: 0.3, normY: 0.5 },
    { kind: "drag", phase: "move", normX: 0.34, normY: 0.55 },
  ]);
  assert.deepEqual(engine.onPointerUp(2, 340, 330, false, 840, toNorm), [
    { kind: "drag", phase: "end", normX: 0.34, normY: 0.55 },
  ]);

  // 3. Single tap followed immediately by 2nd touch + slide triggers double-tap drag without waiting 260ms.
  engine.onPointerDown(3, 400, 300, "touch", 1200, toNorm);
  assert.deepEqual(engine.onPointerUp(3, 400, 300, false, 1280, toNorm), [
    { kind: "tap", normX: 0.4, normY: 0.5, button: "left", clicks: 1 },
  ]);
  engine.onPointerDown(4, 402, 302, "touch", 1400, toNorm);
  const dblDrag = engine.onPointerMove(4, 450, 302, 1440, 0, 1, true, toNorm);
  assert.equal(dblDrag[0]?.kind, "drag");
  assert.equal(dblDrag[0]?.kind === "drag" && dblDrag[0].phase, "start");
  assert.deepEqual(engine.onPointerUp(4, 450, 302, false, 1500, toNorm), [
    { kind: "drag", phase: "end", normX: 0.45, normY: 302 / 600 },
  ]);
});

test("auto-reveals bottom input bar on desktop caret and pans viewport immediately when IME pops up", () => {
  assert.deepEqual(buildProbeCaretCommand("p1"), {
    id: "p1",
    cap: "pointer",
    action: "probe_caret",
    args: {},
  });
  assert.deepEqual(parseCaretProbe('{"active":true,"x":0.35,"y":0.92}'), {
    active: true,
    x: 0.35,
    y: 0.92,
  });

  // 1. Auto-show input bar on text caret, keep open while typing draft, auto-hide on non-text click when idle.
  const kbState = new ScreenMiniKbState();
  assert.equal(kbState.onCaretProbe(true, false), true);
  assert.equal(kbState.autoShown, true);
  assert.equal(kbState.onCaretProbe(false, true), true, "preserve bar while user draft is active");
  assert.equal(kbState.onCaretProbe(false, false), false, "auto-hide on non-text click when idle");
  assert.equal(kbState.toggleManual(), true);
  assert.equal(kbState.onCaretProbe(false, false), true, "manual pin stays visible until closed");
  kbState.close();
  assert.equal(kbState.visible, false);

  // 2. VisualViewportTracker detects soft keyboard across Fullscreen (overlays) and resizes-content,
  //    without false-triggering on desktop resize or portrait<->landscape rotation.
  const vv = new VisualViewportTracker();
  assert.equal(vv.update(1120, 736, 0, 0, 1120, 736, false, 0).keyboardOpen, false);
  // Desktop window resized vertically without focused input -> NOT a soft keyboard
  assert.equal(vv.update(1120, 600, 0, 0, 1120, 600, false, 100).keyboardOpen, false);
  // Regression: entering fullscreen (1244x818) then exiting fullscreen (1244x708, -110px from Edge tab/URL bar)
  // must NEVER mistake browser chrome restoration for a soft keyboard or hide `.tabbar`!
  vv.resetBaseline();
  assert.equal(vv.update(1244, 818, 0, 0, 1244, 818, false, 150).keyboardOpen, false);
  assert.equal(vv.update(1244, 708, 0, 0, 1244, 708, false, 180).keyboardOpen, false);
  vv.resetBaseline();
  // Restore full tablet height, then user taps input and soft keyboard opens in Fullscreen (layoutH=736, vvHeight=360)
  vv.update(1120, 736, 0, 0, 1120, 736, false, 200);
  assert.equal(vv.update(1120, 736, 0, 0, 1120, 360, true, 260).keyboardOpen, true);
  // Android system chevron hides soft keyboard while input still holds focus
  assert.equal(vv.update(1120, 736, 0, 0, 1120, 736, true, 400).keyboardOpen, false);
  // Rotate device to portrait (736x1120) -> resets baseline cleanly
  assert.equal(vv.update(736, 1120, 0, 0, 736, 1120, false, 500).keyboardOpen, false);

  // 3. ScreenViewportTransform immediately pans camera to clicked cursor when IME pops up,
  //    preserving full crisp tablet width without squashing or shrinking to a postage stamp.
  const transform = new ScreenViewportTransform(true); // `铺满` mode on 1120x736 tablet
  transform.computeImageRect(1120, 736, 3840, 2160);

  // Click bottom input box (e.g. WeChat at normY = 0.92), then IME pops up leaving 1120x360 stage:
  transform.setKeyboardFocus(0.5, 0.92);
  transform.setKeyboardOpen(true);
  const bottomFocusRect = transform.computeImageRect(1120, 360, 3840, 2160);
  assert.equal(bottomFocusRect.width, 1120, "must preserve full readable desktop width");
  assert.equal(bottomFocusRect.height, 736, "must not squash desktop vertically when keyboard opens");
  assert.equal(bottomFocusRect.top, 360 - 736, "pans bottom of desktop flush above input bar");
  const bottomTap = transform.clientToNormalized(560, 360 - 59, 1120, 360, 3840, 2160);
  assert.ok(bottomTap && Math.abs(bottomTap.y - 0.92) < 0.01);

  // Click top URL bar (normY = 0.06) while keyboard is open -> pans top of desktop into view:
  transform.setKeyboardFocus(0.3, 0.06);
  const topFocusRect = transform.computeImageRect(1120, 360, 3840, 2160);
  assert.equal(topFocusRect.top, 0, "pans top of desktop into visible area above keyboard");

  // Dismissing IME keyboard restores full unobstructed view:
  transform.setKeyboardOpen(false);
  const restored = transform.computeImageRect(1120, 736, 3840, 2160);
  assert.deepEqual(restored, { left: 0, top: 0, width: 1120, height: 736 });

  // 4. Punch-hole phone regression (REDMI K80 Ultra 853x394 -> 806x119):
  //    Android 17 landscape fullscreen insets width by 47px for the camera cutout
  //    at the exact moment the IME opens. Must still detect keyboardOpen and preserve
  //    full landscape desktop scale instead of shrinking to a tiny thumbnail.
  const phoneVv = new VisualViewportTracker();
  assert.equal(phoneVv.update(853, 394, 0, 0, 853, 394, false, 0).keyboardOpen, false);
  const phoneKbSnap = phoneVv.update(806, 119, 0, 0, 806, 119, true, 80);
  assert.equal(phoneKbSnap.keyboardOpen, true, "47px cutout side inset during IME must not reset baselineH");
  // Real orientation flip to portrait (394x366) while typing still resets cleanly:
  assert.equal(phoneVv.update(394, 366, 0, 0, 394, 366, true, 200).keyboardOpen, false);

  const phoneTransform = new ScreenViewportTransform(false);
  const fullLandscape = phoneTransform.computeImageRect(853, 394, 2880, 1864);
  phoneTransform.setKeyboardFocus(0.5, 0.85);
  phoneTransform.setKeyboardOpen(true);
  const kbLandscape = phoneTransform.computeImageRect(806, 79, 2880, 1864);
  assert.equal(Math.round(kbLandscape.width), Math.round(fullLandscape.width), "must preserve full landscape desktop width across 47px cutout inset");
  assert.equal(Math.round(kbLandscape.height), 394, "must preserve full 394px landscape desktop height");
});
