import { readDetail, useDetail, visibleDetail, type DetailLayout } from "./screen_detail.ts";
import { Magnifier } from "./screen_magnifier.ts";
import { readRegion, type Region } from "./screen_surface.ts";
import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";
import { type Diagnostics, nativeFullscreen } from "./diagnostics.ts";
import { buildImeCommitCommand } from "./keyboard.ts";
import type { NativeKeyboardController } from "./native_keyboard.ts";

export const SCREEN_FRAME_OPCODE = 0x10;
export const SCREEN_FRAME_HEADER_BYTES = 12;

export type ScreenQualityName = "native" | "pixel" | "auto" | "hd" | "balanced" | "eco";
export type ScreenTouchMode = "direct" | "trackpad";

export function viewerProfile(userAgent: string, touches: number, finePointer: boolean) {
  const desktop = touches === 0 && finePointer;
  const macSafari = desktop && /Macintosh/.test(userAgent) &&
    /Version\/\S+.*Safari\//.test(userAgent) && !/Chrome|Chromium|Edg\/|Mobile\//.test(userAgent);
  return { desktop, macSafari };
}

export function supportsNativeZoomFilter(
  hostPlatform: string | undefined,
  quality: ScreenQualityName,
): boolean {
  return (hostPlatform === "windows" || hostPlatform === "macos") && quality === "native";
}

// Keep the CSS rectangle unchanged for input. A scaled-down stream has no
// extra source detail to paint into a much larger Retina backing store.
export function fitCanvasToSource(
  width: number, height: number, frameW: number, frameH: number,
): { width: number; height: number } {
  if (Math.min(width, height, frameW, frameH) <= 0) return { width, height };
  const factor = Math.min(1, Math.max(frameW / width, frameH / height));
  return { width: Math.max(1, Math.round(width * factor)), height: Math.max(1, Math.round(height * factor)) };
}
export type ScreenRotationDeg = 0 | 90 | 270;

export interface ScreenQualityOption {
  key: ScreenQualityName;
  label: string;
  detail: string;
}

export const SCREEN_QUALITY_OPTIONS: readonly ScreenQualityOption[] = [
  { key: "native", label: "原生超清", detail: "适配画面，优先保留文字和细节" },
  { key: "pixel", label: "1:1 像素", detail: "按源像素读小字，⌥ / Alt + 滚动平移" },
  { key: "auto", label: "自适应", detail: "动态 1080P，静止恢复原生细节" },
  { key: "hd", label: "高清 2.5K", detail: "最宽 2560 像素" },
  { key: "balanced", label: "流畅 1080P", detail: "最宽 1920 像素" },
  { key: "eco", label: "极速 720P", detail: "最宽 1280 像素" },
] as const;

export interface ScreenTargetViewport {
  detail?: string;
  width: number;
  height: number;
  stretch: boolean;
}

// A slight zoom should still use the Host's device-pixel downscaler. For
// larger zooms the Host caps the frame at its native monitor resolution.
export function nativeScreenViewport(
  width: number, height: number, zoom: number, stretch: boolean,
): ScreenTargetViewport | undefined {
  const w = Math.round(width * zoom);
  const h = Math.round(height * zoom);
  if (w < 320 || h < 240 || w > 4096 || h > 4096) return undefined;
  return { width: w, height: h, stretch };
}

export function desktopZoomViewport(
  rect: ContainedRect, cssW: number, cssH: number,
  device: {width: number; height: number}, zoom: number,
): ScreenTargetViewport | undefined {
  if (cssW <= 0 || cssH <= 0) return;
  // Letterbox bars are not transmitted. Don't fall back to 4K just because
  // the unused horizontal space in a short Safari window exceeds the cap.
  const w = Math.round(rect.width * device.width / cssW);
  const h = Math.round(rect.height * device.height / cssH);
  if (![w,h].every(n => Number.isFinite(n) && n > 0)) return;
  if (useDetail(zoom, w, h)) {
    const detail = visibleDetail(rect, cssW, cssH);
    if (detail) return {...device, stretch: false, detail};
  }
  return nativeScreenViewport(w, h, 1, false);
}

// Fit normally scales by min(view/frame). Inverting that scale lets one
// received pixel land on one physical display pixel, independent of DPR.
export function sourcePixelZoom(viewW: number, viewH: number, frameW: number, frameH: number): number {
  if (![viewW, viewH, frameW, frameH].every(n => n > 0 && Number.isFinite(n))) return 1;
  return Math.max(frameW / viewW, frameH / viewH);
}

export function coverZoom(viewW: number, viewH: number, frameW: number, frameH: number): number {
  if (Math.min(viewW, viewH, frameW, frameH) <= 0) return 1;
  const ratio = (frameW * viewH) / (frameH * viewW);
  return Math.min(4, Math.max(ratio, 1 / ratio));
}

export interface DecodedScreenFrame {
  displayIndex: number;
  displayCount: number;
  width: number;
  height: number;
  seq: number;
  png?: boolean;
  region?: Region;
  detail?: DetailLayout;
  jpegBytes: Uint8Array;
}

export interface ContainedRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export function decodeScreenFrame(bytes: Uint8Array): DecodedScreenFrame | null {
  if (bytes.byteLength <= SCREEN_FRAME_HEADER_BYTES || bytes[0] !== SCREEN_FRAME_OPCODE) {
    return null;
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const flags = view.getUint8(3);
  if (flags !== 0 && flags !== 1 && flags !== 3 && flags !== 4 && flags !== 5) return null;
  const width = view.getUint16(4), height = view.getUint16(6);
  const region = flags === 3 ? readRegion(view, width, height) : undefined;
  const detail = flags & 4 ? readDetail(view, width, height) : undefined;
  if (region === null || detail === null) return null;
  return {
    ...(flags & 1 ? { png: true } : {}),
    ...(region ? { region } : {}),
    ...(detail ? { detail } : {}),
    displayIndex: view.getUint8(1),
    displayCount: Math.max(1, view.getUint8(2)),
    width, height, seq: view.getUint32(8),
    jpegBytes: bytes.subarray(region || detail ? 24 : SCREEN_FRAME_HEADER_BYTES),
  };
}

export function screenQueue(
  viewer: ReturnType<typeof viewerProfile>, preset: ScreenQualityName, backgroundFrames: boolean,
): "latest" | "pipeline" {
  // All worker presets can overlap ordered authentication with decode.
  return viewer.desktop && !backgroundFrames && (viewer.macSafari || preset === "auto") ? "latest" : "pipeline";
}

export function buildScreenSubscribeCommand(
  reqId: string,
  preset: ScreenQualityName = "native",
  displayIndex = 0,
  targetViewport?: ScreenTargetViewport,
  viewer?: ReturnType<typeof viewerProfile>,
  backgroundFrames = false,
): CommandEnvelope {
  const args: Record<string, string> = {
    preset: preset === "auto" || preset === "pixel" ? "native" : preset,
    display: String(displayIndex),
    flow: "ack",
  };
  if (viewer) {
    if (viewer.desktop) args.cursor = "local";
    if (preset === "native" || preset === "pixel" || preset === "auto") args.still = "png";
    if (screenQueue(viewer, preset, backgroundFrames) === "latest") args.queue = "latest";
    if ((!viewer.desktop || viewer.macSafari) && (preset === "native" || preset === "pixel")) args.regions = "png";
    if (preset === "auto") args.motion = "1080";
  }
  if (viewer && preset === "native" && targetViewport?.detail) {
    args.detail = targetViewport.detail;
  } else if (
    preset !== "pixel" && targetViewport &&
    targetViewport.width >= 320 &&
    targetViewport.height >= 240
  ) {
    args.vw = String(Math.round(targetViewport.width));
    args.vh = String(Math.round(targetViewport.height));
    if (targetViewport.stretch) {
      args.fit = "stretch";
    }
  }
  return createCommand(reqId, "screen", "subscribe", args);
}

export function buildScreenUnsubscribeCommand(reqId: string): CommandEnvelope {
  return createCommand(reqId, "screen", "unsubscribe");
}

export function buildNormMoveCommand(
  reqId: string,
  normX: number,
  normY: number,
): CommandEnvelope {
  return createCommand(reqId, "pointer", "move_norm", {
    x: normX.toFixed(4),
    y: normY.toFixed(4),
  });
}

export function buildNormTapCommand(
  reqId: string,
  normX: number,
  normY: number,
  button: "left" | "right" | "middle" = "left",
  clicks = 1,
): CommandEnvelope {
  return createCommand(reqId, "pointer", "tap_norm", {
    x: normX.toFixed(4),
    y: normY.toFixed(4),
    button,
    clicks: String(clicks),
  });
}

export function buildNormDragCommand(
  reqId: string,
  phase: "start" | "move" | "end",
  normX: number,
  normY: number,
): CommandEnvelope {
  return createCommand(reqId, "pointer", "drag_norm", {
    phase,
    x: normX.toFixed(4),
    y: normY.toFixed(4),
  });
}

export interface CaretProbeResult {
  active: boolean;
  x?: number;
  y?: number;
}

export function buildProbeCaretCommand(reqId: string): CommandEnvelope {
  return createCommand(reqId, "pointer", "probe_caret");
}

export function parseCaretProbe(raw?: string): CaretProbeResult | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as { active?: unknown; x?: unknown; y?: unknown };
    return {
      active: Boolean(parsed.active),
      x: typeof parsed.x === "number" && Number.isFinite(parsed.x) ? parsed.x : undefined,
      y: typeof parsed.y === "number" && Number.isFinite(parsed.y) ? parsed.y : undefined,
    };
  } catch {
    return null;
  }
}

export interface VisualViewportSnapshot {
  vvLeft: number;
  vvTop: number;
  vvWidth: number;
  vvHeight: number;
  keyboardOpen: boolean;
}

/**
 * Tracks mobile/tablet visualViewport geometry across both `resizes-content`
 * and Fullscreen / iOS Safari `overlays-content` modes so soft-keyboard pop-up
 * immediately shrinks the visible stage and triggers camera focus pan before
 * the user types a single character.
 */
export class VisualViewportTracker {
  private baselineW = 0;
  private baselineH = 0;
  private wasKeyboardOpen = false;
  private blurHoldUntilMs = -1;

  resetBaseline(): void {
    this.baselineW = 0;
    this.baselineH = 0;
    this.wasKeyboardOpen = false;
    this.blurHoldUntilMs = -1;
  }

  update(
    layoutW: number,
    layoutH: number,
    vvLeft: number,
    vvTop: number,
    vvWidth: number,
    vvHeight: number,
    textInputFocused: boolean,
    nowMs = 0,
  ): VisualViewportSnapshot {
    const safeW = Math.max(1, Math.round(vvWidth || layoutW));
    const safeH = Math.max(1, Math.round(vvHeight || layoutH));
    const maxH = Math.max(Math.round(layoutH), safeH);

    const widthDelta = Math.abs(safeW - this.baselineW);
    const activeKb = textInputFocused || this.wasKeyboardOpen;
    // In landscape fullscreen on punch-hole Android phones, opening the IME
    // applies camera-cutout / nav-bar side insets (45-96 CSS px) while height
    // collapses. Treat <=15% width shifts (up to 112px) during editing as side
    // insets rather than an orientation rotation so baselineH is preserved.
    const sideInsetLimit =
      activeKb && this.baselineW > 0
        ? Math.max(32, Math.min(112, Math.round(this.baselineW * 0.15)))
        : 32;

    if (this.baselineW <= 0 || widthDelta > sideInsetLimit) {
      this.baselineW = safeW;
      this.baselineH = maxH;
      this.wasKeyboardOpen = false;
      this.blurHoldUntilMs = -1;
    } else if (textInputFocused) {
      if (maxH > this.baselineH) {
        this.baselineH = maxH;
      }
      this.blurHoldUntilMs = -1;
    } else if (this.wasKeyboardOpen) {
      if (this.blurHoldUntilMs < 0) {
        this.blurHoldUntilMs = nowMs + 600;
      }
      if (maxH >= this.baselineH - 40 || nowMs >= this.blurHoldUntilMs) {
        this.baselineH = maxH;
        this.wasKeyboardOpen = false;
        this.blurHoldUntilMs = -1;
      }
    } else {
      this.baselineH = maxH;
    }

    // Never infer a soft keyboard unless an editable input is focused or was just blurred
    // while the keyboard was open; browser fullscreen exit (restoring tab/address bars) can
    // shrink viewport height by 100-130px without any virtual keyboard involvement.
    const keyboardActiveContext = textInputFocused || this.wasKeyboardOpen;
    const keyboardOpen = keyboardActiveContext && this.baselineH - safeH >= 90;
    if (keyboardOpen) {
      this.wasKeyboardOpen = true;
    } else if (!textInputFocused) {
      this.wasKeyboardOpen = false;
      this.blurHoldUntilMs = -1;
    }

    return {
      vvLeft: Math.max(0, Math.round(vvLeft)),
      vvTop: Math.max(0, Math.round(vvTop)),
      vvWidth: safeW,
      vvHeight: safeH,
      keyboardOpen,
    };
  }
}

export class ScreenMiniKbState {
  visible = false;
  pinned = false;
  autoShown = false;

  toggleManual(): boolean {
    if (this.visible) {
      this.visible = false;
      this.pinned = false;
      this.autoShown = false;
    } else {
      this.visible = true;
      this.pinned = true;
      this.autoShown = false;
    }
    return this.visible;
  }

  close(): void {
    this.visible = false;
    this.pinned = false;
    this.autoShown = false;
  }

  onCaretProbe(active: boolean, inputBusy: boolean): boolean {
    if (active) {
      if (!this.visible) {
        this.visible = true;
        this.autoShown = true;
      }
    } else if (this.visible && this.autoShown && !this.pinned && !inputBusy) {
      this.visible = false;
      this.autoShown = false;
    }
    return this.visible;
  }
}

/**
 * Determines effective canvas rotation:
 * - Outside immersive fullscreen, or when the OS viewport is already landscape (`physW >= physH`),
 *   use `0` degrees so natural OS rotation renders without double-rotating.
 * - In immersive fullscreen while OS viewport remains portrait (e.g. iPhone Portrait Orientation Lock ON),
 *   project the desktop rotated `90` (notch-left) or `270` (notch-right) degrees to fill the whole screen!
 */
export function resolveEffectiveRotation(
  immersive: boolean,
  physW: number,
  physH: number,
  preferredPortraitRotation: 90 | 270 = 90,
): ScreenRotationDeg {
  if (!immersive || physW >= physH) {
    return 0;
  }
  return preferredPortraitRotation;
}

export function toLogicalViewportSize(
  physW: number,
  physH: number,
  rotation: ScreenRotationDeg,
): { width: number; height: number } {
  if (rotation === 90 || rotation === 270) {
    return { width: physH, height: physW };
  }
  return { width: physW, height: physH };
}

export function physicalPointToLogical(
  px: number,
  py: number,
  physW: number,
  physH: number,
  rotation: ScreenRotationDeg,
): { x: number; y: number } {
  if (rotation === 90) {
    // Notch on left, charging port on right
    return { x: py, y: physW - px };
  }
  if (rotation === 270) {
    // Notch on right, charging port on left
    return { x: physH - py, y: px };
  }
  return { x: px, y: py };
}

export {
  DIRECT_TOUCH_DRAG_HOLD_MS,
  DirectTouchGestureEngine,
  physicalDeltaToLogical,
  type DirectTouchOutput,
  type NormResolver,
} from "./screen_gestures.ts";

// Request during the original click. A later resize callback no longer has
// browser user activation. Older WebKit may signal success only via events.
export async function requestNativeScreen(lockLandscape: boolean): Promise<boolean> {
  const root = document.documentElement as HTMLElement & { webkitRequestFullscreen?: () => Promise<void> | void };
  try {
    if (!nativeFullscreen()) {
      if (root.requestFullscreen) await root.requestFullscreen({ navigationUI: "hide" });
      else if (root.webkitRequestFullscreen) await root.webkitRequestFullscreen();
      else return false;
    }
    if (lockLandscape && nativeFullscreen()) {
      const orientation = screen.orientation as ScreenOrientation & { lock?: (mode: string) => Promise<void> };
      await orientation?.lock?.("landscape").catch(() => {});
    }
  } catch { /* Keep the in-page controls available when the browser declines. */ }
  return nativeFullscreen();
}

export function leaveNativeScreen(): void {
  const doc = document as Document & {
    webkitFullscreenElement?: Element | null;
    webkitExitFullscreen?: () => Promise<void> | void;
  };
  try { screen.orientation?.unlock?.(); } catch { /* Some desktops have no orientation lock. */ }
  try {
    if (document.fullscreenElement && document.exitFullscreen) void document.exitFullscreen().catch(() => {});
    else if (doc.webkitFullscreenElement) void Promise.resolve(doc.webkitExitFullscreen?.()).catch(() => {});
  } catch { /* The browser may have handled Escape first. */ }
}

export class FullscreenStateController {
  immersive = false;
  autoImmersive = false;
  private suppressedUntilPortrait = false;

  enterManual(): void {
    this.immersive = true;
    this.autoImmersive = false;
    this.suppressedUntilPortrait = false;
  }

  exitManual(): void {
    this.immersive = false;
    this.autoImmersive = false;
    // Prevent subsequent landscape resize events (fired by exitFullscreen) from trapping Android back in fullscreen
    this.suppressedUntilPortrait = true;
  }

  onViewportResize(innerW: number, innerH: number, isDeviceLandscape = innerW > innerH): boolean {
    const genuineLandscape = isDeviceLandscape && innerW > innerH * 1.15;
    if (!genuineLandscape) {
      this.suppressedUntilPortrait = false;
      if (this.immersive && this.autoImmersive) {
        this.immersive = false;
        this.autoImmersive = false;
      }
      return this.immersive;
    }

    if (!this.immersive && !this.suppressedUntilPortrait) {
      this.immersive = true;
      this.autoImmersive = true;
    }
    return this.immersive;
  }
}

export function resolveStageDeviceSize(
  cssW: number,
  cssH: number,
  dpr: number,
  observedDevW: number,
  observedDevH: number,
): { devW: number; devH: number } {
  const safeDpr = dpr > 0 ? dpr : 1;
  const estDevW = Math.max(1, Math.round(cssW * safeDpr));
  const estDevH = Math.max(1, Math.round(cssH * safeDpr));
  return {
    devW: observedDevW > 0 && Math.abs(observedDevW - estDevW) <= 2 ? observedDevW : estDevW,
    devH: observedDevH > 0 && Math.abs(observedDevH - estDevH) <= 2 ? observedDevH : estDevH,
  };
}

/**
 * Projects a CSS-space fitted rectangle onto integer physical device pixels so
 * letterbox borders and 1px desktop text strokes never land on a 0.5px boundary.
 */
export function snapRectToDevicePixels(
  cssRect: ContainedRect,
  cssLogicalW: number,
  cssLogicalH: number,
  devLogicalW: number,
  devLogicalH: number,
  source?: { width: number; height: number },
): ContainedRect {
  if (cssLogicalW <= 0 || cssLogicalH <= 0 || devLogicalW <= 0 || devLogicalH <= 0) {
    return { left: 0, top: 0, width: 0, height: 0 };
  }
  const scaleX = devLogicalW / cssLogicalW;
  const scaleY = devLogicalH / cssLogicalH;
  const rect = {
    left: Math.round(cssRect.left * scaleX),
    top: Math.round(cssRect.top * scaleY),
    width: Math.round(cssRect.width * scaleX),
    height: Math.round(cssRect.height * scaleY),
  };
  if (source) {
    // A single physical pixel of height rounding in a 16:9 window can
    // add two to its fitted width. Avoid an expensive full-canvas rescale
    // for that extra row, without clipping more of an oversized image.
    const dx = rect.width - source.width, dy = rect.height - source.height;
    if (dx >= -1 && dx <= 2 && dy >= -1 && dy <= 2 && (dx <= 1 || dy <= 1)) {
      rect.left += Math.trunc(dx / 2);
      rect.top += Math.trunc(dy / 2);
      rect.width = source.width;
      rect.height = source.height;
    }
  }
  return rect;
}

/**
 * Manages desktop viewport fitting (aspect-preserving or full-bleed `stretchFill`),
 * pinch-to-zoom (1x..4x), pan clamping, and exact inverse mapping from mobile client
 * coordinates (including 90/270-deg portrait-locked landscape projection) to normalized
 * [0..1] desktop coordinates.
 */
export class ScreenViewportTransform {
  zoom = 1;
  panX = 0;
  panY = 0;
  stretchFill = false;
  keyboardOpen = false;
  focusNormX = 0.5;
  focusNormY = 0.5;
  private unobstructedLogicalW = 0;
  private unobstructedLogicalH = 0;
  private userPannedDuringKb = false;

  constructor(stretchFill = false) {
    this.stretchFill = stretchFill;
  }

  reset(): void {
    this.zoom = 1;
    this.panX = 0;
    this.panY = 0;
    this.userPannedDuringKb = false;
  }

  setKeyboardFocus(normX: number, normY: number): void {
    if (Number.isFinite(normX)) {
      this.focusNormX = Math.max(0, Math.min(1, normX));
    }
    if (Number.isFinite(normY)) {
      this.focusNormY = Math.max(0, Math.min(1, normY));
    }
    this.userPannedDuringKb = false;
  }

  setKeyboardOpen(open: boolean): boolean {
    if (this.keyboardOpen === open) return false;
    this.keyboardOpen = open;
    this.userPannedDuringKb = false;
    if (!open && this.zoom <= 1.03) {
      this.panX = 0;
      this.panY = 0;
    }
    return true;
  }

  /**
   * If pinch-zoomed in (`zoom > 1.03`), resets zoom back to 100% while keeping
   * `stretchFill`. Otherwise toggles full-bleed `stretchFill` (`铺满`) so 16:10
   * tablets and 20:9 phones can fill the whole screen with zero black bars.
   */
  toggleStretchOrResetZoom(): boolean {
    if (this.zoom > 1.03) {
      this.reset();
      return this.stretchFill;
    }
    this.stretchFill = !this.stretchFill;
    this.reset();
    return this.stretchFill;
  }

  computeImageRect(
    logicalW: number,
    logicalH: number,
    imageW: number,
    imageH: number,
  ): ContainedRect {
    if (logicalW <= 0 || logicalH <= 0 || imageW <= 0 || imageH <= 0) {
      return { left: 0, top: 0, width: 0, height: 0 };
    }
    if (!this.keyboardOpen) {
      this.unobstructedLogicalW = logicalW;
      this.unobstructedLogicalH = logicalH;
    }

    let refW = logicalW;
    let refH = logicalH;
    if (this.keyboardOpen) {
      const tolW = Math.max(32, Math.min(112, Math.round(this.unobstructedLogicalW * 0.15)));
      const tolH = Math.max(32, Math.min(112, Math.round(this.unobstructedLogicalH * 0.15)));
      const sameAxisAvailable =
        this.unobstructedLogicalW > 0 &&
        this.unobstructedLogicalH > 0 &&
        (Math.abs(logicalW - this.unobstructedLogicalW) <= tolW ||
          Math.abs(logicalH - this.unobstructedLogicalH) <= tolH);
      if (sameAxisAvailable) {
        refW = Math.max(logicalW, this.unobstructedLogicalW);
        refH = Math.max(logicalH, this.unobstructedLogicalH);
      } else if (logicalW >= logicalH) {
        refH = Math.max(logicalH, logicalW * (imageH / imageW));
      } else {
        refW = Math.max(logicalW, logicalH * (imageW / imageH));
      }
    }

    let width: number;
    let height: number;
    if (this.stretchFill) {
      width = refW * this.zoom;
      height = refH * this.zoom;
    } else {
      const baseScale = Math.min(refW / imageW, refH / imageH);
      width = imageW * baseScale * this.zoom;
      height = imageH * baseScale * this.zoom;
    }

    const maxPanX = Math.max(0, (width - logicalW) / 2);
    const maxPanY = Math.max(0, (height - logicalH) / 2);
    if (this.keyboardOpen && !this.userPannedDuringKb) {
      this.panX = (0.5 - this.focusNormX) * width;
      this.panY = (0.5 - this.focusNormY) * height;
    }
    this.panX = Math.max(-maxPanX, Math.min(maxPanX, this.panX));
    this.panY = Math.max(-maxPanY, Math.min(maxPanY, this.panY));

    return {
      left: (logicalW - width) / 2 + this.panX,
      top: (logicalH - height) / 2 + this.panY,
      width,
      height,
    };
  }

  applyPinchAndPan(
    scaleFactor: number,
    logicalDeltaPanX: number,
    logicalDeltaPanY: number,
    logicalW: number,
    logicalH: number,
    imageW: number,
    imageH: number,
    anchor?: { x: number; y: number },
  ): void {
    const nextZoom = Math.max(1, Math.min(4, this.zoom * scaleFactor));
    const ratio = nextZoom / this.zoom;
    this.zoom = nextZoom;
    if (this.keyboardOpen) {
      this.userPannedDuringKb = true;
    }
    // Scale around the previous midpoint, then translate with the two fingers.
    const offsetX = anchor ? anchor.x - logicalW / 2 : 0;
    const offsetY = anchor ? anchor.y - logicalH / 2 : 0;
    this.panX = this.panX * ratio + logicalDeltaPanX + offsetX * (1 - ratio);
    this.panY = this.panY * ratio + logicalDeltaPanY + offsetY * (1 - ratio);
    this.computeImageRect(logicalW, logicalH, imageW, imageH);
  }

  clientToNormalized(
    logicalX: number,
    logicalY: number,
    logicalW: number,
    logicalH: number,
    imageW: number,
    imageH: number,
    mouse?: "hover" | "exit",
  ): { x: number; y: number } | null {
    const rect = this.computeImageRect(logicalW, logicalH, imageW, imageH);
    if (rect.width <= 0 || rect.height <= 0) {
      return null;
    }
    if (mouse === "exit") {
      logicalX = Math.max(0, Math.min(logicalW, logicalX));
      logicalY = Math.max(0, Math.min(logicalH, logicalY));
    }
    const relX = (logicalX - rect.left) / rect.width;
    const relY = (logicalY - rect.top) / rect.height;
    if (mouse !== "exit" && (relX < 0 || relX > 1 || relY < 0 || relY > 1)) {
      return null;
    }
    // A Retina browser can stop several source pixels short of the Windows
    // taskbar. Give hover a narrow edge target without expanding hit tests
    // for clicks, touch, or a zoomed image's invisible edges.
    const axis = (relative: number, start: number, span: number, limit: number) => {
      if (mouse && start >= -0.5 && relative * span <= 3) return 0;
      if (mouse && start + span <= limit + 0.5 && (1 - relative) * span <= 3) return 1;
      return Math.max(0, Math.min(1, relative));
    };
    return { x: axis(relX, rect.left, rect.width, logicalW), y: axis(relY, rect.top, rect.height, logicalH) };
  }

  physicalClientToNormalized(
    physX: number,
    physY: number,
    physW: number,
    physH: number,
    imageW: number,
    imageH: number,
    rotation: ScreenRotationDeg = 0,
    mouse?: "hover" | "exit",
  ): { x: number; y: number } | null {
    const logicalSize = toLogicalViewportSize(physW, physH, rotation);
    const logicalPt = physicalPointToLogical(physX, physY, physW, physH, rotation);
    return this.clientToNormalized(
      logicalPt.x,
      logicalPt.y,
      logicalSize.width,
      logicalSize.height,
      imageW,
      imageH,
      mouse,
    );
  }
}

export function screenHelpForHost(platform: string) {
  if (platform === "windows") {
    return {
      title: "Windows 桌面暂不可用",
      detail: "请在电脑上解锁 Windows，确认显示器已连接，并在当前用户桌面运行 LAN Control。锁屏和系统安全提示期间暂停画面。",
      button: "重新检查桌面",
    };
  }
  return {
    title: "需开启电脑「录屏与系统录音」权限",
    detail: "在 Mac「系统设置 → 隐私与安全 → 录屏与系统录音」中允许运行 LAN Control 的终端或应用录屏。",
    button: "在电脑端弹出录屏授权",
  };
}

export function renderScreenHelp(platform: string): void {
  const help = screenHelpForHost(platform);
  const card = document.getElementById("screen-perm-card")!;
  card.querySelector(".hint-primary")!.textContent = help.title;
  card.querySelector(".hint-sub")!.textContent = help.detail;
  document.getElementById("btn-request-screen-perm")!.textContent = help.button;
}

// The socket has already authenticated these frames in order. Only overlap
// complete JPEGs and palette PNGs. Patches, idle refreshes and detail views
// wait for both slots and never race a change of reference.
export class ScreenDecoder {
  private version = 0;
  private active = 0;
  private parallel = false;
  private issued = 0;
  private completed = 0;
  private queued?: { bytes: Uint8Array; decryptMs: number };
  private readonly draw: (frame: DecodedScreenFrame, bitmap: ImageBitmap) => void;
  private readonly decode: (frame: DecodedScreenFrame) => Promise<ImageBitmap>;
  private readonly onAck?: (seq: number, decoded: boolean) => void;
  private readonly stats?: Diagnostics;
  private readonly canOverlap?: () => boolean;

  constructor(
    draw: (frame: DecodedScreenFrame, bitmap: ImageBitmap) => void,
    decode = (frame: DecodedScreenFrame) =>
      createImageBitmap(new Blob([frame.jpegBytes as BlobPart], { type: frame.png ? "image/png" : "image/jpeg" })),
    onAck?: (seq: number, decoded: boolean) => void,
    stats?: Diagnostics,
    canOverlap?: () => boolean,
  ) {
    this.draw = draw;
    this.decode = decode;
    this.onAck = onAck;
    this.stats = stats;
    this.canOverlap = canOverlap;
  }

  clear(): void {
    this.version++;
    this.active = 0;
    this.queued = undefined;
  }

  push(bytes: Uint8Array, decryptMs = 0): void {
    if (this.queued) this.stats?.count("skipped");
    this.queued = { bytes, decryptMs };
    void this.process();
  }

  private async process(): Promise<void> {
    if (!this.queued || this.active >= 2 || (this.active && (!this.parallel || !this.canOverlap?.()))) return;
    const { bytes, decryptMs } = this.queued;
    const frame = decodeScreenFrame(bytes);
    // The PNG IHDR colour type is at byte 25, relative to the image payload.
    const indexed = !!frame?.png && !frame.detail && !frame.region && frame.jpegBytes[25] === 3;
    const independent = !!frame && !frame.region && !frame.detail && (!frame.png || indexed);
    if (this.active && !independent) return;
    this.queued = undefined;
    if (!frame) {
      this.stats?.count("errors");
      if (bytes.length >= SCREEN_FRAME_HEADER_BYTES && bytes[0] === SCREEN_FRAME_OPCODE) {
        this.onAck?.(new DataView(bytes.buffer, bytes.byteOffset).getUint32(8), false);
      }
      return;
    }
    const version = this.version;
    // Arrival order also handles a wrapping u32 sequence and a same-seq retry.
    const order = ++this.issued;
    this.parallel = independent;
    if (++this.active === 2) this.stats?.count("parallelDecodes");
    let decoded = false;
    try {
      const start = performance.now();
      const bitmap = await this.decode(frame);
      if (version !== this.version || order < this.completed) {
        bitmap.close();
        if (version === this.version) this.stats?.count("skipped");
        return;
      }
      this.draw(frame, bitmap);
      decoded = true;
      this.stats?.decoded(frame.width, frame.height, !!frame.png, performance.now() - start,
        !!frame.region, !!frame.detail, indexed ? { bytes: bytes.byteLength, decryptMs } : undefined, bytes.byteLength);
    } catch {
      if (version === this.version) this.stats?.count("errors");
    } finally {
      if (version === this.version) {
        this.active--;
        // ACKs are cumulative. Never acknowledge a late result over a newer one.
        if (order > this.completed) {
          this.completed = order;
          this.onAck?.(frame.seq, decoded);
        }
        if (this.queued) void this.process();
      }
    }
  }
}

export class ScreenCanvasView {
  private readonly magnifier: Magnifier;
  get scaling() { return this.magnifier.mode; }
  get gpuSetupMs() { return this.magnifier.setupMs; }
  prepareZoom() { this.magnifier.prepare(); }
  private ctx: CanvasRenderingContext2D | null = null;
  private rafId: number | null = null;
  private readonly preview = document.getElementById("screen-drag-preview") as HTMLCanvasElement;
  private previewPoint: { x: number; y: number } | null = null;
  private previewRaf: number | null = null;
  private cssW = 0;
  private cssH = 0;
  private devW = 0;
  private devH = 0;
  private unobstructedDevW = 0;
  private unobstructedDevH = 0;
  private observedDevW = 0;
  private observedDevH = 0;
  private lastRotStr = "";
  private lastZoomKey = "";
  private readonly stage: HTMLElement;
  private readonly canvas: HTMLCanvasElement;
  private readonly rotateBtn: HTMLElement | null;
  private readonly resetZoomBtn: HTMLElement;
  private readonly floatZoomBtn: HTMLElement | null;
  private readonly coverBtn = document.getElementById("btn-float-cover")!;

  private readonly macSafari: boolean;

  constructor(onResize: () => void, macSafari = false) {
    this.macSafari = macSafari;
    this.magnifier = new Magnifier(onResize);
    this.stage = document.getElementById("screen-stage")!;
    this.canvas = document.getElementById("screen-canvas") as HTMLCanvasElement;
    this.rotateBtn = document.getElementById("btn-float-rotate");
    this.resetZoomBtn = document.getElementById("btn-screen-reset-zoom")!;
    this.floatZoomBtn = document.getElementById("btn-float-zoom-reset");
    if (typeof ResizeObserver === "function") {
      const ro = new ResizeObserver((entries) => {
        for (const entry of entries) {
          const dpBox = (
            entry as ResizeObserverEntry & {
              devicePixelContentBoxSize?: ReadonlyArray<{ inlineSize: number; blockSize: number }>;
            }
          ).devicePixelContentBoxSize?.[0];
          if (dpBox && dpBox.inlineSize > 0 && dpBox.blockSize > 0) {
            this.observedDevW = Math.round(dpBox.inlineSize);
            this.observedDevH = Math.round(dpBox.blockSize);
          }
        }
        this.refreshSize();
        onResize();
      });
      try {
        ro.observe(this.stage, { box: "device-pixel-content-box" });
      } catch {
        ro.observe(this.stage);
      }
    }
  }

  refreshSize(): void {
    // Always measure `this.stage` (never `this.canvas`), so `<canvas width height>`
    // backing-store mutations can never feed back into layout or orientation checks.
    const style = window.getComputedStyle(this.stage);
    const bx =
      (Number.parseFloat(style.borderLeftWidth) || 0) +
      (Number.parseFloat(style.borderRightWidth) || 0);
    const by =
      (Number.parseFloat(style.borderTopWidth) || 0) +
      (Number.parseFloat(style.borderBottomWidth) || 0);
    const rect = this.stage.getBoundingClientRect();
    const w = (rect.width > bx ? rect.width - bx : 0) || this.stage.clientWidth;
    const h = (rect.height > by ? rect.height - by : 0) || this.stage.clientHeight;
    if (w > 0 && h > 0) {
      this.cssW = w;
      this.cssH = h;
      const resolved = resolveStageDeviceSize(
        w,
        h,
        window.devicePixelRatio || 1,
        this.observedDevW,
        this.observedDevH,
      );
      this.devW = resolved.devW;
      this.devH = resolved.devH;
      const collapsingForInput =
        document.activeElement?.id === "screen-quick-input" &&
        this.unobstructedDevH > 0 &&
        Math.abs(resolved.devW - this.unobstructedDevW) <= Math.round(this.unobstructedDevW * 0.16) &&
        this.unobstructedDevH - resolved.devH >= 180;
      if (!document.body.classList.contains("kb-open") && !collapsingForInput) {
        this.unobstructedDevW = resolved.devW;
        this.unobstructedDevH = resolved.devH;
      }
    }
  }

  getTargetViewport(
    preset: ScreenQualityName,
    transform: ScreenViewportTransform,
    resolveRot: (physW: number, physH: number) => ScreenRotationDeg,
    desktopFrame?: { width: number; height: number },
  ): ScreenTargetViewport | undefined {
    if (preset !== "native" && preset !== "auto") {
      return undefined;
    }
    if (this.cssW <= 0 || this.cssH <= 0) {
      this.refreshSize();
    }
    const baseDevW =
      transform.keyboardOpen && this.unobstructedDevW > 0 ? this.unobstructedDevW : this.devW;
    const baseDevH =
      transform.keyboardOpen && this.unobstructedDevH > 0 ? this.unobstructedDevH : this.devH;
    const rot = resolveRot(this.cssW, this.cssH);
    const logicalDev = toLogicalViewportSize(baseDevW, baseDevH, rot);
    const scaled = nativeScreenViewport(logicalDev.width, logicalDev.height, transform.zoom, transform.stretchFill);
    if (desktopFrame && preset === "native" && transform.zoom > 1 && desktopFrame.width > 0 && desktopFrame.height > 0) {
      const css = toLogicalViewportSize(this.cssW, this.cssH, rot);
      const rect = transform.computeImageRect(css.width, css.height, desktopFrame.width, desktopFrame.height);
      const target = desktopZoomViewport(rect, css.width, css.height, logicalDev, transform.zoom);
      if (target?.detail || (target && !transform.keyboardOpen && !transform.stretchFill)) return target;
    }
    return scaled;
  }

  schedule(drawNow: () => void): void {
    if (this.rafId !== null) return;
    this.rafId = window.requestAnimationFrame(() => {
      this.rafId = null;
      drawNow();
    });
  }

  private context(): CanvasRenderingContext2D | null {
    if (this.ctx) return this.ctx;
    // Do NOT pass `desynchronized: true`: on 120Hz/LTPO Android tablets,
    // Chromium's uncomposited SurfaceControl swapchain ping-pongs between
    // adjacent HardwareBuffers ("identical frames flickering"). Standard
    // double-buffered VSync compositing eliminates the flicker completely.
    this.ctx =
      this.canvas.getContext("2d", { alpha: false }) ??
      this.canvas.getContext("2d");
    return this.ctx;
  }

  previewDrag(point: { x: number; y: number } | null, dragging: boolean): void {
    this.previewPoint = point;
    if (!point) {
      if (this.previewRaf !== null) window.cancelAnimationFrame(this.previewRaf);
      this.previewRaf = null;
      if (!this.preview.classList.contains("hidden")) {
        this.preview.classList.add("hidden");
        this.preview.width = 1; // Drop the previous desktop pixels as well.
      }
      return;
    }
    this.preview.classList.toggle("dragging", dragging);
    if (this.previewRaf === null) {
      this.previewRaf = window.requestAnimationFrame(() => {
        this.previewRaf = null;
        this.drawPreview();
      });
    }
  }

  // Sample the already rotated and zoomed canvas locally. The lens is a
  // sibling, so it can neither capture input nor recursively magnify itself.
  private drawPreview(): void {
    if (!this.previewPoint) return;
    const bounds = this.canvas.getBoundingClientRect();
    const x = this.previewPoint.x - bounds.left;
    const y = this.previewPoint.y - bounds.top;
    const rotated = this.lastRotStr === "90" || this.lastRotStr === "270";
    const w = rotated ? 76 : 132;
    const h = rotated ? 132 : 76;
    const gap = 38;
    if (bounds.width < w + 12 || bounds.height < h + 12) return;
    let left = x - w / 2;
    let top = y - h / 2;
    if (rotated) {
      const right = x < w + gap || (this.lastRotStr === "90" && x + gap + w <= bounds.width);
      left = right ? x + gap : x - gap - w;
    } else {
      top = y < h + gap + 6 ? y + gap : y - gap - h;
    }
    left = Math.max(6, Math.min(bounds.width - w - 6, left));
    top = Math.max(6, Math.min(bounds.height - h - 6, top));
    const lens = this.preview;
    const sx = this.canvas.width / bounds.width;
    const sy = this.canvas.height / bounds.height;
    const width = Math.round(w * sx);
    const height = Math.round(h * sy);
    if (lens.width !== width || lens.height !== height) {
      lens.width = width;
      lens.height = height;
      lens.style.width = `${w}px`;
      lens.style.height = `${h}px`;
    }
    const ctx = lens.getContext("2d", { alpha: false });
    if (!ctx) return;
    ctx.setTransform(sx, 0, 0, sy, 0, 0);
    ctx.fillStyle = "#06080c";
    ctx.fillRect(0, 0, w, h);
    ctx.drawImage(this.magnifier.layer ?? this.canvas, (x - w / 4) * sx, (y - h / 4) * sy, width / 2, height / 2, 0, 0, w, h);
    ctx.beginPath();
    ctx.arc(w / 2, h / 2, 7, 0, Math.PI * 2);
    ctx.lineWidth = 3;
    ctx.strokeStyle = "#0c152b";
    ctx.stroke();
    ctx.lineWidth = 1.5;
    ctx.strokeStyle = "#fff";
    ctx.stroke();
    lens.style.transform = `translate(${left}px, ${top}px)`;
    lens.classList.remove("hidden");
  }

  clear(): void {
    this.magnifier.clear();
    this.canvas.style.imageRendering = "";
    this.previewDrag(null, false);
    this.coverBtn.classList.add("hidden");
    this.stage.classList.remove("controls-over-image");
    if (this.rafId !== null) {
      window.cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
    const ctx = this.context();
    if (ctx) {
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.fillStyle = "#06080c";
      ctx.fillRect(0, 0, this.canvas.width, this.canvas.height);
    }
  }

  syncScaleButton(transform: ScreenViewportTransform, pixels = false): void {
    const zoomed = pixels || transform.zoom > 1.03;
    const active = zoomed || transform.stretchFill;
    const btnText = zoomed
      ? `${Math.round(transform.zoom * 100)}% ↺`
      : transform.stretchFill
        ? "铺满 ✓"
        : "铺满";
    const zoomKey = `${active ? "1" : "0"}:${btnText}`;
    if (zoomKey !== this.lastZoomKey) {
      this.lastZoomKey = zoomKey;
      this.resetZoomBtn.classList.remove("hidden");
      this.resetZoomBtn.classList.toggle("active", active);
      this.resetZoomBtn.textContent = btnText;
      if (this.floatZoomBtn) {
        this.floatZoomBtn.classList.remove("hidden");
        this.floatZoomBtn.classList.toggle("active", active);
        this.floatZoomBtn.textContent = zoomed ? btnText : transform.stretchFill ? "恢复比例" : "拉伸铺满";
      }
    }
  }

  draw(
    bitmap: ImageBitmap | HTMLCanvasElement | null,
    frameW: number,
    frameH: number,
    transform: ScreenViewportTransform,
    resolveRot: (physW: number, physH: number) => ScreenRotationDeg,
    limitBackingStore = false,
    pixels = false,
    detail?: DetailLayout,
    nativeScaling = false,
  ): void {
    if (this.cssW <= 0 || this.cssH <= 0) this.refreshSize();
    const cssW = this.cssW;
    const cssH = this.cssH;
    let devW = this.devW;
    let devH = this.devH;
    if (cssW <= 0 || cssH <= 0 || devW <= 0 || devH <= 0) return;

    const rot = resolveRot(cssW, cssH);
    if (pixels && bitmap) {
      const size = toLogicalViewportSize(devW, devH, rot);
      transform.zoom = sourcePixelZoom(size.width, size.height, frameW, frameH);
    }
    this.syncScaleButton(transform, pixels);
    const rotStr = String(rot);
    if (rotStr !== this.lastRotStr) {
      this.lastRotStr = rotStr;
      this.stage.dataset.rot = rotStr;
      if (this.rotateBtn) this.rotateBtn.classList.toggle("hidden", rot === 0);
    }
    if (!bitmap) return;

    if (limitBackingStore && !transform.stretchFill && transform.zoom === 1) {
      const source = toLogicalViewportSize(frameW, frameH, rot);
      ({ width: devW, height: devH } = fitCanvasToSource(devW, devH, source.width, source.height));
    }
    if (this.canvas.width !== devW || this.canvas.height !== devH) {
      this.canvas.width = devW;
      this.canvas.height = devH;
    }
    const ctx = this.context();
    if (!ctx) return;

    const cssLogical = toLogicalViewportSize(cssW, cssH, rot);
    const devLogical = toLogicalViewportSize(devW, devH, rot);
    const showCover = !pixels && !transform.keyboardOpen && !transform.stretchFill && transform.zoom <= 1.03 &&
      coverZoom(cssLogical.width, cssLogical.height, frameW, frameH) > 1.05;
    this.coverBtn.classList.toggle("hidden", !showCover);
    const cssRect = transform.computeImageRect(cssLogical.width, cssLogical.height, frameW, frameH);
    this.stage.classList.toggle("controls-over-image", rot !== 0 || cssRect.top < 48);
    this.stage.classList.toggle("no-keyboard-space", rot !== 0 || cssH - cssRect.top - cssRect.height < 45);
    const devRect = snapRectToDevicePixels(
      cssRect,
      cssLogical.width,
      cssLogical.height,
      devLogical.width,
      devLogical.height,
      { width: frameW, height: frameH },
    );

    ctx.setTransform(1, 0, 0, 1, 0, 0);
    const exactOneToOne = devRect.width === frameW && devRect.height === frameH;
    if (this.macSafari) {
      // At 542.5 CSS px on Retina, WebKit may resample a 1085 px canvas
      // even when drawImage is 1:1. Avoid that extra compositor filter
      // only when both the frame and the backing store match device pixels.
      const dpr = window.devicePixelRatio || 1;
      const direct = exactOneToOne && !detail && rot === 0 && (window.visualViewport?.scale ?? 1) === 1 &&
        devW === Math.round(cssW * dpr) && devH === Math.round(cssH * dpr);
      const sampling = direct ? "pixelated" : "";
      if (this.canvas.style.imageRendering !== sampling) this.canvas.style.imageRendering = sampling;
    }
    ctx.imageSmoothingEnabled = !exactOneToOne;
    if (!exactOneToOne) {
      ctx.imageSmoothingQuality = limitBackingStore ? "medium" : "high";
    }

    ctx.save();
    if (rot === 90) {
      ctx.translate(devW, 0);
      ctx.rotate(Math.PI / 2);
    } else if (rot === 270) {
      ctx.translate(0, devH);
      ctx.rotate(-Math.PI / 2);
    }

    // Only fill letterbox strips outside `devRect` (0 fillRects in `铺满` mode),
    // never flashing `#06080c` underneath the active desktop area.
    const lw = devLogical.width;
    const lh = devLogical.height;
    ctx.fillStyle = "#06080c";
    if (devRect.top > 0) {
      ctx.fillRect(0, 0, lw, devRect.top);
    }
    const bot = devRect.top + devRect.height;
    if (bot < lh) {
      ctx.fillRect(0, bot, lw, lh - bot);
    }
    const topClamp = Math.max(0, devRect.top);
    const hClamp = Math.min(lh, bot) - topClamp;
    if (hClamp > 0) {
      if (devRect.left > 0) {
        ctx.fillRect(0, topClamp, devRect.left, hClamp);
      }
      const right = devRect.left + devRect.width;
      if (right < lw) {
        ctx.fillRect(right, topClamp, lw - right, hClamp);
      }
    }

    const filterFull = nativeScaling && !transform.stretchFill && !transform.keyboardOpen;
    this.magnifier.draw(ctx, bitmap, devRect, lw, lh, frameW, frameH, detail, rot, filterFull);
    ctx.restore();
    if (this.previewRaf === null) this.drawPreview();
  }
}

export interface ScreenInputController {
  closeMiniKeyboard: () => void;
  onCaretDetected: (active: boolean) => void;
  scheduleCaretProbe: (hintNorm?: { x: number; y: number }) => void;
  isEditableFocused: () => boolean;
  isKeyboardOpen: () => boolean;
  syncViewport: () => void;
  onFullscreenTransition: () => void;
}

export interface BindScreenInputOptions {
  nativeKeyboard: Pick<NativeKeyboardController, "enabled" | "disable">;
  transform: ScreenViewportTransform;
  nextReqId: () => string;
  sendCommand: (
    cmd: CommandEnvelope,
    onReply?: (data: string | undefined, ok: boolean) => void,
  ) => void;
  onViewportUpdated: () => void;
}

const NON_TEXT_INPUT_TYPES = new Set([
  "range",
  "button",
  "checkbox",
  "radio",
  "file",
  "submit",
  "reset",
]);

export function bindScreenInputViewport(opts: BindScreenInputOptions): ScreenInputController {
  const miniKb = document.getElementById("screen-mini-kb")!;
  const quickInput = document.getElementById("screen-quick-input") as HTMLInputElement;
  const kbToggleBtn = document.getElementById("btn-screen-kb-toggle")!;
  const floatKbBtn = document.getElementById("btn-float-kb")!;
  const closeKbBtn = document.getElementById("btn-screen-kb-close")!;
  const sendTextBtn = document.getElementById("btn-screen-send-text")!;
  const backspaceBtn = document.getElementById("btn-screen-backspace")!;
  const enterBtn = document.getElementById("btn-screen-enter")!;

  const kbState = new ScreenMiniKbState();
  const vvTracker = new VisualViewportTracker();
  let lastKeyboardOpen = false;
  let probeTimer: number | null = null;
  let probeGen = 0;
  let burstTimers: number[] = [];

  const isEditableFocused = (): boolean => {
    const el = document.activeElement as HTMLElement | null;
    if (!el) return false;
    if (el instanceof HTMLTextAreaElement) return true;
    if (el instanceof HTMLInputElement) {
      return !NON_TEXT_INPUT_TYPES.has(el.type);
    }
    return el.isContentEditable;
  };

  const syncMiniKbDom = (): void => {
    miniKb.classList.toggle("hidden", !kbState.visible);
    kbToggleBtn.classList.toggle("active", kbState.visible);
    floatKbBtn.classList.toggle("active", kbState.visible);
  };

  const syncViewport = (): void => {
    const vv = window.visualViewport;
    const snap = vvTracker.update(
      window.innerWidth,
      window.innerHeight,
      vv ? vv.offsetLeft : 0,
      vv ? vv.offsetTop : 0,
      vv ? vv.width : window.innerWidth,
      vv ? vv.height : window.innerHeight,
      isEditableFocused(),
      performance.now(),
    );

    const rootStyle = document.documentElement.style;
    if (snap.keyboardOpen) {
      rootStyle.setProperty("--vv-left", `${snap.vvLeft}px`);
      rootStyle.setProperty("--vv-top", `${snap.vvTop}px`);
      rootStyle.setProperty("--vv-width", `${snap.vvWidth}px`);
      rootStyle.setProperty("--vv-height", `${snap.vvHeight}px`);
    } else {
      rootStyle.removeProperty("--vv-left");
      rootStyle.removeProperty("--vv-top");
      rootStyle.removeProperty("--vv-width");
      rootStyle.removeProperty("--vv-height");
    }
    document.body.classList.toggle("kb-open", snap.keyboardOpen);

    if (window.scrollX !== 0 || window.scrollY !== 0) {
      window.scrollTo(0, 0);
    }

    lastKeyboardOpen = snap.keyboardOpen;
    opts.transform.setKeyboardOpen(snap.keyboardOpen);
    opts.onViewportUpdated();
  };

  const scheduleBurstSync = (): void => {
    for (const id of burstTimers) window.clearTimeout(id);
    burstTimers = [
      window.setTimeout(syncViewport, 50),
      window.setTimeout(syncViewport, 140),
      window.setTimeout(syncViewport, 280),
    ];
  };

  const toggleManualKb = (): void => {
    opts.nativeKeyboard.disable();
    const visible = kbState.toggleManual();
    syncMiniKbDom();
    if (visible) {
      quickInput.focus();
    } else {
      quickInput.blur();
    }
    syncViewport();
    scheduleBurstSync();
  };

  kbToggleBtn.addEventListener("click", toggleManualKb);
  floatKbBtn.addEventListener("click", () => {
    toggleManualKb();
    if (kbState.visible) {
      document.getElementById("screen-float-menu")?.classList.add("hidden");
      document.getElementById("screen-stage")?.classList.remove("tools-open");
      document.getElementById("btn-float-menu-toggle")?.setAttribute("aria-expanded", "false");
    }
  });
  const closeMiniKeyboard = () => {
    probeGen += 1;
    if (probeTimer !== null) window.clearTimeout(probeTimer);
    kbState.close();
    quickInput.blur();
    syncMiniKbDom();
    syncViewport();
    scheduleBurstSync();
  };
  closeKbBtn.addEventListener("click", closeMiniKeyboard);

  // Keep the bar in place through pointerup. Even Close must not blur
  // the editor and move its own hit target before the click is delivered.
  for (const btn of [sendTextBtn, backspaceBtn, enterBtn, closeKbBtn]) {
    btn.addEventListener("pointerdown", (ev) => ev.preventDefault());
  }

  let quickComposing = false;
  const sendQuickText = (): void => {
    const cmd = buildImeCommitCommand(opts.nextReqId(), quickInput.value);
    if (cmd) {
      opts.sendCommand(cmd);
      quickInput.value = "";
    }
  };

  quickInput.addEventListener("compositionstart", () => {
    quickComposing = true;
  });
  quickInput.addEventListener("compositionend", () => {
    quickComposing = false;
  });
  quickInput.addEventListener("keydown", (ev) => {
    if (ev.isComposing || quickComposing || ev.keyCode === 229) return;
    if (ev.key === "Enter") {
      ev.preventDefault();
      if (quickInput.value.length > 0) {
        sendQuickText();
      } else {
        opts.sendCommand(createCommand(opts.nextReqId(), "keyboard", "shortcut", { key: "Return" }));
      }
    } else if (ev.key === "Backspace" && quickInput.value.length === 0) {
      ev.preventDefault();
      opts.sendCommand(
        createCommand(opts.nextReqId(), "keyboard", "shortcut", { key: "Backspace" }),
      );
    }
  });
  sendTextBtn.addEventListener("click", sendQuickText);
  backspaceBtn.addEventListener("click", () => {
    opts.sendCommand(createCommand(opts.nextReqId(), "keyboard", "shortcut", { key: "Backspace" }));
  });
  enterBtn.addEventListener("click", () => {
    if (quickInput.value.length > 0) sendQuickText();
    opts.sendCommand(createCommand(opts.nextReqId(), "keyboard", "shortcut", { key: "Return" }));
  });

  window.visualViewport?.addEventListener("resize", syncViewport);
  window.visualViewport?.addEventListener("scroll", syncViewport);
  document.addEventListener("focusin", () => {
    syncViewport();
    scheduleBurstSync();
  });
  document.addEventListener("focusout", () => {
    syncViewport();
    scheduleBurstSync();
  });

  const onCaretDetected = (active: boolean): void => {
    const inputBusy = document.activeElement === quickInput || quickInput.value.length > 0;
    const prevVisible = kbState.visible;
    const nextVisible = kbState.onCaretProbe(active, inputBusy);
    if (nextVisible !== prevVisible || lastKeyboardOpen) {
      syncMiniKbDom();
      opts.onViewportUpdated();
    }
  };

  const runProbeAttempt = (gen: number, allowRetry: boolean): void => {
    const cmd = buildProbeCaretCommand(opts.nextReqId());
    opts.sendCommand(cmd, (data, ok) => {
      if (gen !== probeGen || !ok) return;
      const parsed = parseCaretProbe(data);
      if (!parsed) return;
      if (parsed.x !== undefined && parsed.y !== undefined) {
        opts.transform.setKeyboardFocus(parsed.x, parsed.y);
      }
      if (parsed.active) {
        onCaretDetected(true);
      } else if (allowRetry) {
        probeTimer = window.setTimeout(() => runProbeAttempt(gen, false), 115);
      } else {
        onCaretDetected(false);
      }
    });
  };

  const scheduleCaretProbe = (hintNorm?: { x: number; y: number }): void => {
    if (hintNorm) {
      opts.transform.setKeyboardFocus(hintNorm.x, hintNorm.y);
    }
    if (opts.nativeKeyboard.enabled()) return;
    probeGen += 1;
    const gen = probeGen;
    if (probeTimer !== null) {
      window.clearTimeout(probeTimer);
    }
    probeTimer = window.setTimeout(() => {
      probeTimer = null;
      runProbeAttempt(gen, true);
    }, 55);
  };

  const onFullscreenTransition = (): void => {
    vvTracker.resetBaseline();
    syncViewport();
    scheduleBurstSync();
  };

  syncViewport();

  return {
    closeMiniKeyboard,
    onCaretDetected,
    scheduleCaretProbe,
    isEditableFocused,
    isKeyboardOpen: () => lastKeyboardOpen,
    syncViewport,
    onFullscreenTransition,
  };
}
