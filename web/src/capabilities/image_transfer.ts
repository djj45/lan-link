// Self-contained. The loopback console embeds the compiled module under its
// own script nonce and the Remote imports it as a regular ES module.
export const IMAGE_LIMIT = 25 * 1024 * 1024;
const extensions = new Map([
  ["image/png", "png"], ["image/jpeg", "jpg"], ["image/webp", "webp"],
  ["image/gif", "gif"], ["image/bmp", "bmp"],
]);

export function pastedImages(data: DataTransfer | null, now = new Date()): File[] {
  if (!data) return [];
  const raster = (file: File | null): file is File =>
    !!file && file.size > 0 && extensions.has(file.type.toLowerCase());
  let files = Array.from(data.files ?? []).filter(raster);
  // Safari may populate items without also exposing FileList. Don't enqueue
  // both representations of a single screenshot.
  if (!files.length) {
    files = Array.from(data.items ?? []).filter(i => i.kind === "file")
      .map(i => i.getAsFile()).filter(raster);
  }
  const stamp = now.toISOString().replace(/\D/g, "").slice(0, 17);
  return files.map((file, index) => {
    const type = file.type.toLowerCase();
    const name = "Paste_" + stamp + (files.length > 1 ? "_" + (index + 1) : "") + "." + extensions.get(type);
    return new File([file], name, { type });
  });
}

export async function rasterType(blob: Blob): Promise<string | null> {
  if (!blob.size || blob.size > IMAGE_LIMIT) return null;
  const head = new Uint8Array(await blob.slice(0, 12).arrayBuffer());
  const has = (...bytes: number[]) => bytes.every((b, i) => head[i] === b);
  if (has(137, 80, 78, 71, 13, 10, 26, 10)) return "image/png";
  if (has(255, 216, 255)) return "image/jpeg";
  if (has(71, 73, 70, 56)) return "image/gif";
  if (has(66, 77)) return "image/bmp";
  if (has(82, 73, 70, 70) && String.fromCharCode(...head.slice(8)) === "WEBP") return "image/webp";
  return null;
}

function imageDialog(title: string, signal?: AbortSignal) {
  const dialog = document.createElement("dialog");
  dialog.className = "utility-dialog image-dialog";
  dialog.setAttribute("aria-label", title);
  const heading = document.createElement("h2");
  heading.textContent = title;
  const preview = document.createElement("div");
  preview.className = "image-previews";
  const text = document.createElement("p");
  text.setAttribute("role", "status");
  const actions = document.createElement("div");
  actions.className = "utility-actions";
  const button = (label: string, primary = false) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.textContent = label;
    btn.className = "action-btn btn" + (primary ? " primary" : "");
    actions.append(btn);
    return btn;
  };
  const close = () => dialog.close();
  const cancel = button("关闭");
  cancel.addEventListener("click", close);
  dialog.append(heading, preview, text, actions);
  document.body.append(dialog);
  const urls: string[] = [];
  dialog.addEventListener("close", () => {
    signal?.removeEventListener("abort", close);
    window.removeEventListener("pagehide", close);
    for (const url of urls) URL.revokeObjectURL(url);
    dialog.remove();
  }, { once: true });
  signal?.addEventListener("abort", close, {once: true});
  window.addEventListener("pagehide", close, {once: true});
  dialog.showModal();

  const show = async (blob: Blob) => {
    const type = await rasterType(blob);
    if (!type || !dialog.open) throw new Error("Invalid image");
    const image = new Image();
    image.alt = "图片预览";
    const url = URL.createObjectURL(blob.slice(0, blob.size, type));
    urls.push(url);
    image.src = url;
    preview.append(image);
    await image.decode();
    if (image.naturalWidth * image.naturalHeight > 32_000_000) throw new Error("Image too large");
    return { image, type };
  };
  return { dialog, cancel, close, button, show, text };
}

interface Recipient {
  id: string;
  label: string;
  hint: string;
  session: object;
  signal?: AbortSignal;
}

export function bindImagePaste(options: {
  active: (event: ClipboardEvent) => boolean;
  recipient: () => Recipient | null;
  send: (files: File[]) => void;
  warn: (msg: string) => void;
  log?: (event: "paste_preview" | "paste_cancel" | "paste_send") => void;
}): void {
  document.addEventListener("paste", event => {
    if (event.defaultPrevented || document.querySelector("dialog[open]") || !options.active(event)) return;
    const files = pastedImages(event.clipboardData);
    if (!files.length) return;
    event.preventDefault();
    const to = options.recipient();
    if (!to || to.signal?.aborted) return options.warn("请先连接并选择可用的收件设备。");
    if (files.length > 8 || files.reduce((sum, file) => sum + file.size, 0) > IMAGE_LIMIT) {
      return options.warn("一次最多粘贴 8 张、共 25 MB。更大的图片请用「选择文件」发送。");
    }
    options.log?.("paste_preview");
    const ui = imageDialog("发送 " + files.length + " 张图片给 " + to.label + "？", to.signal);
    ui.text.textContent = to.hint;
    ui.cancel.textContent = "取消";
    const confirm = ui.button("发送图片", true);
    confirm.disabled = true;
    let sent = false;
    ui.dialog.addEventListener("close", () => {
      if (!sent) options.log?.("paste_cancel");
    }, { once: true });
    const preview = async () => {
      for (const file of files) {
        const { type } = await ui.show(file);
        if (type !== file.type) throw new Error("Wrong image type");
      }
      confirm.disabled = false;
    };
    void preview().catch(() => {
      ui.text.textContent = "无法预览这张图片，请改用「选择文件」发送。";
    });
    confirm.addEventListener("click", () => {
      const current = options.recipient();
      if (current?.id !== to.id || current.session !== to.session || current.label !== to.label ||
          to.signal?.aborted || !options.active(event)) {
        ui.close();
        options.warn("连接或收件设备已变化，图片未发送。请重新选择并粘贴。");
        return;
      }
      confirm.disabled = true;
      sent = true;
      ui.close();
      options.log?.("paste_send");
      options.send(files);
    }, {once: true});
  });
}

function asPng(image: HTMLImageElement): Promise<Blob> {
  const canvas = document.createElement("canvas");
  canvas.width = image.naturalWidth;
  canvas.height = image.naturalHeight;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("No canvas");
  ctx.drawImage(image, 0, 0);
  return new Promise((resolve, reject) => canvas.toBlob(blob => {
    canvas.width = canvas.height = 1;
    if (blob) resolve(blob);
    else reject(new Error("No PNG"));
  }, "image/png"));
}

export function imageCopyButton(load: () => Promise<Blob | null>, signal?: AbortSignal) {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "download-pill btn";
  btn.textContent = "复制图片";
  btn.addEventListener("click", async () => {
    if (signal?.aborted || document.querySelector("dialog[open]")) return;
    const ui = imageDialog("复制图片", signal);
    ui.text.textContent = "正在读取图片…";
    const fallback = "请右键或长按上方图片，选择「复制图像」。也可关闭后下载原文件。";
    try {
      const blob = await load();
      if (!blob || !ui.dialog.open) throw new Error("Unavailable");
      const {image, type} = await ui.show(blob);
      if (!ui.dialog.open || signal?.aborted) return;
      if (!navigator.clipboard?.write || typeof ClipboardItem === "undefined") {
        ui.text.textContent = fallback;
        return;
      }
      ui.text.textContent = "确认后将图片复制到本机剪贴板。";
      const copy = ui.button("复制到剪贴板", true);
      copy.addEventListener("click", async () => {
        copy.disabled = true;
        try {
          // Keep clipboard.write inside the actual user gesture for WebKit.
          const png = type === "image/png" ? Promise.resolve(blob.slice(0, blob.size, type)) : asPng(image);
          await navigator.clipboard.write([new ClipboardItem({ "image/png": png })]);
          ui.text.textContent = "已复制，可以直接粘贴。";
        } catch {
          ui.text.textContent = fallback;
          copy.disabled = false;
        }
      });
    } catch {
      ui.text.textContent = "图片不可用或过大，请关闭后下载原文件。";
    }
  });
  return btn;
}
