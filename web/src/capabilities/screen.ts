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
  { key: "native", label: "原生超清", detail: "原生 4:4:4 · 锐利文字" },
  { key: "hd", label: "高清 2.5K", detail: "2560P · 60fps" },
  { key: "balanced", label: "流畅 1080P", detail: "1920P · 60fps" },
  { key: "eco", label: "极速 720P", detail: "1280P · 60fps" },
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
    flow: "ack",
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
 * Computes the zoom factor (>= 1, <= 4) at which 1 desktop frame pixel maps to
 * exactly 1 physical hardware pixel on the client display. Returns 1 when the
 * physical viewport is already at least as large as the desktop frame.
 */
export function computeOneToOneZoom(
  devLogicalW: number,
  devLogicalH: number,
  imageW: number,
  imageH: number,
): number {
  if (devLogicalW <= 0 || devLogicalH <= 0 || imageW <= 0 || imageH <= 0) {
    return 1;
  }
  const baseScale = Math.min(devLogicalW / imageW, devLogicalH / imageH);
  if (baseScale >= 1) {
    return 1;
  }
  return Math.min(4, 1 / baseScale);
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
 * Manages aspect-ratio-preserving desktop viewport fitting, pinch-to-zoom (1x..4x),
 * pan clamping, and exact inverse mapping from mobile client coordinates (including
 * 90/270-deg portrait-locked landscape projection) to normalized [0..1] desktop coordinates.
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

  toggleOneToOneOrReset(
    devLogicalW: number,
    devLogicalH: number,
    imageW: number,
    imageH: number,
  ): boolean {
    if (this.zoom > 1.03) {
      this.reset();
      return false;
    }
    const targetZoom = computeOneToOneZoom(devLogicalW, devLogicalH, imageW, imageH);
    if (targetZoom > 1.03) {
      this.zoom = targetZoom;
      this.panX = 0;
      this.panY = 0;
      return true;
    }
    this.reset();
    return false;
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

export class ScreenCanvasView {
  private ctx: CanvasRenderingContext2D | null = null;
  private rafId: number | null = null;
  private cssW = 0;
  private cssH = 0;
  private devW = 0;
  private devH = 0;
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
        ro.observe(this.canvas, { box: "device-pixel-content-box" });
      } catch {
        ro.observe(this.stage);
      }
    }
  }

  refreshSize(): void {
    const rect = this.canvas.getBoundingClientRect();
    const w = rect.width || this.stage.clientWidth;
    const h = rect.height || this.stage.clientHeight;
    if (w > 0 && h > 0) {
      this.cssW = w;
      this.cssH = h;
      const dpr = window.devicePixelRatio || 1;
      const estDevW = Math.max(1, Math.round(w * dpr));
      const estDevH = Math.max(1, Math.round(h * dpr));
      this.devW =
        this.observedDevW > 0 && Math.abs(this.observedDevW - estDevW) <= 2
          ? this.observedDevW
          : estDevW;
      this.devH =
        this.observedDevH > 0 && Math.abs(this.observedDevH - estDevH) <= 2
          ? this.observedDevH
          : estDevH;
    }
  }

  toggleOneToOneOrReset(
    frameW: number,
    frameH: number,
    transform: ScreenViewportTransform,
    resolveRot: (physW: number, physH: number) => ScreenRotationDeg,
  ): void {
    if (this.cssW <= 0 || this.cssH <= 0) this.refreshSize();
    if (this.devW <= 0 || this.devH <= 0 || frameW <= 0 || frameH <= 0) {
      transform.reset();
      return;
    }
    const rot = resolveRot(this.cssW, this.cssH);
    const devLogical = toLogicalViewportSize(this.devW, this.devH, rot);
    transform.toggleOneToOneOrReset(devLogical.width, devLogical.height, frameW, frameH);
  }

  panByPointerDelta(
    dx: number,
    dy: number,
    frameW: number,
    frameH: number,
    transform: ScreenViewportTransform,
    resolveRot: (physW: number, physH: number) => ScreenRotationDeg,
  ): boolean {
    if (transform.zoom <= 1.03 || frameW <= 0 || frameH <= 0) return false;
    if (this.cssW <= 0 || this.cssH <= 0) this.refreshSize();
    if (this.cssW <= 0 || this.cssH <= 0) return false;
    const rot = resolveRot(this.cssW, this.cssH);
    const cssLogical = toLogicalViewportSize(this.cssW, this.cssH, rot);
    const prevX = transform.panX;
    const prevY = transform.panY;
    transform.applyPinchAndPan(
      1,
      -dx * 0.45,
      -dy * 0.45,
      cssLogical.width,
      cssLogical.height,
      frameW,
      frameH,
    );
    return Math.abs(transform.panX - prevX) > 0.05 || Math.abs(transform.panY - prevY) > 0.05;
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
    this.ctx =
      this.canvas.getContext("2d", { alpha: false, desynchronized: true }) ??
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

    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.fillStyle = "#06080c";
    ctx.fillRect(0, 0, devW, devH);

    // Disable smoothing completely at exact 1:1 device-pixel match for bit-exact
    // font rendering; otherwise use Bicubic ("high") to avoid 1080P mipmap blur.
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
    ctx.drawImage(bitmap, devRect.left, devRect.top, devRect.width, devRect.height);
    ctx.restore();

    const oneToOneZoom = computeOneToOneZoom(devLogical.width, devLogical.height, frameW, frameH);
    const zoomed = transform.zoom > 1.03;
    const canOneToOne = oneToOneZoom > 1.03;
    const isOneToOne = zoomed && canOneToOne && Math.abs(transform.zoom - oneToOneZoom) <= 0.02;
    const showBtn = zoomed || canOneToOne;
    const btnText = !zoomed
      ? "1:1"
      : isOneToOne
        ? "1:1 ✓"
        : `${Math.round(transform.zoom * 100)}%`;
    const zoomKey = showBtn ? `${zoomed ? "1" : "0"}:${btnText}` : "";
    if (zoomKey !== this.lastZoomKey) {
      this.lastZoomKey = zoomKey;
      this.resetZoomBtn.classList.toggle("hidden", !showBtn);
      this.resetZoomBtn.classList.toggle("active", zoomed);
      this.resetZoomBtn.textContent = btnText;
      if (this.floatZoomBtn) {
        this.floatZoomBtn.classList.toggle("hidden", !showBtn);
        this.floatZoomBtn.classList.toggle("active", zoomed);
        this.floatZoomBtn.textContent = btnText;
      }
    }
  }
}
