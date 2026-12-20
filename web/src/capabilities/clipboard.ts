import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";

export function buildClipboardPushCommand(
  reqId: string,
  text: string,
  pasteImmediately = false,
  ifSeq?: string,
): CommandEnvelope | null {
  if (text.length === 0) {
    return null;
  }
  const args: Record<string, string> = { text };
  if (pasteImmediately && ifSeq) {
    args.if_seq = ifSeq;
  }
  return createCommand(
    reqId,
    "clipboard",
    pasteImmediately ? "push_and_paste" : "push",
    args,
  );
}

export function buildClipboardPullCommand(reqId: string): CommandEnvelope {
  return createCommand(reqId, "clipboard", "pull");
}

export function buildClipboardSeqCommand(reqId: string): CommandEnvelope {
  return createCommand(reqId, "clipboard", "seq");
}
