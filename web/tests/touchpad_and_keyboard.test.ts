import test from "node:test";
import assert from "node:assert/strict";

import { createDefaultRemoteRegistry } from "../src/capabilities/registry.ts";
import { applyPointerAcceleration } from "../src/capabilities/touchpad.ts";
import {
  buildImeCommitCommand,
  StickyModifierBar,
} from "../src/capabilities/keyboard.ts";
import { DEFAULT_DECK_TILES } from "../src/capabilities/deck.ts";

test("registers default Remote capabilities and Deck Macro Tiles", () => {
  const registry = createDefaultRemoteRegistry();
  assert.deepEqual(registry.listIds(), ["pointer", "keyboard", "media", "deck"]);
  assert.ok(DEFAULT_DECK_TILES.length >= 6);
});

test("scales fast touchpad flicks higher per pixel than slow micro-adjustments", () => {
  const slow = applyPointerAcceleration(2, 0, 16);
  const fast = applyPointerAcceleration(40, 0, 8);

  assert.ok(fast.dx / 40 > slow.dx / 2);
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
