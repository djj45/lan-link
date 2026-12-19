import test from "node:test";
import assert from "node:assert/strict";

import { shortcutsForHost, QUICK_SHORTCUT_PRESETS } from "../src/capabilities/keyboard.ts";
import { deckForHost } from "../src/capabilities/deck.ts";
import { screenHelpForHost } from "../src/capabilities/screen.ts";

test("Windows shortcuts follow the connected host, including after switching back to Mac", () => {
  const windows = shortcutsForHost("windows");
  const keys = Object.fromEntries(windows.map(p => [p.id, [...p.modifiers, p.key].join("+")]));
  assert.deepEqual(keys, {
    copy: "ctrl+c", paste: "ctrl+v", cut: "ctrl+x", undo: "ctrl+z", select_all: "ctrl+a",
    spotlight: "meta+s", switch_app: "alt+Tab", close_tab: "ctrl+w",
  });
  assert.ok(windows.every(p => !p.label.includes("⌘")));
  assert.equal(shortcutsForHost("macos"), QUICK_SHORTCUT_PRESETS);
  assert.equal(shortcutsForHost("macos")[0].modifiers[0], "meta");
});

test("Windows deck and display guidance reference the active desktop", () => {
  const tiles = deckForHost("windows");
  assert.equal(tiles.find(t => t.action === "mission_control")?.label, "任务视图");
  assert.equal(tiles.find(t => t.action === "spotlight")?.label, "Windows 搜索");
  assert.ok(screenHelpForHost("windows").detail.includes("解锁 Windows"));
  assert.ok(!JSON.stringify(screenHelpForHost("windows")).includes("Mac"));
  assert.ok(screenHelpForHost("macos").detail.includes("Mac"));
});
