import { isDesktopModeTablet } from "../protocol/device.ts";

// Keep only fixed, numeric observations and enumerated states in tab memory.
// Never take an Error, URL, raw UA, command, clipboard, or session as log data.
const WINDOW_MS = 300_000;
const webBuild = "__REMOTE_BUILD__";
type Connection = "connecting" | "connected" | "disconnected";
type EventName = Connection | "screen_start" | "screen_stop" | "screen_unavailable"
  | "fullscreen_request" | "fullscreen_native" | "fullscreen_fallback" | "fullscreen_exit"
  | "visible" | "hidden" | "orientation" | "online" | "offline" | "script_error"
  | "promise_error" | "frame_error" | "viewport" | "mark" | "paste_preview" | "paste_cancel" | "paste_send";

export function browserInfo(ua: string, touches: number) {
  const [browser, major] = ((): [string, number] => {
    for (const [name, token] of [
      ["Edge", /Edg(?:iOS|A)?\/(\d+)/], ["Firefox", /(?:Firefox|FxiOS)\/(\d+)/],
      ["Chrome", /(?:Chrome|CriOS)\/(\d+)/], ["Safari", /Version\/(\d+).*Safari\//],
    ] as const) {
      const match = token.exec(ua);
      if (match) return [name, Math.min(999, Number(match[1]))];
    }
    return ["Other", 0];
  })();
  const platform = /iPad/.test(ua) || (/Macintosh/.test(ua) && touches > 1) ? "iPadOS"
    : /iPhone|iPod/.test(ua) ? "iOS" : /Android/.test(ua) || isDesktopModeTablet(ua, touches) ? "Android"
    : /Macintosh/.test(ua) ? "macOS" : /Windows/.test(ua) ? "Windows" : "Other";
  return { platform, browser, major, touch: touches > 0 };
}

function currentBrowser() {
  const touches = navigator.maxTouchPoints || (matchMedia("(pointer: coarse)").matches ? 1 : 0);
  return browserInfo(navigator.userAgent, touches);
}

interface ViewState {
  screen: boolean;
  hostPlatform?: string;
  requestedViewport: [number, number] | null;
  nativeKeyboard: "off" | "active" | "paused";
  quality: "auto" | "native" | "pixel" | "hd" | "balanced" | "eco";
  mode: "direct" | "trackpad";
  zoom: number;
  stretch: boolean;
  queuedBytes: number;
  wasm: "simd" | "baseline";
  frameThread: "worker" | "page";
  frameQueue: "pipeline" | "latest";
  decodeThread: "worker" | "page";
  decodeWorkers: number;
  scaling: "normal" | "sharp" | "crisp" | "smooth";
  gpuSetupMs: number;
}

function counters() {
  return {
    parallelDecodes: 0, regionBytes: 0,
    indexedFrames: 0, indexedBytes: 0, indexedDecryptMs: 0, indexedDecodeMs: 0,
    frames: 0, bytes: 0, png: 0, regions: 0, detailFrames: 0, sizeChanges: 0, decoded: 0, painted: 0, skipped: 0, errors: 0,
    decryptMs: 0, maxDecryptMs: 0, decodeMs: 0, maxDecodeMs: 0, paintMs: 0, maxPaintMs: 0, maxGapMs: 0,
    pinch: 0, hover: 0, absolute: 0, bottomEdge: 0, touch: 0, cancel: 0, drag: 0, scroll: 0,
  };
}

export function nativeFullscreen(): boolean {
  return !!(document.fullscreenElement ||
    (document as Document & { webkitFullscreenElement?: Element }).webkitFullscreenElement);
}

export class Diagnostics {
  private samples: Array<{ t: number } & Record<string, unknown>> = [];
  private events: Array<{ t: number; event: EventName }> = [];
  private connection: Connection = "disconnected";
  private rtt: number | null = null;
  private started = performance.now();
  private lastSample = this.started;
  private lastFrame = 0;
  private frameSize = [0, 0];
  private pendingPaint = false;
  private stats = counters();
  private paused = false;
  private readView?: () => ViewState;
  private lastLayout = "";

  event(event: EventName): void {
    if (event === "connected" || event === "connecting" || event === "disconnected") {
      this.connection = event;
      this.rtt = null;
    }
    if (event === "screen_stop" || event === "disconnected" || event === "screen_unavailable") {
      this.frameSize = [0, 0];
      this.lastFrame = 0;
      this.pendingPaint = false;
    }
    if (this.paused) return;
    this.events.push({ t: this.time(), event });
    this.trim();
  }

  private time(): number { return Math.round(performance.now() - this.started); }

  private trim(): void {
    const min = this.time() - WINDOW_MS;
    while (this.events.length > 120 || (this.events[0] && this.events[0].t < min)) this.events.shift();
    while (this.samples.length > 151 || (this.samples[0] && this.samples[0].t < min)) this.samples.shift();
  }

  latency(ms: number): void {
    if (!this.paused) this.rtt = Math.round(Math.min(60000, Math.max(0, ms)));
  }

  count(key: "pinch" | "hover" | "absolute" | "bottomEdge" | "touch" | "scroll" | "drag" | "cancel" | "skipped" | "errors" | "parallelDecodes"): void {
    if (!this.paused) this.stats[key]++;
  }

  receive(bytes: number, decryptMs: number): void {
    if (this.paused) return;
    const now = performance.now();
    const s = this.stats;
    s.bytes += bytes;
    s.frames++;
    s.decryptMs += decryptMs;
    s.maxDecryptMs = Math.max(s.maxDecryptMs, decryptMs);
    if (this.lastFrame) s.maxGapMs = Math.max(s.maxGapMs, now - this.lastFrame);
    this.lastFrame = now;
  }

  decoded(width: number, height: number, png: boolean, ms: number, region = false, detail = false,
    indexed?: { bytes: number; decryptMs: number }, regionBytes = 0): void {
    if (this.paused) return;
    // Attribute all indexed costs to the same decoded frame, even if a
    // sample boundary or a newer arrival fell between receive and decode.
    if (indexed) {
      this.stats.indexedFrames++;
      this.stats.indexedBytes += indexed.bytes;
      this.stats.indexedDecryptMs += indexed.decryptMs;
      this.stats.indexedDecodeMs += ms;
    }
    if (region) {
      this.stats.regions++;
      this.stats.regionBytes += regionBytes;
    }
    if (detail) this.stats.detailFrames++;
    if (this.frameSize[0] && (width !== this.frameSize[0] || height !== this.frameSize[1])) this.stats.sizeChanges++;
    this.frameSize = [width, height];
    const s = this.stats;
    s.decoded++;
    if (png) s.png++;
    s.decodeMs += ms;
    s.maxDecodeMs = Math.max(s.maxDecodeMs, ms);
    this.pendingPaint = true;
  }

  painted(ms: number): void {
    if (this.paused || !this.pendingPaint) return;
    this.pendingPaint = false;
    this.stats.painted++;
    this.stats.paintMs += ms;
    this.stats.maxPaintMs = Math.max(this.stats.maxPaintMs, ms);
  }

  sample(): void {
    if (!this.readView || this.paused) return;
    const now = performance.now();
    const duration = Math.round(now - this.lastSample);
    if (duration < 100 && this.samples.length) return;
    const view = this.readView();
    const canvas = document.querySelector<HTMLCanvasElement>("#screen-canvas")!;
    const vv = window.visualViewport;
    const layout = {
      viewport: [innerWidth, innerHeight], visual: [Math.round(vv?.width ?? innerWidth), Math.round(vv?.height ?? innerHeight)],
      dpr: devicePixelRatio, canvas: view.screen ? [canvas.width, canvas.height] : [0, 0],
      css: view.screen ? [canvas.clientWidth, canvas.clientHeight] : [0, 0],
      fullscreen: nativeFullscreen() ? "native" : document.body.classList.contains("screen-immersive") ? "page" : "off",
      keyboard: document.body.classList.contains("kb-open"), hidden: document.hidden,
    };
    const signature = JSON.stringify(layout);
    if (signature !== this.lastLayout) this.event("viewport");
    this.lastLayout = signature;
    const host = view.hostPlatform;
    const stats = Object.fromEntries(Object.entries(this.stats).map(([k,v]) => [k, Math.round(v * 10) / 10]));
    this.samples.push({
      t: this.time(), duration, state: this.connection, rttMs: this.rtt, ...layout,
      hostPlatform: host === "macos" || host === "windows" ? host : "unknown",
      requestedViewport: view.screen ? view.requestedViewport : null,
      nativeKeyboard: view.nativeKeyboard, wasm: view.wasm, frameThread: view.frameThread, decodeThread: view.decodeThread,
      decodeWorkers: view.decodeWorkers, frameQueue: view.frameQueue, scaling: view.scaling, gpuSetupMs: view.gpuSetupMs,
      screen: view.screen, quality: view.quality, mode: view.mode, zoom: Math.round(view.zoom * 100) / 100,
      stretch: view.stretch, queuedBytes: view.queuedBytes, frame: this.frameSize, ...stats,
    });
    this.trim();
    this.stats = counters();
    this.lastSample = now;
  }

  report(): string {
    this.sample();
    this.trim();
    return JSON.stringify({
      schema: "lan-control-diagnostics/1", webBuild, ...currentBrowser(),
      secureContext: window.isSecureContext, elapsedMs: this.time(), events: this.events, samples: this.samples,
    });
  }

  bind(readView: () => ViewState, sendToHost: (file: File) => Promise<boolean>): void {
    this.readView = readView;
    const dialog = document.querySelector<HTMLDialogElement>("#diagnostics")!;
    const summary = document.getElementById("diag-summary")!;
    const output = document.querySelector<HTMLTextAreaElement>("#diag-output")!;
    const status = document.getElementById("diag-status")!;
    const pause = document.getElementById("diag-pause")!;
    const canvas = document.getElementById("screen-canvas")!;
    canvas.addEventListener("pointermove", e => { if (e.pointerType === "mouse" && !e.buttons) this.count("hover"); });
    canvas.addEventListener("pointerdown", e => { if (e.pointerType === "touch") this.count("touch"); });
    canvas.addEventListener("pointercancel", () => this.count("cancel"));
    window.addEventListener("error", () => this.event("script_error"));
    window.addEventListener("unhandledrejection", () => this.event("promise_error"));
    for (const name of ["online", "offline"] as const) window.addEventListener(name, () => this.event(name));
    window.addEventListener("orientationchange", () => this.event("orientation"));
    document.addEventListener("visibilitychange", () => { this.event(document.hidden ? "hidden" : "visible"); this.sample(); });

    const transfer = document.getElementById("diag-transfer")!;
    const send = document.querySelector<HTMLButtonElement>("#diag-send")!;
    const update = () => {
      transfer.hidden = this.connection !== "connected";
      const last = this.samples.at(-1);
      const { platform, browser, major } = currentBrowser();
      const latency = this.rtt === null ? "等待连接" : this.rtt + " ms";
      const resolution = this.frameSize[0] ? this.frameSize.join("×") : "未接收画面";
      const fps = last && Number(last.duration) > 0 ? Math.round(Number(last.painted) * 1000 / Number(last.duration)) : 0;
      summary.textContent = [platform, browser + " " + major, latency, resolution, this.paused ? "已暂停" : fps ? fps + " fps" : "暂无新帧", "网页 " + webBuild].join(" · ");
    };
    window.setInterval(() => {
      if (!document.hidden) this.sample();
      if (dialog.open) update();
    }, 2000);
    for (const button of document.querySelectorAll("[data-diagnostics]")) {
      button.addEventListener("click", () => {
        this.sample();
        update();
        dialog.showModal();
      });
      button.removeAttribute("disabled");
    }
    document.getElementById("diag-mark")!.addEventListener("click", () => {
      this.event("mark");
      status.textContent = this.paused ? "记录已暂停" : "已标记此刻，方便定位刚才的问题";
    });
    pause.addEventListener("click", () => {
      if (!this.paused) this.sample();
      this.paused = !this.paused;
      this.lastFrame = 0;
      this.pendingPaint = false;
      this.stats = counters();
      this.lastSample = performance.now();
      pause.textContent = this.paused ? "继续记录" : "暂停记录";
      update();
    });
    document.getElementById("diag-clear")!.addEventListener("click", () => {
      this.events = [];
      this.samples = [];
      this.stats = counters();
      this.lastFrame = 0;
      this.pendingPaint = false;
      this.started = this.lastSample = performance.now();
      this.lastLayout = "";
      this.rtt = null;
      output.value = "";
      output.hidden = true;
      status.textContent = "已清空本页历史记录";
      update();
    });
    const reportFile = () => {
      const { platform, browser } = currentBrowser();
      const stamp = new Date().toISOString().replace(/[:.]/g, "-");
      return new File([this.report()], ["LAN-Control", platform, browser, stamp].join("-") + ".json",
        { type: "application/json" });
    };
    send.addEventListener("click", async () => {
      if (this.connection !== "connected") return;
      send.disabled = true;
      status.textContent = "正在加密发送…";
      try {
        const ok = await sendToHost(reportFile());
        if (dialog.open) status.textContent = ok ? "已发到主机互传目录" : "发送失败，可先导出到本机";
      } catch {
        if (dialog.open) status.textContent = "发送失败，可先导出到本机";
      } finally {
        send.disabled = false;
      }
    });
    document.getElementById("diag-download")!.addEventListener("click", () => {
      const file = reportFile();
      const url = URL.createObjectURL(file);
      const link = document.createElement("a");
      link.download = file.name;
      link.href = url;
      dialog.append(link);
      link.click();
      link.remove();
      window.setTimeout(() => URL.revokeObjectURL(url), 60_000);
      status.textContent = "请在浏览器下载中查看 JSON 文件。若无法下载，可点「复制日志」。";
    });
    document.getElementById("diag-copy")!.addEventListener("click", async () => {
      const text = this.report();
      try {
        await navigator.clipboard.writeText(text);
        status.textContent = "已复制诊断日志";
      } catch {
        if (!dialog.open) return;
        output.value = text;
        output.hidden = false;
        output.focus();
        output.select();
        status.textContent = "请长按选择复制，或按 ⌘C / Ctrl+C";
      }
    });
    dialog.addEventListener("close", () => {
      output.value = "";
      output.hidden = true;
      status.textContent = "";
    });
  }
}
