export interface SharedFileItem {
  name: string;
  sizeBytes: number;
  modifiedSec: number;
  fromDeviceId?: string;
  fromLabel?: string;
  targetDeviceId?: string;
  targetLabel?: string;
}

const GENERIC_CAMERA_NAME_RE = /^(image|photo|capture|img|temp|camera)(\.[a-z0-9]{2,5})?$/i;

function pad2(n: number): string {
  return String(n).padStart(2, "0");
}

export function formatTimestampTag(date: Date): string {
  return (
    `${date.getFullYear()}${pad2(date.getMonth() + 1)}${pad2(date.getDate())}_` +
    `${pad2(date.getHours())}${pad2(date.getMinutes())}${pad2(date.getSeconds())}`
  );
}

/**
 * Mobile browsers (especially iOS Safari & Android WebViews) often name every
 * photo captured via `<input capture="environment">` generically as `image.jpg`.
 * When `isCameraCapture` is true and the browser used a generic name, give it a
 * crisp chronological name like `Photo_20261218_235634.jpg`.
 */
export function normalizeUploadFileName(
  rawName: string,
  isCameraCapture: boolean,
  now: Date = new Date(),
): string {
  const trimmed = rawName.trim();
  const extMatch = /\.([a-z0-9]{2,5})$/i.exec(trimmed);
  const ext = extMatch ? extMatch[1]!.toLowerCase() : "jpg";

  if (!trimmed) {
    return `${isCameraCapture ? "Photo" : "File"}_${formatTimestampTag(now)}.${ext}`;
  }

  if (isCameraCapture && GENERIC_CAMERA_NAME_RE.test(trimmed)) {
    return `Photo_${formatTimestampTag(now)}.${ext}`;
  }

  return trimmed;
}

export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

export function buildFileUploadUrl(fileName: string, target = "all"): string {
  const cleanTarget = target && target.trim().length > 0 ? target.trim() : "all";
  return `/api/files/upload?name=${encodeURIComponent(fileName)}&target=${encodeURIComponent(cleanTarget)}`;
}

export function buildFileDownloadUrl(fileName: string, sessionToken: string): string {
  return `/api/files/download/${encodeURIComponent(fileName)}?token=${encodeURIComponent(sessionToken)}`;
}

export function guessMimeTypeFromFileName(fileName: string): string {
  const lower = fileName.trim().toLowerCase();
  if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) return "image/jpeg";
  if (lower.endsWith(".png")) return "image/png";
  if (lower.endsWith(".webp")) return "image/webp";
  if (lower.endsWith(".gif")) return "image/gif";
  if (lower.endsWith(".bmp")) return "image/bmp";
  if (lower.endsWith(".pdf")) return "application/pdf";
  if (lower.endsWith(".txt") || lower.endsWith(".md")) return "text/plain;charset=utf-8";
  return "application/octet-stream";
}
