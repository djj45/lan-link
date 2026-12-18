import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";

export type ModifierKey = "ctrl" | "alt" | "meta" | "shift";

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
