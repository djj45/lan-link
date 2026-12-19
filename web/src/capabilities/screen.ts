import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";
import { buildImeCommitCommand } from "./keyboard.ts";

export const SCREEN_FRAME_OPCODE = 0x10;
export const SCREEN_FRAME_HEADER_BYTES = 12;

export type ScreenQualityName = "native" | "hd" | "balanced" | "eco";
export type ScreenTouchMode = "direct" | "trackpad";
export type ScreenRotationDeg = 0 | 90 | 270;

export interface ScreenQualityOption {
  key: ScreenQualityName;
  label: string;
  detail: string;
}

export const SCREEN_QUALITY_OPTIONS: readonly ScreenQualityOption[] = [
  { key: "native", label: "原生超清", detail: "点对点 CAS 锐化 · 4:4:4" },
  { key: "hd", label: "高清 2.5K", detail: "2560P · 60fps" },
  { key: "balanced", label: "流畅 1080P", detail: "1920P · 60fps" },
  { key: "eco", label: "极速 720P", detail: "1280P · 60fps" },
] as const;

export interface ScreenTargetViewport {
  width: number;
  height: number;
  stretch: boolean;
}

export interface DecodedScreenFrame {
  displayIndex: number;
  displayCount: number;
  width: number;
  height: number;
  seq: number;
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
  return {
    displayIndex: view.getUint8(1),
    displayCount: Math.max(1, view.getUint8(2)),
    width: view.getUint16(4, false),
    height: view.getUint16(6, false),
    seq: view.getUint32(8, false),
    jpegBytes: bytes.subarray(SCREEN_FRAME_HEADER_BYTES),
  };
}

export function buildScreenSubscribeCommand(
  reqId: string,
  preset: ScreenQualityName = "native",
  displayIndex = 0,
  targetViewport?: ScreenTargetViewport,
): CommandEnvelope {
  const args: Record<string, string> = {
    preset,
    display: String(displayIndex),
    flow: "ack",
  };
  if (
    targetViewport &&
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

    if (this.baselineW <= 0 || Math.abs(safeW - this.baselineW) > 32) {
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

export function physicalDeltaToLogical(
  pdx: number,
  pdy: number,
  rotation: ScreenRotationDeg,
): { dx: number; dy: number } {
  if (rotation === 90) {
    return { dx: pdy || 0, dy: -pdx || 0 };
  }
  if (rotation === 270) {
    return { dx: -pdy || 0, dy: pdx || 0 };
  }
  return { dx: pdx || 0, dy: pdy || 0 };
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
): ContainedRect {
  if (cssLogicalW <= 0 || cssLogicalH <= 0 || devLogicalW <= 0 || devLogicalH <= 0) {
    return { left: 0, top: 0, width: 0, height: 0 };
  }
  const scaleX = devLogicalW / cssLogicalW;
  const scaleY = devLogicalH / cssLogicalH;
  return {
    left: Math.round(cssRect.left * scaleX),
    top: Math.round(cssRect.top * scaleY),
    width: Math.round(cssRect.width * scaleX),
    height: Math.round(cssRect.height * scaleY),
  };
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
      const sameAxisAvailable =
        this.unobstructedLogicalW > 0 &&
        this.unobstructedLogicalH > 0 &&
        (Math.abs(logicalW - this.unobstructedLogicalW) <= 32 ||
          Math.abs(logicalH - this.unobstructedLogicalH) <= 32);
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
  ): void {
    const nextZoom = Math.max(1, Math.min(4, this.zoom * scaleFactor));
    const ratio = nextZoom / this.zoom;
    this.zoom = nextZoom;
    if (this.keyboardOpen) {
      this.userPannedDuringKb = true;
    }
    this.panX = this.panX * ratio + logicalDeltaPanX;
    this.panY = this.panY * ratio + logicalDeltaPanY;
    this.computeImageRect(logicalW, logicalH, imageW, imageH);
  }

  clientToNormalized(
    logicalX: number,
    logicalY: number,
    logicalW: number,
    logicalH: number,
    imageW: number,
    imageH: number,
  ): { x: number; y: number } | null {
    const rect = this.computeImageRect(logicalW, logicalH, imageW, imageH);
    if (rect.width <= 0 || rect.height <= 0) {
      return null;
    }
    const relX = (logicalX - rect.left) / rect.width;
    const relY = (logicalY - rect.top) / rect.height;
    if (relX < -0.02 || relX > 1.02 || relY < -0.02 || relY > 1.02) {
      return null;
    }
    return {
      x: Math.max(0, Math.min(1, relX)),
      y: Math.max(0, Math.min(1, relY)),
    };
  }

  physicalClientToNormalized(
    physX: number,
    physY: number,
    physW: number,
    physH: number,
    imageW: number,
    imageH: number,
    rotation: ScreenRotationDeg = 0,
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

// Retain only the newest queued packet. clear() also invalidates any decode
// already underway when the desktop locks, the monitor changes or the WS closes.
export class ScreenDecoder {
  private version = 0;
  private busy = false;
  private queued: Uint8Array | null = null;
  private readonly draw: (frame: DecodedScreenFrame, bitmap: ImageBitmap) => void;
  private readonly decode: (frame: DecodedScreenFrame) => Promise<ImageBitmap>;
  private readonly onAck?: (seq: number) => void;

  constructor(
    draw: (frame: DecodedScreenFrame, bitmap: ImageBitmap) => void,
    decode = (frame: DecodedScreenFrame) =>
      createImageBitmap(new Blob([frame.jpegBytes as BlobPart], { type: "image/jpeg" })),
    onAck?: (seq: number) => void,
  ) {
    this.draw = draw;
    this.decode = decode;
    this.onAck = onAck;
  }

  clear(): void {
    this.version++;
    this.queued = null;
  }

  push(bytes: Uint8Array): void {
    this.queued = bytes;
    if (!this.busy) void this.process();
  }

  private async process(): Promise<void> {
    this.busy = true;
    while (this.queued) {
      const version = this.version;
      const frame = decodeScreenFrame(this.queued);
      this.queued = null;
      if (!frame) continue;
      try {
        const bitmap = await this.decode(frame);
        if (version === this.version) this.draw(frame, bitmap);
        else bitmap.close();
      } catch {
        // Drop corrupt frames and keep processing the next packet.
      } finally {
        if (version === this.version) this.onAck?.(frame.seq);
      }
    }
    this.busy = false;
  }
}

export type DirectTouchOutput =
  | { kind: "tap"; normX: number; normY: number; button: "left" | "right"; clicks: 1 | 2 }
  | { kind: "move_norm"; normX: number; normY: number }
  | { kind: "scroll"; dx: number; dy: number; dtMs: number }
  | { kind: "drag"; phase: "start" | "move" | "end"; normX: number; normY: number }
  | { kind: "pinch_pan"; scaleFactor: number; panDx: number; panDy: number };

export type NormResolver = (clientX: number, clientY: number) => { x: number; y: number } | null;

export const DIRECT_TOUCH_DRAG_HOLD_MS = 260;
export const DIRECT_TOUCH_RIGHT_CLICK_MS = 560;

/**
 * Direct-touch screen gesture engine:
 * - Quick 1-finger swipe (`zoom <= 1.05`): positions cursor at touch point and scrolls webpage smoothly
 * - Quick 1-finger swipe (`zoom > 1.05`): pans the zoomed viewport
 * - Hold >= 260ms + drag (or double-tap + drag, or physical mouse drag): left-button desktop drag / selection
 * - Stationary hold (>= 420ms lift or >= 560ms timer): right-click
 * - Tap / double-tap: single / double left-click
 * - 2-finger pinch & pan: zoom 1x..4x
 */
export class DirectTouchGestureEngine {
  private readonly pointers = new Map<number, { x: number; y: number }>();
  private downTimeMs = 0;
  private lastMoveMs = 0;
  private downPos = { x: 0, y: 0 };
  private totalTravel = 0;
  private maxTouches = 0;
  private mode: "idle" | "scroll" | "pan" | "drag" | "pinch" = "idle";
  private dragArmed = false;
  private doubleTapCandidate = false;
  private rightClickFired = false;
  private lastLeftTapMs = -1000;
  private lastLeftTapNorm = { x: -1, y: -1 };
  private prevPinchDist = 0;
  private prevPinchMid = { x: 0, y: 0 };
  private scrollRemX = 0;
  private scrollRemY = 0;

  onPointerDown(
    pointerId: number,
    clientX: number,
    clientY: number,
    pointerType: string,
    nowMs: number,
    toNorm: NormResolver,
  ): DirectTouchOutput[] {
    const out: DirectTouchOutput[] = [];
    if (this.pointers.size === 0) {
      this.downTimeMs = nowMs;
      this.lastMoveMs = nowMs;
      this.downPos = { x: clientX, y: clientY };
      this.totalTravel = 0;
      this.maxTouches = 0;
      this.mode = "idle";
      this.dragArmed = pointerType === "mouse";
      this.rightClickFired = false;
      this.scrollRemX = 0;
      this.scrollRemY = 0;

      const norm = pointerType !== "mouse" ? toNorm(clientX, clientY) : null;
      this.doubleTapCandidate = Boolean(
        norm &&
          nowMs - this.lastLeftTapMs <= 320 &&
          Math.hypot(norm.x - this.lastLeftTapNorm.x, norm.y - this.lastLeftTapNorm.y) <= 0.05,
      );
    }

    this.pointers.set(pointerId, { x: clientX, y: clientY });
    this.maxTouches = Math.max(this.maxTouches, this.pointers.size);

    if (this.pointers.size === 2) {
      if (this.mode === "drag") {
        const norm = toNorm(clientX, clientY) ?? toNorm(this.downPos.x, this.downPos.y);
        if (norm) {
          out.push({ kind: "drag", phase: "end", normX: norm.x, normY: norm.y });
        }
      }
      this.mode = "pinch";
      const pts = Array.from(this.pointers.values());
      this.prevPinchDist = Math.hypot(pts[1]!.x - pts[0]!.x, pts[1]!.y - pts[0]!.y);
      this.prevPinchMid = {
        x: (pts[0]!.x + pts[1]!.x) / 2,
        y: (pts[0]!.y + pts[1]!.y) / 2,
      };
    }
    return out;
  }

  onDragHoldTimer(): boolean {
    if (
      this.pointers.size === 1 &&
      this.maxTouches === 1 &&
      this.mode === "idle" &&
      this.totalTravel < 10 &&
      !this.rightClickFired
    ) {
      this.dragArmed = true;
      return true;
    }
    return false;
  }

  onRightClickTimer(toNorm: NormResolver): DirectTouchOutput[] {
    if (
      this.pointers.size === 1 &&
      this.maxTouches === 1 &&
      this.mode === "idle" &&
      this.totalTravel < 10 &&
      !this.rightClickFired
    ) {
      const norm = toNorm(this.downPos.x, this.downPos.y);
      if (norm) {
        this.rightClickFired = true;
        this.dragArmed = false;
        this.lastLeftTapMs = -1000;
        return [{ kind: "tap", normX: norm.x, normY: norm.y, button: "right", clicks: 1 }];
      }
    }
    return [];
  }

  onPointerMove(
    pointerId: number,
    clientX: number,
    clientY: number,
    nowMs: number,
    rot: ScreenRotationDeg,
    zoom: number,
    naturalScroll: boolean,
    toNorm: NormResolver,
  ): DirectTouchOutput[] {
    const prev = this.pointers.get(pointerId);
    if (!prev) return [];
    const dx = clientX - prev.x;
    const dy = clientY - prev.y;
    const stepDist = Math.hypot(dx, dy);
    const dtMs = Math.max(1, Math.round(nowMs - this.lastMoveMs));
    this.lastMoveMs = nowMs;
    this.pointers.set(pointerId, { x: clientX, y: clientY });
    const prevTravel = this.totalTravel;
    this.totalTravel += stepDist;

    if (this.pointers.size === 2) {
      const pts = Array.from(this.pointers.values());
      const dist = Math.max(12, Math.hypot(pts[1]!.x - pts[0]!.x, pts[1]!.y - pts[0]!.y));
      const mid = { x: (pts[0]!.x + pts[1]!.x) / 2, y: (pts[0]!.y + pts[1]!.y) / 2 };
      const scaleFactor = this.prevPinchDist > 0 ? dist / this.prevPinchDist : 1;
      const lPan = physicalDeltaToLogical(
        mid.x - this.prevPinchMid.x,
        mid.y - this.prevPinchMid.y,
        rot,
      );
      this.prevPinchDist = dist;
      this.prevPinchMid = mid;
      this.mode = "pinch";
      return [{ kind: "pinch_pan", scaleFactor, panDx: lPan.dx, panDy: lPan.dy }];
    }

    if (this.pointers.size !== 1 || this.maxTouches !== 1 || this.rightClickFired) {
      return [];
    }

    if (
      this.mode === "idle" &&
      prevTravel < 10 &&
      nowMs - this.downTimeMs >= DIRECT_TOUCH_DRAG_HOLD_MS
    ) {
      this.dragArmed = true;
    }

    if (this.mode === "idle" && this.totalTravel <= 10) {
      return [];
    }

    const out: DirectTouchOutput[] = [];
    if (this.mode === "idle") {
      if (this.dragArmed || this.doubleTapCandidate) {
        const startNorm = toNorm(this.downPos.x, this.downPos.y);
        if (!startNorm) return [];
        this.mode = "drag";
        this.lastLeftTapMs = -1000;
        out.push({ kind: "drag", phase: "start", normX: startNorm.x, normY: startNorm.y });
      } else if (zoom > 1.05) {
        this.mode = "pan";
      } else {
        this.mode = "scroll";
        const startNorm = toNorm(this.downPos.x, this.downPos.y);
        if (startNorm) {
          out.push({ kind: "move_norm", normX: startNorm.x, normY: startNorm.y });
        }
      }
    }

    if (this.mode === "drag") {
      const curNorm = toNorm(clientX, clientY);
      if (curNorm) {
        out.push({ kind: "drag", phase: "move", normX: curNorm.x, normY: curNorm.y });
      }
    } else if (this.mode === "pan") {
      const lPan = physicalDeltaToLogical(dx, dy, rot);
      out.push({ kind: "pinch_pan", scaleFactor: 1, panDx: lPan.dx, panDy: lPan.dy });
    } else if (this.mode === "scroll") {
      const lDelta = physicalDeltaToLogical(dx, dy, rot);
      const sign = naturalScroll ? 1 : -1;
      const exactSx = lDelta.dx * 1.25 * sign + this.scrollRemX;
      const exactSy = lDelta.dy * 1.25 * sign + this.scrollRemY;
      const sx = Math.trunc(exactSx);
      const sy = Math.trunc(exactSy);
      this.scrollRemX = exactSx - sx;
      this.scrollRemY = exactSy - sy;
      if (sx !== 0 || sy !== 0) {
        out.push({ kind: "scroll", dx: sx, dy: sy, dtMs });
      }
    }
    return out;
  }

  onPointerUp(
    pointerId: number,
    clientX: number,
    clientY: number,
    cancelled: boolean,
    nowMs: number,
    toNorm: NormResolver,
  ): DirectTouchOutput[] {
    this.pointers.delete(pointerId);
    if (this.pointers.size > 0) return [];

    const finishedMode = this.mode;
    this.mode = "idle";
    this.dragArmed = false;

    if (finishedMode === "drag") {
      const endNorm = toNorm(clientX, clientY) ?? toNorm(this.downPos.x, this.downPos.y);
      return endNorm
        ? [{ kind: "drag", phase: "end", normX: endNorm.x, normY: endNorm.y }]
        : [];
    }

    if (
      cancelled ||
      this.rightClickFired ||
      finishedMode !== "idle" ||
      this.maxTouches !== 1 ||
      this.totalTravel > 10
    ) {
      return [];
    }

    const norm = toNorm(clientX, clientY);
    if (!norm) return [];
    const elapsed = nowMs - this.downTimeMs;

    if (elapsed >= 420) {
      this.lastLeftTapMs = -1000;
      return [{ kind: "tap", normX: norm.x, normY: norm.y, button: "right", clicks: 1 }];
    }
    if (elapsed <= 350) {
      const isDouble =
        this.doubleTapCandidate &&
        nowMs - this.lastLeftTapMs <= 320 &&
        Math.hypot(norm.x - this.lastLeftTapNorm.x, norm.y - this.lastLeftTapNorm.y) <= 0.05;
      const clicks: 1 | 2 = isDouble ? 2 : 1;
      this.lastLeftTapMs = isDouble ? -1000 : nowMs;
      this.lastLeftTapNorm = norm;
      return [{ kind: "tap", normX: norm.x, normY: norm.y, button: "left", clicks }];
    }
    return [];
  }
}

export class ScreenCanvasView {
  private ctx: CanvasRenderingContext2D | null = null;
  private rafId: number | null = null;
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

  constructor(onResize: () => void) {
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
      if (!document.body.classList.contains("kb-open")) {
        this.unobstructedDevW = resolved.devW;
        this.unobstructedDevH = resolved.devH;
      }
    }
  }

  getTargetViewport(
    preset: ScreenQualityName,
    transform: ScreenViewportTransform,
    resolveRot: (physW: number, physH: number) => ScreenRotationDeg,
  ): ScreenTargetViewport | undefined {
    if (preset !== "native" || transform.zoom > 1.06) {
      return undefined;
    }
    if (this.cssW <= 0 || this.cssH <= 0) {
      this.refreshSize();
    }
    const baseDevW =
      transform.keyboardOpen && this.unobstructedDevW > 0 ? this.unobstructedDevW : this.devW;
    const baseDevH =
      transform.keyboardOpen && this.unobstructedDevH > 0 ? this.unobstructedDevH : this.devH;
    if (baseDevW < 320 || baseDevH < 240) {
      return undefined;
    }
    const rot = resolveRot(this.cssW, this.cssH);
    const logicalDev = toLogicalViewportSize(baseDevW, baseDevH, rot);
    return {
      width: logicalDev.width,
      height: logicalDev.height,
      stretch: transform.stretchFill,
    };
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

  clear(): void {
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

  syncScaleButton(transform: ScreenViewportTransform): void {
    const zoomed = transform.zoom > 1.03;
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
        this.floatZoomBtn.textContent = btnText;
      }
    }
  }

  draw(
    bitmap: ImageBitmap | null,
    frameW: number,
    frameH: number,
    transform: ScreenViewportTransform,
    resolveRot: (physW: number, physH: number) => ScreenRotationDeg,
  ): void {
    if (this.cssW <= 0 || this.cssH <= 0) this.refreshSize();
    const cssW = this.cssW;
    const cssH = this.cssH;
    const devW = this.devW;
    const devH = this.devH;
    this.syncScaleButton(transform);
    if (cssW <= 0 || cssH <= 0 || devW <= 0 || devH <= 0) return;

    const rot = resolveRot(cssW, cssH);
    const rotStr = String(rot);
    if (rotStr !== this.lastRotStr) {
      this.lastRotStr = rotStr;
      this.stage.dataset.rot = rotStr;
      if (this.rotateBtn) this.rotateBtn.classList.toggle("hidden", rot === 0);
    }
    if (!bitmap) return;

    if (this.canvas.width !== devW || this.canvas.height !== devH) {
      this.canvas.width = devW;
      this.canvas.height = devH;
    }
    const ctx = this.context();
    if (!ctx) return;

    const cssLogical = toLogicalViewportSize(cssW, cssH, rot);
    const devLogical = toLogicalViewportSize(devW, devH, rot);
    const cssRect = transform.computeImageRect(cssLogical.width, cssLogical.height, frameW, frameH);
    const devRect = snapRectToDevicePixels(
      cssRect,
      cssLogical.width,
      cssLogical.height,
      devLogical.width,
      devLogical.height,
    );
    if (
      Math.abs(devRect.width - frameW) <= 1 &&
      Math.abs(devRect.height - frameH) <= 1
    ) {
      devRect.left += Math.trunc((devRect.width - frameW) / 2);
      devRect.top += Math.trunc((devRect.height - frameH) / 2);
      devRect.width = frameW;
      devRect.height = frameH;
    }

    ctx.setTransform(1, 0, 0, 1, 0, 0);
    const exactOneToOne = devRect.width === frameW && devRect.height === frameH;
    ctx.imageSmoothingEnabled = !exactOneToOne;
    if (!exactOneToOne) {
      ctx.imageSmoothingQuality = "high";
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

    ctx.drawImage(bitmap, devRect.left, devRect.top, devRect.width, devRect.height);
    ctx.restore();
  }
}

export interface ScreenInputController {
  onCaretDetected: (active: boolean) => void;
  scheduleCaretProbe: (hintNorm?: { x: number; y: number }) => void;
  isEditableFocused: () => boolean;
  isKeyboardOpen: () => boolean;
  syncViewport: () => void;
  onFullscreenTransition: () => void;
}

export interface BindScreenInputOptions {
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
  floatKbBtn.addEventListener("click", toggleManualKb);
  closeKbBtn.addEventListener("click", () => {
    kbState.close();
    quickInput.blur();
    syncMiniKbDom();
    syncViewport();
    scheduleBurstSync();
  });

  // Prevent mobile tap on Send / Backspace / Enter from blurring quickInput and collapsing IME.
  for (const btn of [sendTextBtn, backspaceBtn, enterBtn]) {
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
    onCaretDetected,
    scheduleCaretProbe,
    isEditableFocused,
    isKeyboardOpen: () => lastKeyboardOpen,
    syncViewport,
    onFullscreenTransition,
  };
}
