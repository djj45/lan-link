import {
  createCommand,
  encodePointerFrame,
  POINTER_OP,
  type CommandEnvelope,
} from "./protocol/frames.ts";
import {
  computeReconnectDelayMs,
  detectMobileDeviceLabel,
  extractTicketFromHash,
  type StoredSession,
} from "./protocol/session_client.ts";
import {
  TouchpadGestureEngine,
  type TouchpadGestureOutput,
  type TouchpadPreferences,
} from "./capabilities/touchpad.ts";
import { buildImeCommitCommand, StickyModifierBar, type ModifierKey } from "./capabilities/keyboard.ts";
import { DEFAULT_DECK_TILES } from "./capabilities/deck.ts";

const STORAGE_KEY = "lan_control_session_v1";
const PREFS_KEY = "lan_control_touchpad_prefs_v1";

function loadTouchpadPrefs(): Partial<TouchpadPreferences> {
  try {
    const raw = localStorage.getItem(PREFS_KEY);
    if (raw) return JSON.parse(raw) as Partial<TouchpadPreferences>;
  } catch {
    // Ignore
  }
  return {};
}

function saveTouchpadPrefs(prefs: TouchpadPreferences): void {
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify(prefs));
  } catch {
    // Ignore
  }
}

function loadStoredSession(): StoredSession | null {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<StoredSession>;
    if (parsed.deviceId && parsed.sessionToken && parsed.deviceLabel) {
      return parsed as StoredSession;
    }
  } catch {
    // Ignore storage errors in private browsing
  }
  return null;
}

function saveStoredSession(session: StoredSession): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(session));
  } catch {
    // Ignore private browsing storage quota errors
  }
}

function clearStoredSession(): void {
  try {
    localStorage.removeItem(STORAGE_KEY);
  } catch {
    // Ignore
  }
}

function getOrCreateDeviceId(): string {
  const existing = loadStoredSession()?.deviceId;
  if (existing) return existing;
  const rand = Math.random().toString(36).slice(2, 10);
  return `rem_${rand}`;
}

class LanControlApp {
  private ws: WebSocket | null = null;
  private reconnectAttempt = 0;
  private reconnectTimer: number | null = null;
  private pingTimer: number | null = null;
  private reqSeq = 0;
  private dragLocked = false;
  private isImeComposing = false;
  private readonly modifierBar = new StickyModifierBar();

  private readonly connDot = document.getElementById("conn-dot")!;
  private readonly connLabel = document.getElementById("conn-label")!;
  private readonly latencyPill = document.getElementById("latency-pill")!;
  private readonly banner = document.getElementById("pairing-banner")!;

  async boot(): Promise<void> {
    this.bindTabs();
    this.bindTouchpad();
    this.bindKeyboard();
    this.renderDeck();

    const ticket = extractTicketFromHash(window.location.hash);
    if (ticket) {
      history.replaceState(null, "", window.location.pathname + window.location.search);
      const paired = await this.redeemTicket(ticket);
      if (paired) {
        this.connectWebSocket(paired);
        return;
      }
    }

    const stored = loadStoredSession();
    if (stored && (await this.verifyStoredSession(stored))) {
      this.connectWebSocket(stored);
      return;
    }

    this.setConnectionState("disconnected", "未配对");
    this.showBanner("请使用手机相机重新扫描电脑端显示的配对二维码。");
  }

  private nextReqId(): string {
    this.reqSeq += 1;
    return `cmd_${this.reqSeq}`;
  }

  private setConnectionState(state: "connected" | "connecting" | "disconnected", text: string): void {
    this.connDot.className = `status-dot ${state === "disconnected" ? "" : state}`.trim();
    this.connLabel.textContent = text;
  }

  private showBanner(message: string | null): void {
    if (!message) {
      this.banner.textContent = "";
      this.banner.classList.add("hidden");
    } else {
      this.banner.textContent = message;
      this.banner.classList.remove("hidden");
    }
  }

  private async redeemTicket(ticket: string): Promise<StoredSession | null> {
    this.setConnectionState("connecting", "正在配对…");
    const deviceId = getOrCreateDeviceId();
    const deviceLabel = detectMobileDeviceLabel(navigator.userAgent);
    try {
      const resp = await fetch("/api/pair", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ticket, deviceId, deviceLabel }),
      });
      const body = (await resp.json()) as {
        ok: boolean;
        sessionToken?: string;
        error?: string;
      };
      if (!resp.ok || !body.ok || !body.sessionToken) {
        this.showBanner(`配对票据无效或已过期（${body.error ?? "unauthorized"}），请重新扫码。`);
        return null;
      }
      const session: StoredSession = {
        deviceId,
        deviceLabel,
        sessionToken: body.sessionToken,
      };
      saveStoredSession(session);
      this.showBanner(null);
      return session;
    } catch {
      this.showBanner("无法连接电脑局域网服务，请确认手机与电脑处于同一 Wi-Fi。");
      return null;
    }
  }

  private async verifyStoredSession(session: StoredSession): Promise<boolean> {
    try {
      const resp = await fetch("/api/session/verify", {
        headers: { Authorization: `Bearer ${session.sessionToken}` },
      });
      if (resp.status === 401) {
        clearStoredSession();
        return false;
      }
      return resp.ok;
    } catch {
      // Temporary Wi-Fi blip: keep token and let WS reconnect handle recovery
      return true;
    }
  }

  private connectWebSocket(session: StoredSession): void {
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.setConnectionState("connecting", "连接中…");
    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const wsUrl = `${proto}//${window.location.host}/ws?token=${encodeURIComponent(session.sessionToken)}`;
    const ws = new WebSocket(wsUrl);
    ws.binaryType = "arraybuffer";
    this.ws = ws;

    ws.addEventListener("open", () => {
      this.reconnectAttempt = 0;
      this.setConnectionState("connected", "已连接电脑");
      this.showBanner(null);
      this.startHeartbeat();
    });

    ws.addEventListener("message", (ev) => {
      if (typeof ev.data === "string") {
        try {
          const msg = JSON.parse(ev.data) as { type?: string; ts?: number };
          if (msg.type === "pong" && typeof msg.ts === "number") {
            const rtt = Math.max(1, Date.now() - msg.ts);
            this.latencyPill.textContent = `${rtt} ms`;
          }
        } catch {
          // Ignore non-JSON frames
        }
      }
    });

    ws.addEventListener("close", async () => {
      this.stopHeartbeat();
      this.ws = null;
      const stillValid = await this.verifyStoredSession(session);
      if (!stillValid) {
        this.setConnectionState("disconnected", "授权已失效");
        this.showBanner("电脑端已解除此手机授权，请重新扫码配对。");
        return;
      }
      const delay = computeReconnectDelayMs(this.reconnectAttempt);
      this.reconnectAttempt += 1;
      this.setConnectionState("connecting", "断线重连中…");
      this.reconnectTimer = window.setTimeout(() => this.connectWebSocket(session), delay);
    });
  }

  private startHeartbeat(): void {
    this.stopHeartbeat();
    const sendPing = () => {
      if (this.ws && this.ws.readyState === WebSocket.OPEN) {
        this.ws.send(JSON.stringify({ type: "ping", ts: Date.now() }));
      }
    };
    sendPing();
    this.pingTimer = window.setInterval(sendPing, 3000);
  }

  private stopHeartbeat(): void {
    if (this.pingTimer !== null) {
      window.clearInterval(this.pingTimer);
      this.pingTimer = null;
    }
  }

  private sendCommand(cmd: CommandEnvelope): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(cmd));
    }
  }

  private sendPointerBinary(op: typeof POINTER_OP.MOVE | typeof POINTER_OP.SCROLL, dx: number, dy: number, dtMs: number): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN && (dx !== 0 || dy !== 0)) {
      this.ws.send(encodePointerFrame({ op, dx, dy, dtMs }));
    }
  }

  private bindTabs(): void {
    const tabbar = document.getElementById("tabbar")!;
    tabbar.addEventListener("click", (ev) => {
      const target = (ev.target as HTMLElement).closest<HTMLButtonElement>(".tab-btn");
      if (!target) return;
      const panelId = target.dataset.panel;
      for (const btn of tabbar.querySelectorAll(".tab-btn")) {
        btn.classList.toggle("active", btn === target);
      }
      for (const panel of document.querySelectorAll(".panel")) {
        panel.classList.toggle("active", panel.id === `panel-${panelId}`);
      }
    });
  }

  private bindTouchpad(): void {
    const surface = document.getElementById("touchpad-surface")!;
    const dragBtn = document.getElementById("btn-drag-lock")!;
    const slider = document.getElementById("sensitivity-slider") as HTMLInputElement;
    const naturalBtn = document.getElementById("btn-natural-scroll")!;

    const engine = new TouchpadGestureEngine(loadTouchpadPrefs());
    const initPrefs = engine.getPreferences();
    slider.value = String(initPrefs.sensitivity);
    naturalBtn.classList.toggle("active", initPrefs.naturalScroll);
    naturalBtn.setAttribute("aria-pressed", String(initPrefs.naturalScroll));

    slider.addEventListener("input", () => {
      const sensitivity = Number.parseFloat(slider.value) || 1.15;
      engine.updatePreferences({ sensitivity });
      saveTouchpadPrefs(engine.getPreferences());
    });

    naturalBtn.addEventListener("click", () => {
      const next = !engine.getPreferences().naturalScroll;
      engine.updatePreferences({ naturalScroll: next });
      naturalBtn.classList.toggle("active", next);
      naturalBtn.setAttribute("aria-pressed", String(next));
      saveTouchpadPrefs(engine.getPreferences());
    });

    const emitOutputs = (outputs: TouchpadGestureOutput[]) => {
      for (const item of outputs) {
        if (item.kind === "move") {
          this.sendPointerBinary(POINTER_OP.MOVE, item.dx, item.dy, item.dtMs);
        } else if (item.kind === "scroll") {
          this.sendPointerBinary(POINTER_OP.SCROLL, item.dx, item.dy, item.dtMs);
        } else if (item.kind === "click") {
          this.sendCommand(
            createCommand(this.nextReqId(), "pointer", "click", { button: item.button }),
          );
        } else if (item.kind === "drag_state") {
          this.dragLocked = item.active;
          dragBtn.setAttribute("aria-pressed", String(this.dragLocked));
          this.sendCommand(
            createCommand(this.nextReqId(), "pointer", "drag_lock", {
              active: String(item.active),
            }),
          );
        }
      }
    };

    surface.addEventListener("pointerdown", (ev) => {
      surface.setPointerCapture(ev.pointerId);
      emitOutputs(engine.onPointerDown(ev.pointerId, ev.clientX, ev.clientY, performance.now()));
    });

    surface.addEventListener("pointermove", (ev) => {
      emitOutputs(engine.onPointerMove(ev.pointerId, ev.clientX, ev.clientY, performance.now()));
    });

    surface.addEventListener("pointerup", (ev) => {
      emitOutputs(engine.onPointerUp(ev.pointerId, performance.now()));
    });

    surface.addEventListener("pointercancel", (ev) => {
      emitOutputs(engine.onPointerCancel(ev.pointerId));
    });

    document.getElementById("btn-left-click")!.addEventListener("click", () => {
      this.sendCommand(createCommand(this.nextReqId(), "pointer", "click", { button: "left" }));
    });
    document.getElementById("btn-right-click")!.addEventListener("click", () => {
      this.sendCommand(createCommand(this.nextReqId(), "pointer", "click", { button: "right" }));
    });
    dragBtn.addEventListener("click", () => {
      this.dragLocked = !this.dragLocked;
      dragBtn.setAttribute("aria-pressed", String(this.dragLocked));
      this.sendCommand(
        createCommand(this.nextReqId(), "pointer", "drag_lock", {
          active: String(this.dragLocked),
        }),
      );
    });
  }

  private bindKeyboard(): void {
    const imeInput = document.getElementById("ime-input") as HTMLTextAreaElement;
    const flushImeText = () => {
      const cmd = buildImeCommitCommand(this.nextReqId(), imeInput.value);
      if (cmd) {
        this.sendCommand(cmd);
        imeInput.value = "";
      }
    };

    imeInput.addEventListener("compositionstart", () => {
      this.isImeComposing = true;
    });
    imeInput.addEventListener("compositionend", () => {
      this.isImeComposing = false;
    });
    imeInput.addEventListener("keydown", (ev) => {
      if (ev.isComposing || this.isImeComposing || ev.keyCode === 229) {
        return;
      }
      if (ev.key === "Enter" && !ev.shiftKey) {
        ev.preventDefault();
        if (imeInput.value.length > 0) {
          flushImeText();
        } else {
          this.sendCommand(createCommand(this.nextReqId(), "keyboard", "shortcut", { key: "Return" }));
        }
      } else if (ev.key === "Backspace" && imeInput.value.length === 0) {
        ev.preventDefault();
        this.sendCommand(createCommand(this.nextReqId(), "keyboard", "shortcut", { key: "Backspace" }));
      }
    });

    document.getElementById("btn-send-ime")!.addEventListener("click", flushImeText);
    document.getElementById("btn-key-backspace")!.addEventListener("click", () => {
      this.sendCommand(createCommand(this.nextReqId(), "keyboard", "shortcut", { key: "Backspace" }));
    });
    document.getElementById("btn-key-enter")!.addEventListener("click", () => {
      flushImeText();
      this.sendCommand(createCommand(this.nextReqId(), "keyboard", "shortcut", { key: "Return" }));
    });

    const modBar = document.getElementById("modifier-bar")!;
    modBar.addEventListener("click", (ev) => {
      const chip = (ev.target as HTMLElement).closest<HTMLButtonElement>(".mod-chip");
      if (!chip) return;
      const mod = chip.dataset.mod as ModifierKey;
      const active = this.modifierBar.toggle(mod);
      chip.classList.toggle("active", active);
    });

    document.getElementById("special-keys")!.addEventListener("click", (ev) => {
      const chip = (ev.target as HTMLElement).closest<HTMLButtonElement>(".key-chip");
      if (!chip || !chip.dataset.key) return;
      const cmd = this.modifierBar.consumeForShortcut(this.nextReqId(), chip.dataset.key);
      for (const m of modBar.querySelectorAll(".mod-chip")) {
        m.classList.remove("active");
      }
      this.sendCommand(cmd);
    });
  }

  private renderDeck(): void {
    const grid = document.getElementById("deck-grid")!;
    grid.innerHTML = "";
    for (const tile of DEFAULT_DECK_TILES) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "deck-tile";
      btn.textContent = tile.label;
      btn.dataset.cap = tile.cap;
      btn.dataset.action = tile.action;
      grid.appendChild(btn);
    }
    grid.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>(".deck-tile");
      if (!btn || !btn.dataset.cap || !btn.dataset.action) return;
      this.sendCommand(createCommand(this.nextReqId(), btn.dataset.cap, btn.dataset.action));
    });
  }
}

const app = new LanControlApp();
void app.boot();
