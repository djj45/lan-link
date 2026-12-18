import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";

export const SCREEN_FRAME_OPCODE = 0x10;
export const SCREEN_FRAME_HEADER_BYTES = 12;

export type ScreenQualityName = "eco" | "balanced" | "hd";
export type ScreenTouchMode = "direct" | "trackpad";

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
  preset: ScreenQualityName = "balanced",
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
  button: "left" | "right" = "left",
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
 * Manages aspect-ratio-preserving desktop viewport fitting, pinch-to-zoom (1x..4x),
 * pan clamping, and exact inverse mapping from mobile client coordinates to
 * normalized [0..1] Mac desktop coordinates.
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
    containerW: number,
    containerH: number,
    imageW: number,
    imageH: number,
  ): ContainedRect {
    if (containerW <= 0 || containerH <= 0 || imageW <= 0 || imageH <= 0) {
      return { left: 0, top: 0, width: 0, height: 0 };
    }
    const baseScale = Math.min(containerW / imageW, containerH / imageH);
    const width = imageW * baseScale * this.zoom;
    const height = imageH * baseScale * this.zoom;

    const maxPanX = Math.max(0, (width - containerW) / 2);
    const maxPanY = Math.max(0, (height - containerH) / 2);
    this.panX = Math.max(-maxPanX, Math.min(maxPanX, this.panX));
    this.panY = Math.max(-maxPanY, Math.min(maxPanY, this.panY));

    return {
      left: (containerW - width) / 2 + this.panX,
      top: (containerH - height) / 2 + this.panY,
      width,
      height,
    };
  }

  applyPinchAndPan(
    scaleFactor: number,
    deltaPanX: number,
    deltaPanY: number,
    containerW: number,
    containerH: number,
    imageW: number,
    imageH: number,
  ): void {
    const nextZoom = Math.max(1, Math.min(4, this.zoom * scaleFactor));
    const ratio = nextZoom / this.zoom;
    this.zoom = nextZoom;
    this.panX = this.panX * ratio + deltaPanX;
    this.panY = this.panY * ratio + deltaPanY;
    this.computeImageRect(containerW, containerH, imageW, imageH);
  }

  clientToNormalized(
    localX: number,
    localY: number,
    containerW: number,
    containerH: number,
    imageW: number,
    imageH: number,
  ): { x: number; y: number } | null {
    const rect = this.computeImageRect(containerW, containerH, imageW, imageH);
    if (rect.width <= 0 || rect.height <= 0) {
      return null;
    }
    const relX = (localX - rect.left) / rect.width;
    const relY = (localY - rect.top) / rect.height;
    if (relX < -0.02 || relX > 1.02 || relY < -0.02 || relY > 1.02) {
      return null;
    }
    return {
      x: Math.max(0, Math.min(1, relX)),
      y: Math.max(0, Math.min(1, relY)),
    };
  }
}
