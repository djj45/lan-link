export interface MacroTile {
  tileId: string;
  label: string;
  cap: string;
  action: string;
}

export const DEFAULT_DECK_TILES: readonly MacroTile[] = [
  { tileId: "play_pause", label: "播放/暂停", cap: "media", action: "play_pause" },
  { tileId: "vol_down", label: "音量 -", cap: "media", action: "volume_down" },
  { tileId: "vol_up", label: "音量 +", cap: "media", action: "volume_up" },
  { tileId: "mute", label: "静音", cap: "media", action: "mute_toggle" },
  { tileId: "ppt_prev", label: "上一页", cap: "deck", action: "present_prev" },
  { tileId: "ppt_next", label: "下一页", cap: "deck", action: "present_next" },
  { tileId: "lock", label: "锁定电脑", cap: "deck", action: "lock_screen" },
] as const;
