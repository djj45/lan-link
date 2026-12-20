import { bindImagePaste, IMAGE_LIMIT, imageCopyButton, rasterType } from "./image_transfer.ts";
import type { CommandEnvelope } from "../protocol/frames.ts";
import {
  downloadEncryptedFileBlob,
  encryptedJsonFetch,
  uploadEncryptedFileWithProgress,
  type RemoteSession,
} from "../protocol/session_client.ts";
import {
  buildClipboardPullCommand,
  buildClipboardPushCommand,
} from "./clipboard.ts";
import {
  formatFileSize,
  guessMimeTypeFromFileName,
  normalizeUploadFileName,
  type SharedFileItem,
} from "./files.ts";
import {
  correctedTabletLabel,
  distinguishPeerLabels,
  extractSafeHttpUrl,
  filterOtherOnlinePeers,
  formatFileProvenanceBadge,
  isPreviewableImageName,
  resolveTransferTarget,
  type OnlinePeer,
  type TransferTargetId,
} from "./peers.ts";

export interface TransferPanelHooks {
  nextReqId: () => string;
  sendCommand: (cmd: CommandEnvelope, onReply?: (data: string | undefined, ok: boolean) => void) => void;
  getSession: () => RemoteSession | null;
  onSessionUpdated: (updated: RemoteSession) => void;
  showBanner: (msg: string | null) => void;
  logPaste?: (event: "paste_preview" | "paste_cancel" | "paste_send") => void;
}

export class TransferPanelController {
  private readonly hooks: TransferPanelHooks;
  private onlinePeers: OnlinePeer[] = [];
  private selectedTransferTarget: TransferTargetId = "all";
  private activeToastThumbUrl: string | null = null;
  private toastVersion = 0;

  constructor(hooks: TransferPanelHooks) {
    this.hooks = hooks;
  }

  bind(): void {
    this.bindClipboard();
    this.bindFileTransfer();
  }

  async correctTabletLabel(session: RemoteSession): Promise<void> {
    const label = correctedTabletLabel(session, navigator.userAgent, navigator.maxTouchPoints);
    if (label) await this.renameDevice(session, label, session.deviceLabel);
  }

  private async renameDevice(session: RemoteSession, label: string, expectedLabel?: string): Promise<boolean> {
    try {
      const res = await encryptedJsonFetch<{ ok: boolean; deviceLabel?: string }>(
        session, "POST", "/api/device/rename", { label, expectedLabel },
      );
      if (session !== this.hooks.getSession()) return false;
      if (res.ok && res.data?.ok) {
        if (expectedLabel && session.deviceLabel !== expectedLabel) return false;
        session.pairing.deviceLabel = res.data.deviceLabel ?? label;
        this.hooks.onSessionUpdated(session);
        this.renderTransferTargets();
        return true;
      }
    } catch { /* Preserve the previous name on failure. */ }
    return false;
  }

  setOnlinePeers(peers: OnlinePeer[]): void {
    if (!this.hooks.getSession()) {
      this.revokeToastThumbUrl();
      document.getElementById("peer-drop-toast")!.classList.add("hidden");
      document.getElementById("peer-toast-thumb")!.removeAttribute("src");
    }
    this.onlinePeers = distinguishPeerLabels(peers);
    this.renderTransferTargets();
  }

  renderTransferTargets(): void {
    const session = this.hooks.getSession();
    const selfNameEl = document.getElementById("self-device-name");
    if (selfNameEl && session) {
      selfNameEl.textContent = session.deviceLabel;
    }

    const others = filterOtherOnlinePeers(this.onlinePeers, session?.deviceId ?? "");
    const target = resolveTransferTarget(this.selectedTransferTarget, others);
    const textButton = document.getElementById("btn-peer-send-text") as HTMLButtonElement;
    textButton.disabled = !target?.phoneTarget;
    textButton.textContent = !target ? "收件设备已离线"
      : target.id === "host" ? "已选仅传主机"
      : target.id === "all" ? "发给所有在线设备" : `发文字给 ${target.label}`;

    const pills = document.getElementById("transfer-target-pills");
    if (!pills) return;
    pills.innerHTML = "";

    const options: { id: TransferTargetId; label: string }[] = [
      {
        id: "all",
        label: "🌐 主机 + 所有设备",
      },
      { id: "host", label: "💻 仅传主机" },
      ...others.map((p) => ({ id: p.deviceId, label: p.deviceLabel })),
    ];

    for (const opt of options) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = `target-pill${this.selectedTransferTarget === opt.id ? " active" : ""}`;
      btn.dataset.targetId = opt.id;
      btn.setAttribute("aria-pressed", String(this.selectedTransferTarget === opt.id));
      btn.textContent = opt.label;
      pills.appendChild(btn);
    }

    const hintEl = document.getElementById("upload-target-hint");
    if (hintEl) {
      hintEl.textContent = target?.hint ?? "收件设备已离线，请等待它重新上线或选择其他收件人。";
    }
  }

  async refreshSharedFilesList(): Promise<void> {
    const container = document.getElementById("shared-files-list")!;
    const session = this.hooks.getSession();
    if (!session) {
      container.innerHTML = `<span class="card-label">尚未配对连接电脑</span>`;
      return;
    }
    try {
      const res = await encryptedJsonFetch<{ ok: boolean; files?: SharedFileItem[] }>(
        session,
        "GET",
        "/api/files/list",
      );
      if (!res.ok || !res.data) {
        container.innerHTML = `<span class="card-label">加载加密文件列表失败</span>`;
        return;
      }
      const files = res.data.files ?? [];
      container.innerHTML = "";
      if (files.length === 0) {
        const empty = document.createElement("span");
        empty.className = "card-label";
        empty.textContent = "暂无文件。可从主机控制台发送文件，或从其他设备发到本机。";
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
          session.deviceId,
        );
        metaEl.textContent = badge
          ? `${formatFileSize(item.sizeBytes)} · ${badge}`
          : formatFileSize(item.sizeBytes);
        info.append(nameEl, metaEl);

        const dlBtn = document.createElement("button");
        dlBtn.type = "button";
        dlBtn.className = "download-pill";
        dlBtn.textContent = "⬇ 加密下载";
        dlBtn.addEventListener("click", () => {
          void this.triggerDecryptedSave(item.name, dlBtn);
        });

        row.append(info);
        this.appendImageCopy(row, item, session);
        row.append(dlBtn);
        container.appendChild(row);
      }
    } catch {
      container.innerHTML = `<span class="card-label">网络异常，无法读取电脑共享目录</span>`;
    }
  }

  private appendImageCopy(parent: HTMLElement, file: SharedFileItem, session: RemoteSession): void {
    if (!isPreviewableImageName(file.name) || file.sizeBytes > IMAGE_LIMIT) return;
    parent.append(imageCopyButton(
      () => downloadEncryptedFileBlob(session, file.name, guessMimeTypeFromFileName(file.name), IMAGE_LIMIT),
      session.signal,
    ));
  }

  showIncomingFileToast(fromLabel: string, file: SharedFileItem): void {
    const session = this.hooks.getSession();
    if (!session) return;

    this.revokeToastThumbUrl();
    const toast = document.getElementById("peer-drop-toast")!;
    const senderEl = document.getElementById("peer-toast-sender")!;
    const thumbEl = document.getElementById("peer-toast-thumb") as HTMLImageElement;
    const bodyEl = document.getElementById("peer-toast-body")!;
    const actionsEl = document.getElementById("peer-toast-actions")!;

    senderEl.textContent = `来自 ${fromLabel} 的文件 · 经电脑转发`;
    bodyEl.textContent = `${file.name} (${formatFileSize(file.sizeBytes)})`;
    thumbEl.removeAttribute("src");
    thumbEl.classList.add("hidden");

    if (isPreviewableImageName(file.name) && file.sizeBytes <= IMAGE_LIMIT) {
      const version = this.toastVersion;
      void downloadEncryptedFileBlob(
        session,
        file.name,
        guessMimeTypeFromFileName(file.name),
        IMAGE_LIMIT,
      )
        .then(async (blob) => {
          if (!blob || !(await rasterType(blob)) || version !== this.toastVersion ||
              session.signal.aborted || toast.classList.contains("hidden")) return;
          this.revokeToastThumbUrl();
          this.activeToastThumbUrl = URL.createObjectURL(blob);
          thumbEl.src = this.activeToastThumbUrl;
          thumbEl.classList.remove("hidden");
        })
        .catch(() => {
          // Ignore preview failure
        });
    }

    actionsEl.innerHTML = "";
    const saveBtn = document.createElement("button");
    saveBtn.type = "button";
    saveBtn.className = "download-pill";
    saveBtn.textContent = "⬇ 解密保存到本机";
    saveBtn.addEventListener("click", () => {
      void this.triggerDecryptedSave(file.name, saveBtn);
    });
    this.appendImageCopy(actionsEl, file, session);
    actionsEl.appendChild(saveBtn);

    toast.classList.remove("hidden");
  }

  showIncomingTextToast(fromLabel: string, text: string): void {
    this.revokeToastThumbUrl();
    const toast = document.getElementById("peer-drop-toast")!;
    const senderEl = document.getElementById("peer-toast-sender")!;
    const thumbEl = document.getElementById("peer-toast-thumb") as HTMLImageElement;
    const bodyEl = document.getElementById("peer-toast-body")!;
    const actionsEl = document.getElementById("peer-toast-actions")!;

    senderEl.textContent = `来自 ${fromLabel} 的文字 · 经电脑转发`;
    thumbEl.removeAttribute("src");
    thumbEl.classList.add("hidden");
    bodyEl.textContent = text;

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

  private revokeToastThumbUrl(): void {
    this.toastVersion++;
    if (this.activeToastThumbUrl) {
      URL.revokeObjectURL(this.activeToastThumbUrl);
      this.activeToastThumbUrl = null;
    }
  }

  private async triggerDecryptedSave(fileName: string, btnEl: HTMLButtonElement): Promise<void> {
    const session = this.hooks.getSession();
    if (!session) return;
    const origText = btnEl.textContent;
    btnEl.disabled = true;
    btnEl.textContent = "解密中…";
    try {
      const blob = await downloadEncryptedFileBlob(
        session,
        fileName,
        guessMimeTypeFromFileName(fileName),
      );
      if (!blob) {
        btnEl.textContent = "下载失败";
        return;
      }
      const objUrl = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = objUrl;
      a.download = fileName;
      document.body.appendChild(a);
      a.click();
      document.body.removeChild(a);
      window.setTimeout(() => URL.revokeObjectURL(objUrl), 30_000);
      btnEl.textContent = "✓ 已保存";
    } catch {
      btnEl.textContent = "校验失败";
    } finally {
      btnEl.disabled = false;
      window.setTimeout(() => {
        btnEl.textContent = origText;
      }, 2200);
    }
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
      const cmd = buildClipboardPushCommand(
        this.hooks.nextReqId(),
        clipArea.value,
        pasteImmediately,
      );
      if (!cmd) {
        flashStatus("内容为空");
        return;
      }
      this.hooks.sendCommand(cmd, (_data, ok) => {
        flashStatus(ok ? (pasteImmediately ? "已加密粘贴到电脑" : "已加密写入电脑剪贴板") : "发送失败");
      });
    };

    document.getElementById("btn-clip-push-paste")!.addEventListener("click", () => pushClip(true));

    document.getElementById("btn-peer-send-text")!.addEventListener("click", async () => {
      const text = clipArea.value.trim();
      if (!text) {
        flashStatus("内容为空");
        return;
      }
      const session = this.hooks.getSession();
      if (!session) {
        flashStatus("尚未配对");
        return;
      }
      const target = resolveTransferTarget(this.selectedTransferTarget, this.onlinePeers)?.phoneTarget;
      if (!target) {
        flashStatus("请先选择在线设备");
        return;
      }
      try {
        const res = await encryptedJsonFetch<{ ok: boolean }>(
          session,
          "POST",
          "/api/peers/text",
          { target, text },
        );
        flashStatus(res.ok ? "已加密推送至在线设备" : "发送失败");
      } catch {
        flashStatus("网络错误");
      }
    });

    document.getElementById("btn-clip-pull")!.addEventListener("click", () => {
      const cmd = buildClipboardPullCommand(this.hooks.nextReqId());
      this.hooks.sendCommand(cmd, (data, ok) => {
        if (ok) {
          clipArea.value = data ?? "";
          flashStatus("已从电脑加密拉取");
        } else {
          flashStatus("拉取失败");
        }
      });
    });

    document.getElementById("btn-clip-copy-phone")!.addEventListener("click", async () => {
      if (!clipArea.value) return;
      try {
        if (navigator.clipboard && window.isSecureContext) {
          await navigator.clipboard.writeText(clipArea.value);
          flashStatus("已复制到本机");
          return;
        }
      } catch {
        // Fallback below for plain HTTP LAN context
      }
      clipArea.focus();
      clipArea.select();
      const copied = document.execCommand("copy");
      flashStatus(copied ? "已复制到本机" : "请长按文本框复制");
    });
  }

  private bindFileTransfer(): void {
    const cameraInput = document.getElementById("input-camera-capture") as HTMLInputElement;
    const filePicker = document.getElementById("input-file-picker") as HTMLInputElement;
    const progressBox = document.getElementById("upload-progress-box")!;
    const fileLabel = document.getElementById("upload-file-label")!;
    const speedLabel = document.getElementById("upload-speed-label")!;
    const fillBar = document.getElementById("upload-progress-fill")!;

    const enqueueUploadBatch = async (files: FileList | File[] | null, isCameraCapture: boolean) => {
      if (!files || files.length === 0) return;
      const list = Array.from(files);
      const session = this.hooks.getSession();
      if (!session) {
        this.hooks.showBanner("尚未配对电脑，请先扫码配对后再传文件。");
        return;
      }

      // Pin the selected recipient for every file in this batch.
      const target = resolveTransferTarget(this.selectedTransferTarget, this.onlinePeers);
      if (!target) {
        this.hooks.showBanner("收件设备已离线，请等待它重新上线或选择其他收件人。");
        return;
      }
      progressBox.classList.remove("hidden");
      let successCount = 0;
      let lastSavedName = "";

      for (let i = 0; i < list.length; i += 1) {
        const file = list[i]!;
        const uploadName = normalizeUploadFileName(file.name, isCameraCapture, new Date());
        const prefix = list.length > 1 ? `(${i + 1}/${list.length}) ` : "";
        fileLabel.textContent = `🔒 ${prefix}正在加密并发送：${uploadName}`;
        speedLabel.textContent = "加密中…";
        fillBar.style.width = "0%";

        const startedAt = performance.now();
        const result = await uploadEncryptedFileWithProgress(
          session,
          file,
          uploadName,
          target.id,
          (loaded, total) => {
            const pct = total > 0 ? Math.min(100, Math.round((loaded * 100) / total)) : 100;
            const elapsedSec = Math.max(0.05, (performance.now() - startedAt) / 1000);
            const mbps = loaded / (1024 * 1024) / elapsedSec;
            fillBar.style.width = `${pct}%`;
            speedLabel.textContent = `${pct}% · ${mbps.toFixed(1)} MB/s`;
          },
        ).catch(() => ({ ok: false as const, savedName: undefined }));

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
        fileLabel.textContent = list.length === 1
          ? `✓ 已发送至 ${target.label}（${lastSavedName}）`
          : `已发送至 ${target.label}（${successCount}/${list.length} 个文件）`;
        speedLabel.textContent = successCount === list.length ? "完成" : "部分失败";
        void this.refreshSharedFilesList();
      }
    };

    bindImagePaste({
      active: event => !!document.querySelector("#panel-clipboard.active") &&
        (!(event.target instanceof HTMLInputElement) || event.target.type === "file"),
      recipient: () => {
        const session = this.hooks.getSession();
        const to = resolveTransferTarget(this.selectedTransferTarget, this.onlinePeers);
        return session && to ? { ...to, session, signal: session.signal } : null;
      },
      send: files => { void enqueueUploadBatch(files, false); },
      warn: msg => this.hooks.showBanner(msg),
      log: this.hooks.logPaste,
    });

    cameraInput.addEventListener("change", () => {
      void enqueueUploadBatch(cameraInput.files, true);
      cameraInput.value = "";
    });

    filePicker.addEventListener("change", () => {
      void enqueueUploadBatch(filePicker.files, false);
      filePicker.value = "";
    });

    const dropzone = document.querySelector<HTMLElement>(".file-hero")!;
    if (window.matchMedia("(pointer: fine)").matches) {
      dropzone.querySelector(".hero-title")!.textContent = "选择文件或拖到这里";
      dropzone.querySelector(".hero-sub")!.textContent = "也可用 ⌘V / Ctrl+V 粘贴图片";
    }
    dropzone.addEventListener("dragover", event => {
      if (!event.dataTransfer?.types.includes("Files")) return;
      event.preventDefault();
      dropzone.classList.add("dragover");
    });
    dropzone.addEventListener("dragleave", () => dropzone.classList.remove("dragover"));
    dropzone.addEventListener("drop", event => {
      event.preventDefault();
      dropzone.classList.remove("dragover");
      void enqueueUploadBatch(event.dataTransfer?.files ?? null, false);
    });

    document.getElementById("btn-refresh-files")!.addEventListener("click", () => {
      void this.refreshSharedFilesList();
    });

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
        renameInput.value = this.hooks.getSession()?.deviceLabel ?? "";
        renameInput.focus();
      }
    });

    const submitRename = async () => {
      const label = renameInput.value.trim();
      const session = this.hooks.getSession();
      if (!label || !session) return;
      if (await this.renameDevice(session, label)) {
        renameBox.classList.add("hidden");
        return;
      }
      if (session !== this.hooks.getSession()) return;
      this.hooks.showBanner("未能保存设备名称，请检查电脑连接和存储权限后重试。");
    };

    document.getElementById("btn-save-device-name")!.addEventListener("click", () => {
      void submitRename();
    });

    document.getElementById("btn-close-peer-toast")!.addEventListener("click", () => {
      this.revokeToastThumbUrl();
      document.getElementById("peer-drop-toast")!.classList.add("hidden");
    });

    this.renderTransferTargets();
  }
}
