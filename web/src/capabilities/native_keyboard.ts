import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";
import { buildImeCommitCommand, type ModifierKey } from "./keyboard.ts";

interface NativeKey {
  key: string;
  code: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  isComposing?: boolean;
  keyCode?: number;
  getModifierState?: (name: string) => boolean;
}

interface Shortcut {
  key: string;
  modifiers: ModifierKey[];
}

const editingKeys = new Set([
  "Backspace", "Tab", "Escape", "ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown",
  "Home", "End", "PageUp", "PageDown",
]);
const punctuation = new Set([
  "Semicolon", "Equal", "Comma", "Minus", "Period", "Slash", "Backquote",
  "BracketLeft", "Backslash", "BracketRight", "Quote",
]);

// Never forward arbitrary browser key names. Some hosts interpret unknown
// shortcuts as literal text, and a modifier by itself must stay local.
function shortcutKey(ev: NativeKey, windows: boolean, modified: boolean): string | null {
  if (editingKeys.has(ev.key)) return ev.key;
  if (ev.key === "Enter") return "Return";
  if (ev.key === "Delete") return windows ? "Delete" : "ForwardDelete";
  if (ev.key === " ") return "Space";
  if (windows && (ev.key === "Insert" || ev.key === "PrintScreen")) return ev.key;
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(ev.key) && (windows || Number(ev.key.slice(1)) <= 12)) return ev.key;
  // Let the focused text area handle printable characters in the user's
  // current layout. Only resolve physical positions for shortcut chords.
  if (!modified) return null;
  if (/^[a-z0-9]$/i.test(ev.key)) return ev.key.toLowerCase();
  if (/^Key[A-Z]$/.test(ev.code)) return ev.code.slice(3).toLowerCase();
  if (/^(Digit|Numpad)[0-9]$/.test(ev.code)) return ev.code.slice(-1);
  if (punctuation.has(ev.code)) return ev.code;
  return null;
}

export function resolveNativeShortcut(ev: NativeKey, apple: boolean, host: string): Shortcut | null {
  if (ev.isComposing || ev.keyCode === 229 || ev.key === "Dead" || ev.key === "Process" ||
    ev.key === "Unidentified" || (!apple && ev.getModifierState?.("AltGraph"))) return null;
  const windows = host === "windows";
  let key = shortcutKey(ev, windows, ev.ctrlKey || ev.metaKey || ev.altKey);
  if (!key) return null;
  let ctrl = ev.ctrlKey;
  let meta = ev.metaKey;
  let alt = ev.altKey;
  if (apple && windows) {
    if (meta) {
      meta = false;
      ctrl = true;
      if (key === "ArrowLeft" || key === "ArrowRight") {
        ctrl = ev.ctrlKey;
        key = key === "ArrowLeft" ? "Home" : "End";
      } else if (key === "ArrowUp" || key === "ArrowDown") {
        key = key === "ArrowUp" ? "Home" : "End";
      }
    } else if (alt && ["ArrowLeft", "ArrowRight", "Backspace", "Delete"].includes(key)) {
      ctrl = true;
      alt = false;
    }
  }
  const modifiers: ModifierKey[] = [];
  if (ctrl) modifiers.push("ctrl");
  if (alt) modifiers.push("alt");
  if (meta) modifiers.push("meta");
  if (ev.shiftKey) modifiers.push("shift");
  return { key, modifiers };
}

export interface NativeKeyboardController {
  setReady: (ready: boolean) => void;
  enabled: () => boolean;
  status: () => "off" | "active" | "paused";
  disable: () => void;
}

interface KeyboardHooks {
  nextReqId: () => string;
  sendCommand: (command: CommandEnvelope) => void;
  // Only return a platform while a control session is showing a live desktop.
  host: () => string | null;
  closeMiniKeyboard: () => void;
}

export function bindNativeKeyboard(hooks: KeyboardHooks): NativeKeyboardController {
  const field = document.getElementById("native-keyboard-input") as HTMLTextAreaElement;
  const canvas = document.getElementById("screen-canvas")!;
  const buttons = document.querySelectorAll<HTMLButtonElement>("[data-native-keyboard]");
  const apple = /Macintosh|Mac OS X|iPhone|iPad|iPod/i.test(navigator.userAgent);
  // A tablet's built-in stylus can report any-pointer: fine without a
  // mouse. Prefer the primary pointer or a device that supports hover.
  const desktopInput = matchMedia("(pointer: fine), (any-hover: hover)");
  const touch = navigator.maxTouchPoints > 0 || matchMedia("(pointer: coarse)").matches;
  let hardwareKeySeen = false;
  let enabled = false;
  let ready = false;
  let composing = false;
  let focused = false;
  let committed: string | null = null;
  let clearCommit: number | undefined;

  const canFocus = () => enabled && ready && !document.hidden && document.hasFocus() &&
    !!hooks.host() && !document.querySelector("dialog[open]");
  const active = () => focused && document.activeElement === field && canFocus();

  // A Bluetooth keyboard need not come with a mouse. Only reveal the
  // opt-in control on a trusted physical key release outside an editor.
  // Never forward, prevent or store this event.
  function revealKeyboard(ev: KeyboardEvent): void {
    if (!ready || !hooks.host() || !ev.isTrusted || ev.isComposing || ev.keyCode === 229 ||
        !ev.code || ev.code === "Unidentified" || !(ev.target instanceof Element) ||
        ev.target.closest("input, textarea, select, [contenteditable], dialog")) return;
    hardwareKeySeen = true;
    render();
  }

  function render(): void {
    const hidden = touch && !desktopInput.matches && !hardwareKeySeen && !enabled;
    if (hidden && ready) document.addEventListener("keyup", revealKeyboard);
    else document.removeEventListener("keyup", revealKeyboard);
    field.disabled = !ready || !enabled;
    const mapping = apple && hooks.host() === "windows" ? "⌘ → Ctrl，⌥ → Alt。 " : "";
    for (const btn of buttons) {
      btn.hidden = hidden;
      btn.disabled = !ready;
      btn.classList.toggle("active", focused);
      btn.setAttribute("aria-pressed", String(enabled));
      btn.textContent = focused ? "⌨ 输入中" : enabled ? "⌨ 已暂停" : "⌨ 原生键盘";
      btn.title = !ready ? "等待电脑画面" : !enabled ? mapping + "开启后直接使用本机键盘"
        : focused ? mapping + "点击或按 Ctrl + Alt + K 停止远程输入" : "点击画面继续输入，点击此处关闭";
    }
  }

  function reset(): void {
    focused = false;
    composing = false;
    committed = null;
    window.clearTimeout(clearCommit);
    field.classList.remove("composing");
    field.value = "";
    render();
  }

  function pause(): void {
    reset();
    if (document.activeElement === field) field.blur();
  }

  function disable(): void {
    enabled = false;
    pause();
  }

  function focus(): void {
    if (!canFocus()) return;
    field.focus({ preventScroll: true });
    focused = document.activeElement === field;
    render();
  }

  function sendText(text: string): void {
    if (!active() || !text) return;
    const cmd = buildImeCommitCommand(hooks.nextReqId(), text);
    if (cmd) hooks.sendCommand(cmd);
  }

  function sendShortcut({ key, modifiers }: Shortcut): void {
    if (!active()) return;
    // Each shortcut is a complete down/up sequence on the host. Lost keyup,
    // switching tabs or losing the socket cannot strand a held modifier.
    hooks.sendCommand(createCommand(hooks.nextReqId(), "keyboard", "shortcut", {
      key, modifiers: modifiers.join(","),
    }));
  }

  for (const btn of buttons) {
    // In WebKit a blur can change the button's text node between mousedown
    // and mouseup, losing the subsequent click. Keep focus until it toggles.
    btn.addEventListener("mousedown", ev => {
      if (focused) ev.preventDefault();
    });
    btn.addEventListener("click", () => {
      if (enabled) return disable();
      if (!ready || !hooks.host()) return;
      hooks.closeMiniKeyboard();
      enabled = true;
      render();
      focus();
    });
  }
  canvas.addEventListener("pointerdown", event => {
    if (!event.isPrimary || event.button !== 0 || !canFocus()) return;
    event.preventDefault(); // Keep the canvas' mouse default from blurring the field.
    focus();
  });
  document.addEventListener("pointerdown", ev => {
    if (focused && ev.target !== canvas && !(ev.target as Element).closest("[data-native-keyboard]")) pause();
  }, true);
  field.addEventListener("blur", reset);
  window.addEventListener("blur", pause);
  window.addEventListener("pagehide", disable);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) pause();
  });

  // Listen exclusively on the dedicated editor, never on the whole page.
  field.addEventListener("keydown", ev => {
    if (!active() || ev.defaultPrevented) return;
    ev.stopPropagation();
    if (composing || ev.isComposing || ev.keyCode === 229) return;
    committed = null;
    if (ev.ctrlKey && ev.altKey && !ev.metaKey && !ev.shiftKey && ev.code === "KeyK" &&
      !ev.getModifierState("AltGraph")) {
      ev.preventDefault();
      disable();
      return;
    }
    const shortcut = resolveNativeShortcut(ev, apple, hooks.host()!);
    if (!shortcut) return;
    ev.preventDefault();
    sendShortcut(shortcut);
  });

  field.addEventListener("compositionstart", () => {
    if (!active()) return;
    committed = null;
    composing = true;
    field.classList.add("composing");
  });
  field.addEventListener("compositionend", ev => {
    if (!composing) return;
    composing = false;
    field.classList.remove("composing");
    field.value = "";
    // Engines differ on whether the final input comes before or after this
    // event. A cancelled composition has no committed text.
    committed = ev.data || null;
    window.clearTimeout(clearCommit);
    clearCommit = window.setTimeout(() => { committed = null; }, 0);
    sendText(ev.data);
  });

  // A tablet IME may emit only beforeinput for editing an empty field.
  field.addEventListener("beforeinput", ev => {
    if (!active() || composing || ev.isComposing) return;
    if (ev.inputType === "insertFromPaste" || ev.inputType === "insertFromDrop") {
      ev.preventDefault();
      return;
    }
    const key = ev.inputType === "deleteContentBackward" ? "Backspace"
      : ev.inputType === "deleteContentForward" ? (hooks.host() === "windows" ? "Delete" : "ForwardDelete")
      : ev.inputType === "insertLineBreak" || ev.inputType === "insertParagraph" ? "Return" : null;
    if (key && ev.cancelable) {
      ev.preventDefault();
      sendShortcut({ key, modifiers: [] });
    }
  });
  field.addEventListener("input", event => {
    const ev = event as InputEvent;
    if (composing || ev.isComposing) return;
    const text = field.value;
    field.value = "";
    if (ev.inputType === "insertFromComposition" || ev.inputType === "insertFromPaste" ||
      ev.inputType === "insertFromDrop" || committed === text) return;
    sendText(text);
  });
  // Cmd/Ctrl+V uses the remote clipboard. Local transfers stay in 互传.
  for (const type of ["paste", "drop", "cut", "copy"]) {
    field.addEventListener(type, event => event.preventDefault());
  }

  desktopInput.addEventListener?.("change", render);
  render();
  return {
    setReady(value) {
      ready = value;
      if (!ready) pause();
      else render();
    },
    enabled: () => enabled,
    status: () => !enabled ? "off" : focused ? "active" : "paused",
    disable,
  };
}
