import test from "node:test";
import assert from "node:assert/strict";
import { wheelPinchScale } from "../src/capabilities/screen_gestures.ts";
import {
  DirectTouchGestureEngine,
  DIRECT_TOUCH_DRAG_HOLD_MS,
  ScreenViewportTransform,
} from "../src/capabilities/screen.ts";

test("trackpad zoom preserves subpixel wheel motion, reverses cleanly and clamps extreme input", () => {
  assert.ok(wheelPinchScale(-0.2, 0) > 1);
  assert.ok(wheelPinchScale(0.2, 0) < 1);
  assert.equal(wheelPinchScale(1, 1), wheelPinchScale(16, 0));
  assert.equal(wheelPinchScale(-1, 2), Math.E);
  assert.equal(wheelPinchScale(-4000, 0), 4);
  assert.equal(wheelPinchScale(Infinity, 0), 1);
  const view = new ScreenViewportTransform();
  const zoom = (delta: number) => view.applyPinchAndPan(wheelPinchScale(delta, 0), 0, 0,
    1440, 903, 2880, 1620, { x: 360, y: 451.5 });
  for (let i = 0; i < 10; i++) zoom(-5);
  assert.ok(Math.abs(view.zoom - Math.exp(0.5)) < 0.000001);
  assert.ok(Math.abs(view.clientToNormalized(360, 451.5, 1440, 903, 2880, 1620)!.x - 0.25) < 1e-6);
  for (let i = 0; i < 10; i++) zoom(5);
  assert.ok(Math.abs(view.zoom - 1) < 1e-6);
});

test("a Retina mouse reaches the hidden taskbar without making black bars clickable", () => {
  const transform = new ScreenViewportTransform();
  const point = (y: number, mouse?: "hover" | "exit") =>
    transform.physicalClientToNormalized(720, y, 1440, 903, 2880, 1620, 0, mouse);
  assert.deepEqual(point(855, "hover"), {x: 0.5, y: 1});
  assert.ok(point(855)!.y < 1);
  assert.equal(point(866, "hover"), null);
  assert.equal(point(866), null);
  assert.deepEqual(point(866, "exit"), {x: 0.5, y: 1});
  assert.deepEqual(point(44, "exit"), {x: 0.5, y: 0});
  assert.deepEqual(transform.physicalClientToNormalized(47, 720, 903, 1440, 2880, 1620, 90, "hover"), {x: 0.5, y: 1});
  transform.applyPinchAndPan(2, 0, 0, 1440, 903, 2880, 1620);
  assert.ok(point(903, "hover")!.y < 1);
  assert.deepEqual(point(2000, "exit"), point(903));
  const stretch = new ScreenViewportTransform(true);
  assert.deepEqual(stretch.clientToNormalized(1439, 902, 1440, 903, 1920, 1080, "hover"), {x: 1, y: 1});
});

function setup() {
  const engine = new DirectTouchGestureEngine();
  const norm = (x: number, y: number) =>
    x >= 0 && x <= 1000 && y >= 0 && y <= 600 ? { x: x / 1000, y: y / 600 } : null;
  const down = (id: number, x: number, y: number, t: number, type = "touch") =>
    engine.onPointerDown(id, x, y, type, t, norm);
  const move = (id: number, x: number, y: number, t: number, zoom = 1) =>
    engine.onPointerMove(id, x, y, t, 0, zoom, true, norm);
  const up = (id: number, x: number, y: number, t: number, cancelled = false) =>
    engine.onPointerUp(id, x, y, cancelled, t, norm);
  return { engine, down, move, up };
}

test("a long hold never clicks, even when a timer is late or the finger trembles", () => {
  for (const duration of [DIRECT_TOUCH_DRAG_HOLD_MS, 310, 420, 560, 2400]) {
    const { engine, down, move, up } = setup();
    down(1, 100, 300, 0);
    for (let t = 10; t < duration; t += 10) {
      assert.deepEqual(move(1, t % 20 ? 102 : 98, 301, t), []);
    }
    assert.equal(engine.onDragHoldTimer(), true);
    assert.deepEqual(up(1, 100, 300, duration), []);
    assert.deepEqual(up(1, 100, 300, duration + 5), []);
    down(2, 100, 300, 4000);
    assert.deepEqual(up(2, 100, 300, 4000 + duration), []);
  }
});

test("a slow drag starts at the original contact after an unlimited hold, even when zoomed", () => {
  for (const zoom of [1, 1.2, 3]) {
    const { down, move, up } = setup();
    down(1, 100, 300, 100);
    for (let i = 1; i < 100; i++) {
      assert.deepEqual(move(1, 100 + (i % 3) - 1, 300, 100 + i * 10, zoom), []);
    }
    assert.deepEqual(move(1, 106, 300, 1100, zoom), [
      { kind: "drag", phase: "start", normX: 0.1, normY: 0.5 },
      { kind: "drag", phase: "move", normX: 0.106, normY: 0.5 },
    ]);
    assert.deepEqual(move(1, 173, 300, 1450, zoom), [
      { kind: "drag", phase: "move", normX: 0.173, normY: 0.5 },
    ]);
    assert.deepEqual(up(1, 200, 300, 1480), [
      { kind: "drag", phase: "end", normX: 0.2, normY: 0.5 },
    ]);
  }
});

test("cancellation, a second finger and leaving the frame release only at the last valid location", () => {
  for (const reason of ["cancel", "outside", "second", "reset"]) {
    const { engine, down, move, up } = setup();
    down(1, 100, 300, 0);
    move(1, 200, 300, 750);
    assert.deepEqual(move(1, 1200, 300, 850), []);
    const end = reason === "cancel" ? up(1, 0, 0, 950, true)
      : reason === "outside" ? up(1, 1200, 300, 950)
      : reason === "second" ? down(2, 650, 250, 950)
      : engine.cancel();
    assert.deepEqual(end, [{ kind: "drag", phase: "end", normX: 0.2, normY: 0.5 }]);
    assert.deepEqual(up(1, 0, 0, 960), []);
    assert.deepEqual(up(2, 650, 250, 970), []);
    assert.deepEqual(engine.cancel(), []);
    assert.equal(engine.onDragHoldTimer(), false);
    down(3, 400, 300, 1020);
    assert.deepEqual(up(3, 400, 300, 1100), [
      { kind: "tap", button: "left", clicks: 1, normX: 0.4, normY: 0.5 },
    ]);
  }
});

test("two short stationary touches right-click once at the first contact, in either lift order", () => {
  for (const first of [1, 2]) {
    const { down, move, up } = setup();
    down(1, 300, 300, 0);
    down(2, 500, 300, 42);
    assert.deepEqual(move(1, 301, 300, 58), []);
    assert.deepEqual(move(2, 501, 299, 65), []);
    assert.deepEqual(up(first, first === 1 ? 300 : 500, 300, 100), []);
    assert.deepEqual(up(3 - first, first === 1 ? 500 : 300, 300, 119), [
      { kind: "tap", button: "right", clicks: 1, normX: 0.3, normY: 0.5 },
    ]);
  }
});

test("pinch, cancelled touch, extra fingers, or a prolonged two-finger hold never right-click", () => {
  for (const action of ["pinch", "cancel", "third", "delay", "drift", "pan", "late"]) {
    const { down, move, up } = setup();
    down(1, 150, 300, 0);
    if (action === "pan") move(1, 150, 355, 25, 2);
    down(2, 250, 300, 35);
    if (action === "pinch") {
      const result = move(2, 350, 300, 50);
      assert.equal(result[0]?.kind, "pinch_pan");
      assert.deepEqual(move(2, 250, 300, 75).map(item => item.kind), ["pinch_pan"]);
    }
    if (action === "third") {
      down(3, 450, 300, 70);
      assert.deepEqual(up(3, 450, 300, 80), []);
    }
    assert.deepEqual(up(2, 250, 300, 110, action === "cancel"), []);
    if (action === "drift") move(1, 210, 300, 120);
    assert.deepEqual(up(1, action === "late" ? 220 : 150, 300, action === "delay" ? 550 : 130), []);
  }
});

test("a drag never starts from a black bar and mouse buttons do not need a touch hold", () => {
  const { engine, down, move, up } = setup();
  down(1, 500, -12, 0);
  assert.equal(engine.onDragHoldTimer(), false);
  assert.deepEqual(move(1, 500, 60, 800), []);
  assert.deepEqual(up(1, 500, 130, 820), []);
  down(2, 100, 300, 900, "mouse");
  assert.equal(move(2, 105, 300, 910)[0]?.kind, "drag");
  assert.equal(up(2, 105, 300, 945)[0]?.kind, "drag");
});

test("pinching over small off-centre text keeps that text under the fingers", () => {
  const view = new ScreenViewportTransform();
  const viewport = [1120, 736, 2800, 1575] as const;
  const prior = view.clientToNormalized(370, 260, ...viewport)!;
  view.applyPinchAndPan(2, 10, 12, ...viewport, { x: 370, y: 260 });
  const after = view.clientToNormalized(380, 272, ...viewport)!;
  assert.ok(Math.abs(prior.x - after.x) < 1e-9);
  assert.ok(Math.abs(prior.y - after.y) < 1e-9);
});
