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

export function filterOtherOnlinePeers(
  peers: readonly OnlinePeer[],
  selfDeviceId: string,
): OnlinePeer[] {
  return peers.filter((p) => p.deviceId !== selfDeviceId);
}

// A disappearing phone must not silently expand the audience to everyone.
export function resolveTransferTarget(id: TransferTargetId, peers: readonly OnlinePeer[]) {
  if (id === "all") return { id, label: "全部设备", phoneTarget: "all", hint: "所有已配对手机都能下载，电脑会保存明文文件。" };
  if (id === "host") return { id, label: "电脑", phoneTarget: null, hint: "文件仅传到电脑，以明文保存。其他手机无法下载。" };
  const peer = peers.find(p => p.deviceId === id);
  if (!peer) return null;
  return {
    id,
    label: peer.deviceLabel,
    phoneTarget: id,
    hint: `发给 ${peer.deviceLabel}。电脑会解密转发，并保存明文文件。`,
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
