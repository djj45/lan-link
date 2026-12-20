import { wasmVariant } from "./crypto.ts";
import { openChannel, type FromWorker, type SecureChannel, type ToWorker } from "./channel.ts";
import { verifyStoredSession } from "./session_store.ts";
import type { ActiveSession } from "./session_client.ts";

const scope = self as unknown as {
  postMessage(message: FromWorker, transfer?: Transferable[]): void;
  onmessage: (event: MessageEvent<ToWorker>) => void;
};
let verifying = false;
let session: ActiveSession | undefined;
let channel: SecureChannel | undefined;

function fail(): void {
  session?.close();
  channel?.close();
  scope.postMessage({ type: "error" });
}

scope.onmessage = async ({ data }) => {
  try {
    if (data.type === "verify" && !verifying) {
      verifying = true;
      const result = await verifyStoredSession(data.saved);
      if (result.status !== "valid") {
        scope.postMessage({ type: "failed", status: result.status });
        return;
      }
      session = result.session;
      const { access, hostPlatform, deviceLabel, hostFingerprint } = session;
      scope.postMessage({ type: "verified", access, hostPlatform, deviceLabel, hostFingerprint });
      return;
    }
    if (!session || session.signal.aborted) return fail();
    if (data.type === "open" && !channel) {
      channel = openChannel(session, {
        open: () => scope.postMessage({ type: "open" }),
        close: () => scope.postMessage({ type: "closed" }),
        error: () => scope.postMessage({ type: "error" }),
        frame(kind, payload, decryptMs) {
          // Both the socket buffer and the small-frame fallback are owned here.
          // Transfer only after authentication. The view may have a nonzero offset.
          scope.postMessage({ type: "frame", kind, payload, decryptMs, queued: channel!.bufferedAmount },
            [payload.buffer as ArrayBuffer]);
        },
      });
    } else if (data.type === "exchange") {
      const value = session.beginExchange(data.method, data.path);
      scope.postMessage({ type: "exchange", id: data.id, value }, [value.key.buffer as ArrayBuffer]);
    } else if (data.type === "send" && channel) {
      channel.send(data.kind, data.payload);
    } else {
      fail();
    }
  } catch {
    fail();
  }
};
scope.postMessage({ type: "ready", variant: wasmVariant });
