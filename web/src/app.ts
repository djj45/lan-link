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
import {
  buildImeCommitCommand,
  QUICK_SHORTCUT_PRESETS,
  resolveLiveInputCommit,
  StickyModifierBar,
  type KeyboardInputMode,
  type ModifierKey,
} from "./capabilities/keyboard.ts";
import { DEFAULT_DECK_TILES, formatElapsedTimer } from "./capabilities/deck.ts";
import {
  buildClipboardPullCommand,
  buildClipboardPushCommand,
} from "./capabilities/clipboard.ts";
import {
  buildNormDragCommand,
  buildNormTapCommand,
  buildScreenSubscribeCommand,
  buildScreenUnsubscribeCommand,
  decodeScreenFrame,
  ScreenViewportTransform,
  type DecodedScreenFrame,
  type ScreenQualityName,
  type ScreenTouchMode,
} from "./capabilities/screen.ts";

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
  private kbMode: KeyboardInputMode = "live";
  private presenterTimerId: number | null = null;
  private presenterStartSec = 0;
  private readonly modifierBar = new StickyModifierBar();
  private readonly pendingReplies = new Map<string, (data: string | undefined, ok: boolean) => void>();

  private activePanelId = "pointer";
  private screenQuality: ScreenQualityName = "balanced";
  private screenDisplayIdx = 0;
  private screenDisplayCount = 1;
  private screenTouchMode: ScreenTouchMode = "direct";
  private readonly screenTransform = new ScreenViewportTransform();
  private latestBitmap: ImageBitmap | null = null;
  private latestFrameW = 0;
  private latestFrameH = 0;
  private frameCounter = 0;
  private lastFpsTickMs = performance.now();
  private measuredFps = 0;
  private decodingFrame = false;
  private queuedScreenPacket: Uint8Array | null = null;

  private readonly connDot = document.getElementById("conn-dot")!;
  private readonly connLabel = document.getElementById("conn-label")!;
  private readonly latencyPill = document.getElementById("latency-pill")!;
  private readonly banner = document.getElementById("pairing-banner")!;

  async boot(): Promise<void> {
    this.bindTabs();
    this.bindTouchpad();
    this.bindScreenViewer();
    this.bindKeyboard();
    this.renderDeck();
    this.bindClipboard();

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
      if (this.activePanelId === "screen") {
        this.syncScreenSubscription(true);
      }
    });

    ws.addEventListener("message", (ev) => {
      if (ev.data instanceof ArrayBuffer) {
        this.onBinaryFrame(new Uint8Array(ev.data));
        return;
      }
      if (typeof ev.data === "string") {
        try {
          const msg = JSON.parse(ev.data) as {
            type?: string;
            ts?: number;
            id?: string;
            ok?: boolean;
            data?: string;
          };
          if (msg.type === "pong" && typeof msg.ts === "number") {
            const rtt = Math.max(1, Date.now() - msg.ts);
            this.latencyPill.textContent = `${rtt} ms`;
          } else if (msg.id && this.pendingReplies.has(msg.id)) {
            const resolver = this.pendingReplies.get(msg.id)!;
            this.pendingReplies.delete(msg.id);
            resolver(msg.data, Boolean(msg.ok));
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
      if (!target || !target.dataset.panel) return;
      const panelId = target.dataset.panel;
      if (panelId === this.activePanelId) return;
      const prevPanel = this.activePanelId;
      this.activePanelId = panelId;

      for (const btn of tabbar.querySelectorAll(".tab-btn")) {
        btn.classList.toggle("active", btn === target);
      }
      for (const panel of document.querySelectorAll(".panel")) {
        panel.classList.toggle("active", panel.id === `panel-${panelId}`);
      }

      if (panelId === "screen") {
        this.syncScreenSubscription(true);
        this.redrawScreenCanvas();
      } else if (prevPanel === "screen") {
        this.syncScreenSubscription(false);
      }
    });
  }

  private syncScreenSubscription(subscribe: boolean): void {
    const permCard = document.getElementById("screen-perm-card")!;
    const hud = document.getElementById("screen-hud")!;
    if (!subscribe) {
      this.sendCommand(buildScreenUnsubscribeCommand(this.nextReqId()));
      return;
    }
    hud.textContent = "正在连接桌面画面流…";
    const cmd = buildScreenSubscribeCommand(
      this.nextReqId(),
      this.screenQuality,
      this.screenDisplayIdx,
    );
    this.pendingReplies.set(cmd.id, (data, ok) => {
      if (!ok || !data) return;
      try {
        const parsed = JSON.parse(data) as { screenCaptureGranted?: boolean };
        if (parsed.screenCaptureGranted === false) {
          permCard.classList.remove("hidden");
          hud.textContent = "等待开启录屏权限";
        } else {
          permCard.classList.add("hidden");
        }
      } catch {
        // Ignore
      }
    });
    this.sendCommand(cmd);
  }

  private onBinaryFrame(bytes: Uint8Array): void {
    // Latest-frame-wins decoding queue so mobile GPU never lags behind incoming Wi-Fi packets
    if (this.decodingFrame) {
      this.queuedScreenPacket = bytes;
      return;
    }
    void this.decodeAndRenderLoop(bytes);
  }

  private async decodeAndRenderLoop(initialPacket: Uint8Array): Promise<void> {
    this.decodingFrame = true;
    let packet: Uint8Array | null = initialPacket;

    while (packet) {
      const parsed: DecodedScreenFrame | null = decodeScreenFrame(packet);
      packet = null;
      if (parsed) {
        try {
          const copy = new Uint8Array(parsed.jpegBytes.byteLength);
          copy.set(parsed.jpegBytes);
          const blob = new Blob([copy], { type: "image/jpeg" });
          const bitmap = await createImageBitmap(blob);
          if (this.latestBitmap) {
            this.latestBitmap.close();
          }
          this.latestBitmap = bitmap;
          this.latestFrameW = parsed.width;
          this.latestFrameH = parsed.height;
          this.screenDisplayIdx = parsed.displayIndex;
          this.screenDisplayCount = parsed.displayCount;

          document.getElementById("screen-perm-card")!.classList.add("hidden");
          const dispBtn = document.getElementById("btn-screen-display")!;
          dispBtn.classList.toggle("hidden", parsed.displayCount <= 1);
          dispBtn.textContent = `屏幕 ${parsed.displayIndex + 1}/${parsed.displayCount}`;

          this.frameCounter += 1;
          const now = performance.now();
          if (now - this.lastFpsTickMs >= 1000) {
            this.measuredFps = Math.round((this.frameCounter * 1000) / (now - this.lastFpsTickMs));
            this.frameCounter = 0;
            this.lastFpsTickMs = now;
          }
          document.getElementById("screen-hud")!.textContent =
            `${parsed.width}×${parsed.height} · ${this.measuredFps || 1} fps` +
            (this.screenTransform.zoom > 1.02 ? ` · ${Math.round(this.screenTransform.zoom * 100)}%` : "");

          this.redrawScreenCanvas();
        } catch {
          // Skip corrupted frame
        }
      }

      if (this.queuedScreenPacket) {
        packet = this.queuedScreenPacket;
        this.queuedScreenPacket = null;
      }
    }

    this.decodingFrame = false;
  }

  private redrawScreenCanvas(): void {
    const canvas = document.getElementById("screen-canvas") as HTMLCanvasElement;
    const stage = document.getElementById("screen-stage")!;
    if (!this.latestBitmap) return;

    const dpr = window.devicePixelRatio || 1;
    const cssW = stage.clientWidth;
    const cssH = stage.clientHeight;
    if (cssW <= 0 || cssH <= 0) return;

    const targetW = Math.round(cssW * dpr);
    const targetH = Math.round(cssH * dpr);
    if (canvas.width !== targetW || canvas.height !== targetH) {
      canvas.width = targetW;
      canvas.height = targetH;
    }

    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.fillStyle = "#06080c";
    ctx.fillRect(0, 0, cssW, cssH);

    const rect = this.screenTransform.computeImageRect(
      cssW,
      cssH,
      this.latestFrameW,
      this.latestFrameH,
    );
    ctx.drawImage(this.latestBitmap, rect.left, rect.top, rect.width, rect.height);

    const resetBtn = document.getElementById("btn-screen-reset-zoom")!;
    resetBtn.classList.toggle("hidden", this.screenTransform.zoom <= 1.03);
    resetBtn.textContent = `${Math.round(this.screenTransform.zoom * 100)}%`;
  }

  private bindScreenViewer(): void {
    const stage = document.getElementById("screen-stage")!;
    const canvas = document.getElementById("screen-canvas") as HTMLCanvasElement;
    const modeGroup = document.getElementById("screen-touch-mode")!;
    const qualityBtn = document.getElementById("btn-screen-quality")!;
    const displayBtn = document.getElementById("btn-screen-display")!;
    const resetZoomBtn = document.getElementById("btn-screen-reset-zoom")!;
    const kbToggleBtn = document.getElementById("btn-screen-kb-toggle")!;
    const miniKb = document.getElementById("screen-mini-kb")!;
    const quickInput = document.getElementById("screen-quick-input") as HTMLInputElement;

    window.addEventListener("resize", () => {
      if (this.activePanelId === "screen") this.redrawScreenCanvas();
    });

    modeGroup.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>("[data-touch-mode]");
      if (!btn || !btn.dataset.touchMode) return;
      this.screenTouchMode = btn.dataset.touchMode as ScreenTouchMode;
      for (const b of modeGroup.querySelectorAll(".seg-btn")) {
        b.classList.toggle("active", b === btn);
      }
    });

    const qualityOrder: { key: ScreenQualityName; label: string }[] = [
      { key: "balanced", label: "流畅" },
      { key: "hd", label: "高清" },
      { key: "eco", label: "省电" },
    ];
    qualityBtn.addEventListener("click", () => {
      const idx = qualityOrder.findIndex((q) => q.key === this.screenQuality);
      const next = qualityOrder[(idx + 1) % qualityOrder.length]!;
      this.screenQuality = next.key;
      qualityBtn.textContent = next.label;
      this.syncScreenSubscription(true);
    });

    displayBtn.addEventListener("click", () => {
      this.screenDisplayIdx = (this.screenDisplayIdx + 1) % Math.max(1, this.screenDisplayCount);
      this.screenTransform.reset();
      this.syncScreenSubscription(true);
    });

    resetZoomBtn.addEventListener("click", () => {
      this.screenTransform.reset();
      this.redrawScreenCanvas();
    });

    document.getElementById("btn-request-screen-perm")!.addEventListener("click", () => {
      const cmd = createCommand(this.nextReqId(), "screen", "request_permission");
      this.pendingReplies.set(cmd.id, () => {
        window.setTimeout(() => this.syncScreenSubscription(true), 600);
      });
      this.sendCommand(cmd);
    });

    // Inline mini-keyboard so users can type while watching the live desktop screen
    kbToggleBtn.addEventListener("click", () => {
      const hidden = miniKb.classList.toggle("hidden");
      kbToggleBtn.classList.toggle("active", !hidden);
      if (!hidden) quickInput.focus();
      this.redrawScreenCanvas();
    });

    let quickComposing = false;
    const sendQuickText = () => {
      const cmd = buildImeCommitCommand(this.nextReqId(), quickInput.value);
      if (cmd) {
        this.sendCommand(cmd);
        quickInput.value = "";
      }
    };
    quickInput.addEventListener("compositionstart", () => {
      quickComposing = true;
    });
    quickInput.addEventListener("compositionend", () => {
      quickComposing = false;
    });
    quickInput.addEventListener("keydown", (ev) => {
      if (ev.isComposing || quickComposing || ev.keyCode === 229) return;
      if (ev.key === "Enter") {
        ev.preventDefault();
        if (quickInput.value.length > 0) {
          sendQuickText();
        } else {
          this.sendCommand(createCommand(this.nextReqId(), "keyboard", "shortcut", { key: "Return" }));
        }
      } else if (ev.key === "Backspace" && quickInput.value.length === 0) {
        ev.preventDefault();
        this.sendCommand(createCommand(this.nextReqId(), "keyboard", "shortcut", { key: "Backspace" }));
      }
    });
    document.getElementById("btn-screen-send-text")!.addEventListener("click", sendQuickText);
    document.getElementById("btn-screen-backspace")!.addEventListener("click", () => {
      this.sendCommand(createCommand(this.nextReqId(), "keyboard", "shortcut", { key: "Backspace" }));
    });
    document.getElementById("btn-screen-enter")!.addEventListener("click", () => {
      if (quickInput.value.length > 0) sendQuickText();
      this.sendCommand(createCommand(this.nextReqId(), "keyboard", "shortcut", { key: "Return" }));
    });

    // Dual-mode canvas gestures: Trackpad Overlay vs Direct Touch + Pinch-Zoom
    const overlayTrackpad = new TouchpadGestureEngine(loadTouchpadPrefs());
    const pointers = new Map<number, { x: number; y: number }>();
    let downTimeMs = 0;
    let downPos = { x: 0, y: 0 };
    let totalTravel = 0;
    let maxTouches = 0;
    let draggingDesktop = false;
    let longPressFired = false;
    let longPressTimer: number | null = null;
    let lastTapMs = -1000;
    let lastTapNorm = { x: -1, y: -1 };
    let prevPinchDist = 0;
    let prevPinchMid = { x: 0, y: 0 };

    const clearLongPress = () => {
      if (longPressTimer !== null) {
        window.clearTimeout(longPressTimer);
        longPressTimer = null;
      }
    };

    const toNorm = (clientX: number, clientY: number) => {
      if (!this.latestFrameW || !this.latestFrameH) return null;
      const bounds = stage.getBoundingClientRect();
      return this.screenTransform.clientToNormalized(
        clientX - bounds.left,
        clientY - bounds.top,
        bounds.width,
        bounds.height,
        this.latestFrameW,
        this.latestFrameH,
      );
    };

    canvas.addEventListener("pointerdown", (ev) => {
      canvas.setPointerCapture(ev.pointerId);
      if (this.screenTouchMode === "trackpad") {
        const outs = overlayTrackpad.onPointerDown(
          ev.pointerId,
          ev.clientX,
          ev.clientY,
          performance.now(),
        );
        this.emitTouchpadOutputs(outs);
        return;
      }

      if (pointers.size === 0) {
        downTimeMs = performance.now();
        downPos = { x: ev.clientX, y: ev.clientY };
        totalTravel = 0;
        maxTouches = 0;
        draggingDesktop = false;
        longPressFired = false;

        clearLongPress();
        longPressTimer = window.setTimeout(() => {
          if (pointers.size === 1 && maxTouches === 1 && totalTravel < 10 && !draggingDesktop) {
            const norm = toNorm(downPos.x, downPos.y);
            if (norm) {
              longPressFired = true;
              this.sendCommand(buildNormTapCommand(this.nextReqId(), norm.x, norm.y, "right", 1));
            }
          }
        }, 430);
      } else {
        clearLongPress();
      }

      pointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
      maxTouches = Math.max(maxTouches, pointers.size);

      if (pointers.size === 2) {
        if (draggingDesktop) {
          const norm = toNorm(ev.clientX, ev.clientY);
          if (norm) {
            this.sendCommand(buildNormDragCommand(this.nextReqId(), "end", norm.x, norm.y));
          }
          draggingDesktop = false;
        }
        const pts = Array.from(pointers.values());
        prevPinchDist = Math.hypot(pts[1]!.x - pts[0]!.x, pts[1]!.y - pts[0]!.y);
        prevPinchMid = { x: (pts[0]!.x + pts[1]!.x) / 2, y: (pts[0]!.y + pts[1]!.y) / 2 };
      }
    });

    canvas.addEventListener("pointermove", (ev) => {
      if (this.screenTouchMode === "trackpad") {
        const outs = overlayTrackpad.onPointerMove(
          ev.pointerId,
          ev.clientX,
          ev.clientY,
          performance.now(),
        );
        this.emitTouchpadOutputs(outs);
        return;
      }

      const prev = pointers.get(ev.pointerId);
      if (!prev) return;
      const dx = ev.clientX - prev.x;
      const dy = ev.clientY - prev.y;
      pointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
      totalTravel += Math.hypot(dx, dy);

      if (totalTravel >= 10) {
        clearLongPress();
      }

      if (pointers.size === 2 && this.latestFrameW > 0) {
        const pts = Array.from(pointers.values());
        const dist = Math.max(12, Math.hypot(pts[1]!.x - pts[0]!.x, pts[1]!.y - pts[0]!.y));
        const mid = { x: (pts[0]!.x + pts[1]!.x) / 2, y: (pts[0]!.y + pts[1]!.y) / 2 };
        const scaleFactor = prevPinchDist > 0 ? dist / prevPinchDist : 1;
        this.screenTransform.applyPinchAndPan(
          scaleFactor,
          mid.x - prevPinchMid.x,
          mid.y - prevPinchMid.y,
          stage.clientWidth,
          stage.clientHeight,
          this.latestFrameW,
          this.latestFrameH,
        );
        prevPinchDist = dist;
        prevPinchMid = mid;
        this.redrawScreenCanvas();
        return;
      }

      if (pointers.size === 1 && maxTouches === 1 && !longPressFired && totalTravel > 10) {
        if (this.screenTransform.zoom > 1.05) {
          // When zoomed in, 1-finger drag smoothly pans the zoomed viewport
          this.screenTransform.applyPinchAndPan(
            1,
            dx,
            dy,
            stage.clientWidth,
            stage.clientHeight,
            this.latestFrameW,
            this.latestFrameH,
          );
          this.redrawScreenCanvas();
        } else {
          // At 100% view, 1-finger drag directly drags windows/selections on Mac desktop
          if (!draggingDesktop) {
            const startNorm = toNorm(downPos.x, downPos.y);
            if (startNorm) {
              draggingDesktop = true;
              this.sendCommand(buildNormDragCommand(this.nextReqId(), "start", startNorm.x, startNorm.y));
            }
          }
          const curNorm = toNorm(ev.clientX, ev.clientY);
          if (draggingDesktop && curNorm) {
            this.sendCommand(buildNormDragCommand(this.nextReqId(), "move", curNorm.x, curNorm.y));
          }
        }
      }
    });

    const endScreenPointer = (ev: PointerEvent, cancelled: boolean) => {
      if (this.screenTouchMode === "trackpad") {
        const outs = cancelled
          ? overlayTrackpad.onPointerCancel(ev.pointerId)
          : overlayTrackpad.onPointerUp(ev.pointerId, performance.now());
        this.emitTouchpadOutputs(outs);
        return;
      }

      pointers.delete(ev.pointerId);
      clearLongPress();

      if (pointers.size === 0) {
        if (draggingDesktop) {
          const endNorm = toNorm(ev.clientX, ev.clientY);
          if (endNorm) {
            this.sendCommand(buildNormDragCommand(this.nextReqId(), "end", endNorm.x, endNorm.y));
          }
          draggingDesktop = false;
          return;
        }

        if (!cancelled && !longPressFired && maxTouches === 1 && totalTravel <= 10) {
          const now = performance.now();
          if (now - downTimeMs <= 320) {
            const norm = toNorm(ev.clientX, ev.clientY);
            if (norm) {
              const isDouble =
                now - lastTapMs <= 320 &&
                Math.hypot(norm.x - lastTapNorm.x, norm.y - lastTapNorm.y) <= 0.04;
              const clicks = isDouble ? 2 : 1;
              lastTapMs = isDouble ? -1000 : now;
              lastTapNorm = norm;
              this.sendCommand(buildNormTapCommand(this.nextReqId(), norm.x, norm.y, "left", clicks));
            }
          }
        }
      }
    };

    canvas.addEventListener("pointerup", (ev) => endScreenPointer(ev, false));
    canvas.addEventListener("pointercancel", (ev) => endScreenPointer(ev, true));
  }

  private emitTouchpadOutputs(outputs: TouchpadGestureOutput[]): void {
    const dragBtn = document.getElementById("btn-drag-lock")!;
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

    const emitOutputs = (outputs: TouchpadGestureOutput[]) => this.emitTouchpadOutputs(outputs);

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
    const sendBtn = document.getElementById("btn-send-ime")!;
    const modeToggle = document.getElementById("kb-mode-toggle")!;
    const modBar = document.getElementById("modifier-bar")!;

    const syncModifierUi = () => {
      const activeSet = new Set(this.modifierBar.activeList());
      for (const m of modBar.querySelectorAll<HTMLButtonElement>(".mod-chip")) {
        m.classList.toggle("active", activeSet.has(m.dataset.mod as ModifierKey));
      }
    };

    modeToggle.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>(".seg-btn");
      if (!btn || !btn.dataset.mode) return;
      this.kbMode = btn.dataset.mode as KeyboardInputMode;
      for (const b of modeToggle.querySelectorAll(".seg-btn")) {
        b.classList.toggle("active", b === btn);
      }
      const isBatch = this.kbMode === "batch";
      sendBtn.classList.toggle("hidden", !isBatch);
      imeInput.placeholder = isBatch
        ? "草稿模式：可自由编辑多行文字，点击下方「发送草稿」一次性上屏…"
        : "实时模式：手机选词/语音上屏即刻同步到电脑…";
    });

    const flushBatchText = () => {
      const cmd = buildImeCommitCommand(this.nextReqId(), imeInput.value);
      if (cmd) {
        this.sendCommand(cmd);
        imeInput.value = "";
      }
    };

    const tryFlushLiveInput = () => {
      if (this.kbMode !== "live") return;
      const resolved = resolveLiveInputCommit(
        this.nextReqId(),
        imeInput.value,
        this.isImeComposing,
        this.modifierBar,
      );
      if (resolved) {
        this.sendCommand(resolved.command);
        imeInput.value = "";
        if (resolved.consumedModifiers) {
          syncModifierUi();
        }
      }
    };

    imeInput.addEventListener("compositionstart", () => {
      this.isImeComposing = true;
    });
    imeInput.addEventListener("compositionend", () => {
      this.isImeComposing = false;
      // Defer clearing until after mobile Safari finishes committing composition state
      queueMicrotask(tryFlushLiveInput);
    });
    imeInput.addEventListener("input", () => {
      if (!this.isImeComposing) {
        tryFlushLiveInput();
      }
    });
    imeInput.addEventListener("keydown", (ev) => {
      if (ev.isComposing || this.isImeComposing || ev.keyCode === 229) {
        return;
      }
      if (this.kbMode === "live" && ev.key === "Enter" && !ev.shiftKey) {
        ev.preventDefault();
        if (imeInput.value.length > 0) {
          tryFlushLiveInput();
        } else {
          this.sendCommand(this.modifierBar.consumeForShortcut(this.nextReqId(), "Return"));
          syncModifierUi();
        }
      } else if (ev.key === "Backspace" && imeInput.value.length === 0) {
        ev.preventDefault();
        this.sendCommand(this.modifierBar.consumeForShortcut(this.nextReqId(), "Backspace"));
        syncModifierUi();
      }
    });

    sendBtn.addEventListener("click", flushBatchText);
    document.getElementById("btn-key-backspace")!.addEventListener("click", () => {
      this.sendCommand(this.modifierBar.consumeForShortcut(this.nextReqId(), "Backspace"));
      syncModifierUi();
    });
    document.getElementById("btn-key-space")!.addEventListener("click", () => {
      this.sendCommand(this.modifierBar.consumeForShortcut(this.nextReqId(), "Space"));
      syncModifierUi();
    });
    document.getElementById("btn-key-enter")!.addEventListener("click", () => {
      if (this.kbMode === "batch" && imeInput.value.length > 0) {
        flushBatchText();
      } else {
        this.sendCommand(this.modifierBar.consumeForShortcut(this.nextReqId(), "Return"));
        syncModifierUi();
      }
    });

    modBar.addEventListener("click", (ev) => {
      const chip = (ev.target as HTMLElement).closest<HTMLButtonElement>(".mod-chip");
      if (!chip) return;
      const mod = chip.dataset.mod as ModifierKey;
      this.modifierBar.toggle(mod);
      syncModifierUi();
    });

    document.getElementById("special-keys")!.addEventListener("click", (ev) => {
      const chip = (ev.target as HTMLElement).closest<HTMLButtonElement>(".key-chip");
      if (!chip || !chip.dataset.key) return;
      const cmd = this.modifierBar.consumeForShortcut(this.nextReqId(), chip.dataset.key);
      syncModifierUi();
      this.sendCommand(cmd);
    });

    const quickContainer = document.getElementById("quick-shortcuts")!;
    for (const preset of QUICK_SHORTCUT_PRESETS) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "key-chip";
      btn.textContent = preset.label;
      btn.dataset.modifiers = preset.modifiers.join(",");
      btn.dataset.key = preset.key;
      quickContainer.appendChild(btn);
    }
    quickContainer.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>(".key-chip");
      if (!btn || !btn.dataset.key) return;
      this.sendCommand(
        createCommand(this.nextReqId(), "keyboard", "shortcut", {
          modifiers: btn.dataset.modifiers ?? "",
          key: btn.dataset.key,
        }),
      );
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

    // Media & precise volume slider
    const panelDeck = document.getElementById("panel-deck")!;
    panelDeck.addEventListener("click", (ev) => {
      const mediaBtn = (ev.target as HTMLElement).closest<HTMLButtonElement>("[data-media]");
      if (!mediaBtn || !mediaBtn.dataset.media) return;
      this.sendCommand(createCommand(this.nextReqId(), "media", mediaBtn.dataset.media));
    });

    const volSlider = document.getElementById("volume-slider") as HTMLInputElement;
    const volLabel = document.getElementById("vol-label")!;
    let volDebounce: number | null = null;
    volSlider.addEventListener("input", () => {
      volLabel.textContent = `${volSlider.value}%`;
      if (volDebounce !== null) window.clearTimeout(volDebounce);
      volDebounce = window.setTimeout(() => {
        this.sendCommand(
          createCommand(this.nextReqId(), "media", "volume_set", { level: volSlider.value }),
        );
      }, 90);
    });

    // Fullscreen PPT / Keynote Presenter overlay with layered Esc unwind
    const overlay = document.getElementById("presenter-overlay")!;
    const timerEl = document.getElementById("presenter-timer")!;

    const updateTimer = () => {
      const elapsed = Math.floor(Date.now() / 1000) - this.presenterStartSec;
      timerEl.textContent = formatElapsedTimer(elapsed);
    };

    const closePresenter = () => {
      overlay.classList.add("hidden");
      if (this.presenterTimerId !== null) {
        window.clearInterval(this.presenterTimerId);
        this.presenterTimerId = null;
      }
    };

    document.getElementById("btn-open-presenter")!.addEventListener("click", () => {
      overlay.classList.remove("hidden");
      this.presenterStartSec = Math.floor(Date.now() / 1000);
      updateTimer();
      if (this.presenterTimerId !== null) window.clearInterval(this.presenterTimerId);
      this.presenterTimerId = window.setInterval(updateTimer, 1000);
    });

    document.getElementById("btn-close-presenter")!.addEventListener("click", closePresenter);
    document.getElementById("btn-reset-timer")!.addEventListener("click", () => {
      this.presenterStartSec = Math.floor(Date.now() / 1000);
      updateTimer();
    });

    overlay.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>("[data-deck]");
      if (!btn || !btn.dataset.deck) return;
      this.sendCommand(createCommand(this.nextReqId(), "deck", btn.dataset.deck));
    });

    window.addEventListener("keydown", (ev) => {
      if (ev.isComposing || this.isImeComposing || ev.keyCode === 229) return;
      if (ev.key === "Escape" && !overlay.classList.contains("hidden")) {
        ev.preventDefault();
        closePresenter();
      }
    });
  }

  private bindClipboard(): void {
    const clipArea = document.getElementById("clipboard-text") as HTMLTextAreaElement;
    const statusEl = document.getElementById("clipboard-status")!;

    const flashStatus = (msg: string) => {
      statusEl.textContent = msg;
      window.setTimeout(() => {
        if (statusEl.textContent === msg) statusEl.textContent = "";
      }, 2200);
    };

    const pushClip = (pasteImmediately: boolean) => {
      const cmd = buildClipboardPushCommand(this.nextReqId(), clipArea.value, pasteImmediately);
      if (!cmd) {
        flashStatus("内容为空");
        return;
      }
      this.pendingReplies.set(cmd.id, (_data, ok) => {
        flashStatus(ok ? (pasteImmediately ? "已粘贴到电脑" : "已写入电脑剪贴板") : "发送失败");
      });
      this.sendCommand(cmd);
    };

    document.getElementById("btn-clip-push-paste")!.addEventListener("click", () => pushClip(true));
    document.getElementById("btn-clip-push")!.addEventListener("click", () => pushClip(false));

    document.getElementById("btn-clip-pull")!.addEventListener("click", () => {
      const cmd = buildClipboardPullCommand(this.nextReqId());
      this.pendingReplies.set(cmd.id, (data, ok) => {
        if (ok) {
          clipArea.value = data ?? "";
          flashStatus("已从电脑拉取");
        } else {
          flashStatus("拉取失败");
        }
      });
      this.sendCommand(cmd);
    });

    document.getElementById("btn-clip-copy-phone")!.addEventListener("click", async () => {
      if (!clipArea.value) return;
      try {
        if (navigator.clipboard && window.isSecureContext) {
          await navigator.clipboard.writeText(clipArea.value);
          flashStatus("已复制到手机");
          return;
        }
      } catch {
        // Fallback below for plain HTTP LAN context
      }
      clipArea.focus();
      clipArea.select();
      const copied = document.execCommand("copy");
      flashStatus(copied ? "已复制到手机" : "请长按文本框复制");
    });
  }
}

const app = new LanControlApp();
void app.boot();
