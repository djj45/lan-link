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
  buildFileDownloadUrl,
  buildFileUploadUrl,
  formatFileSize,
  normalizeUploadFileName,
  type SharedFileItem,
} from "./capabilities/files.ts";
import {
  extractSafeHttpUrl,
  filterOtherOnlinePeers,
  formatDistinctDeviceLabel,
  formatFileProvenanceBadge,
  isPreviewableImageName,
  type OnlinePeer,
  type TransferTargetId,
} from "./capabilities/peers.ts";
import {
  buildNormDragCommand,
  buildNormTapCommand,
  buildScreenSubscribeCommand,
  buildScreenUnsubscribeCommand,
  decodeScreenFrame,
  FullscreenStateController,
  physicalDeltaToLogical,
  physicalPointToLogical,
  resolveEffectiveRotation,
  SCREEN_QUALITY_OPTIONS,
  ScreenViewportTransform,
  toLogicalViewportSize,
  type DecodedScreenFrame,
  type ScreenQualityName,
  type ScreenRotationDeg,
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
  private currentSession: StoredSession | null = null;
  private onlinePeers: OnlinePeer[] = [];
  private selectedTransferTarget: TransferTargetId = "all";

  private activePanelId = "pointer";
  private screenQuality: ScreenQualityName = "native";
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
  private readonly fsCtrl = new FullscreenStateController();
  private pushedFullscreenHistory = false;
  private preferredPortraitRot: 90 | 270 = 90;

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
    this.bindFileTransfer();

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
    const deviceLabel = formatDistinctDeviceLabel(
      detectMobileDeviceLabel(navigator.userAgent),
      deviceId,
    );
    try {
      const resp = await fetch("/api/pair", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ticket, deviceId, deviceLabel }),
      });
      const body = (await resp.json()) as {
        ok: boolean;
        deviceLabel?: string;
        sessionToken?: string;
        error?: string;
      };
      if (!resp.ok || !body.ok || !body.sessionToken) {
        this.showBanner(`配对票据无效或已过期（${body.error ?? "unauthorized"}），请重新扫码。`);
        return null;
      }
      const session: StoredSession = {
        deviceId,
        deviceLabel: body.deviceLabel ?? deviceLabel,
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
      if (resp.ok) {
        const body = (await resp.json()) as { deviceLabel?: string };
        if (body.deviceLabel && body.deviceLabel !== session.deviceLabel) {
          session.deviceLabel = body.deviceLabel;
          saveStoredSession(session);
        }
      }
      return resp.ok;
    } catch {
      // Temporary Wi-Fi blip: keep token and let WS reconnect handle recovery
      return true;
    }
  }

  private connectWebSocket(session: StoredSession): void {
    this.currentSession = session;
    this.renderTransferTargets();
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
            peers?: OnlinePeer[];
            fromId?: string;
            fromLabel?: string;
            file?: SharedFileItem;
            text?: string;
          };
          if (msg.type === "pong" && typeof msg.ts === "number") {
            const rtt = Math.max(1, Date.now() - msg.ts);
            this.latencyPill.textContent = `${rtt} ms`;
          } else if (msg.type === "peers_updated" && Array.isArray(msg.peers)) {
            this.onlinePeers = msg.peers;
            const me = msg.peers.find((p) => p.deviceId === session.deviceId);
            if (me && me.deviceLabel !== session.deviceLabel) {
              session.deviceLabel = me.deviceLabel;
              saveStoredSession(session);
            }
            this.renderTransferTargets();
          } else if (msg.type === "peer_file_drop" && msg.file && msg.fromLabel) {
            this.showIncomingFileToast(msg.fromLabel, msg.file);
            if (this.activePanelId === "clipboard") {
              void this.refreshSharedFilesList();
            }
          } else if (msg.type === "peer_text_drop" && typeof msg.text === "string" && msg.fromLabel) {
            this.showIncomingTextToast(msg.fromLabel, msg.text);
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
        document.getElementById("screen-quality-popover")?.classList.add("hidden");
        this.syncScreenSubscription(false);
      }

      if (panelId === "clipboard") {
        void this.refreshSharedFilesList();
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

  private currentScreenRotation(physW: number, physH: number): ScreenRotationDeg {
    return resolveEffectiveRotation(
      this.fsCtrl.immersive,
      physW,
      physH,
      this.preferredPortraitRot,
    );
  }

  private isDeviceOrientationLandscape(): boolean {
    if (screen.orientation && typeof screen.orientation.type === "string") {
      return screen.orientation.type.startsWith("landscape");
    }
    if (typeof window.matchMedia === "function") {
      return (
        window.matchMedia("(orientation: landscape)").matches &&
        window.screen.width >= window.screen.height
      );
    }
    return window.innerWidth > window.innerHeight;
  }

  private syncImmersiveDom(active: boolean): void {
    document.body.classList.toggle("screen-immersive", active);
    document.getElementById("screen-quality-popover")?.classList.add("hidden");
    const floatDock = document.getElementById("screen-float-dock")!;
    const floatMenu = document.getElementById("screen-float-menu")!;
    floatDock.classList.toggle("hidden", !active);
    if (!active) {
      floatMenu.classList.add("hidden");
    }
  }

  private enterScreenFullscreen(requestNativeApi: boolean): void {
    if (requestNativeApi) {
      this.fsCtrl.enterManual();
    }
    this.syncImmersiveDom(true);

    if (!this.pushedFullscreenHistory) {
      this.pushedFullscreenHistory = true;
      try {
        history.pushState({ lanFullscreen: true }, "");
      } catch {
        // Ignore
      }
    }

    if (requestNativeApi) {
      const rootEl = document.documentElement as HTMLElement & {
        webkitRequestFullscreen?: () => Promise<void> | void;
      };
      try {
        if (typeof rootEl.requestFullscreen === "function" && !document.fullscreenElement) {
          void rootEl.requestFullscreen({ navigationUI: "hide" }).catch(() => {});
        } else if (typeof rootEl.webkitRequestFullscreen === "function") {
          rootEl.webkitRequestFullscreen();
        }
        const orient = screen.orientation as ScreenOrientation & {
          lock?: (mode: string) => Promise<void>;
        };
        if (orient && typeof orient.lock === "function") {
          void orient.lock("landscape").catch(() => {});
        }
      } catch {
        // Fallback: CSS fixed 100vw x 100dvh + 90-deg canvas projection
      }
    }

    window.setTimeout(() => this.redrawScreenCanvas(), 30);
  }

  private exitScreenFullscreen(): void {
    this.fsCtrl.exitManual();
    this.syncImmersiveDom(false);

    const docAny = document as Document & {
      webkitFullscreenElement?: Element | null;
      webkitExitFullscreen?: () => Promise<void> | void;
    };
    try {
      const orient = screen.orientation as ScreenOrientation & {
        unlock?: () => void;
      };
      if (orient && typeof orient.unlock === "function") {
        orient.unlock();
      }
      if (document.fullscreenElement && typeof document.exitFullscreen === "function") {
        void document.exitFullscreen().catch(() => {});
      } else if (docAny.webkitFullscreenElement && typeof docAny.webkitExitFullscreen === "function") {
        docAny.webkitExitFullscreen();
      }
    } catch {
      // Ignore
    }

    window.setTimeout(() => this.redrawScreenCanvas(), 30);
  }

  private redrawScreenCanvas(): void {
    const canvas = document.getElementById("screen-canvas") as HTMLCanvasElement;
    const stage = document.getElementById("screen-stage")!;
    const physW = stage.clientWidth;
    const physH = stage.clientHeight;
    if (physW <= 0 || physH <= 0) return;

    const rot = this.currentScreenRotation(physW, physH);
    stage.dataset.rot = String(rot);

    // Show ↻ 翻转 button in floating menu whenever portrait-lock 90/270 projection is active
    const rotateBtn = document.getElementById("btn-float-rotate");
    if (rotateBtn) {
      rotateBtn.classList.toggle("hidden", rot === 0);
    }

    if (!this.latestBitmap) return;

    const dpr = window.devicePixelRatio || 1;
    const targetW = Math.round(physW * dpr);
    const targetH = Math.round(physH * dpr);
    if (canvas.width !== targetW || canvas.height !== targetH) {
      canvas.width = targetW;
      canvas.height = targetH;
    }

    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = "high";
    ctx.fillStyle = "#06080c";
    ctx.fillRect(0, 0, physW, physH);

    ctx.save();
    if (rot === 90) {
      ctx.translate(physW, 0);
      ctx.rotate(Math.PI / 2);
    } else if (rot === 270) {
      ctx.translate(0, physH);
      ctx.rotate(-Math.PI / 2);
    }

    const logicalSize = toLogicalViewportSize(physW, physH, rot);
    const rect = this.screenTransform.computeImageRect(
      logicalSize.width,
      logicalSize.height,
      this.latestFrameW,
      this.latestFrameH,
    );
    ctx.drawImage(this.latestBitmap, rect.left, rect.top, rect.width, rect.height);
    ctx.restore();

    const zoomed = this.screenTransform.zoom > 1.03;
    const zoomText = `${Math.round(this.screenTransform.zoom * 100)}%`;
    const resetBtn = document.getElementById("btn-screen-reset-zoom")!;
    resetBtn.classList.toggle("hidden", !zoomed);
    resetBtn.textContent = zoomText;

    const floatZoomBtn = document.getElementById("btn-float-zoom-reset");
    if (floatZoomBtn) {
      floatZoomBtn.classList.toggle("hidden", !zoomed);
      floatZoomBtn.textContent = zoomText;
    }
  }

  private bindScreenViewer(): void {
    const stage = document.getElementById("screen-stage")!;
    const canvas = document.getElementById("screen-canvas") as HTMLCanvasElement;
    const modeGroup = document.getElementById("screen-touch-mode")!;
    const qualityBtn = document.getElementById("btn-screen-quality")!;
    const displayBtn = document.getElementById("btn-screen-display")!;
    const resetZoomBtn = document.getElementById("btn-screen-reset-zoom")!;
    const kbToggleBtn = document.getElementById("btn-screen-kb-toggle")!;
    const fullscreenBtn = document.getElementById("btn-screen-fullscreen")!;
    const floatMenuToggle = document.getElementById("btn-float-menu-toggle")!;
    const floatMenu = document.getElementById("screen-float-menu")!;
    const floatModeBtn = document.getElementById("btn-float-mode")!;
    const floatQualityBtn = document.getElementById("btn-float-quality")!;
    const floatKbBtn = document.getElementById("btn-float-kb")!;
    const floatRotateBtn = document.getElementById("btn-float-rotate")!;
    const floatZoomResetBtn = document.getElementById("btn-float-zoom-reset")!;
    const exitFullscreenBtn = document.getElementById("btn-exit-fullscreen")!;
    const miniKb = document.getElementById("screen-mini-kb")!;
    const quickInput = document.getElementById("screen-quick-input") as HTMLInputElement;

    const syncTouchModeUi = () => {
      for (const b of modeGroup.querySelectorAll<HTMLButtonElement>(".seg-btn")) {
        b.classList.toggle("active", b.dataset.touchMode === this.screenTouchMode);
      }
      floatModeBtn.textContent = this.screenTouchMode === "direct" ? "👆 直点" : "🖱️ 指针";
    };

    const handleViewportChange = () => {
      if (this.activePanelId !== "screen") return;
      const wasImmersive = this.fsCtrl.immersive;
      const nextImmersive = this.fsCtrl.onViewportResize(
        window.innerWidth,
        window.innerHeight,
        this.isDeviceOrientationLandscape(),
      );
      if (nextImmersive !== wasImmersive) {
        if (nextImmersive) {
          this.enterScreenFullscreen(false);
        } else {
          this.syncImmersiveDom(false);
          this.pushedFullscreenHistory = false;
        }
      }
      this.redrawScreenCanvas();
    };

    window.addEventListener("resize", handleViewportChange);
    window.addEventListener("orientationchange", () => {
      window.setTimeout(handleViewportChange, 80);
    });
    document.addEventListener("fullscreenchange", () => {
      if (!document.fullscreenElement && this.fsCtrl.immersive) {
        // Android system swipe exited native fullscreen: disarm auto-reentry immediately!
        this.exitScreenFullscreen();
      }
    });
    window.addEventListener("popstate", () => {
      this.pushedFullscreenHistory = false;
      if (this.fsCtrl.immersive) {
        this.exitScreenFullscreen();
      }
    });

    // Prevent floating dock touches from leaking onto underlying canvas pointer capture
    document.getElementById("screen-float-dock")!.addEventListener("pointerdown", (ev) => {
      ev.stopPropagation();
    });

    fullscreenBtn.addEventListener("click", () => {
      this.enterScreenFullscreen(true);
    });
    exitFullscreenBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      this.exitScreenFullscreen();
    });
    floatMenuToggle.addEventListener("click", () => {
      floatMenu.classList.toggle("hidden");
    });
    floatModeBtn.addEventListener("click", () => {
      this.screenTouchMode = this.screenTouchMode === "direct" ? "trackpad" : "direct";
      syncTouchModeUi();
    });
    floatRotateBtn.addEventListener("click", () => {
      this.preferredPortraitRot = this.preferredPortraitRot === 90 ? 270 : 90;
      this.redrawScreenCanvas();
    });
    floatZoomResetBtn.addEventListener("click", () => {
      this.screenTransform.reset();
      this.redrawScreenCanvas();
    });
    floatKbBtn.addEventListener("click", () => {
      const hidden = miniKb.classList.toggle("hidden");
      if (!hidden) quickInput.focus();
    });

    modeGroup.addEventListener("click", (ev) => {
      const btn = (ev.target as HTMLElement).closest<HTMLButtonElement>("[data-touch-mode]");
      if (!btn || !btn.dataset.touchMode) return;
      this.screenTouchMode = btn.dataset.touchMode as ScreenTouchMode;
      syncTouchModeUi();
    });

    const qualityPopover = document.getElementById("screen-quality-popover")!;
    let activeQualityAnchor: HTMLElement | null = null;

    const closeQualityPopover = () => {
      qualityPopover.classList.add("hidden");
      qualityBtn.setAttribute("aria-expanded", "false");
      floatQualityBtn.setAttribute("aria-expanded", "false");
      activeQualityAnchor = null;
    };

    const renderQualityOptions = () => {
      const currentOpt =
        SCREEN_QUALITY_OPTIONS.find((q) => q.key === this.screenQuality) ??
        SCREEN_QUALITY_OPTIONS[0]!;
      qualityBtn.textContent = `${currentOpt.label} ▾`;
      floatQualityBtn.textContent = `${currentOpt.label} ▾`;

      qualityPopover.innerHTML = "";
      for (const opt of SCREEN_QUALITY_OPTIONS) {
        const selected = opt.key === this.screenQuality;
        const row = document.createElement("button");
        row.type = "button";
        row.role = "option";
        row.className = `quality-option${selected ? " selected" : ""}`;
        row.dataset.quality = opt.key;
        row.setAttribute("aria-selected", String(selected));

        const textWrap = document.createElement("span");
        textWrap.className = "quality-opt-text";
        const title = document.createElement("span");
        title.className = "quality-opt-label";
        title.textContent = opt.label;
        const detail = document.createElement("span");
        detail.className = "quality-opt-detail";
        detail.textContent = opt.detail;
        textWrap.append(title, detail);

        const check = document.createElement("span");
        check.className = "quality-opt-check";
        check.textContent = selected ? "✓" : "";

        row.append(textWrap, check);
        qualityPopover.appendChild(row);
      }
    };

    const toggleQualityPopover = (anchor: HTMLElement) => {
      const isOpenForSame =
        !qualityPopover.classList.contains("hidden") && activeQualityAnchor === anchor;
      if (isOpenForSame) {
        closeQualityPopover();
        return;
      }
      renderQualityOptions();
      activeQualityAnchor = anchor;
      qualityPopover.classList.remove("hidden");
      anchor.setAttribute("aria-expanded", "true");

      const anchorRect = anchor.getBoundingClientRect();
      const popW = Math.max(196, qualityPopover.offsetWidth);
      const popH = qualityPopover.offsetHeight || 200;
      const left = Math.max(
        10,
        Math.min(window.innerWidth - popW - 10, anchorRect.right - popW),
      );
      const fitsBelow = anchorRect.bottom + 8 + popH <= window.innerHeight - 10;
      const top = fitsBelow
        ? anchorRect.bottom + 8
        : Math.max(10, anchorRect.top - popH - 8);

      qualityPopover.style.left = `${Math.round(left)}px`;
      qualityPopover.style.top = `${Math.round(top)}px`;
    };

    renderQualityOptions();

    qualityBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      toggleQualityPopover(qualityBtn);
    });
    floatQualityBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      toggleQualityPopover(floatQualityBtn);
    });
    qualityPopover.addEventListener("pointerdown", (ev) => {
      ev.stopPropagation();
    });
    qualityPopover.addEventListener("click", (ev) => {
      ev.stopPropagation();
      const optBtn = (ev.target as HTMLElement).closest<HTMLButtonElement>("[data-quality]");
      if (!optBtn || !optBtn.dataset.quality) return;
      const chosen = optBtn.dataset.quality as ScreenQualityName;
      const changed = chosen !== this.screenQuality;
      this.screenQuality = chosen;
      renderQualityOptions();
      closeQualityPopover();
      if (changed) {
        this.syncScreenSubscription(true);
      }
    });
    document.addEventListener("pointerdown", (ev) => {
      if (qualityPopover.classList.contains("hidden")) return;
      const t = ev.target as Node | null;
      if (t && (qualityPopover.contains(t) || qualityBtn.contains(t) || floatQualityBtn.contains(t))) {
        return;
      }
      closeQualityPopover();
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

    const toLogicalPoint = (clientX: number, clientY: number) => {
      const bounds = stage.getBoundingClientRect();
      const rot = this.currentScreenRotation(bounds.width, bounds.height);
      return physicalPointToLogical(
        clientX - bounds.left,
        clientY - bounds.top,
        bounds.width,
        bounds.height,
        rot,
      );
    };

    const toNorm = (clientX: number, clientY: number) => {
      if (!this.latestFrameW || !this.latestFrameH) return null;
      const bounds = stage.getBoundingClientRect();
      const rot = this.currentScreenRotation(bounds.width, bounds.height);
      return this.screenTransform.physicalClientToNormalized(
        clientX - bounds.left,
        clientY - bounds.top,
        bounds.width,
        bounds.height,
        this.latestFrameW,
        this.latestFrameH,
        rot,
      );
    };

    canvas.addEventListener("pointerdown", (ev) => {
      canvas.setPointerCapture(ev.pointerId);
      if (this.screenTouchMode === "trackpad") {
        const lpt = toLogicalPoint(ev.clientX, ev.clientY);
        const outs = overlayTrackpad.onPointerDown(
          ev.pointerId,
          lpt.x,
          lpt.y,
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
        const lpt = toLogicalPoint(ev.clientX, ev.clientY);
        const outs = overlayTrackpad.onPointerMove(
          ev.pointerId,
          lpt.x,
          lpt.y,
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

      const rot = this.currentScreenRotation(stage.clientWidth, stage.clientHeight);
      const logicalSize = toLogicalViewportSize(stage.clientWidth, stage.clientHeight, rot);

      if (pointers.size === 2 && this.latestFrameW > 0) {
        const pts = Array.from(pointers.values());
        const dist = Math.max(12, Math.hypot(pts[1]!.x - pts[0]!.x, pts[1]!.y - pts[0]!.y));
        const mid = { x: (pts[0]!.x + pts[1]!.x) / 2, y: (pts[0]!.y + pts[1]!.y) / 2 };
        const scaleFactor = prevPinchDist > 0 ? dist / prevPinchDist : 1;
        const lPan = physicalDeltaToLogical(mid.x - prevPinchMid.x, mid.y - prevPinchMid.y, rot);
        this.screenTransform.applyPinchAndPan(
          scaleFactor,
          lPan.dx,
          lPan.dy,
          logicalSize.width,
          logicalSize.height,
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
          const lPan = physicalDeltaToLogical(dx, dy, rot);
          this.screenTransform.applyPinchAndPan(
            1,
            lPan.dx,
            lPan.dy,
            logicalSize.width,
            logicalSize.height,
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
      if (ev.key === "Escape") {
        const qualityPop = document.getElementById("screen-quality-popover");
        if (qualityPop && !qualityPop.classList.contains("hidden")) {
          ev.preventDefault();
          qualityPop.classList.add("hidden");
        } else if (!overlay.classList.contains("hidden")) {
          ev.preventDefault();
          closePresenter();
        } else if (this.fsCtrl.immersive) {
          ev.preventDefault();
          this.exitScreenFullscreen();
        }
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

    document.getElementById("btn-peer-send-text")!.addEventListener("click", async () => {
      const text = clipArea.value.trim();
      if (!text) {
        flashStatus("内容为空");
        return;
      }
      const token = this.currentSession?.sessionToken ?? loadStoredSession()?.sessionToken;
      if (!token) {
        flashStatus("尚未配对");
        return;
      }
      const target =
        this.selectedTransferTarget === "host" ? "all" : this.selectedTransferTarget;
      try {
        const resp = await fetch("/api/peers/text", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: `Bearer ${token}`,
          },
          body: JSON.stringify({ target, text }),
        });
        flashStatus(resp.ok ? "已推送至在线手机" : "发送失败");
      } catch {
        flashStatus("网络错误");
      }
    });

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

  private async refreshSharedFilesList(): Promise<void> {
    const container = document.getElementById("shared-files-list")!;
    const token = this.currentSession?.sessionToken ?? loadStoredSession()?.sessionToken;
    if (!token) {
      container.innerHTML = `<span class="card-label">尚未配对连接电脑</span>`;
      return;
    }
    try {
      const resp = await fetch("/api/files/list", {
        headers: { Authorization: `Bearer ${token}` },
      });
      if (!resp.ok) {
        container.innerHTML = `<span class="card-label">加载文件列表失败</span>`;
        return;
      }
      const data = (await resp.json()) as { ok: boolean; files?: SharedFileItem[] };
      const files = data.files ?? [];
      container.innerHTML = "";
      if (files.length === 0) {
        const empty = document.createElement("span");
        empty.className = "card-label";
        empty.textContent = "暂无文件。手机拍的照片或电脑放入 Downloads/LAN Control 的文件都会显示在这里。";
        container.appendChild(empty);
        return;
      }
      for (const item of files) {
        const row = document.createElement("div");
        row.className = "shared-file-row";

        const info = document.createElement("div");
        info.className = "shared-file-info";
        const nameEl = document.createElement("span");
        nameEl.className = "shared-file-name";
        nameEl.textContent = item.name;
        const metaEl = document.createElement("span");
        metaEl.className = "shared-file-meta";
        const badge = formatFileProvenanceBadge(
          item.fromDeviceId,
          item.fromLabel,
          item.targetDeviceId,
          item.targetLabel,
          this.currentSession?.deviceId ?? "",
        );
        metaEl.textContent = badge
          ? `${formatFileSize(item.sizeBytes)} · ${badge}`
          : formatFileSize(item.sizeBytes);
        info.append(nameEl, metaEl);

        const link = document.createElement("a");
        link.className = "download-pill";
        link.href = buildFileDownloadUrl(item.name, token);
        link.download = item.name;
        link.textContent = "⬇ 下载";

        row.append(info, link);
        container.appendChild(row);
      }
    } catch {
      container.innerHTML = `<span class="card-label">网络异常，无法读取电脑共享目录</span>`;
    }
  }

  private uploadSingleFileWithProgress(
    file: File,
    targetName: string,
    targetRecipient: TransferTargetId,
    token: string,
    onProgress: (loaded: number, total: number) => void,
  ): Promise<{ ok: boolean; savedName?: string }> {
    return new Promise((resolve) => {
      const xhr = new XMLHttpRequest();
      xhr.open("POST", buildFileUploadUrl(targetName, targetRecipient), true);
      xhr.setRequestHeader("Authorization", `Bearer ${token}`);

      xhr.upload.addEventListener("progress", (ev) => {
        if (ev.lengthComputable) {
          onProgress(ev.loaded, ev.total);
        }
      });

      xhr.addEventListener("load", () => {
        if (xhr.status >= 200 && xhr.status < 300) {
          try {
            const parsed = JSON.parse(xhr.responseText) as {
              ok?: boolean;
              file?: { name?: string };
            };
            resolve({ ok: Boolean(parsed.ok), savedName: parsed.file?.name });
            return;
          } catch {
            // Fallthrough
          }
        }
        resolve({ ok: false });
      });

      xhr.addEventListener("error", () => resolve({ ok: false }));
      xhr.addEventListener("abort", () => resolve({ ok: false }));
      xhr.send(file);
    });
  }

  private bindFileTransfer(): void {
    const cameraInput = document.getElementById("input-camera-capture") as HTMLInputElement;
    const filePicker = document.getElementById("input-file-picker") as HTMLInputElement;
    const progressBox = document.getElementById("upload-progress-box")!;
    const fileLabel = document.getElementById("upload-file-label")!;
    const speedLabel = document.getElementById("upload-speed-label")!;
    const fillBar = document.getElementById("upload-progress-fill")!;

    const enqueueUploadBatch = async (files: FileList | null, isCameraCapture: boolean) => {
      if (!files || files.length === 0) return;
      const list = Array.from(files);
      const token = this.currentSession?.sessionToken ?? loadStoredSession()?.sessionToken;
      if (!token) {
        this.showBanner("尚未配对电脑，请先扫码配对后再传文件。");
        return;
      }

      progressBox.classList.remove("hidden");
      let successCount = 0;
      let lastSavedName = "";

      for (let i = 0; i < list.length; i += 1) {
        const file = list[i]!;
        const uploadName = normalizeUploadFileName(file.name, isCameraCapture, new Date());
        const prefix = list.length > 1 ? `(${i + 1}/${list.length}) ` : "";
        fileLabel.textContent = `${prefix}${uploadName}`;
        speedLabel.textContent = "0%";
        fillBar.style.width = "0%";

        const startedAt = performance.now();
        const result = await this.uploadSingleFileWithProgress(
          file,
          uploadName,
          this.selectedTransferTarget,
          token,
          (loaded, total) => {
            const pct = total > 0 ? Math.min(100, Math.round((loaded * 100) / total)) : 100;
            const elapsedSec = Math.max(0.05, (performance.now() - startedAt) / 1000);
            const mbps = loaded / (1024 * 1024) / elapsedSec;
            fillBar.style.width = `${pct}%`;
            speedLabel.textContent = `${pct}% · ${mbps.toFixed(1)} MB/s`;
          },
        );

        if (result.ok) {
          successCount += 1;
          lastSavedName = result.savedName ?? uploadName;
          fillBar.style.width = "100%";
        } else {
          fileLabel.textContent = `❌ 上传失败：${uploadName}`;
          speedLabel.textContent = "请重试";
        }
      }

      if (successCount > 0) {
        const destName = this.currentTargetDisplayLabel();
        fileLabel.textContent =
          list.length === 1
            ? `✓ 已发送至 ${destName}：${lastSavedName}`
            : `✓ 已全部发送至 ${destName}（共 ${successCount} 个文件）`;
        speedLabel.textContent = "完成";
        void this.refreshSharedFilesList();
      }
    };

    cameraInput.addEventListener("change", () => {
      void enqueueUploadBatch(cameraInput.files, true);
      // Clear value so shooting another photo back-to-back triggers change reliably
      cameraInput.value = "";
    });

    filePicker.addEventListener("change", () => {
      void enqueueUploadBatch(filePicker.files, false);
      filePicker.value = "";
    });

    document.getElementById("btn-refresh-files")!.addEventListener("click", () => {
      void this.refreshSharedFilesList();
    });

    // Peer target selection & device nickname editor
    const pillsContainer = document.getElementById("transfer-target-pills")!;
    pillsContainer.addEventListener("click", (ev) => {
      const pill = (ev.target as HTMLElement).closest<HTMLButtonElement>("[data-target-id]");
      if (!pill || !pill.dataset.targetId) return;
      this.selectedTransferTarget = pill.dataset.targetId;
      this.renderTransferTargets();
    });

    const renameBox = document.getElementById("rename-inline-box")!;
    const renameInput = document.getElementById("rename-device-input") as HTMLInputElement;
    document.getElementById("btn-rename-device")!.addEventListener("click", () => {
      const hidden = renameBox.classList.toggle("hidden");
      if (!hidden) {
        renameInput.value = this.currentSession?.deviceLabel ?? "";
        renameInput.focus();
      }
    });

    const submitRename = async () => {
      const label = renameInput.value.trim();
      const token = this.currentSession?.sessionToken ?? loadStoredSession()?.sessionToken;
      if (!label || !token) return;
      try {
        const resp = await fetch("/api/device/rename", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            Authorization: `Bearer ${token}`,
          },
          body: JSON.stringify({ label }),
        });
        if (resp.ok && this.currentSession) {
          const data = (await resp.json()) as { deviceLabel?: string };
          this.currentSession.deviceLabel = data.deviceLabel ?? label;
          saveStoredSession(this.currentSession);
          renameBox.classList.add("hidden");
          this.renderTransferTargets();
        }
      } catch {
        // Ignore
      }
    };

    document.getElementById("btn-save-device-name")!.addEventListener("click", () => {
      void submitRename();
    });

    document.getElementById("btn-close-peer-toast")!.addEventListener("click", () => {
      document.getElementById("peer-drop-toast")!.classList.add("hidden");
    });

    this.renderTransferTargets();
  }

  private currentTargetDisplayLabel(): string {
    if (this.selectedTransferTarget === "all") return "全部设备";
    if (this.selectedTransferTarget === "host") return "仅电脑";
    const found = this.onlinePeers.find((p) => p.deviceId === this.selectedTransferTarget);
    return found ? found.deviceLabel : "全部设备";
  }

  private renderTransferTargets(): void {
    const selfNameEl = document.getElementById("self-device-name");
    if (selfNameEl && this.currentSession) {
      selfNameEl.textContent = this.currentSession.deviceLabel;
    }

    const others = filterOtherOnlinePeers(
      this.onlinePeers,
      this.currentSession?.deviceId ?? "",
    );
    if (
      this.selectedTransferTarget !== "all" &&
      this.selectedTransferTarget !== "host" &&
      !others.some((p) => p.deviceId === this.selectedTransferTarget)
    ) {
      this.selectedTransferTarget = "all";
    }

    const pills = document.getElementById("transfer-target-pills");
    if (!pills) return;
    pills.innerHTML = "";

    const options: { id: TransferTargetId; label: string }[] = [
      {
        id: "all",
        label: others.length > 0 ? `🌐 全部设备 (${others.length + 1})` : "🌐 电脑 + 所有手机",
      },
      { id: "host", label: "💻 仅传电脑" },
      ...others.map((p) => ({ id: p.deviceId, label: `📱 ${p.deviceLabel}` })),
    ];

    for (const opt of options) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `target-pill${this.selectedTransferTarget === opt.id ? " active" : ""}`;
      btn.dataset.targetId = opt.id;
      btn.textContent = opt.label;
      pills.appendChild(btn);
    }

    const hintEl = document.getElementById("upload-target-hint");
    if (hintEl) {
      hintEl.textContent = `拍照或选文件 → 发送至：${this.currentTargetDisplayLabel()}`;
    }
  }

  private showIncomingFileToast(fromLabel: string, file: SharedFileItem): void {
    const token = this.currentSession?.sessionToken ?? loadStoredSession()?.sessionToken;
    if (!token) return;

    const toast = document.getElementById("peer-drop-toast")!;
    const senderEl = document.getElementById("peer-toast-sender")!;
    const thumbEl = document.getElementById("peer-toast-thumb") as HTMLImageElement;
    const bodyEl = document.getElementById("peer-toast-body")!;
    const actionsEl = document.getElementById("peer-toast-actions")!;

    const dlUrl = buildFileDownloadUrl(file.name, token);
    senderEl.textContent = `📲 来自 ${fromLabel} 的文件`;
    bodyEl.textContent = `${file.name} (${formatFileSize(file.sizeBytes)})`;

    if (isPreviewableImageName(file.name)) {
      thumbEl.src = dlUrl;
      thumbEl.classList.remove("hidden");
    } else {
      thumbEl.removeAttribute("src");
      thumbEl.classList.add("hidden");
    }

    actionsEl.innerHTML = "";
    const saveLink = document.createElement("a");
    saveLink.className = "download-pill";
    saveLink.href = dlUrl;
    saveLink.download = file.name;
    saveLink.textContent = "⬇ 保存到本手机";
    actionsEl.appendChild(saveLink);

    toast.classList.remove("hidden");
  }

  private showIncomingTextToast(fromLabel: string, text: string): void {
    const toast = document.getElementById("peer-drop-toast")!;
    const senderEl = document.getElementById("peer-toast-sender")!;
    const thumbEl = document.getElementById("peer-toast-thumb") as HTMLImageElement;
    const bodyEl = document.getElementById("peer-toast-body")!;
    const actionsEl = document.getElementById("peer-toast-actions")!;

    senderEl.textContent = `💬 来自 ${fromLabel} 的文字`;
    thumbEl.removeAttribute("src");
    thumbEl.classList.add("hidden");
    bodyEl.textContent = text;

    // Also populate clipboard textarea so user can edit/re-use it easily
    const clipArea = document.getElementById("clipboard-text") as HTMLTextAreaElement | null;
    if (clipArea) {
      clipArea.value = text;
    }

    actionsEl.innerHTML = "";
    const copyBtn = document.createElement("button");
    copyBtn.type = "button";
    copyBtn.className = "chip-toggle active";
    copyBtn.textContent = "📋 复制文字";
    copyBtn.addEventListener("click", async () => {
      try {
        if (navigator.clipboard && window.isSecureContext) {
          await navigator.clipboard.writeText(text);
          copyBtn.textContent = "✓ 已复制";
          return;
        }
      } catch {
        // Fallback below
      }
      const temp = document.createElement("textarea");
      temp.value = text;
      temp.style.position = "fixed";
      temp.style.opacity = "0";
      document.body.appendChild(temp);
      temp.focus();
      temp.select();
      document.execCommand("copy");
      document.body.removeChild(temp);
      copyBtn.textContent = "✓ 已复制";
    });
    actionsEl.appendChild(copyBtn);

    const safeUrl = extractSafeHttpUrl(text);
    if (safeUrl) {
      const openLink = document.createElement("a");
      openLink.className = "download-pill";
      openLink.href = safeUrl;
      openLink.target = "_blank";
      openLink.rel = "noopener noreferrer";
      openLink.textContent = "🔗 打开链接";
      actionsEl.appendChild(openLink);
    }

    toast.classList.remove("hidden");
  }
}

const app = new LanControlApp();
void app.boot();
