// Android tablets in desktop mode can omit Android from the UA entirely.
// Classify the browser for display only. It never determines permissions.
export function isDesktopModeTablet(ua: string, touches: number): boolean {
  return touches > 1 && /Linux|X11/i.test(ua) && !/CrOS|Android|Windows|Macintosh/i.test(ua);
}

export function detectMobileDeviceLabel(userAgent: string, touches = 0): string {
  if (/iPhone/i.test(userAgent)) return "iPhone Safari";
  if (/iPad/i.test(userAgent)) return "iPad Safari";
  if (/Android/i.test(userAgent)) return "Android Browser";
  if (/Windows NT/i.test(userAgent)) return "Windows 电脑";
  if (/Macintosh/i.test(userAgent)) return /Mobile/i.test(userAgent) || touches > 1 ? "iPad Safari" : "Mac";
  if (/CrOS/i.test(userAgent)) return "Chromebook";
  if (isDesktopModeTablet(userAgent, touches)) return "安卓平板";
  if (/Linux/i.test(userAgent)) return "Linux 电脑";
  return "Mobile Browser";
}
