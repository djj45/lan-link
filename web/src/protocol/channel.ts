import { buildEncryptedWsConnect, type ActiveSession, type Exchange, type StoredSession } from "./session_client.ts";
import type { wasmVariant } from "./crypto.ts";

export interface SecureChannel {
  readonly readyState: number;
  readonly bufferedAmount: number;
  send(kind: number, payload: Uint8Array): void;
  close(): void;
}

export interface ChannelEvents {
  open(): void;
  frame(kind: number, payload: Uint8Array, decryptMs: number): void;
  error(): void;
  close(): void;
}

// Both execution contexts use the same authenticated WebSocket. Each
// session owns one socket and its ordered cipher state for its full lifetime.
export function openChannel(session: ActiveSession, events: ChannelEvents): SecureChannel {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  const { url, cipher } = buildEncryptedWsConnect(session, proto, location.host);
  const socket = new WebSocket(url);
  socket.binaryType = "arraybuffer";
  const close = () => {
    session.close();
    socket.close();
  };
  socket.onopen = () => { if (!session.signal.aborted) events.open(); };
  socket.onclose = () => {
    session.close();
    events.close();
  };
  socket.onmessage = ev => {
    if (session.signal.aborted) return;
    try {
      if (!(ev.data instanceof ArrayBuffer)) throw new Error("invalid_frame");
      const start = performance.now();
      const { kind, payload } = cipher.openFrame(new Uint8Array(ev.data));
      events.frame(kind, payload, performance.now() - start);
    } catch {
      // Authentication/ordering failures invalidate this connection immediately.
      close();
      events.error();
    }
  };
  return {
    get readyState() { return socket.readyState; },
    get bufferedAmount() { return socket.bufferedAmount; },
    send(kind, payload) {
      if (socket.readyState !== WebSocket.OPEN || session.signal.aborted) return;
      try {
        socket.send(cipher.sealFrame(kind, payload));
      } catch {
        close();
        events.error();
      }
    },
    close,
  };
}

export type ToWorker =
  | { type: "verify"; saved: StoredSession }
  | { type: "open" }
  | { type: "send"; kind: number; payload: Uint8Array }
  | { type: "exchange"; id: number; method: string; path: string };

export type FromWorker =
  | { type: "ready"; variant: typeof wasmVariant }
  | { type: "verified"; access: ActiveSession["access"]; hostPlatform: string; deviceLabel: string; hostFingerprint: string }
  | { type: "failed"; status: "retry" | "revoked" | "invalid" }
  | { type: "open" | "closed" | "error" }
  | { type: "frame"; kind: number; payload: Uint8Array; decryptMs: number; queued: number }
  | { type: "exchange"; id: number; value: Exchange };
