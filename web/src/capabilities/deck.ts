import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";

export type DeckCategory = "window" | "system";

export interface MacroTile {
  tileId: string;
  label: string;
  category: DeckCategory;
  cap: string;
  action: string;
}

export const DEFAULT_DECK_TILES: readonly MacroTile[] = [
  { tileId: "desktop_left", label: "⬅ 左桌面空间", category: "window", cap: "deck", action: "desktop_left" },
  { tileId: "desktop_right", label: "右桌面空间 ➡", category: "window", cap: "deck", action: "desktop_right" },
  { tileId: "mission_control", label: "调度中心", category: "window", cap: "deck", action: "mission_control" },
  { tileId: "window_fullscreen", label: "窗口全屏切换", category: "window", cap: "deck", action: "window_fullscreen" },
  { tileId: "spotlight", label: "聚焦搜索", category: "system", cap: "deck", action: "spotlight" },
  { tileId: "screenshot_area", label: "区域截图", category: "system", cap: "deck", action: "screenshot_area" },
  { tileId: "sleep_display", label: "电脑息屏", category: "system", cap: "deck", action: "sleep_display" },
  { tileId: "lock", label: "锁定电脑", category: "system", cap: "deck", action: "lock_screen" },
] as const;

export function formatElapsedTimer(elapsedSec: number): string {
  const safe = Math.max(0, Math.floor(elapsedSec));
  const mins = Math.floor(safe / 60);
  const secs = safe % 60;
  return `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
}

export interface DeckPanelHooks {
  nextReqId: () => string;
  sendCommand: (cmd: CommandEnvelope) => void;
  isImeComposing: () => boolean;
  isImmersiveFullscreen: () => boolean;
  exitImmersiveFullscreen: () => void;
}

export function deckForHost(platform: string): readonly MacroTile[] {
  if (platform !== "windows") return DEFAULT_DECK_TILES;
  const labels: Record<string, string> = {
    mission_control: "任务视图", spotlight: "Windows 搜索",
    desktop_left: "⬅ 上一个桌面", desktop_right: "下一个桌面 ➡",
    window_fullscreen: "全屏 F11",
  };
  return DEFAULT_DECK_TILES.map(tile => ({ ...tile, label: labels[tile.action] ?? tile.label }));
}

export function renderHostDeck(platform: string): void {
  const grid = document.getElementById("deck-grid")!;
  grid.innerHTML = "";
  for (const tile of deckForHost(platform)) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "deck-tile";
    btn.textContent = tile.label;
    btn.dataset.cap = tile.cap;
    btn.dataset.action = tile.action;
    grid.appendChild(btn);
  }
}

export function bindDeckAndPresenter(hooks: DeckPanelHooks): void {
  let presenterTimerId: number | null = null;
  let presenterStartSec = 0;

  const grid = document.getElementById("deck-grid")!;
  grid.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>(".deck-tile");
    if (!btn || !btn.dataset.cap || !btn.dataset.action) return;
    hooks.sendCommand(createCommand(hooks.nextReqId(), btn.dataset.cap, btn.dataset.action));
  });

  const panelDeck = document.getElementById("panel-deck")!;
  panelDeck.addEventListener("click", (ev) => {
    const mediaBtn = (ev.target as HTMLElement).closest<HTMLButtonElement>("[data-media]");
    if (!mediaBtn || !mediaBtn.dataset.media) return;
    hooks.sendCommand(createCommand(hooks.nextReqId(), "media", mediaBtn.dataset.media));
  });

  const volSlider = document.getElementById("volume-slider") as HTMLInputElement;
  const volLabel = document.getElementById("vol-label")!;
  let volDebounce: number | null = null;
  volSlider.addEventListener("input", () => {
    volLabel.textContent = `${volSlider.value}%`;
    if (volDebounce !== null) window.clearTimeout(volDebounce);
    volDebounce = window.setTimeout(() => {
      hooks.sendCommand(
        createCommand(hooks.nextReqId(), "media", "volume_set", { level: volSlider.value }),
      );
    }, 90);
  });

  const overlay = document.getElementById("presenter-overlay")!;
  const timerEl = document.getElementById("presenter-timer")!;

  const updateTimer = () => {
    const elapsed = Math.floor(Date.now() / 1000) - presenterStartSec;
    timerEl.textContent = formatElapsedTimer(elapsed);
  };

  const closePresenter = () => {
    overlay.classList.add("hidden");
    if (presenterTimerId !== null) {
      window.clearInterval(presenterTimerId);
      presenterTimerId = null;
    }
  };

  document.getElementById("btn-open-presenter")!.addEventListener("click", () => {
    overlay.classList.remove("hidden");
    presenterStartSec = Math.floor(Date.now() / 1000);
    updateTimer();
    if (presenterTimerId !== null) window.clearInterval(presenterTimerId);
    presenterTimerId = window.setInterval(updateTimer, 1000);
  });

  document.getElementById("btn-close-presenter")!.addEventListener("click", closePresenter);
  document.getElementById("btn-reset-timer")!.addEventListener("click", () => {
    presenterStartSec = Math.floor(Date.now() / 1000);
    updateTimer();
  });

  overlay.addEventListener("click", (ev) => {
    const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>("[data-deck]");
    if (!btn || !btn.dataset.deck) return;
    hooks.sendCommand(createCommand(hooks.nextReqId(), "deck", btn.dataset.deck));
  });

  window.addEventListener("keydown", (ev) => {
    if (ev.isComposing || hooks.isImeComposing() || ev.keyCode === 229) return;
    if (ev.key === "Escape" && !document.querySelector("dialog[open]")) {
      const qualityPop = document.getElementById("screen-quality-popover");
      if (qualityPop && !qualityPop.classList.contains("hidden")) {
        ev.preventDefault();
        qualityPop.classList.add("hidden");
      } else if (!overlay.classList.contains("hidden")) {
        ev.preventDefault();
        closePresenter();
      } else if (hooks.isImmersiveFullscreen()) {
        ev.preventDefault();
        hooks.exitImmersiveFullscreen();
      }
    }
  });
}
