import type { DecodedScreenFrame } from "./screen.ts";
import type { DetailLayout } from "./screen_detail.ts";

export type Region = { base: number; x: number; y: number; width: number; height: number };

// Validate the crop and PNG dimensions before handing the image to a codec.
export function readRegion(view: DataView, fullWidth: number, fullHeight: number): Region | null {
  if (view.byteLength < 48 || !fullWidth || !fullHeight || fullWidth > 4096 || fullHeight > 4096) return null;
  const base = view.getUint32(12);
  const x = view.getUint16(16), y = view.getUint16(18);
  const width = view.getUint16(20), height = view.getUint16(22);
  if (!width || !height || x + width > fullWidth || y + height > fullHeight ||
      width * height > 384 * 1024 || view.getUint32(24) !== 0x89504e47 ||
      view.getUint32(28) !== 0x0d0a1a0a || view.getUint32(32) !== 13 ||
      view.getUint32(36) !== 0x49484452 || view.getUint32(40) !== width || view.getUint32(44) !== height) return null;
  return { base, x, y, width, height };
}

// A structured-cloned Blob can be retried locally on engines that cannot
// transfer ImageBitmap from a dedicated worker.
class BitmapSlot {
  private worker?: Worker;
  private enabled: boolean;
  private cancel?: () => void;
  private generation = 0;

  constructor(background: boolean) {
    this.enabled = background && typeof Worker === "function";
  }

  get running(): boolean { return !!this.worker; }
  get available(): boolean { return this.enabled; }
  get busy(): boolean { return !!this.cancel; }

  clear(): void {
    this.generation++;
    this.cancel?.();
    this.worker?.terminate();
    this.worker = undefined;
  }

  async decode(frame: DecodedScreenFrame): Promise<ImageBitmap> {
    const blob = new Blob([frame.jpegBytes as BlobPart], { type: frame.png ? "image/png" : "image/jpeg" });
    if (this.enabled) {
      const generation = this.generation;
      try {
        const worker = this.worker ??= new Worker("/assets/capabilities/bitmap_worker.js", { type: "module" });
        return await new Promise<ImageBitmap>((resolve, reject) => {
          const finish = (image: ImageBitmap | null) => {
            clearTimeout(timer);
            this.cancel = undefined;
            worker.onmessage = worker.onmessageerror = worker.onerror = null;
            if (image) resolve(image);
            else reject(new Error("worker_decode_failed"));
          };
          const timer = setTimeout(() => finish(null), 2500);
          this.cancel = () => finish(null);
          worker.onmessage = ({ data }) => finish(data);
          worker.onmessageerror = () => finish(null);
          worker.onerror = ev => { ev.preventDefault(); finish(null); };
          try { worker.postMessage(blob); } catch { finish(null); }
        });
      } catch (error) {
        if (generation !== this.generation) throw error;
        this.enabled = false;
        this.clear();
      }
    }
    return createImageBitmap(blob);
  }
}

// Give each outstanding image its own worker and cancellation handler. The
// second worker starts only when a large indexed frame overlaps another one.
export class BitmapDecoder {
  private readonly first: BitmapSlot;
  private readonly second: BitmapSlot;

  constructor(background: boolean) {
    this.first = new BitmapSlot(background);
    this.second = new BitmapSlot(background);
  }

  get workers(): number { return Number(this.first.running) + Number(this.second.running); }
  get thread(): "worker" | "page" { return this.first.running ? "worker" : "page"; }
  get canOverlap(): boolean { return this.first.running && this.second.available; }

  clear(): void {
    this.first.clear();
    this.second.clear();
  }

  decode(frame: DecodedScreenFrame): Promise<ImageBitmap> {
    const slot = this.first.busy ? this.second : this.first;
    if (slot.busy) return Promise.reject(new Error("bitmap_decoder_busy"));
    return slot.decode(frame);
  }
}

// Preserve the source pixels for zoom, rotation and window resize. Complete
// frames stay as ImageBitmaps. Allocate a backing canvas only for a patch.
export class ScreenSurface {
  image: ImageBitmap | HTMLCanvasElement | null = null;
  detail?: DetailLayout;
  private display = -1;
  private seq = -1;

  clear(): void {
    if (this.image) {
      if ("close" in this.image) this.image.close();
      else this.image.width = this.image.height = 0;
    }
    this.image = null;
    this.detail = undefined;
    this.seq = this.display = -1;
  }

  apply(frame: DecodedScreenFrame, bitmap: ImageBitmap): void {
    const { region, detail } = frame;
    if (!region) {
      if (detail && (bitmap.width !== Math.max(detail.width, detail.previewWidth) ||
          bitmap.height !== detail.height + detail.previewHeight)) {
        bitmap.close();
        throw new Error("invalid_detail_dimensions");
      }
      this.clear();
      this.detail = detail;
      this.image = bitmap;
    } else {
      try {
        const before = this.image;
        if (!before || this.detail || this.seq !== region.base || this.display !== frame.displayIndex ||
            before.width !== frame.width || before.height !== frame.height ||
            bitmap.width !== region.width || bitmap.height !== region.height) {
          throw new Error("missing_screen_reference");
        }
        const canvas = "getContext" in before ? before : document.createElement("canvas");
        if (canvas !== before) {
          canvas.width = frame.width;
          canvas.height = frame.height;
        }
        const ctx = canvas.getContext("2d", { alpha: false });
        if (!ctx || ctx.isContextLost?.()) throw new Error("screen_context_unavailable");
        if (canvas !== before) ctx.drawImage(before, 0, 0);
        ctx.drawImage(bitmap, region.x, region.y);
        if ("close" in before) before.close();
        this.image = canvas;
      } finally {
        bitmap.close();
      }
    }
    this.seq = frame.seq;
    this.display = frame.displayIndex;
  }
}
