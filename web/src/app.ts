import { Diagnostics, nativeFullscreen } from "./capabilities/diagnostics.ts";
import {
  utf8Decode,
  utf8Encode,
  WS_KIND_BINARY,
  WS_KIND_TEXT,
  type WsCipherSession,
} from "./protocol/crypto.ts";
import {
  absoluteAxis,
  createCommand,
  encodePointerFrame,
  POINTER_OP,
  type PointerOpCode,
  type CommandEnvelope,
} from "./protocol/frames.ts";
import {
  buildEncryptedWsConnect,
  computeReconnectDelayMs,
  detectMobileDeviceLabel,
  extractPairingFromHash,
  pairingForCurrentHost,
  uploadEncryptedFileWithProgress,
  type ActiveSession,
  type QrPairingFragment,
  type StoredSession,
} from "./protocol/session_client.ts";
import {
  clearStoredSession,
  concurrentQrPairing,
  loadStoredSession,
  pairFromQr,
  saveStoredSession,
  updateStoredSession,
  verifyStoredSession,
} from "./protocol/session_store.ts";
import {
  bindDesktopMouse,
  eventTimeMs,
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
  bindScreenInputViewport,
  buildNormDragCommand,
  buildNormMoveCommand,
  buildNormTapCommand,
  buildScreenSubscribeCommand,
  buildScreenUnsubscribeCommand,
  coverZoom,
  ScreenCanvasView,
  ScreenDecoder,
  FullscreenStateController,
  requestNativeScreen,
  leaveNativeScreen,
  physicalPointToLogical,
  resolveEffectiveRotation,
  SCREEN_QUALITY_OPTIONS,
  ScreenViewportTransform,
  toLogicalViewportSize,
  viewerProfile,
  type DecodedScreenFrame,
  type DirectTouchOutput,
  type ScreenInputController,
  type ScreenQualityName,
  type ScreenRotationDeg,
  type ScreenTargetViewport,
  type ScreenTouchMode,
} from "./capabilities/screen.ts";
import { bindScreenPointers } from "./capabilities/screen_gestures.ts";

const PREFS_KEY = "lan_control_touchpad_prefs_v1";
const SCREEN_PREFS_KEY = "lan_control_screen_prefs_v1";

function loadStretchFillPref(): boolean {
  try {
    const raw = localStorage.getItem(SCREEN_PREFS_KEY);
    if (raw) return Boolean((JSON.parse(raw) as { stretchFill?: boolean }).stretchFill);
  } catch {
    // Ignore
  }
  return false;
}

function saveStretchFillPref(stretchFill: boolean): void {
  try {
    localStorage.setItem(SCREEN_PREFS_KEY, JSON.stringify({ stretchFill }));
  } catch {
    // Ignore
  }
}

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
  private readonly diagnostics = new Diagnostics();
  private readonly viewer = viewerProfile(navigator.userAgent, navigator.maxTouchPoints ?? 0,
    window.matchMedia("(hover: hover) and (pointer: fine)").matches);
  private screenQuality: ScreenQualityName = this.viewer.macSafari ? "auto" : "native";
  private refreshQualityOptions?: () => void;
  private screenDisplayIdx = 0;
  private screenDisplayCount = 1;
  private screenTouchMode: ScreenTouchMode = "direct";
  private readonly screenTransform = new ScreenViewportTransform(loadStretchFillPref());
  private readonly overlayTrackpad = new TouchpadGestureEngine(loadTouchpadPrefs());
  private cancelScreenPointers?: () => void;
  private latestBitmap: ImageBitmap | null = null;
  private latestFrameW = 0;
  private latestFrameH = 0;
  private frameCounter = 0;
  private lastFpsTickMs = performance.now();
  private measuredFps = 0;
  private fpsIdleTimer?: number;
  private lastHudText = "";
  private lastDispKey = "";
  private readonly screenHud = document.getElementById("screen-hud")!;
  private readonly screenPermCard = document.getElementById("screen-perm-card")!;
  private readonly screenDispBtn = document.getElementById("btn-screen-display")!;
  private readonly screenView = new ScreenCanvasView(() => {
    if (this.activePanelId === "screen") {
      this.scheduleScreenRedraw();
      this.syncLiveScreenViewport(false);
    }
  });
  private readonly screenDecoder = new ScreenDecoder(
    (frame, image) => this.showScreenFrame(frame, image),
    undefined,
    (seq) => this.sendScreenAck(seq),
    this.diagnostics,
  );
  private readonly fsCtrl = new FullscreenStateController();
  private screenInputCtrl: ScreenInputController | null = null;
  private viewportSubTimer: number | null = null;
  private lastSubSignature = "";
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
    logPaste: event => this.diagnostics.event(event),
  });

  async boot(rawHash: string): Promise<void> {
    this.diagnostics.bind(() => ({
      screen: this.activePanelId === "screen", quality: this.screenQuality, mode: this.screenTouchMode,
      zoom: this.screenTransform.zoom, stretch: this.screenTransform.stretchFill,
      queuedBytes: this.ws?.bufferedAmount ?? 0,
    }), async file => {
      const session = this.currentSession;
      if (!session || session.signal.aborted) return false;
      const result = await uploadEncryptedFileWithProgress(session, file, file.name, "host", () => {});
      return result.ok;
    });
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
    if (!pairingFrag && new URLSearchParams(rawHash.replace(/^#/, "")).has("ticket")) {
      this.setConnectionState("disconnected", "需刷新二维码");
      this.showBanner("配对码不完整或版本过旧，请刷新电脑端二维码后重新扫码。");
      this.offerManualPairing();
      return;
    }

    if (pairingFrag) {
      const paired = await this.redeemEncryptedQr(pairingFrag, stored);
      if (paired) {
        await this.resumeSession(paired);
        return;
      }
      this.setConnectionState("disconnected", "配对未完成");
      this.offerManualPairing();
      return;
    }

    if (stored) {
      await this.resumeSession(stored);
      return;
    }

    this.setConnectionState("disconnected", "未配对");
    this.offerManualPairing();
    this.showBanner(
      reason === "invalid"
        ? "手机上的配对记录已损坏，请重新扫描电脑端二维码。"
        : reason === "legacy"
          ? "配对协议已升级，请重新扫描电脑端二维码。"
          : secure
            ? "请扫描电脑端 HTTPS 模式的配对二维码。"
            : "请在可信局域网内扫描电脑端二维码，或在下方粘贴配对链接。",
    );
  }

  private offerManualPairing(): void {
    const form = document.getElementById("pairing-manual") as HTMLFormElement;
    const input = document.getElementById("pairing-link") as HTMLInputElement;
    const submit = form.querySelector("button")!;
    form.classList.remove("hidden");
    const clear = () => { input.value = ""; };
    window.addEventListener("pagehide", clear);
    document.addEventListener("visibilitychange", () => { if (document.hidden) clear(); });
    form.onsubmit = async ev => {
      ev.preventDefault();
      if (submit.disabled) return;
      const frag = pairingForCurrentHost(input.value, location.origin);
      clear();
      if (!frag) {
        this.showBanner(`请粘贴 ${location.host} 的完整配对链接，地址、端口和协议须与当前页面一致。`);
        input.focus();
        return;
      }
      submit.disabled = input.disabled = true;
      this.showBanner(null);
      const paired = await this.redeemEncryptedQr(frag, loadStoredSession().session);
      if (!paired) {
        submit.disabled = input.disabled = false;
        this.setConnectionState("disconnected", "配对未完成");
        return;
      }
      form.classList.add("hidden");
      await this.resumeSession(paired);
    };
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
    this.diagnostics.event(state);
    if (state !== "connected") this.latencyPill.textContent = "诊断";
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
        if (res.error === "unauthorized") {
          const concurrent = concurrentQrPairing(frag, stored);
          if (concurrent) return concurrent;
        }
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
      if (session.hostPlatform !== "windows" && this.screenQuality === "auto") this.screenQuality = "native";
      this.refreshQualityOptions?.();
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
        const start = performance.now();
        const opened = this.wsCipher.openFrame(new Uint8Array(ev.data));
        if (opened.kind === WS_KIND_BINARY) {
          if (this.activePanelId === "screen" && !document.hidden && session.access === "control") {
            this.diagnostics.receive(opened.payload.byteLength, performance.now() - start);
            this.screenDecoder.push(opened.payload);
          }
        } else if (opened.kind === WS_KIND_TEXT) {
          this.onDecryptedTextFrame(utf8Decode(opened.payload), session);
        }
      } catch {
        this.diagnostics.event("frame_error");
        // Reject tampered or replayed frame by terminating connection
        ws.close();
      }
    });

    ws.addEventListener("close", () => {
      window.clearTimeout(deadline);
      window.removeEventListener("pagehide", disconnect);
      session.close();
      this.diagnostics.event("disconnected");
      this.stopHeartbeat();
      this.ws = null;
      this.wsCipher = null;
      this.currentSession = null;
      this.lastSubSignature = "";
      if (this.viewportSubTimer !== null) {
        window.clearTimeout(this.viewportSubTimer);
        this.viewportSubTimer = null;
      }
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
        this.diagnostics.latency(rtt);
        this.latencyPill.textContent = `诊断 · ${rtt} ms`;
      } else if (msg.type === "screen_unavailable" && this.activePanelId === "screen") {
        this.diagnostics.event("screen_unavailable");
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
    op: PointerOpCode,
    dx: number,
    dy: number,
    dtMs: number,
  ): void {
    if (
      this.currentSession?.access === "control" &&
      this.ws &&
      this.ws.readyState === WebSocket.OPEN &&
      this.wsCipher &&
      (op === POINTER_OP.ABSOLUTE || dx !== 0 || dy !== 0)
    ) {
      if (op === POINTER_OP.ABSOLUTE) {
        this.diagnostics.count("absolute");
        if (dy === 32767) this.diagnostics.count("bottomEdge");
      } else if (op === POINTER_OP.SCROLL) this.diagnostics.count("scroll");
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
        const landscape = innerWidth > innerHeight * 1.15 && this.isDeviceOrientationLandscape();
        if (ev.isTrusted && (this.viewer.desktop || landscape) && this.currentSession?.access === "control") {
          this.enterScreenFullscreen(true);
        }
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

  private currentTargetViewport(): ScreenTargetViewport | undefined {
    return this.screenView.getTargetViewport(
      this.screenQuality,
      this.screenTransform,
      (w, h) => this.currentScreenRotation(w, h),
    );
  }

  private formatSubSignature(vp?: ScreenTargetViewport): string {
    return `${this.screenDisplayIdx}:${this.screenQuality}:${
      vp ? `${vp.width}x${vp.height}:${vp.stretch ? 1 : 0}` : "full"
    }`;
  }

  private syncLiveScreenViewport(immediate = false): void {
    if (this.viewportSubTimer !== null) {
      window.clearTimeout(this.viewportSubTimer);
      this.viewportSubTimer = null;
    }
    if (document.hidden || this.activePanelId !== "screen" || this.currentSession?.access !== "control") {
      return;
    }
    const run = () => {
      this.viewportSubTimer = null;
      if (document.hidden || this.activePanelId !== "screen" || this.currentSession?.access !== "control") return;
      const vp = this.currentTargetViewport();
      const sig = this.formatSubSignature(vp);
      if (sig === this.lastSubSignature) return;
      this.lastSubSignature = sig;
      this.sendCommand(
        buildScreenSubscribeCommand(
          this.nextReqId(),
          this.screenQuality,
          this.screenDisplayIdx,
          vp,
          this.viewer,
        ),
      );
    };
    if (immediate) run();
    else this.viewportSubTimer = window.setTimeout(run, 140);
  }

  private syncScreenSubscription(subscribe: boolean): void {
    if (this.viewportSubTimer !== null) {
      window.clearTimeout(this.viewportSubTimer);
      this.viewportSubTimer = null;
    }
    this.clearScreenFrame();
    this.frameCounter = 0;
    this.measuredFps = 0;
    this.lastFpsTickMs = performance.now();
    this.lastHudText = "";
    const permCard = this.screenPermCard;
    const hud = this.screenHud;
    this.diagnostics.event(subscribe && !document.hidden ? "screen_start" : "screen_stop");
    if (!subscribe || document.hidden) {
      this.lastSubSignature = "";
      this.sendCommand(buildScreenUnsubscribeCommand(this.nextReqId()));
      return;
    }
    hud.textContent = "正在连接加密桌面画面流…";
    this.screenView.refreshSize();
    const vp = this.currentTargetViewport();
    this.lastSubSignature = this.formatSubSignature(vp);
    const cmd = buildScreenSubscribeCommand(
      this.nextReqId(),
      this.screenQuality,
      this.screenDisplayIdx,
      vp,
      this.viewer,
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
    this.cancelScreenPointers?.();
    window.clearTimeout(this.fpsIdleTimer);
    this.lastHudText = "";
    this.screenHud.textContent = "等待电脑画面…";
    this.screenDecoder.clear();
    this.latestBitmap?.close();
    this.latestBitmap = null;
    this.latestFrameW = this.latestFrameH = 0;
    this.screenView.clear();
  }

  private updateScreenHudText(): void {
    if (this.latestFrameW <= 0 || this.latestFrameH <= 0) return;
    const transport = location.protocol === "https:" ? "HTTPS" : "HTTP · 会话加密";
    const hudText =
      `${transport} · ${this.latestFrameW}×${this.latestFrameH}` +
      (this.measuredFps > 0 ? ` · ${this.measuredFps} fps` : "") +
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
      for (const btn of [this.screenDispBtn, document.getElementById("btn-float-display")!]) {
        btn.classList.toggle("hidden", parsed.displayCount <= 1);
        btn.textContent = `屏幕 ${parsed.displayIndex + 1}/${parsed.displayCount}`;
      }
    }

    this.frameCounter += 1;
    const now = performance.now();
    if (now - this.lastFpsTickMs >= 500) {
      this.measuredFps = this.frameCounter > 1
        ? Math.round((this.frameCounter * 1000) / (now - this.lastFpsTickMs)) : 0;
      this.frameCounter = 0;
      this.lastFpsTickMs = now;
    }
    // The Host skips unchanged frames. Do not leave an old FPS estimate
    // on the screen while the desktop is idle.
    window.clearTimeout(this.fpsIdleTimer);
    this.fpsIdleTimer = window.setTimeout(() => {
      this.measuredFps = this.frameCounter = 0;
      this.lastFpsTickMs = performance.now();
      this.updateScreenHudText();
    }, 1200);
    this.updateScreenHudText();
    this.scheduleScreenRedraw();
  }

  private currentScreenRotation(physW: number, physH: number): ScreenRotationDeg {
    return resolveEffectiveRotation(
      this.fsCtrl.immersive && !this.viewer.desktop,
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
      document.getElementById("screen-stage")!.classList.remove("tools-open");
      document.getElementById("btn-float-menu-toggle")!.setAttribute("aria-expanded", "false");
    }
  }

  private enterScreenFullscreen(requestNativeApi: boolean): void {
    if (requestNativeApi) {
      this.fsCtrl.enterManual();
    }
    this.syncImmersiveDom(true);

    if (!this.viewer.desktop && !this.pushedFullscreenHistory) {
      this.pushedFullscreenHistory = true;
      try {
        history.pushState({ lanFullscreen: true }, "");
      } catch {
        // Ignore
      }
    }

    const retry = document.getElementById("btn-retry-fullscreen")!;
    retry.classList.toggle("hidden", requestNativeApi || nativeFullscreen());
    if (requestNativeApi) {
      this.diagnostics.event("fullscreen_request");
      void requestNativeScreen(!this.viewer.desktop).then(entered => {
        if (!this.fsCtrl.immersive) {
          if (entered) leaveNativeScreen();
          return;
        }
        if (!entered) this.diagnostics.event("fullscreen_fallback");
        retry.classList.toggle("hidden", entered);
        this.screenInputCtrl?.onFullscreenTransition();
      });
    }

    window.setTimeout(() => {
      this.screenInputCtrl?.onFullscreenTransition();
      this.screenView.refreshSize();
      this.redrawScreenCanvas();
      this.syncLiveScreenViewport(false);
    }, 30);
  }

  private exitScreenFullscreen(): void {
    this.fsCtrl.exitManual();
    this.syncImmersiveDom(false);

    this.diagnostics.event("fullscreen_exit");
    leaveNativeScreen();
    this.screenInputCtrl?.onFullscreenTransition();
    window.setTimeout(() => {
      this.screenInputCtrl?.onFullscreenTransition();
      this.screenView.refreshSize();
      this.redrawScreenCanvas();
      this.syncLiveScreenViewport(false);
    }, 60);
  }

  private redrawScreenCanvas(): void {
    const started = performance.now();
    this.screenView.draw(
      this.latestBitmap,
      this.latestFrameW,
      this.latestFrameH,
      this.screenTransform,
      (w, h) => this.currentScreenRotation(w, h),
      this.viewer.macSafari && this.screenQuality !== "native",
    );
    if (this.latestBitmap) this.diagnostics.painted(performance.now() - started);
  }

  private bindScreenViewer(): void {
    const stage = document.getElementById("screen-stage")!;
    const canvas = document.getElementById("screen-canvas") as HTMLCanvasElement;
    const modeGroup = document.getElementById("screen-touch-mode")!;
    const qualityBtn = document.getElementById("btn-screen-quality")!;
    const displayBtn = document.getElementById("btn-screen-display")!;
    const resetZoomBtn = document.getElementById("btn-screen-reset-zoom")!;
    const fullscreenBtn = document.getElementById("btn-screen-fullscreen")!;
    const floatMenuToggle = document.getElementById("btn-float-menu-toggle")!;
    const floatMenu = document.getElementById("screen-float-menu")!;
    const floatModeBtn = document.getElementById("btn-float-mode")!;
    const floatQualityBtn = document.getElementById("btn-float-quality")!;
    const floatRotateBtn = document.getElementById("btn-float-rotate")!;
    const floatZoomResetBtn = document.getElementById("btn-float-zoom-reset")!;
    const exitFullscreenBtn = document.getElementById("btn-exit-fullscreen")!;

    const syncTouchModeUi = () => {
      this.cancelScreenPointers?.();
      for (const b of modeGroup.querySelectorAll<HTMLButtonElement>(".seg-btn")) {
        b.classList.toggle("active", b.dataset.touchMode === this.screenTouchMode);
      }
      floatModeBtn.textContent = this.screenTouchMode === "direct" ? "👆 直点" : "🖱️ 指针";
      document.getElementById("screen-gesture-hint")!.textContent = this.viewer.desktop
        ? "鼠标跟随 · 按住左键拖动 · 移至画面底边唤出任务栏"
        : this.screenTouchMode === "direct"
        ? "长按拖动 · 双指轻点右键 · 双指缩放"
        : "双击按住拖动 · 双指轻点右键 · 双指滚动";
    };

    const handleViewportChange = () => {
      if (this.activePanelId !== "screen") return;
      this.screenView.refreshSize();
      if (!this.viewer.desktop && !this.screenInputCtrl?.isKeyboardOpen() && !this.screenInputCtrl?.isEditableFocused()) {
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
      }
      this.redrawScreenCanvas();
      this.syncLiveScreenViewport(false);
    };

    this.screenInputCtrl = bindScreenInputViewport({
      transform: this.screenTransform,
      nextReqId: () => this.nextReqId(),
      sendCommand: (cmd, onReply) => {
        if (onReply) {
          this.pendingReplies.set(cmd.id, onReply);
        }
        this.sendCommand(cmd);
      },
      onViewportUpdated: handleViewportChange,
    });

    window.addEventListener("resize", () => {
      this.screenInputCtrl?.syncViewport();
    });
    window.addEventListener("orientationchange", () => {
      window.setTimeout(() => this.screenInputCtrl?.syncViewport(), 80);
    });
    const fullscreenChanged = () => {
      if (!this.fsCtrl.immersive) return;
      if (!nativeFullscreen()) return this.exitScreenFullscreen();
      this.diagnostics.event("fullscreen_native");
      document.getElementById("btn-retry-fullscreen")!.classList.add("hidden");
      this.screenInputCtrl?.onFullscreenTransition();
    };
    document.addEventListener("fullscreenchange", fullscreenChanged);
    document.addEventListener("webkitfullscreenchange", fullscreenChanged);
    document.getElementById("btn-retry-fullscreen")!.addEventListener("click", () => this.enterScreenFullscreen(true));
    if (this.viewer.desktop) fullscreenBtn.textContent = "⛶ 全屏";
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
      const closed = floatMenu.classList.toggle("hidden");
      stage.classList.toggle("tools-open", !closed);
      floatMenuToggle.setAttribute("aria-expanded", String(!closed));
    });
    floatModeBtn.addEventListener("click", () => {
      this.screenTouchMode = this.screenTouchMode === "direct" ? "trackpad" : "direct";
      syncTouchModeUi();
    });
    floatRotateBtn.addEventListener("click", () => {
      this.cancelScreenPointers?.();
      this.preferredPortraitRot = this.preferredPortraitRot === 90 ? 270 : 90;
      this.redrawScreenCanvas();
    });
    const toggleStretchOrReset = () => {
      this.cancelScreenPointers?.();
      const stretchFill = this.screenTransform.toggleStretchOrResetZoom();
      saveStretchFillPref(stretchFill);
      this.screenView.syncScaleButton(this.screenTransform);
      this.updateScreenHudText();
      this.redrawScreenCanvas();
      this.syncLiveScreenViewport(true);
    };

    this.screenView.syncScaleButton(this.screenTransform);
    floatZoomResetBtn.addEventListener("click", toggleStretchOrReset);
    document.getElementById("btn-float-cover")!.addEventListener("click", () => {
      this.cancelScreenPointers?.();
      const { width, height } = canvas.getBoundingClientRect();
      const size = toLogicalViewportSize(width, height, this.currentScreenRotation(width, height));
      this.screenTransform.reset();
      this.screenTransform.zoom = coverZoom(size.width, size.height, this.latestFrameW, this.latestFrameH);
      this.updateScreenHudText();
      this.redrawScreenCanvas();
      this.syncLiveScreenViewport(true);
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
        if (opt.key === "auto" && (!this.viewer.desktop || this.currentSession?.hostPlatform !== "windows")) continue;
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

    this.refreshQualityOptions = renderQualityOptions;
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
        this.syncLiveScreenViewport(true);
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

    document.getElementById("btn-float-display")!.addEventListener("click", () => displayBtn.click());
    displayBtn.addEventListener("click", () => {
      this.screenDisplayIdx = (this.screenDisplayIdx + 1) % Math.max(1, this.screenDisplayCount);
      this.screenTransform.reset();
      this.syncScreenSubscription(true);
    });

    resetZoomBtn.addEventListener("click", toggleStretchOrReset);

    document.getElementById("btn-request-screen-perm")!.addEventListener("click", () => {
      const cmd = createCommand(this.nextReqId(), "screen", "request_permission");
      this.pendingReplies.set(cmd.id, () => {
        window.setTimeout(() => this.syncScreenSubscription(true), 600);
      });
      this.sendCommand(cmd);
    });

    const toLogicalPoint = (clientX: number, clientY: number) => {
      const bounds = canvas.getBoundingClientRect();
      const rot = this.currentScreenRotation(bounds.width, bounds.height);
      return physicalPointToLogical(
        clientX - bounds.left,
        clientY - bounds.top,
        bounds.width,
        bounds.height,
        rot,
      );
    };

    const toNorm = (clientX: number, clientY: number, mouse?: "hover" | "exit") => {
      if (!this.latestFrameW || !this.latestFrameH) return null;
      const bounds = canvas.getBoundingClientRect();
      const rot = this.currentScreenRotation(bounds.width, bounds.height);
      return this.screenTransform.physicalClientToNormalized(
        clientX - bounds.left,
        clientY - bounds.top,
        bounds.width,
        bounds.height,
        this.latestFrameW,
        this.latestFrameH,
        rot,
        mouse,
      );
    };

    const emitDirectOutputs = (outputs: DirectTouchOutput[]) => {
      for (const item of outputs) {
        if (item.kind === "tap") {
          // Windows counts consecutive clicks itself. The first tap was sent
          // immediately, so sending two more would select a line of text.
          const clicks = this.currentSession?.hostPlatform === "windows" ? 1 : item.clicks;
          this.sendCommand(buildNormTapCommand(this.nextReqId(), item.normX, item.normY, item.button, clicks));
          if (item.button === "left" && !this.viewer.desktop) {
            this.screenInputCtrl?.scheduleCaretProbe({ x: item.normX, y: item.normY });
          }
        } else if (item.kind === "move_norm") {
          this.sendCommand(buildNormMoveCommand(this.nextReqId(), item.normX, item.normY));
        } else if (item.kind === "scroll") {
          this.sendPointerBinary(POINTER_OP.SCROLL, item.dx, item.dy, item.dtMs);
        } else if (item.kind === "drag") {
          if (item.phase === "start") this.diagnostics.count("drag");
          this.sendCommand(
            buildNormDragCommand(this.nextReqId(), item.phase, item.normX, item.normY),
          );
        } else if (item.kind === "pinch_pan" && this.latestFrameW > 0) {
          const rot = this.currentScreenRotation(stage.clientWidth, stage.clientHeight);
          const logicalSize = toLogicalViewportSize(stage.clientWidth, stage.clientHeight, rot);
          this.screenTransform.applyPinchAndPan(
            item.scaleFactor,
            item.panDx,
            item.panDy,
            logicalSize.width,
            logicalSize.height,
            this.latestFrameW,
            this.latestFrameH,
            item.anchor && toLogicalPoint(item.anchor.x, item.anchor.y),
          );
          this.updateScreenHudText();
          this.redrawScreenCanvas();
          this.syncLiveScreenViewport(false);
        }
      }
    };

    this.cancelScreenPointers = bindScreenPointers({
      canvas,
      emitMousePosition: (x, y) => this.sendPointerBinary(
        POINTER_OP.ABSOLUTE, absoluteAxis(x), absoluteAxis(y), 0,
      ),
      trackpad: this.overlayTrackpad,
      useTrackpad: () => this.screenTouchMode === "trackpad",
      toLogicalPoint,
      toNorm,
      rotation: () => this.currentScreenRotation(stage.clientWidth, stage.clientHeight),
      zoom: () => this.screenTransform.zoom,
      emitDirect: emitDirectOutputs,
      emitTrackpad: outputs => this.emitTouchpadOutputs(outputs),
      preview: (point, dragging) => this.screenView.previewDrag(point, dragging),
    });
    window.addEventListener("blur", this.cancelScreenPointers);
    window.addEventListener("pagehide", () => this.clearScreenFrame());
    document.addEventListener("visibilitychange", () => {
      if (this.activePanelId !== "screen") return;
      this.syncScreenSubscription(!document.hidden);
    });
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
        if (item.button === "left" && this.activePanelId === "screen") {
          this.screenInputCtrl?.scheduleCaretProbe();
        }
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
      emitOutputs(engine.onPointerDown(ev.pointerId, ev.clientX, ev.clientY, eventTimeMs(ev)));
    });

    surface.addEventListener("pointermove", (ev) => {
      emitOutputs(engine.onPointerMove(ev.pointerId, ev.clientX, ev.clientY, eventTimeMs(ev)));
    });

    surface.addEventListener("pointerup", (ev) => {
      emitOutputs(engine.onPointerUp(ev.pointerId, eventTimeMs(ev)));
    });

    const cancelPointer = (ev: PointerEvent) => emitOutputs(engine.onPointerCancel(ev.pointerId));
    surface.addEventListener("pointercancel", cancelPointer);
    surface.addEventListener("lostpointercapture", cancelPointer);
    window.addEventListener("blur", () => emitOutputs(engine.cancel()));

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
