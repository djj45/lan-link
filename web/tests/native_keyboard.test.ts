import test from "node:test";
import assert from "node:assert/strict";
import { resolveNativeShortcut } from "../src/capabilities/native_keyboard.ts";

type EventFields = Parameters<typeof resolveNativeShortcut>[0];

function key(key: string, fields: Partial<EventFields> = {}, apple = true, host = "windows") {
  return resolveNativeShortcut({
    key, code: "", ctrlKey: false, altKey: false, metaKey: false, shiftKey: false, ...fields,
  }, apple, host);
}

test("Mac and iPad command chords use Ctrl on Windows and retain Command on macOS", () => {
  for (const letter of "acvxzsf") {
    assert.deepEqual(key(letter, { metaKey: true }), { key: letter, modifiers: ["ctrl"] });
    assert.deepEqual(key(letter, { metaKey: true }, true, "macos"), { key: letter, modifiers: ["meta"] });
  }
  assert.deepEqual(key("Z", { metaKey: true, shiftKey: true, ctrlKey: true }),
    { key: "z", modifiers: ["ctrl", "shift"] });
  assert.deepEqual(key("s", { metaKey: true }, false), { key: "s", modifiers: ["meta"] });
  assert.deepEqual(key("v", { ctrlKey: true, shiftKey: true }, false), { key: "v", modifiers: ["ctrl", "shift"] });
  assert.deepEqual(key("ƒ", { altKey: true, code: "KeyF" }), { key: "f", modifiers: ["alt"] });
  assert.deepEqual(key("+", { metaKey: true, code: "Equal", shiftKey: true }),
    { key: "Equal", modifiers: ["ctrl", "shift"] });
  assert.deepEqual(key("!", { metaKey: true, code: "Digit1", shiftKey: true }),
    { key: "1", modifiers: ["ctrl", "shift"] });
});

test("Mac text navigation and selection translate to Windows editing keys", () => {
  assert.deepEqual(key("ArrowLeft", { metaKey: true }), { key: "Home", modifiers: [] });
  assert.deepEqual(key("ArrowRight", { metaKey: true, shiftKey: true }), { key: "End", modifiers: ["shift"] });
  assert.deepEqual(key("ArrowUp", { metaKey: true }), { key: "Home", modifiers: ["ctrl"] });
  assert.deepEqual(key("ArrowDown", { metaKey: true, shiftKey: true }),
    { key: "End", modifiers: ["ctrl", "shift"] });
  for (const name of ["ArrowLeft", "ArrowRight", "Backspace", "Delete"]) {
    assert.deepEqual(key(name, { altKey: true }), { key: name, modifiers: ["ctrl"] });
  }
  assert.deepEqual(key("ArrowLeft", { altKey: true }, true, "macos"), { key: "ArrowLeft", modifiers: ["alt"] });
  assert.deepEqual(key("ArrowLeft", { altKey: true }, false), { key: "ArrowLeft", modifiers: ["alt"] });
});

test("editing keys are supported by both hosts, without literal fallback for unknown keys", () => {
  for (const name of ["Tab", "Escape", "Backspace", "ArrowRight", "PageUp", "Home", "End", "F1", "F12"]) {
    assert.deepEqual(key(name), { key: name, modifiers: [] });
  }
  assert.deepEqual(key("Enter", { shiftKey: true }), { key: "Return", modifiers: ["shift"] });
  assert.deepEqual(key(" "), { key: "Space", modifiers: [] });
  assert.deepEqual(key("Delete", {}, true, "macos"), { key: "ForwardDelete", modifiers: [] });
  assert.deepEqual(key("F24"), { key: "F24", modifiers: [] });
  assert.equal(key("F13", {}, true, "macos"), null);
  assert.equal(key("Insert", {}, true, "macos"), null);
  for (const name of ["F25", "Shift", "Meta", "Control", "Alt", "CapsLock", "Fn", "AudioVolumeMute"]) {
    assert.equal(key(name), null);
  }
});

test("printable characters, IMEs, dead keys and AltGraph stay with the local input method", () => {
  for (const name of ["a", "A", "й", "é", "你", "😊", "¿"]) assert.equal(key(name), null);
  assert.equal(key("A", { shiftKey: true }), null);
  assert.equal(key("Enter", { isComposing: true }), null);
  assert.equal(key("Backspace", { keyCode: 229 }), null);
  for (const name of ["Dead", "Process", "Unidentified"]) {
    assert.equal(key(name, { altKey: true, code: "KeyE" }), null);
  }
  assert.equal(key("€", {
    ctrlKey: true, altKey: true, code: "KeyE", getModifierState: mod => mod === "AltGraph",
  }, false), null);
});
