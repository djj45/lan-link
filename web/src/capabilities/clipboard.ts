import { createCommand, type CommandEnvelope } from "../protocol/frames.ts";

export function buildClipboardPushCommand(
  reqId: string,
  text: string,
  pasteImmediately = false,
): CommandEnvelope | null {
  if (text.length === 0) {
    return null;
  }
  return createCommand(
    reqId,
    "clipboard",
    pasteImmediately ? "push_and_paste" : "push",
    { text },
  );
}

export function buildClipboardPullCommand(reqId: string): CommandEnvelope {
  return createCommand(reqId, "clipboard", "pull");
}
