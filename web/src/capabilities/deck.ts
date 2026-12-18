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
