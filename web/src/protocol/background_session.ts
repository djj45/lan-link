import type { ChannelEvents, FromWorker, SecureChannel, ToWorker } from "./channel.ts";
import type { wasmVariant } from "./crypto.ts";
import type { ActiveSession, Exchange, RemoteSession, StoredSession } from "./session_client.ts";
import { verifyStoredSession } from "./session_store.ts";

type Verification = Awaited<ReturnType<typeof verifyStoredSession>> | { status: "valid"; session: BackgroundSession };

export async function verifyForRemote(saved: StoredSession, preferWorker: boolean): Promise<Verification> {
  if (preferWorker && typeof Worker === "function") {
    let worker: Worker | undefined;
    try {
      worker = new Worker("/assets/protocol/session_worker.js", { type: "module" });
    } catch { /* Local module workers may be unavailable. */ }
    if (worker) {
      const result = await verifyInWorker(worker, saved);
      if (result) return result;
    }
  }
  return verifyStoredSession(saved);
}

// Only an unavailable worker at startup can select the page path. Once
// verification starts, respect every failure (including a revoked pairing).
function verifyInWorker(worker: Worker, saved: StoredSession): Promise<Verification | null> {
  return new Promise(resolve => {
    let variant: typeof wasmVariant | undefined;
    const stop = (result: Verification | null) => {
      clearTimeout(timer);
      worker.terminate();
      resolve(result);
    };
    const unavailable = () => stop(variant ? { status: "retry" } : null);
    let timer = setTimeout(unavailable, 4000);
    worker.onerror = ev => { ev.preventDefault(); unavailable(); };
    worker.onmessageerror = unavailable;
    worker.onmessage = ({ data }: MessageEvent<FromWorker>) => {
      if (data.type === "ready" && !variant) {
        variant = data.variant;
        clearTimeout(timer);
        timer = setTimeout(unavailable, 17000);
        worker.postMessage({ type: "verify", saved } satisfies ToWorker);
      } else if (data.type === "verified" && variant) {
        clearTimeout(timer);
        resolve({ status: "valid", session: new BackgroundSession(worker, saved, variant, data) });
      } else if (data.type === "failed") {
        stop({ status: data.status });
      } else {
        stop({ status: "retry" });
      }
    };
  });
}

export class BackgroundSession implements RemoteSession, SecureChannel {
  readonly pairing: StoredSession;
  readonly access: ActiveSession["access"];
  readonly hostPlatform: string;
  readonly variant: typeof wasmVariant;
  readonly #worker: Worker;
  readonly #lifetime = new AbortController();
  readonly #requests = new Map<number, { resolve: (exchange: Exchange) => void; reject: (error: Error) => void }>();
  #events?: ChannelEvents;
  #id = 0;
  readyState: number = WebSocket.CONNECTING;
  bufferedAmount = 0;

  constructor(worker: Worker, saved: StoredSession, variant: typeof wasmVariant, verified: Extract<FromWorker, { type: "verified" }>) {
    this.#worker = worker;
    this.variant = variant;
    this.pairing = { ...saved, deviceLabel: verified.deviceLabel, hostFingerprint: verified.hostFingerprint };
    this.access = verified.access;
    this.hostPlatform = verified.hostPlatform;
    worker.onerror = worker.onmessageerror = () => this.fail();
    worker.onmessage = ({ data }: MessageEvent<FromWorker>) => {
      if (this.signal.aborted) return;
      try {
        switch (data.type) {
          case "open":
            this.readyState = WebSocket.OPEN;
            this.#events!.open();
            break;
          case "frame":
            this.bufferedAmount = data.queued;
            this.#events!.frame(data.kind, data.payload, data.decryptMs);
            break;
          case "exchange": {
            const request = this.#requests.get(data.id);
            this.#requests.delete(data.id);
            if (request) request.resolve(data.value);
            else data.value.key.fill(0);
            break;
          }
          case "closed": this.close(); break;
          default: this.fail();
        }
      } catch {
        this.fail();
      }
    };
  }

  get deviceId(): string { return this.pairing.deviceId; }
  get deviceLabel(): string { return this.pairing.deviceLabel; }
  get hostFingerprint(): string { return this.pairing.hostFingerprint; }
  get signal(): AbortSignal { return this.#lifetime.signal; }

  connect(events: ChannelEvents): SecureChannel {
    if (this.#events || this.signal.aborted) throw new Error("session_unavailable");
    this.#worker.postMessage({ type: "open" } satisfies ToWorker);
    this.#events = events;
    return this;
  }

  beginExchange(method: string, path: string): Promise<Exchange> {
    return new Promise((resolve, reject) => {
      if (this.signal.aborted) throw new Error("session_closed");
      const id = ++this.#id;
      this.#worker.postMessage({ type: "exchange", id, method, path } satisfies ToWorker);
      this.#requests.set(id, { resolve, reject });
    });
  }

  send(kind: number, payload: Uint8Array): void {
    if (this.readyState === WebSocket.OPEN) {
      this.#worker.postMessage({ type: "send", kind, payload } satisfies ToWorker);
    }
  }

  private fail(): void {
    if (this.signal.aborted) return;
    this.#events?.error();
    this.close();
  }

  close(): void {
    if (this.signal.aborted) return;
    this.readyState = WebSocket.CLOSED;
    this.#lifetime.abort();
    this.#worker.terminate();
    for (const request of this.#requests.values()) request.reject(new Error("session_closed"));
    this.#requests.clear();
    this.#events?.close();
  }

  toJSON(): never { throw new Error("ephemeral_session"); }
}
