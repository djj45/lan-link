import test from "node:test";
import assert from "node:assert/strict";

import { createDefaultRemoteRegistry } from "../src/capabilities/registry.ts";
import {
  applyPointerAcceleration,
  computeAccelerationGainFromVelocity,
  eventTimeMs,
  TouchpadGestureEngine,
} from "../src/capabilities/touchpad.ts";
import {
  buildImeCommitCommand,
  QUICK_SHORTCUT_PRESETS,
  resolveLiveInputCommit,
  StickyModifierBar,
} from "../src/capabilities/keyboard.ts";
import { DEFAULT_DECK_TILES, formatElapsedTimer } from "../src/capabilities/deck.ts";

import {
  buildClipboardPullCommand,
  buildClipboardPushCommand,
} from "../src/capabilities/clipboard.ts";

test("registers default Remote capabilities and Deck Macro Tiles", () => {
  const registry = createDefaultRemoteRegistry();
  assert.deepEqual(registry.listIds(), [
    "pointer",
    "screen",
    "keyboard",
    "native_keyboard",
    "media",
    "deck",
    "clipboard",
    "files",
    "computers",
    "diagnostics",
  ]);
  assert.ok(DEFAULT_DECK_TILES.length >= 6);
});

test("scales fast touchpad flicks higher per pixel than slow micro-adjustments", () => {
  const slow = applyPointerAcceleration(2, 0, 16);
  const fast = applyPointerAcceleration(40, 0, 8);
  assert.ok(fast.dx / 40 > slow.dx / 2);
});

test("accumulates sub-pixel slow movement without dead-zone loss", () => {
  const engine = new TouchpadGestureEngine({ sensitivity: 0.5 });
  engine.onPointerDown(1, 100, 100, 0);
  // Small 0.6px steps should accumulate into an integer move rather than rounding to 0 forever
  const m1 = engine.onPointerMove(1, 100.6, 100, 16);
  const m2 = engine.onPointerMove(1, 101.2, 100, 32);
  const m3 = engine.onPointerMove(1, 101.8, 100, 48);
  const m4 = engine.onPointerMove(1, 102.6, 100, 64);

  const totalDx = [...m1, ...m2, ...m3, ...m4]
    .filter((e) => e.kind === "move")
    .reduce((acc, e) => acc + e.dx, 0);
  assert.ok(totalDx >= 1, "sub-pixel steps must accumulate to >=1px move");
});

test("distinguishes 2-finger right-click and suppresses post-scroll 1-finger cursor jump", () => {
  const engine = new TouchpadGestureEngine();
  // Two-finger tap with slight 3px thumb jitter
  engine.onPointerDown(1, 50, 50, 100);
  engine.onPointerDown(2, 90, 55, 115);
  engine.onPointerMove(1, 52, 51, 130);
  assert.deepEqual(engine.onPointerUp(2, 160), []);
  assert.deepEqual(engine.onPointerUp(1, 170), [{ kind: "click", button: "right" }]);

  // Two-finger scroll followed by staggered finger lift must NOT emit cursor move
  engine.onPointerDown(1, 50, 50, 300);
  engine.onPointerDown(2, 90, 50, 305);
  const scrollOut = engine.onPointerMove(1, 50, 80, 320);
  assert.equal(scrollOut[0]?.kind, "scroll");
  engine.onPointerUp(2, 340);
  const trailingSingleFingerMove = engine.onPointerMove(1, 75, 95, 355);
  assert.deepEqual(trailingSingleFingerMove, []);
  engine.onPointerUp(1, 365);
});

test("supports double-tap-and-hold (Tap-to-Drag) lifecycle", () => {
  const engine = new TouchpadGestureEngine();
  engine.onPointerDown(1, 10, 10, 100);
  assert.deepEqual(engine.onPointerUp(1, 160), [{ kind: "click", button: "left" }]);

  // Second touch within 280ms engages drag_state: true
  const down2 = engine.onPointerDown(1, 11, 11, 320);
  assert.deepEqual(down2, [{ kind: "drag_state", active: true }]);

  const dragMoves = engine.onPointerMove(1, 45, 45, 340);
  assert.equal(dragMoves[0]?.kind, "move");

  // Lifting releases drag_state: false without emitting a spurious extra click
  assert.deepEqual(engine.onPointerUp(1, 450), [{ kind: "drag_state", active: false }]);
});

test("separates Chinese IME text commit from sticky modifier shortcuts", () => {
  const imeCmd = buildImeCommitCommand("req_1", "局域网秒控");
  assert.deepEqual(imeCmd, {
    id: "req_1",
    cap: "keyboard",
    action: "ime_commit",
    args: { text: "局域网秒控" },
  });

  const bar = new StickyModifierBar();
  bar.toggle("meta");
  bar.toggle("shift");
  const combo = bar.consumeForShortcut("req_2", "4");

  assert.deepEqual(combo, {
    id: "req_2",
    cap: "keyboard",
    action: "shortcut",
    args: { modifiers: "meta,shift", key: "4" },
  });
});

test("suppresses live IME flush while composing Pinyin and converts armed Cmd+letter into shortcut", () => {
  const bar = new StickyModifierBar();

  // Mid-composition Pinyin syllables must never flush prematurely
  assert.equal(resolveLiveInputCommit("req_3", "ni'hao", true, bar), null);

  // Finished Chinese composition flushes full Unicode text
  const committed = resolveLiveInputCommit("req_4", "你好世界", false, bar);
  assert.deepEqual(committed, {
    command: {
      id: "req_4",
      cap: "keyboard",
      action: "ime_commit",
      args: { text: "你好世界" },
    },
    consumedModifiers: false,
  });

  // Armed Cmd + typing "f" on mobile soft keyboard triggers Cmd+F shortcut
  bar.toggle("meta");
  const findCombo = resolveLiveInputCommit("req_5", "F", false, bar);
  assert.deepEqual(findCombo, {
    command: {
      id: "req_5",
      cap: "keyboard",
      action: "shortcut",
      args: { modifiers: "meta", key: "f" },
    },
    consumedModifiers: true,
  });
  assert.equal(bar.hasActiveModifiers(), false);
  assert.ok(QUICK_SHORTCUT_PRESETS.length >= 6);
  assert.equal(formatElapsedTimer(125), "02:05");
});

test("builds bidirectional clipboard push, push-and-paste, and pull commands", () => {
  assert.equal(buildClipboardPushCommand("c1", ""), null);
  assert.deepEqual(buildClipboardPushCommand("c2", "https://example.com", false), {
    id: "c2",
    cap: "clipboard",
    action: "push",
    args: { text: "https://example.com" },
  });
  assert.deepEqual(buildClipboardPushCommand("c3", "验证码 884210", true), {
    id: "c3",
    cap: "clipboard",
    action: "push_and_paste",
    args: { text: "验证码 884210" },
  });
  assert.deepEqual(buildClipboardPullCommand("c4"), {
    id: "c4",
    cap: "clipboard",
    action: "pull",
    args: {},
  });
});

test("precision-touchpad S-curve smooths single-frame dt jitter and prefers hardware timeStamp", () => {
  assert.equal(eventTimeMs({ timeStamp: 1234.5 }), 1234.5);

  const gSlow = computeAccelerationGainFromVelocity(0.05, 1.0);
  const gMid = computeAccelerationGainFromVelocity(0.9, 1.0);
  const gFast = computeAccelerationGainFromVelocity(2.5, 1.0);
  assert.ok(Math.abs(gSlow - 0.8) < 1e-6);
  assert.ok(gMid > gSlow && gMid < gFast);
  assert.ok(Math.abs(gFast - 2.65) < 1e-6);

  // Steady glide at 0.3 px/ms followed by a single 4ms coalesced jitter packet (4px / 4ms = 1.0 px/ms)
  // must be damped by EMA velocity smoothing rather than jumping straight to full 1.0 px/ms gain.
  const engine = new TouchpadGestureEngine({ sensitivity: 1.0 });
  engine.onPointerDown(1, 100, 100, 0);
  engine.onPointerMove(1, 104.8, 100, 16);
  engine.onPointerMove(1, 109.6, 100, 32);
  const jitterOut = engine.onPointerMove(1, 113.6, 100, 36);
  const moveEv = jitterOut.find((e) => e.kind === "move");
  assert.ok(moveEv && moveEv.kind === "move");
  const unsmoothedSpike = applyPointerAcceleration(4, 0, 4, 1.0).dx;
  assert.ok(moveEv.dx <= unsmoothedSpike, "EMA smoothing damps single-frame dt jitter spikes");
});
