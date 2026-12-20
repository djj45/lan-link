import { detectMobileDeviceLabel, isDesktopModeTablet } from "../protocol/device.ts";

export interface OnlinePeer {
  deviceId: string;
  deviceLabel: string;
}

export type TransferTargetId = "all" | "host" | string;

const PREVIEW_IMAGE_EXT_RE = /\.(jpe?g|png|webp|gif|bmp)$/i;

/**
 * Appends a short 4-char device suffix to default generic mobile labels
 * so two Android phones or two iPhones are immediately distinguishable.
 */
export function formatDistinctDeviceLabel(baseLabel: string, deviceId: string): string {
  const suffix = deviceId.replace(/^rem_/, "").slice(-4);
  const shortBase = baseLabel
    .replace(/\s+Safari$/i, "")
    .replace(/\s+Browser$/i, "")
    .trim();
  return suffix ? `${shortBase} · ${suffix}` : baseLabel;
}

// Correct only the old generated label, including this pairing's own suffix.
export function correctedTabletLabel(peer: OnlinePeer, ua: string, touches: number): string | undefined {
  if (!isDesktopModeTablet(ua, touches) ||
      peer.deviceLabel !== formatDistinctDeviceLabel(detectMobileDeviceLabel(ua), peer.deviceId)) return;
  return formatDistinctDeviceLabel(detectMobileDeviceLabel(ua, touches), peer.deviceId);
}

export function filterOtherOnlinePeers(
  peers: readonly OnlinePeer[],
  selfDeviceId: string,
): OnlinePeer[] {
  return peers.filter((p) => p.deviceId !== selfDeviceId);
}

export function distinguishPeerLabels(peers: readonly OnlinePeer[]): OnlinePeer[] {
  const names = new Map<string, number>();
  const suffixes = new Map<string, number>();
  for (const { deviceLabel, deviceId } of peers) {
    const suffix = deviceId.slice(-4);
    names.set(deviceLabel, (names.get(deviceLabel) ?? 0) + 1);
    suffixes.set(suffix, (suffixes.get(suffix) ?? 0) + 1);
  }
  return peers.map(peer => {
    if (names.get(peer.deviceLabel) === 1) return peer;
    const suffix = peer.deviceId.slice(-4);
    const id = suffixes.get(suffix) === 1 ? suffix : peer.deviceId;
    return { ...peer, deviceLabel: peer.deviceLabel + " · " + id };
  });
}

// A disappearing phone must not silently expand the audience to everyone.
export function resolveTransferTarget(id: TransferTargetId, peers: readonly OnlinePeer[]) {
  if (id === "all") return { id, label: "全部设备", phoneTarget: "all", hint: "所有已配对和今后配对的设备都能下载。主机会保存明文文件。" };
  if (id === "host") return { id, label: "主机", phoneTarget: null, hint: "文件仅传到主机，以明文保存。其他设备无法下载。" };
  const peer = peers.find(p => p.deviceId === id);
  if (!peer) return null;
  return {
    id,
    label: peer.deviceLabel,
    phoneTarget: id,
    hint: `发给 ${peer.deviceLabel}。主机会解密转发，并保存明文文件。`,
  };
}

export function isPreviewableImageName(fileName: string): boolean {
  return PREVIEW_IMAGE_EXT_RE.test(fileName.trim());
}

/**
 * Extracts a safe `http://` or `https://` URL from shared text if present,
 * strictly rejecting `javascript:`, `data:`, or other dangerous URI schemes.
 */
export function extractSafeHttpUrl(text: string): string | null {
  const match = /https?:\/\/[^\s<>"']+/i.exec(text.trim());
  if (!match) {
    return null;
  }
  try {
    const parsed = new URL(match[0]);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") {
      return parsed.toString();
    }
  } catch {
    // Ignore malformed URLs
  }
  return null;
}

export function formatFileProvenanceBadge(
  fromId: string | undefined,
  fromLabel: string | undefined,
  targetId: string | undefined,
  targetLabel: string | undefined,
  selfId: string,
): string {
  if (!fromLabel) {
    return "";
  }
  const sender = fromId === selfId ? "本机" : fromLabel;
  if (!targetId) {
    return `来自 ${sender}`;
  }
  const recipient = targetId === selfId ? "发给你" : `发给 ${targetLabel ?? targetId}`;
  return `${sender} → ${recipient}`;
}
