export interface AcceleratedDelta {
  dx: number;
  dy: number;
}

export interface TouchpadPreferences {
  sensitivity: number;
  naturalScroll: boolean;
}

export type TouchpadGestureOutput =
  | { kind: "move"; dx: number; dy: number; dtMs: number }
  | { kind: "scroll"; dx: number; dy: number; dtMs: number }
  | { kind: "click"; button: "left" | "right" | "middle" }
  | { kind: "drag_state"; active: boolean };

// Secondary mouse buttons must not also enter the one-finger tap engine.
// Leave touch, trackpad pinch-to-zoom and browser shortcuts alone.
export function bindDesktopMouse(
  surface: HTMLElement,
  click: (button: "right" | "middle", event: PointerEvent) => void,
  scroll: (dx: number, dy: number, event: WheelEvent) => void,
): void {
  const secondary = (event: PointerEvent) => {
    if (event.pointerType !== "mouse" || (event.button !== 1 && event.button !== 2)) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (event.type === "pointerdown") click(event.button === 2 ? "right" : "middle", event);
  };
  surface.addEventListener("pointerdown", secondary, true);
  surface.addEventListener("pointerup", secondary, true);
  surface.addEventListener("contextmenu", event => event.preventDefault());
  surface.addEventListener("auxclick", event => event.preventDefault());
  // Keep long presses local to the control surface. Leave text inputs and
  // the clipboard panel free to use the browser's selection and copy UI.
  surface.addEventListener("selectstart", event => event.preventDefault());
  surface.addEventListener("dragstart", event => event.preventDefault());
  surface.addEventListener("touchstart", event => event.preventDefault(), { passive: false });
  surface.addEventListener("wheel", event => {
    if (event.ctrlKey || event.metaKey) return;
    event.preventDefault();
    const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? surface.clientHeight : 1;
    scroll(-Math.round(event.deltaX * unit), -Math.round(event.deltaY * unit), event);
  }, { passive: false });
}

export function eventTimeMs(ev: { timeStamp?: number }): number {
  return typeof ev.timeStamp === "number" && ev.timeStamp > 0
    ? ev.timeStamp
    : performance.now();
}

/**
 * Smooth laptop Precision-Touchpad S-curve (Hermite smoothstep):
 * - Slow micro-aiming (<= 0.08 px/ms): 0.80x flat floor with zero slope jump
 * - Medium glide (~0.85 px/ms): smooth S-curve ramp (~1.60x)
 * - Fast monitor-crossing flick (>= 1.85 px/ms): smooth 2.65x plateau without cliffs
 */
export function computeAccelerationGainFromVelocity(
  velocityPxPerMs: number,
  sensitivity = 1.0,
): number {
  const v0 = 0.08;
  const v1 = 1.85;
  const t = Math.max(0, Math.min(1, (velocityPxPerMs - v0) / (v1 - v0)));
  const smooth = t * t * (3 - 2 * t);
  return (0.8 + (2.65 - 0.8) * smooth) * sensitivity;
}

export function computeAccelerationGain(
  rawDx: number,
  rawDy: number,
  dtMs: number,
  sensitivity = 1.0,
): number {
  const safeDt = Math.max(dtMs, 4);
  const distance = Math.hypot(rawDx, rawDy);
  const velocityPxPerMs = distance / safeDt;
  return computeAccelerationGainFromVelocity(velocityPxPerMs, sensitivity);
}

export function applyPointerAcceleration(
  rawDx: number,
  rawDy: number,
  dtMs: number,
  sensitivity = 1.0,
): AcceleratedDelta {
  const gain = computeAccelerationGain(rawDx, rawDy, dtMs, sensitivity);
  return {
    dx: Math.round(rawDx * gain),
    dy: Math.round(rawDy * gain),
  };
}

/**
 * Stateful multi-touch gesture engine handling:
 * - Sub-pixel remainder accumulation for silky 1px slow targeting
 * - 1-finger tap (left), 2-finger tap (right), 3-finger tap (middle) with 12px jitter tolerance
 * - 2-finger scroll with post-multi-touch cursor freeze (no cursor jump when lifting fingers)
 * - Double-tap-and-hold (Tap-to-Drag) automatic left-button drag lifecycle
 */
export class TouchpadGestureEngine {
  private readonly pointers = new Map<number, { x: number; y: number; t: number }>();
  private gestureStartMs = 0;
  private maxConcurrentTouches = 0;
  private totalTravelPx = 0;
  private remX = 0;
  private remY = 0;
  private scrollRemX = 0;
  private scrollRemY = 0;
  private smoothedVelocity = -1;

  private lastSingleTapEndMs = -1000;
  private tapDragActive = false;

  private prefs: TouchpadPreferences;

  constructor(prefs: Partial<TouchpadPreferences> = {}) {
    this.prefs = {
      sensitivity: prefs.sensitivity ?? 1.15,
      naturalScroll: prefs.naturalScroll ?? true,
    };
  }

  updatePreferences(next: Partial<TouchpadPreferences>): void {
    this.prefs = { ...this.prefs, ...next };
  }

  getPreferences(): TouchpadPreferences {
    return { ...this.prefs };
  }

  onPointerDown(pointerId: number, x: number, y: number, nowMs: number): TouchpadGestureOutput[] {
    const out: TouchpadGestureOutput[] = [];
    if (this.pointers.size === 0) {
      this.gestureStartMs = nowMs;
      this.maxConcurrentTouches = 0;
      this.totalTravelPx = 0;
      this.remX = 0;
      this.remY = 0;
      this.scrollRemX = 0;
      this.scrollRemY = 0;
      this.smoothedVelocity = -1;

      // Double-tap-and-hold within 280ms engages Tap-to-Drag
      if (nowMs - this.lastSingleTapEndMs <= 280) {
        this.tapDragActive = true;
        out.push({ kind: "drag_state", active: true });
      }
    } else if (this.tapDragActive) {
      // Adding a second finger cancels tap-drag cleanly
      this.tapDragActive = false;
      out.push({ kind: "drag_state", active: false });
    }

    this.pointers.set(pointerId, { x, y, t: nowMs });
    this.maxConcurrentTouches = Math.max(this.maxConcurrentTouches, this.pointers.size);
    return out;
  }

  onPointerMove(pointerId: number, x: number, y: number, nowMs: number): TouchpadGestureOutput[] {
    const prev = this.pointers.get(pointerId);
    if (!prev) return [];

    const rawDx = x - prev.x;
    const rawDy = y - prev.y;
    const dtMs = Math.max(1, Math.round(nowMs - prev.t));
    this.pointers.set(pointerId, { x, y, t: nowMs });
    this.totalTravelPx += Math.hypot(rawDx, rawDy);

    const out: TouchpadGestureOutput[] = [];

    // Once >=2 fingers touched in this cycle, suppress 1-finger cursor jump on lift
    if (this.pointers.size === 1 && this.maxConcurrentTouches === 1) {
      const safeDt = Math.max(dtMs, 4);
      const instVelocity = Math.hypot(rawDx, rawDy) / safeDt;
      if (this.smoothedVelocity < 0 || dtMs > 48) {
        this.smoothedVelocity = instVelocity;
      } else {
        const alpha = Math.min(1, safeDt / 20);
        this.smoothedVelocity += alpha * (instVelocity - this.smoothedVelocity);
      }
      const gain = computeAccelerationGainFromVelocity(
        this.smoothedVelocity,
        this.prefs.sensitivity,
      );
      const exactX = rawDx * gain + this.remX;
      const exactY = rawDy * gain + this.remY;
      const dx = Math.trunc(exactX);
      const dy = Math.trunc(exactY);
      this.remX = exactX - dx;
      this.remY = exactY - dy;

      if (dx !== 0 || dy !== 0) {
        out.push({ kind: "move", dx, dy, dtMs });
      }
    } else if (this.pointers.size === 2 && this.totalTravelPx > 4) {
      // Divide by 2 since both active pointers report parallel deltas
      const sign = this.prefs.naturalScroll ? 1 : -1;
      const exactSx = rawDx * 0.65 * sign + this.scrollRemX;
      const exactSy = rawDy * 0.65 * sign + this.scrollRemY;
      const sx = Math.trunc(exactSx);
      const sy = Math.trunc(exactSy);
      this.scrollRemX = exactSx - sx;
      this.scrollRemY = exactSy - sy;

      if (sx !== 0 || sy !== 0) {
        out.push({ kind: "scroll", dx: sx, dy: sy, dtMs });
      }
    }

    return out;
  }

  onPointerUp(pointerId: number, nowMs: number): TouchpadGestureOutput[] {
    if (!this.pointers.delete(pointerId)) return [];
    const out: TouchpadGestureOutput[] = [];

    if (this.pointers.size === 0) {
      if (this.tapDragActive) {
        this.tapDragActive = false;
        this.lastSingleTapEndMs = -1000;
        out.push({ kind: "drag_state", active: false });
        return out;
      }

      const elapsed = nowMs - this.gestureStartMs;
      // 12px micro-jitter tolerance for comfortable thumb tapping
      if (elapsed <= 260 && this.totalTravelPx <= 12) {
        if (this.maxConcurrentTouches === 1) {
          this.lastSingleTapEndMs = nowMs;
          out.push({ kind: "click", button: "left" });
        } else if (this.maxConcurrentTouches === 2) {
          out.push({ kind: "click", button: "right" });
        } else if (this.maxConcurrentTouches >= 3) {
          out.push({ kind: "click", button: "middle" });
        }
      }
    }

    return out;
  }

  onPointerCancel(pointerId: number): TouchpadGestureOutput[] {
    return this.pointers.has(pointerId) ? this.cancel() : [];
  }

  cancel(): TouchpadGestureOutput[] {
    this.pointers.clear();
    this.lastSingleTapEndMs = -1000;
    if (!this.tapDragActive) return [];
    this.tapDragActive = false;
    return [{ kind: "drag_state", active: false }];
  }
}
