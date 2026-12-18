export interface StoredSession {
  deviceId: string;
  deviceLabel: string;
  sessionToken: string;
}

export function extractTicketFromHash(hash: string): string | null {
  const trimmed = hash.startsWith("#") ? hash.slice(1) : hash;
  if (!trimmed) {
    return null;
  }
  const params = new URLSearchParams(trimmed);
  const ticket = params.get("ticket");
  return ticket && ticket.trim().length > 0 ? ticket.trim() : null;
}

export function computeReconnectDelayMs(attempt: number): number {
  const clamped = Math.max(0, Math.min(attempt, 5));
  return Math.min(8000, 400 * Math.pow(2, clamped));
}

export function detectMobileDeviceLabel(userAgent: string): string {
  if (/iPhone/i.test(userAgent)) return "iPhone Safari";
  if (/iPad/i.test(userAgent)) return "iPad Safari";
  if (/Android/i.test(userAgent)) return "Android Browser";
  return "Mobile Browser";
}
