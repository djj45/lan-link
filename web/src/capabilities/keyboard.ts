import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";

export type ModifierKey = "ctrl" | "alt" | "meta" | "shift";

export type KeyboardInputMode = "live" | "batch";

export interface QuickShortcutPreset {
  id: string;
  label: string;
  modifiers: ModifierKey[];
  key: string;
}

export const QUICK_SHORTCUT_PRESETS: readonly QuickShortcutPreset[] = [
  { id: "copy", label: "复制 ⌘C", modifiers: ["meta"], key: "c" },
  { id: "paste", label: "粘贴 ⌘V", modifiers: ["meta"], key: "v" },
  { id: "cut", label: "剪切 ⌘X", modifiers: ["meta"], key: "x" },
  { id: "undo", label: "撤销 ⌘Z", modifiers: ["meta"], key: "z" },
  { id: "select_all", label: "全选 ⌘A", modifiers: ["meta"], key: "a" },
  { id: "spotlight", label: "搜索 ⌘Space", modifiers: ["meta"], key: "Space" },
  { id: "switch_app", label: "切应用 ⌘Tab", modifiers: ["meta"], key: "Tab" },
  { id: "close_tab", label: "关标签 ⌘W", modifiers: ["meta"], key: "w" },
] as const;

export class StickyModifierBar {
  private readonly active = new Set<ModifierKey>();

  toggle(mod: ModifierKey): boolean {
    if (this.active.has(mod)) {
      this.active.delete(mod);
      return false;
    }
    this.active.add(mod);
    return true;
  }

  hasActiveModifiers(): boolean {
    return this.active.size > 0;
  }

  activeList(): ModifierKey[] {
    return Array.from(this.active);
  }

  clear(): void {
    this.active.clear();
  }

  consumeForShortcut(id: string, key: string): CommandEnvelope {
    const modifiers = Array.from(this.active);
    this.active.clear();
    return createCommand(id, "keyboard", "shortcut", {
      modifiers: modifiers.join(","),
      key,
    });
  }
}

export function buildImeCommitCommand(id: string, committedText: string): CommandEnvelope | null {
  if (committedText.length === 0) {
    return null;
  }
  return createCommand(id, "keyboard", "ime_commit", { text: committedText });
}

/**
 * Decides what Command to emit when text arrives in Live Sync mode:
 * - While IME is actively composing Pinyin syllables (`isComposing=true`), wait silently.
 * - If sticky modifiers (e.g. Cmd) are armed and a single ASCII key was typed on the
 *   phone soft keyboard, emit a modifier shortcut (e.g. Cmd + F) instead of raw text!
 * - Otherwise emit `ime_commit` with the full committed Unicode string.
 */
export function resolveLiveInputCommit(
  reqId: string,
  value: string,
  isComposing: boolean,
  modifierBar: StickyModifierBar,
): { command: CommandEnvelope; consumedModifiers: boolean } | null {
  if (isComposing || value.length === 0) {
    return null;
  }

  if (modifierBar.hasActiveModifiers() && value.length === 1 && /^[\x20-\x7e]$/.test(value)) {
    const key = value === " " ? "Space" : value.toLowerCase();
    return {
      command: modifierBar.consumeForShortcut(reqId, key),
      consumedModifiers: true,
    };
  }

  const cmd = buildImeCommitCommand(reqId, value);
  return cmd ? { command: cmd, consumedModifiers: false } : null;
}

const WINDOWS_SHORTCUTS: readonly QuickShortcutPreset[] = [
  { id: "copy", label: "复制 Ctrl+C", modifiers: ["ctrl"], key: "c" },
  { id: "paste", label: "粘贴 Ctrl+V", modifiers: ["ctrl"], key: "v" },
  { id: "cut", label: "剪切 Ctrl+X", modifiers: ["ctrl"], key: "x" },
  { id: "undo", label: "撤销 Ctrl+Z", modifiers: ["ctrl"], key: "z" },
  { id: "select_all", label: "全选 Ctrl+A", modifiers: ["ctrl"], key: "a" },
  { id: "spotlight", label: "搜索 Win+S", modifiers: ["meta"], key: "s" },
  { id: "switch_app", label: "切应用 Alt+Tab", modifiers: ["alt"], key: "Tab" },
  { id: "close_tab", label: "关标签 Ctrl+W", modifiers: ["ctrl"], key: "w" },
];

export function shortcutsForHost(platform: string): readonly QuickShortcutPreset[] {
  return platform === "windows" ? WINDOWS_SHORTCUTS : QUICK_SHORTCUT_PRESETS;
}

export function renderHostKeyboard(platform: string): void {
  const windows = platform === "windows";
  document.querySelector<HTMLElement>('#modifier-bar [data-mod="meta"]')!.textContent = windows ? "Win" : "Cmd ⌘";
  document.querySelector<HTMLElement>('#modifier-bar [data-mod="alt"]')!.textContent = windows ? "Alt" : "Opt ⌥";
  const container = document.getElementById("quick-shortcuts")!;
  container.replaceChildren(...shortcutsForHost(platform).map(preset => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "key-chip";
    btn.textContent = preset.label;
    btn.dataset.modifiers = preset.modifiers.join(",");
    btn.dataset.key = preset.key;
    return btn;
  }));
}

export function bindKeyboardPanel(
  nextReqId: () => string,
  sendCommand: (cmd: CommandEnvelope) => void,
): () => boolean {
  let isImeComposing = false;
  let kbMode: KeyboardInputMode = "live";
  const modifierBar = new StickyModifierBar();
  const imeInput = document.getElementById("ime-input") as HTMLTextAreaElement;
  const sendBtn = document.getElementById("btn-send-ime")!;
  const modeToggle = document.getElementById("kb-mode-toggle")!;
  const modBar = document.getElementById("modifier-bar")!;

  const syncModifierUi = () => {
    const activeSet = new Set(modifierBar.activeList());
    for (const m of modBar.querySelectorAll<HTMLButtonElement>(".mod-chip")) {
      m.classList.toggle("active", activeSet.has(m.dataset.mod as ModifierKey));
    }
  };

  modeToggle.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>(".seg-btn");
    if (!btn || !btn.dataset.mode) return;
    kbMode = btn.dataset.mode as KeyboardInputMode;
    for (const b of modeToggle.querySelectorAll(".seg-btn")) {
      b.classList.toggle("active", b === btn);
    }
    const isBatch = kbMode === "batch";
    sendBtn.classList.toggle("hidden", !isBatch);
    imeInput.placeholder = isBatch
      ? "草稿模式：可自由编辑多行文字，点击下方「发送草稿」一次性加密上屏…"
      : "实时模式下，手机选词或语音上屏后会立即加密发送到电脑…";
  });

  const flushBatchText = () => {
    const cmd = buildImeCommitCommand(nextReqId(), imeInput.value);
    if (cmd) {
      sendCommand(cmd);
      imeInput.value = "";
    }
  };

  const tryFlushLiveInput = () => {
    if (kbMode !== "live") return;
    const resolved = resolveLiveInputCommit(
      nextReqId(),
      imeInput.value,
      isImeComposing,
      modifierBar,
    );
    if (resolved) {
      sendCommand(resolved.command);
      imeInput.value = "";
      if (resolved.consumedModifiers) {
        syncModifierUi();
      }
    }
  };

  imeInput.addEventListener("compositionstart", () => {
    isImeComposing = true;
  });
  imeInput.addEventListener("compositionend", () => {
    isImeComposing = false;
    queueMicrotask(tryFlushLiveInput);
  });
  imeInput.addEventListener("input", () => {
    if (!isImeComposing) {
      tryFlushLiveInput();
    }
  });
  imeInput.addEventListener("keydown", (ev) => {
    if (ev.isComposing || isImeComposing || ev.keyCode === 229) {
      return;
    }
    if (kbMode === "live" && ev.key === "Enter" && !ev.shiftKey) {
      ev.preventDefault();
      if (imeInput.value.length > 0) {
        tryFlushLiveInput();
      } else {
        sendCommand(modifierBar.consumeForShortcut(nextReqId(), "Return"));
        syncModifierUi();
      }
    } else if (ev.key === "Backspace" && imeInput.value.length === 0) {
      ev.preventDefault();
      sendCommand(modifierBar.consumeForShortcut(nextReqId(), "Backspace"));
      syncModifierUi();
    }
  });

  sendBtn.addEventListener("click", flushBatchText);
  document.getElementById("btn-key-backspace")!.addEventListener("click", () => {
    sendCommand(modifierBar.consumeForShortcut(nextReqId(), "Backspace"));
    syncModifierUi();
  });
  document.getElementById("btn-key-space")!.addEventListener("click", () => {
    sendCommand(modifierBar.consumeForShortcut(nextReqId(), "Space"));
    syncModifierUi();
  });
  document.getElementById("btn-key-enter")!.addEventListener("click", () => {
    if (kbMode === "batch" && imeInput.value.length > 0) {
      flushBatchText();
    } else {
      sendCommand(modifierBar.consumeForShortcut(nextReqId(), "Return"));
      syncModifierUi();
    }
  });

  modBar.addEventListener("click", (ev) => {
    const chip = (ev.target as HTMLElement).closest<HTMLButtonElement>(".mod-chip");
    if (!chip) return;
    const mod = chip.dataset.mod as ModifierKey;
    modifierBar.toggle(mod);
    syncModifierUi();
  });

  document.getElementById("special-keys")!.addEventListener("click", (ev) => {
    const chip = (ev.target as HTMLElement).closest<HTMLButtonElement>(".key-chip");
    if (!chip || !chip.dataset.key) return;
    const cmd = modifierBar.consumeForShortcut(nextReqId(), chip.dataset.key);
    syncModifierUi();
    sendCommand(cmd);
  });

  const quickContainer = document.getElementById("quick-shortcuts")!;
  quickContainer.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>(".key-chip");
    if (!btn || !btn.dataset.key) return;
    sendCommand(
      createCommand(nextReqId(), "keyboard", "shortcut", {
        modifiers: btn.dataset.modifiers ?? "",
        key: btn.dataset.key,
      }),
    );
  });
  return () => isImeComposing;
}
