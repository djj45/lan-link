import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";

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
  { key: "native", label: "原生超清", detail: "Retina 1:1 · 30fps" },
  { key: "hd", label: "高清 2.5K", detail: "2560P · 30fps" },
  { key: "balanced", label: "流畅 1080P", detail: "1920P · 24fps" },
  { key: "eco", label: "省流 720P", detail: "1280P · 12fps" },
] as const;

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
): CommandEnvelope {
  return createCommand(reqId, "screen", "subscribe", {
    preset,
    display: String(displayIndex),
  });
}

export function buildScreenUnsubscribeCommand(reqId: string): CommandEnvelope {
  return createCommand(reqId, "screen", "unsubscribe");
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

/**
 * Manages aspect-ratio-preserving desktop viewport fitting, pinch-to-zoom (1x..4x),
 * pan clamping, and exact inverse mapping from mobile client coordinates (including
 * 90/270-deg portrait-locked landscape projection) to normalized [0..1] Mac desktop coordinates.
 */
export class ScreenViewportTransform {
  zoom = 1;
  panX = 0;
  panY = 0;

  reset(): void {
    this.zoom = 1;
    this.panX = 0;
    this.panY = 0;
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
    const baseScale = Math.min(logicalW / imageW, logicalH / imageH);
    const width = imageW * baseScale * this.zoom;
    const height = imageH * baseScale * this.zoom;

    const maxPanX = Math.max(0, (width - logicalW) / 2);
    const maxPanY = Math.max(0, (height - logicalH) / 2);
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

  constructor(
    draw: (frame: DecodedScreenFrame, bitmap: ImageBitmap) => void,
    decode = (frame: DecodedScreenFrame) =>
      createImageBitmap(new Blob([new Uint8Array(frame.jpegBytes)], { type: "image/jpeg" })),
  ) {
    this.draw = draw;
    this.decode = decode;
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
      }
    }
    this.busy = false;
  }
}
