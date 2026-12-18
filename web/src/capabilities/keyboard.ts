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
