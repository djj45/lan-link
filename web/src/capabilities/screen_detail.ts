import type { ContainedRect } from "./screen.ts";

export interface DetailLayout {
  x: number;
  y: number;
  width: number;
  height: number;
  previewWidth: number;
  previewHeight: number;
}

// Near 1.3x on a 2880-pixel display the picture already approaches 4K.
// For a small window it is cheaper to keep scaling to exact device pixels.
export const MIN_DETAIL_ZOOM = 1.30;
export function useDetail(zoom: number, projectedWidth: number, projectedHeight: number): boolean {
  return zoom >= 2 || (zoom >= MIN_DETAIL_ZOOM && Math.max(projectedWidth, projectedHeight) >= 3600);
}

// Describe only the visible desktop area. Round the edges out so no part
// of a letter is lost at fractional zoom or at the monitor boundary.
export function visibleDetail(rect: ContainedRect, viewW: number, viewH: number): string | undefined {
  if (![rect.width,rect.height,viewW,viewH].every(n => Number.isFinite(n) && n > 0)) return;
  const left = Math.max(0, Math.floor(-rect.left / rect.width * 10000));
  const top = Math.max(0, Math.floor(-rect.top / rect.height * 10000));
  const right = Math.min(10000, Math.ceil((viewW - rect.left) / rect.width * 10000));
  const bottom = Math.min(10000, Math.ceil((viewH - rect.top) / rect.height * 10000));
  if (!(right > left && bottom > top) || (right - left) * (bottom - top) > 68_000_000) return;
  return [left,top,right,bottom].join(",");
}

// The Windows encoder emits baseline JPEG. Validate the size in its SOF
// header before giving a compact frame to the browser's image decoder.
function jpegSize(view: DataView, width: number, height: number): boolean {
  if (view.getUint16(24) !== 0xffd8) return false;
  let at = 26;
  while (at + 4 <= view.byteLength) {
    const marker = view.getUint16(at);
    const len = view.getUint16(at + 2);
    if (marker < 0xff01 || marker === 0xffda || marker === 0xffd9 ||
        len < 2 || at + 2 + len > view.byteLength) return false;
    if (marker === 0xffc0) {
      return len >= 8 && view.getUint16(at + 5) === height && view.getUint16(at + 7) === width;
    }
    at += 2 + len;
  }
  return false;
}

export function readDetail(view: DataView, fw: number, fh: number): DetailLayout | null {
  if (view.byteLength < 26 || !fw || !fh || fw > 4096 || fh > 4096) return null;
  const x = view.getUint16(12), y = view.getUint16(14);
  const width = view.getUint16(16), height = view.getUint16(18);
  const previewWidth = view.getUint16(20), previewHeight = view.getUint16(22);
  const w = Math.max(width, previewWidth), h = height + previewHeight;
  if (!width || !height || x + width > fw || y + height > fh ||
      previewWidth !== Math.ceil(fw / 8) || previewHeight !== Math.ceil(fh / 8) ||
      h > 4096 || w * h > 6400 * 1024 || w * h >= fw * fh) return null;
  if (view.getUint8(3) === 5) {
    if (view.byteLength < 48 || view.getUint32(24) !== 0x89504e47 || view.getUint32(28) !== 0x0d0a1a0a ||
        view.getUint32(32) !== 13 || view.getUint32(36) !== 0x49484452 ||
        view.getUint32(40) !== w || view.getUint32(44) !== h) return null;
  } else if (!jpegSize(view, w, h)) return null;
  return {x, y, width, height, previewWidth, previewHeight};
}

export function detailRect(detail: DetailLayout, rect: ContainedRect, fw: number, fh: number): ContainedRect {
  const scaleX = rect.width / fw, scaleY = rect.height / fh;
  return {
    left: rect.left + detail.x * scaleX,
    top: rect.top + detail.y * scaleY,
    width: detail.width * scaleX,
    height: detail.height * scaleY,
  };
}
