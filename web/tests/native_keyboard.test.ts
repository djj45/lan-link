import test from "node:test";
import assert from "node:assert/strict";
import { buildClipboardPushCommand, buildClipboardSeqCommand } from "../src/capabilities/clipboard.ts";
import { bindNativeKeyboard, resolveNativeShortcut } from "../src/capabilities/native_keyboard.ts";
import type { CommandEnvelope } from "../src/protocol/frames.ts";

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

test("Windows and Android physical keyboards map Ctrl shortcuts and navigation to macOS Command and Option", () => {
  for (const letter of "acvxzsfwt") {
    assert.deepEqual(key(letter, { ctrlKey: true }, false, "macos"), { key: letter, modifiers: ["meta"] });
  }
  assert.deepEqual(key("Z", { ctrlKey: true, shiftKey: true }, false, "macos"),
    { key: "z", modifiers: ["meta", "shift"] });
  assert.deepEqual(key("y", { ctrlKey: true }, false, "macos"),
    { key: "z", modifiers: ["meta", "shift"] });
  assert.deepEqual(key("c", { ctrlKey: true, metaKey: true }, false, "macos"),
    { key: "c", modifiers: ["ctrl"] });

  assert.deepEqual(key("Home", {}, false, "macos"), { key: "ArrowLeft", modifiers: ["meta"] });
  assert.deepEqual(key("End", { shiftKey: true }, false, "macos"),
    { key: "ArrowRight", modifiers: ["meta", "shift"] });
  assert.deepEqual(key("Home", { ctrlKey: true }, false, "macos"), { key: "ArrowUp", modifiers: ["meta"] });
  assert.deepEqual(key("End", { ctrlKey: true, shiftKey: true }, false, "macos"),
    { key: "ArrowDown", modifiers: ["meta", "shift"] });

  assert.deepEqual(key("ArrowLeft", { ctrlKey: true }, false, "macos"),
    { key: "ArrowLeft", modifiers: ["alt"] });
  assert.deepEqual(key("ArrowRight", { ctrlKey: true, shiftKey: true }, false, "macos"),
    { key: "ArrowRight", modifiers: ["alt", "shift"] });
  assert.deepEqual(key("Backspace", { ctrlKey: true }, false, "macos"),
    { key: "Backspace", modifiers: ["alt"] });
  assert.deepEqual(key("Delete", { ctrlKey: true }, false, "macos"),
    { key: "ForwardDelete", modifiers: ["alt"] });
});

test("idle IME VK_PROCESSKEY (229) preserves Ctrl and Command chords via physical key code", () => {
  assert.deepEqual(
    key("Process", { ctrlKey: true, keyCode: 229, code: "KeyC" }, false, "macos"),
    { key: "c", modifiers: ["meta"] },
  );
  assert.deepEqual(
    key("Process", { ctrlKey: true, keyCode: 229, code: "KeyV" }, false, "windows"),
    { key: "v", modifiers: ["ctrl"] },
  );
  assert.equal(
    key("Process", { ctrlKey: true, keyCode: 229, code: "KeyV", isComposing: true }, false, "windows"),
    null,
  );
});

test("clipboard sequence and conditional push_and_paste commands carry if_seq only when pasting", () => {
  assert.deepEqual(buildClipboardSeqCommand("req_1"), {
    id: "req_1",
    cap: "clipboard",
    action: "seq",
    args: {},
  });
  assert.deepEqual(buildClipboardPushCommand("req_2", "hello", true, "42"), {
    id: "req_2",
    cap: "clipboard",
    action: "push_and_paste",
    args: { text: "hello", if_seq: "42" },
  });
  assert.deepEqual(buildClipboardPushCommand("req_3", "hello", false, "42"), {
    id: "req_3",
    cap: "clipboard",
    action: "push",
    args: { text: "hello" },
  });
});

test("bindNativeKeyboard bridges cross-device copy/paste while preserving remote-internal copies", async () => {
  class FakeElement extends EventTarget {
    value = "";
    disabled = true;
    hidden = false;
    title = "";
    textContent = "";
    readonly attrs = new Map<string, string>();
    readonly classes = new Set<string>();
    readonly classList = {
      add: (c: string) => { this.classes.add(c); },
      remove: (c: string) => { this.classes.delete(c); },
      toggle: (c: string, on?: boolean) => {
        const next = on ?? !this.classes.has(c);
        if (next) this.classes.add(c);
        else this.classes.delete(c);
        return next;
      },
    };
    setAttribute(k: string, v: string) { this.attrs.set(k, v); }
    getAttribute(k: string) { return this.attrs.get(k) ?? null; }
    closest(sel: string) { return sel === "[data-native-keyboard]" && this === btn ? this : null; }
    focus() { fakeDoc.activeElement = this; }
    blur() {
      if (fakeDoc.activeElement === this) fakeDoc.activeElement = null;
      this.dispatchEvent(new Event("blur"));
    }
    select() { selectedText = this.value; }
  }

  const field = new FakeElement();
  const canvas = new FakeElement();
  const btn = new FakeElement();
  let selectedText = "";
  let copiedViaExecCommand = "";

  const fakeWin = Object.assign(new EventTarget(), {
    isSecureContext: false,
    setTimeout: globalThis.setTimeout.bind(globalThis),
    clearTimeout: globalThis.clearTimeout.bind(globalThis),
  });
  const fakeDoc = Object.assign(new EventTarget(), {
    hidden: false,
    activeElement: null as FakeElement | null,
    hasFocus: () => true,
    querySelector: () => null,
    querySelectorAll: (sel: string) => (sel === "[data-native-keyboard]" ? [btn] : []),
    getElementById: (id: string) => (id === "native-keyboard-input" ? field : id === "screen-canvas" ? canvas : null),
    execCommand: (cmd: string) => {
      if (cmd !== "copy") return false;
      const copyEv = new Event("copy", { bubbles: true, cancelable: true });
      if (!field.dispatchEvent(copyEv)) return false;
      copiedViaExecCommand = selectedText;
      return true;
    },
  });

  const prevGlobals = {
    window: globalThis.window,
    document: globalThis.document,
    navigator: globalThis.navigator,
    matchMedia: globalThis.matchMedia,
    Element: globalThis.Element,
  };
  Object.defineProperty(globalThis, "window", { value: fakeWin, configurable: true });
  Object.defineProperty(globalThis, "document", { value: fakeDoc, configurable: true });
  Object.defineProperty(globalThis, "navigator", {
    value: { userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/135.0", maxTouchPoints: 0 },
    configurable: true,
  });
  Object.defineProperty(globalThis, "matchMedia", {
    value: () => ({ matches: true, addEventListener: () => {} }),
    configurable: true,
  });
  Object.defineProperty(globalThis, "Element", { value: FakeElement, configurable: true });

  try {
    let seq = 0;
    let hostSeq = 12;
    let remoteClip = "远端Mac复制的文本";
    const sent: CommandEnvelope[] = [];

    const kb = bindNativeKeyboard({
      nextReqId: () => `r_${++seq}`,
      host: () => "macos",
      closeMiniKeyboard: () => {},
      sendCommand: (cmd, onReply) => {
        sent.push(cmd);
        if (cmd.cap === "clipboard" && cmd.action === "seq") {
          onReply?.(String(hostSeq), true);
        } else if (cmd.cap === "clipboard" && cmd.action === "push_and_paste") {
          hostSeq += 1;
          remoteClip = cmd.args.text ?? "";
          onReply?.(String(hostSeq), true);
        } else if (cmd.cap === "clipboard" && cmd.action === "pull") {
          onReply?.(remoteClip, true);
        }
      },
    });
    kb.setReady(true);
    btn.dispatchEvent(new Event("click"));
    assert.equal(kb.status(), "active");
    assert.equal(btn.title.includes("Ctrl → ⌘"), true);
    assert.deepEqual(sent.pop(), { id: "r_1", cap: "clipboard", action: "seq", args: {} });

    // 1. Bare synthetic paste event without clipboardData stays blocked and emits nothing.
    const barePaste = new Event("paste", { bubbles: true, cancelable: true });
    assert.equal(field.dispatchEvent(barePaste), false);
    assert.equal(sent.length, 0);

    // 2. Local -> Remote paste via Ctrl+V + browser paste event on Windows controlling macOS.
    const downV = Object.assign(new Event("keydown", { bubbles: true, cancelable: true }), {
      key: "v", code: "KeyV", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false,
      getModifierState: () => false,
    });
    assert.equal(field.dispatchEvent(downV), true); // Allowed through so browser fires paste!
    const pasteEv = Object.assign(new Event("paste", { bubbles: true, cancelable: true }), {
      clipboardData: { getData: (t: string) => (t === "text/plain" ? "来自Windows本机的粘贴" : "") },
    });
    assert.equal(field.dispatchEvent(pasteEv), false);
    field.dispatchEvent(new Event("keyup", { bubbles: true }));
    assert.deepEqual(sent.pop(), {
      id: "r_2",
      cap: "clipboard",
      action: "push_and_paste",
      args: { text: "来自Windows本机的粘贴", if_seq: "12" },
    });
    // Trailing beforeinput(insertFromPaste) in the same synchronous browser task must not double-paste.
    field.dispatchEvent(Object.assign(new Event("beforeinput", { bubbles: true, cancelable: true }), {
      inputType: "insertFromPaste",
      data: "来自Windows本机的粘贴",
    }));
    assert.equal(sent.length, 0);
    assert.equal(field.value, "");

    // 3. Next turn: soft-keyboard clipboard bar `beforeinput(insertFromPaste)` without `paste` event.
    await Promise.resolve();
    const imePaste = Object.assign(new Event("beforeinput", { bubbles: true, cancelable: true }), {
      inputType: "insertFromPaste",
      data: "输入法剪贴板条文本",
    });
    assert.equal(field.dispatchEvent(imePaste), false);
    assert.deepEqual(sent.pop(), {
      id: "r_3",
      cap: "clipboard",
      action: "push_and_paste",
      args: { text: "输入法剪贴板条文本", if_seq: "13" },
    });

    // 4. Synthetic Ctrl+V where browser fires NO paste event falls back on keyup to remote Command+V.
    field.dispatchEvent(Object.assign(new Event("keydown", { bubbles: true, cancelable: true }), {
      key: "v", code: "KeyV", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false,
      getModifierState: () => false,
    }));
    field.dispatchEvent(new Event("keyup", { bubbles: true }));
    assert.deepEqual(sent.pop(), {
      id: "r_4",
      cap: "keyboard",
      action: "shortcut",
      args: { key: "v", modifiers: "meta" },
    });

    // 5. Remote copy (Ctrl+C -> Command+C): pulls remote text to local HTTP clipboard AND keeps
    // subsequent Ctrl+V using native remote Command+V without overwriting remote clipboard!
    remoteClip = "从Mac远端复制回Windows的文字";
    const downC = Object.assign(new Event("keydown", { bubbles: true, cancelable: true }), {
      key: "c", code: "KeyC", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false,
      getModifierState: () => false,
    });
    assert.equal(field.dispatchEvent(downC), false);
    assert.deepEqual(sent.pop(), {
      id: "r_5",
      cap: "keyboard",
      action: "shortcut",
      args: { key: "c", modifiers: "meta" },
    });

    const downVAfterRemoteCopy = Object.assign(new Event("keydown", { bubbles: true, cancelable: true }), {
      key: "v", code: "KeyV", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false,
      getModifierState: () => false,
    });
    assert.equal(field.dispatchEvent(downVAfterRemoteCopy), false);
    assert.deepEqual(sent.pop(), {
      id: "r_6",
      cap: "keyboard",
      action: "shortcut",
      args: { key: "v", modifiers: "meta" },
    });

    await new Promise(resolve => setTimeout(resolve, 95));
    assert.equal(copiedViaExecCommand, "从Mac远端复制回Windows的文字");
    assert.equal(field.value, "");
    assert.equal(kb.status(), "active");
    kb.disable();
  } finally {
    Object.defineProperty(globalThis, "window", { value: prevGlobals.window, configurable: true });
    Object.defineProperty(globalThis, "document", { value: prevGlobals.document, configurable: true });
    Object.defineProperty(globalThis, "navigator", { value: prevGlobals.navigator, configurable: true });
    Object.defineProperty(globalThis, "matchMedia", { value: prevGlobals.matchMedia, configurable: true });
    Object.defineProperty(globalThis, "Element", { value: prevGlobals.Element, configurable: true });
  }
});
