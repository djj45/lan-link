import {
  utf8Decode,
  utf8Encode,
  WS_KIND_BINARY,
  WS_KIND_TEXT,
  type WsCipherSession,
} from "./protocol/crypto.ts";
import {
  createCommand,
  encodePointerFrame,
  POINTER_OP,
  type CommandEnvelope,
} from "./protocol/frames.ts";
import {
  buildEncryptedWsConnect,
  computeReconnectDelayMs,
  detectMobileDeviceLabel,
  extractPairingFromHash,
  extractTicketFromHash,
  type ActiveSession,
  type QrPairingFragment,
  type StoredSession,
} from "./protocol/session_client.ts";
import {
  clearStoredSession,
  loadStoredSession,
  pairFromQr,
  saveStoredSession,
  updateStoredSession,
  verifyStoredSession,
} from "./protocol/session_store.ts";
import {
  bindDesktopMouse,
  TouchpadGestureEngine,
  type TouchpadGestureOutput,
  type TouchpadPreferences,
} from "./capabilities/touchpad.ts";
import {
  buildImeCommitCommand,
  renderHostKeyboard,
  resolveLiveInputCommit,
  StickyModifierBar,
  type KeyboardInputMode,
  type ModifierKey,
} from "./capabilities/keyboard.ts";
import { bindDeckAndPresenter, renderHostDeck } from "./capabilities/deck.ts";
import { bindComputers } from "./capabilities/computers.ts";
import type { SharedFileItem } from "./capabilities/files.ts";
import {
  formatDistinctDeviceLabel,
  type OnlinePeer,
} from "./capabilities/peers.ts";
import { TransferPanelController } from "./capabilities/transfer_ui.ts";
import {
  renderScreenHelp,
  buildNormDragCommand,
  buildNormTapCommand,
  buildScreenSubscribeCommand,
  buildScreenUnsubscribeCommand,
  ScreenCanvasView,
  ScreenDecoder,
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

class LanControlApp {
  private ws: WebSocket | null = null;
  private wsCipher: WsCipherSession | null = null;
  private reconnectAttempt = 0;
  private reconnectTimer: number | null = null;
  private pingTimer: number | null = null;
  private reqSeq = 0;
  private dragLocked = false;
  private isImeComposing = false;
  private kbMode: KeyboardInputMode = "live";
  private readonly modifierBar = new StickyModifierBar();
  private readonly pendingReplies = new Map<string, (data: string | undefined, ok: boolean) => void>();
  private currentSession: ActiveSession | null = null;

  private activePanelId = "pointer";
  private screenQuality: ScreenQualityName = "native";
  private screenDisplayIdx = 0;
  private screenDisplayCount = 1;
  private screenTouchMode: ScreenTouchMode = "direct";
  private readonly screenTransform = new ScreenViewportTransform();
  private readonly overlayTrackpad = new TouchpadGestureEngine(loadTouchpadPrefs());
  private latestBitmap: ImageBitmap | null = null;
  private latestFrameW = 0;
  private latestFrameH = 0;
  private frameCounter = 0;
  private lastFpsTickMs = performance.now();
  private measuredFps = 0;
  private lastHudText = "";
  private lastDispKey = "";
  private readonly screenHud = document.getElementById("screen-hud")!;
  private readonly screenPermCard = document.getElementById("screen-perm-card")!;
  private readonly screenDispBtn = document.getElementById("btn-screen-display")!;
  private readonly screenView = new ScreenCanvasView(() => {
    if (this.activePanelId === "screen") this.scheduleScreenRedraw();
  });
  private readonly screenDecoder = new ScreenDecoder(
    (frame, image) => this.showScreenFrame(frame, image),
    undefined,
    (seq) => this.sendScreenAck(seq),
  );
  private readonly fsCtrl = new FullscreenStateController();
  private pushedFullscreenHistory = false;
  private preferredPortraitRot: 90 | 270 = 90;

  private readonly connDot = document.getElementById("conn-dot")!;
  private readonly connLabel = document.getElementById("conn-label")!;
  private readonly latencyPill = document.getElementById("latency-pill")!;
  private readonly e2eePill = document.getElementById("e2ee-pill")!;
  private readonly securityDetails = document.getElementById("security-details") as HTMLDialogElement;
  private readonly fingerprintEl = document.getElementById("host-fingerprint")!;
  private readonly banner = document.getElementById("pairing-banner")!;

  private readonly transferPanel = new TransferPanelController({
    nextReqId: () => this.nextReqId(),
    sendCommand: (cmd, onReply) => {
      if (onReply) {
        this.pendingReplies.set(cmd.id, onReply);
      }
      this.sendCommand(cmd);
    },
    getSession: () => this.currentSession,
    onSessionUpdated: (updated) => {
      if (this.currentSession === updated) updateStoredSession(updated.pairing);
    },
    showBanner: (msg) => this.showBanner(msg),
  });

  async boot(rawHash: string): Promise<void> {
    bindComputers(rawHash);
    const secure = window.location.protocol === "https:";
    if (secure) {
      this.e2eePill.textContent = "🔒 HTTPS 详情";
      document.getElementById("transport-details")!.textContent =
        "页面与文件通过 HTTPS 传输，控制连接使用 WSS。遇到浏览器证书警告请停止连接。";
    }
    this.e2eePill.addEventListener("click", () => this.securityDetails.showModal());
    this.bindTabs();
    this.bindTouchpad();
    this.bindScreenViewer();
    this.bindKeyboard();
    bindDeckAndPresenter({
      nextReqId: () => this.nextReqId(),
      sendCommand: (cmd) => this.sendCommand(cmd),
      isImeComposing: () => this.isImeComposing,
      isImmersiveFullscreen: () => this.fsCtrl.immersive,
      exitImmersiveFullscreen: () => this.exitScreenFullscreen(),
    });
    this.transferPanel.bind();

    const { session: stored, reason } = loadStoredSession();
    const pairingFrag = extractPairingFromHash(rawHash);
    const bareTicket = !pairingFrag ? extractTicketFromHash(rawHash) : null;

    if (bareTicket && !pairingFrag) {
      this.setConnectionState("disconnected", "需刷新二维码");
      this.showBanner("这是旧版配对码，请刷新电脑端二维码后重新扫码。");
      return;
    }

    if (pairingFrag) {
      const paired = await this.redeemEncryptedQr(pairingFrag, stored);
      if (paired) {
        await this.resumeSession(paired);
        return;
      }
    }

    if (stored) {
      await this.resumeSession(stored);
      return;
    }

    this.setConnectionState("disconnected", "未配对");
    if (pairingFrag) return; // Keep the specific pairing error visible.
    this.showBanner(
      reason === "invalid"
        ? "手机上的配对记录已损坏，请重新扫描电脑端二维码。"
        : reason === "legacy"
          ? "配对协议已升级，请重新扫描电脑端二维码。"
          : secure
            ? "请扫描电脑端 HTTPS 模式的配对二维码。"
            : "请在可信局域网内使用手机相机扫描电脑端的配对二维码。",
    );
  }

  private nextReqId(): string {
    this.reqSeq += 1;
    return `cmd_${this.reqSeq}`;
  }

  private setConnectionState(
    state: "connected" | "connecting" | "disconnected",
    text: string,
    fingerprint?: string,
  ): void {
    this.connDot.className = `status-dot ${state === "disconnected" ? "" : state}`.trim();
    this.connLabel.textContent = text;
    if (state === "connected" && fingerprint) {
      this.fingerprintEl.textContent = fingerprint;
      this.e2eePill.classList.remove("hidden");
    } else {
      if (this.securityDetails.open) this.securityDetails.close();
      this.fingerprintEl.textContent = "";
      this.e2eePill.classList.add("hidden");
    }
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

  private async redeemEncryptedQr(
    frag: QrPairingFragment,
    stored: StoredSession | null,
  ): Promise<StoredSession | null> {
    this.setConnectionState("connecting", "正在加密握手…");
    try {
      const res = await pairFromQr(frag, stored, (id) =>
        formatDistinctDeviceLabel(detectMobileDeviceLabel(navigator.userAgent), id),
      );
      if (!res.ok) {
        const messages: Record<string, string> = {
          state_save_failed: "电脑无法保存配对信息，请检查存储权限后重新扫码。",
          pairing_busy: "配对请求较多，请等 10 秒后重新扫码。",
          mitm_verification_failed: "未能验证电脑身份，请在可信局域网内刷新二维码后重试。",
        };
        this.showBanner(messages[res.error] ?? "配对码无效或已过期，请刷新电脑端二维码后重新扫码。");
        return null;
      }
      saveStoredSession(res.session);
      this.showBanner(null);
      return res.session;
    } catch {
      this.showBanner("无法连接电脑局域网服务，请确认手机与电脑处于同一 Wi-Fi。");
      return null;
    }
  }

  private scheduleReconnect(session: StoredSession): void {
    const delay = computeReconnectDelayMs(this.reconnectAttempt++);
    this.setConnectionState("connecting", "断线重连中…");
    this.reconnectTimer = window.setTimeout(() => void this.resumeSession(session), delay);
  }

  private async resumeSession(session: StoredSession): Promise<void> {
    const result = await verifyStoredSession(session);
    if (result.status === "retry") {
      this.scheduleReconnect(session);
      return;
    }
    if (result.status === "valid") {
      updateStoredSession(result.session.pairing);
      try {
        this.connectWebSocket(result.session);
      } catch {
        result.session.close();
        this.scheduleReconnect(result.session.pairing);
      }
      return;
    }
    this.currentSession = null;
    if (result.status === "revoked") {
      clearStoredSession(session);
      this.setConnectionState("disconnected", "授权已失效");
      this.showBanner("电脑端已解除授权或更换了主机密钥，请重新扫码配对。");
    } else {
      this.setConnectionState("disconnected", "连接验证失败");
      this.showBanner("未能验证电脑身份，请确认网络可信后重新扫码。");
    }
  }

  private connectWebSocket(session: ActiveSession): void {
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.setConnectionState("connecting", "建立加密通道…");
    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const { url, cipher } = buildEncryptedWsConnect(session, proto, window.location.host);
    const ws = new WebSocket(url);
    ws.binaryType = "arraybuffer";
    this.ws = ws;
    this.wsCipher = cipher;

    const deadline = window.setTimeout(() => ws.close(), 15000);
    const disconnect = () => {
      session.close();
      ws.close();
    };
    window.addEventListener("pagehide", disconnect, { once: true });

    ws.addEventListener("open", () => {
      window.clearTimeout(deadline);
      if (session.signal.aborted) return;
      this.currentSession = session;
      renderHostKeyboard(session.hostPlatform);
      renderHostDeck(session.hostPlatform);
      renderScreenHelp(session.hostPlatform);
      document.body.classList.toggle("transfer-only", session.access === "transfer");
      this.transferPanel.renderTransferTargets();
      this.reconnectAttempt = 0;
      this.setConnectionState("connected", "已加密连接", session.hostFingerprint);
      this.showBanner(null);
      this.startHeartbeat();
      if (session.access === "transfer" && this.activePanelId !== "clipboard") {
        document.querySelector<HTMLButtonElement>('[data-panel="clipboard"]')!.click();
      } else if (this.activePanelId === "clipboard") {
        void this.transferPanel.refreshSharedFilesList();
      } else if (this.activePanelId === "screen") {
        this.syncScreenSubscription(true);
      }
    });

    ws.addEventListener("message", (ev) => {
      if (!(ev.data instanceof ArrayBuffer) || !this.wsCipher) {
        ws.close();
        return;
      }
      try {
        const opened = this.wsCipher.openFrame(new Uint8Array(ev.data));
        if (opened.kind === WS_KIND_BINARY) {
          if (this.activePanelId === "screen") this.screenDecoder.push(opened.payload);
        } else if (opened.kind === WS_KIND_TEXT) {
          this.onDecryptedTextFrame(utf8Decode(opened.payload), session);
        }
      } catch {
        // Reject tampered or replayed frame by terminating connection
        ws.close();
      }
    });

    ws.addEventListener("close", () => {
      window.clearTimeout(deadline);
      window.removeEventListener("pagehide", disconnect);
      session.close();
      this.stopHeartbeat();
      this.ws = null;
      this.wsCipher = null;
      this.currentSession = null;
      this.clearScreenFrame();
      this.pendingReplies.clear();
      this.dragLocked = false;
      document.getElementById("btn-drag-lock")!.setAttribute("aria-pressed", "false");
      this.transferPanel.setOnlinePeers([]);
      this.scheduleReconnect(session.pairing);
    });
  }

  private onDecryptedTextFrame(rawText: string, session: ActiveSession): void {
    try {
      const msg = JSON.parse(rawText) as {
        type?: string;
        ts?: number;
        id?: string;
        ok?: boolean;
        data?: string;
        error?: string;
        peers?: OnlinePeer[];
        fromId?: string;
        fromLabel?: string;
        file?: SharedFileItem;
        text?: string;
      };
      if (msg.type === "pong" && typeof msg.ts === "number") {
        const rtt = Math.max(1, Date.now() - msg.ts);
        this.latencyPill.textContent = `${rtt} ms`;
      } else if (msg.type === "screen_unavailable" && this.activePanelId === "screen") {
        this.clearScreenFrame();
        document.getElementById("screen-perm-card")!.classList.remove("hidden");
        document.getElementById("screen-hud")!.textContent = "等待桌面可用";
      } else if (msg.type === "peers_updated" && Array.isArray(msg.peers)) {
        const me = msg.peers.find((p) => p.deviceId === session.deviceId);
        if (me && me.deviceLabel !== session.deviceLabel) {
          session.pairing.deviceLabel = me.deviceLabel;
          updateStoredSession(session.pairing);
        }
        this.transferPanel.setOnlinePeers(msg.peers);
      } else if (msg.type === "peer_file_drop" && msg.file && msg.fromLabel) {
        this.transferPanel.showIncomingFileToast(msg.fromLabel, msg.file);
        if (this.activePanelId === "clipboard") {
          void this.transferPanel.refreshSharedFilesList();
        }
      } else if (msg.type === "peer_text_drop" && typeof msg.text === "string" && msg.fromLabel) {
        this.transferPanel.showIncomingTextToast(msg.fromLabel, msg.text);
      } else if (msg.id && this.pendingReplies.has(msg.id)) {
        const resolver = this.pendingReplies.get(msg.id)!;
        this.pendingReplies.delete(msg.id);
        resolver(msg.data, Boolean(msg.ok));
      } else if (msg.ok === false && msg.error?.startsWith("unavailable:") && session.hostPlatform === "windows") {
        this.showBanner("Windows 未能执行操作。请确认桌面已解锁，目标应用未以管理员身份运行。");
      }
    } catch {
      // Ignore malformed JSON
    }
  }

  private sendEncryptedText(text: string): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN && this.wsCipher) {
      this.ws.send(this.wsCipher.sealFrame(WS_KIND_TEXT, utf8Encode(text)));
    }
  }

  private startHeartbeat(): void {
    this.stopHeartbeat();
    const sendPing = () => {
      this.sendEncryptedText(JSON.stringify({ type: "ping", ts: Date.now() }));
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
    if (this.currentSession?.access !== "control") return;
    this.sendEncryptedText(JSON.stringify(cmd));
  }

  private sendPointerBinary(
    op: typeof POINTER_OP.MOVE | typeof POINTER_OP.SCROLL,
    dx: number,
    dy: number,
    dtMs: number,
  ): void {
    if (
      this.currentSession?.access === "control" &&
      this.ws &&
      this.ws.readyState === WebSocket.OPEN &&
      this.wsCipher &&
      (dx !== 0 || dy !== 0)
    ) {
      const raw9 = encodePointerFrame({ op, dx, dy, dtMs });
      this.ws.send(this.wsCipher.sealFrame(WS_KIND_BINARY, raw9));
    }
  }

  private bindTabs(): void {
    const tabbar = document.getElementById("tabbar")!;
    tabbar.addEventListener("click", (ev) => {
      const target = (ev.target as HTMLElement).closest<HTMLButtonElement>(".tab-btn");
      if (!target || !target.dataset.panel) return;
      const panelId = target.dataset.panel;
      if (this.currentSession?.access === "transfer" && panelId !== "clipboard") return;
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
        this.screenView.refreshSize();
        this.syncScreenSubscription(true);
        this.redrawScreenCanvas();
      } else if (prevPanel === "screen") {
        document.getElementById("screen-quality-popover")?.classList.add("hidden");
        this.syncScreenSubscription(false);
      }

      if (panelId === "clipboard") {
        void this.transferPanel.refreshSharedFilesList();
      }
    });
  }

  private syncScreenSubscription(subscribe: boolean): void {
    this.clearScreenFrame();
    this.frameCounter = 0;
    this.measuredFps = 0;
    this.lastFpsTickMs = performance.now();
    this.lastHudText = "";
    const permCard = this.screenPermCard;
    const hud = this.screenHud;
    if (!subscribe) {
      this.sendCommand(buildScreenUnsubscribeCommand(this.nextReqId()));
      return;
    }
    hud.textContent = "正在连接加密桌面画面流…";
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
          hud.textContent = this.currentSession?.hostPlatform === "windows" ? "等待桌面可用" : "等待开启录屏权限";
        } else {
          permCard.classList.add("hidden");
        }
      } catch {
        // Ignore
      }
    });
    this.sendCommand(cmd);
  }

  private sendScreenAck(seq: number): void {
    if (this.activePanelId !== "screen" || this.currentSession?.access !== "control") return;
    this.sendEncryptedText(JSON.stringify({ type: "screen_ack", seq }));
  }

  private scheduleScreenRedraw(): void {
    this.screenView.schedule(() => this.redrawScreenCanvas());
  }

  private clearScreenFrame(): void {
    this.screenDecoder.clear();
    this.latestBitmap?.close();
    this.latestBitmap = null;
    this.latestFrameW = this.latestFrameH = 0;
    this.screenView.clear();
  }

  private updateScreenHudText(): void {
    if (this.latestFrameW <= 0 || this.latestFrameH <= 0) return;
    const hudText =
      `🔒 ${this.latestFrameW}×${this.latestFrameH} · ${this.measuredFps || 1} fps` +
      (this.screenTransform.zoom > 1.02 ? ` · ${Math.round(this.screenTransform.zoom * 100)}%` : "");
    if (hudText !== this.lastHudText) {
      this.lastHudText = hudText;
      this.screenHud.textContent = hudText;
    }
  }

  private showScreenFrame(parsed: DecodedScreenFrame, bitmap: ImageBitmap): void {
    if (this.latestBitmap) {
      this.latestBitmap.close();
    }
    this.latestBitmap = bitmap;
    this.latestFrameW = parsed.width;
    this.latestFrameH = parsed.height;
    this.screenDisplayIdx = parsed.displayIndex;
    this.screenDisplayCount = parsed.displayCount;

    if (!this.screenPermCard.classList.contains("hidden")) {
      this.screenPermCard.classList.add("hidden");
    }
    const dispKey = `${parsed.displayIndex}/${parsed.displayCount}`;
    if (dispKey !== this.lastDispKey) {
      this.lastDispKey = dispKey;
      this.screenDispBtn.classList.toggle("hidden", parsed.displayCount <= 1);
      this.screenDispBtn.textContent = `屏幕 ${parsed.displayIndex + 1}/${parsed.displayCount}`;
    }

    this.frameCounter += 1;
    const now = performance.now();
    if (now - this.lastFpsTickMs >= 500) {
      this.measuredFps = Math.round((this.frameCounter * 1000) / (now - this.lastFpsTickMs));
      this.frameCounter = 0;
      this.lastFpsTickMs = now;
    }
    this.updateScreenHudText();
    this.scheduleScreenRedraw();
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

    window.setTimeout(() => {
      this.screenView.refreshSize();
      this.redrawScreenCanvas();
    }, 30);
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

    window.setTimeout(() => {
      this.screenView.refreshSize();
      this.redrawScreenCanvas();
    }, 30);
  }

  private redrawScreenCanvas(): void {
    this.screenView.draw(
      this.latestBitmap,
      this.latestFrameW,
      this.latestFrameH,
      this.screenTransform,
      (w, h) => this.currentScreenRotation(w, h),
    );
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
      this.screenView.refreshSize();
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
        this.exitScreenFullscreen();
      }
    });
    window.addEventListener("popstate", () => {
      this.pushedFullscreenHistory = false;
      if (this.fsCtrl.immersive) {
        this.exitScreenFullscreen();
      }
    });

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
    const toggleOneToOneZoom = () => {
      this.screenView.toggleOneToOneOrReset(
        this.latestFrameW,
        this.latestFrameH,
        this.screenTransform,
        (w, h) => this.currentScreenRotation(w, h),
      );
      this.updateScreenHudText();
      this.redrawScreenCanvas();
    };

    floatZoomResetBtn.addEventListener("click", toggleOneToOneZoom);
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

    resetZoomBtn.addEventListener("click", toggleOneToOneZoom);

    document.getElementById("btn-request-screen-perm")!.addEventListener("click", () => {
      const cmd = createCommand(this.nextReqId(), "screen", "request_permission");
      this.pendingReplies.set(cmd.id, () => {
        window.setTimeout(() => this.syncScreenSubscription(true), 600);
      });
      this.sendCommand(cmd);
    });

    kbToggleBtn.addEventListener("click", () => {
      const hidden = miniKb.classList.toggle("hidden");
      kbToggleBtn.classList.toggle("active", !hidden);
      if (!hidden) quickInput.focus();
      this.screenView.refreshSize();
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

    const overlayTrackpad = this.overlayTrackpad;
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

    bindDesktopMouse(canvas, (button, ev) => {
      if (this.screenTouchMode === "trackpad") {
        this.emitTouchpadOutputs([{ kind: "click", button }]);
        return;
      }
      const point = toNorm(ev.clientX, ev.clientY);
      if (point) this.sendCommand(buildNormTapCommand(this.nextReqId(), point.x, point.y, button));
    }, (dx, dy) => this.sendPointerBinary(POINTER_OP.SCROLL, dx, dy, 0));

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
        if (ev.pointerType !== "mouse") longPressTimer = window.setTimeout(() => {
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
        for (const item of outs) {
          if (
            item.kind === "move" &&
            this.screenView.panByPointerDelta(
              item.dx,
              item.dy,
              this.latestFrameW,
              this.latestFrameH,
              this.screenTransform,
              (w, h) => this.currentScreenRotation(w, h),
            )
          ) {
            this.scheduleScreenRedraw();
          }
        }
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
      this.overlayTrackpad.updatePreferences({ sensitivity });
      saveTouchpadPrefs(engine.getPreferences());
    });

    naturalBtn.addEventListener("click", () => {
      const next = !engine.getPreferences().naturalScroll;
      engine.updatePreferences({ naturalScroll: next });
      this.overlayTrackpad.updatePreferences({ naturalScroll: next });
      naturalBtn.classList.toggle("active", next);
      naturalBtn.setAttribute("aria-pressed", String(next));
      saveTouchpadPrefs(engine.getPreferences());
    });

    const emitOutputs = (outputs: TouchpadGestureOutput[]) => this.emitTouchpadOutputs(outputs);

    bindDesktopMouse(surface, button => emitOutputs([{ kind: "click", button }]),
      (dx, dy) => this.sendPointerBinary(POINTER_OP.SCROLL, dx, dy, 0));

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
        ? "草稿模式：可自由编辑多行文字，点击下方「发送草稿」一次性加密上屏…"
        : "实时模式下，手机选词或语音上屏后会立即加密发送到电脑…";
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
}

export function boot(fragment: string): Promise<void> {
  return new LanControlApp().boot(fragment);
}
