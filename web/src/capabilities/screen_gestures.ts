import type { ScreenRotationDeg } from "./screen.ts";
import { bindDesktopMouse, eventTimeMs, type TouchpadGestureEngine, type TouchpadGestureOutput } from "./touchpad.ts";

export function physicalDeltaToLogical(
  pdx: number,
  pdy: number,
  rotation: ScreenRotationDeg,
): { dx: number; dy: number } {
  if (rotation === 90) {
    return { dx: pdy || 0, dy: -pdx || 0 };
  }
  if (rotation === 270) {
    return { dx: -pdy || 0, dy: pdx || 0 };
  }
  return { dx: pdx || 0, dy: pdy || 0 };
}

type Point = { x: number; y: number };
type Contact = Point & { start: Point; type: string };

export type DirectTouchOutput =
  | { kind: "tap"; normX: number; normY: number; button: "left" | "right" | "middle"; clicks: 1 | 2 }
  | { kind: "move_norm"; normX: number; normY: number }
  | { kind: "scroll"; dx: number; dy: number; dtMs: number }
  | { kind: "drag"; phase: "start" | "move" | "end"; normX: number; normY: number }
  | { kind: "pinch_pan"; scaleFactor: number; panDx: number; panDy: number; anchor?: Point };

export type NormResolver = (clientX: number, clientY: number, mouse?: "hover" | "exit") => Point | null;

export const DIRECT_TOUCH_DRAG_HOLD_MS = 260;
const SWIPE_SLOP = 10;
const DRAG_SLOP = 5;
const TWO_FINGER_SLOP = 6;
const TWO_FINGER_TAP_MS = 250;
const DOUBLE_TAP_MS = 320;

function distance(a: Point, b: Point): number {
  return Math.hypot(a.x - b.x, a.y - b.y);
}

// Arm on hold, press on movement. A stationary finger never produces a
// long-press click. Only a brief two-finger tap can request a context menu.
export class DirectTouchGestureEngine {
  private readonly pointers = new Map<number, Contact>();
  private downTimeMs = 0;
  private lastMoveMs = 0;
  private downNorm: Point | null = null;
  private mode: "idle" | "scroll" | "pan" | "drag" | "pinch" = "idle";
  private dragArmed = false;
  private lastDrag: Point | null = null;
  private lastTap: { time: number; pos: Point; norm: Point } | null = null;
  private doubleTap: Point | null = null;
  private twoFingerTap = false;
  private prevPinchDist = 0;
  private prevPinchMid = { x: 0, y: 0 };
  private scrollRemX = 0;
  private scrollRemY = 0;

  private releaseDrag(point: Point | null = null): DirectTouchOutput[] {
    if (!this.lastDrag) return [];
    const end = point ?? this.lastDrag;
    this.lastDrag = null;
    return [{ kind: "drag", phase: "end", normX: end.x, normY: end.y }];
  }

  cancel(): DirectTouchOutput[] {
    this.pointers.clear();
    this.mode = "idle";
    this.dragArmed = false;
    this.downNorm = this.lastTap = this.doubleTap = null;
    this.twoFingerTap = false;
    return this.releaseDrag();
  }

  onPointerDown(
    pointerId: number,
    clientX: number,
    clientY: number,
    pointerType: string,
    nowMs: number,
    toNorm: NormResolver,
  ): DirectTouchOutput[] {
    if (this.pointers.has(pointerId)) return [];
    const pos = { x: clientX, y: clientY };
    this.pointers.set(pointerId, { ...pos, start: pos, type: pointerType });
    if (this.pointers.size === 1) {
      this.downTimeMs = this.lastMoveMs = nowMs;
      this.downNorm = toNorm(clientX, clientY);
      this.mode = "idle";
      this.dragArmed = pointerType === "mouse";
      this.scrollRemX = this.scrollRemY = 0;
      this.doubleTap = pointerType === "touch" && this.lastTap &&
        nowMs - this.lastTap.time <= DOUBLE_TAP_MS && distance(pos, this.lastTap.pos) <= 16
          ? this.lastTap.norm : null;
      this.lastTap = null;
      return [];
    }

    // Stop at the first finger, never teleport to the new contact.
    const out = this.releaseDrag();
    const [a, b] = this.pair();
    this.twoFingerTap = this.pointers.size === 2 && this.mode === "idle" &&
      a.type === "touch" && b.type === "touch" && !this.dragArmed &&
      nowMs - this.downTimeMs <= TWO_FINGER_TAP_MS && distance(a, a.start) <= TWO_FINGER_SLOP;
    this.mode = "pinch";
    this.prevPinchDist = Math.max(12, distance(a, b));
    this.prevPinchMid = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
    return out;
  }

  private pair(): [Contact, Contact] {
    const contacts = this.pointers.values();
    return [contacts.next().value!, contacts.next().value!];
  }

  onDragHoldTimer(): boolean {
    if (this.pointers.size !== 1 || this.mode !== "idle" || !this.downNorm) return false;
    this.dragArmed = true;
    return true;
  }

  private pinch(rot: ScreenRotationDeg): DirectTouchOutput[] {
    if (this.pointers.size !== 2) return [];
    const [a, b] = this.pair();
    const dist = Math.max(12, distance(a, b));
    const mid = { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
    const anchor = this.prevPinchMid;
    if (this.twoFingerTap && Math.abs(dist - this.prevPinchDist) <= TWO_FINGER_SLOP &&
        distance(mid, anchor) <= TWO_FINGER_SLOP) return [];
    this.twoFingerTap = false;
    const delta = physicalDeltaToLogical(mid.x - anchor.x, mid.y - anchor.y, rot);
    const scaleFactor = dist / this.prevPinchDist;
    this.prevPinchDist = dist;
    this.prevPinchMid = mid;
    return [{ kind: "pinch_pan", scaleFactor, panDx: delta.dx, panDy: delta.dy, anchor }];
  }

  onPointerMove(
    pointerId: number,
    clientX: number,
    clientY: number,
    nowMs: number,
    rot: ScreenRotationDeg,
    zoom: number,
    naturalScroll: boolean,
    toNorm: NormResolver,
  ): DirectTouchOutput[] {
    const contact = this.pointers.get(pointerId);
    if (!contact) return [];
    const dx = clientX - contact.x;
    const dy = clientY - contact.y;
    const dtMs = Math.max(1, Math.round(nowMs - this.lastMoveMs));
    this.lastMoveMs = nowMs;
    contact.x = clientX;
    contact.y = clientY;
    const travel = distance(contact, contact.start);
    if (this.mode === "pinch") {
      if (travel > TWO_FINGER_SLOP) this.twoFingerTap = false;
      return this.pinch(rot);
    }
    if (!this.downNorm) return [];

    const out: DirectTouchOutput[] = [];
    if (this.mode === "idle") {
      if (nowMs - this.downTimeMs >= DIRECT_TOUCH_DRAG_HOLD_MS) this.dragArmed = true;
      // Compare displacement from the initial contact, never accumulated jitter.
      const drag = this.dragArmed || this.doubleTap !== null;
      if (travel < (drag ? DRAG_SLOP : SWIPE_SLOP)) return [];
      if (drag) {
        if (!toNorm(clientX, clientY)) return [];
        this.mode = "drag";
        out.push({ kind: "drag", phase: "start", normX: this.downNorm.x, normY: this.downNorm.y });
      } else if (zoom > 1.05) {
        this.mode = "pan";
      } else {
        this.mode = "scroll";
        out.push({ kind: "move_norm", normX: this.downNorm.x, normY: this.downNorm.y });
      }
    }
    if (this.mode === "drag") {
      const norm = toNorm(clientX, clientY);
      if (norm) {
        this.lastDrag = norm;
        out.push({ kind: "drag", phase: "move", normX: norm.x, normY: norm.y });
      }
    } else if (this.mode === "pan") {
      const delta = physicalDeltaToLogical(dx, dy, rot);
      out.push({ kind: "pinch_pan", scaleFactor: 1, panDx: delta.dx, panDy: delta.dy });
    } else if (this.mode === "scroll") {
      const delta = physicalDeltaToLogical(dx, dy, rot);
      const gain = naturalScroll ? 1.25 : -1.25;
      const exactX = delta.dx * gain + this.scrollRemX;
      const exactY = delta.dy * gain + this.scrollRemY;
      const sx = Math.trunc(exactX);
      const sy = Math.trunc(exactY);
      this.scrollRemX = exactX - sx;
      this.scrollRemY = exactY - sy;
      if (sx || sy) out.push({ kind: "scroll", dx: sx, dy: sy, dtMs });
    }
    return out;
  }

  onPointerUp(
    pointerId: number,
    clientX: number,
    clientY: number,
    cancelled: boolean,
    nowMs: number,
    toNorm: NormResolver,
  ): DirectTouchOutput[] {
    const contact = this.pointers.get(pointerId);
    if (!contact) return [];
    if (cancelled) return this.cancel();
    this.pointers.delete(pointerId);
    const travel = distance({ x: clientX, y: clientY }, contact.start);
    if (travel > TWO_FINGER_SLOP) this.twoFingerTap = false;
    if (this.pointers.size > 0) return [];

    const elapsed = nowMs - this.downTimeMs;
    const norm = this.downNorm;
    const mode = this.mode;
    this.mode = "idle";
    if (mode === "drag") return this.releaseDrag(toNorm(clientX, clientY));
    if (!norm) return [];
    if (mode === "pinch" && this.twoFingerTap && elapsed <= TWO_FINGER_TAP_MS) {
      return [{ kind: "tap", normX: norm.x, normY: norm.y, button: "right", clicks: 1 }];
    }
    if (mode !== "idle" || travel >= SWIPE_SLOP || !toNorm(clientX, clientY)) return [];
    if (contact.type !== "mouse" && (this.dragArmed || elapsed >= DIRECT_TOUCH_DRAG_HOLD_MS)) return [];

    const point = this.doubleTap ?? norm;
    if (!this.doubleTap && contact.type === "touch") {
      this.lastTap = { time: nowMs, pos: contact.start, norm };
    }
    return [{ kind: "tap", normX: point.x, normY: point.y, button: "left", clicks: this.doubleTap ? 2 : 1 }];
  }
}

interface ScreenPointerOptions {
  canvas: HTMLCanvasElement;
  trackpad: TouchpadGestureEngine;
  useTrackpad: () => boolean;
  toLogicalPoint: (x: number, y: number) => Point;
  toNorm: NormResolver;
  rotation: () => ScreenRotationDeg;
  zoom: () => number;
  emitDirect: (outputs: DirectTouchOutput[]) => void;
  emitMousePosition: (x: number, y: number) => void;
  emitTrackpad: (outputs: TouchpadGestureOutput[]) => void;
  preview: (point: Point | null, dragging: boolean) => void;
}

export function bindScreenPointers(options: ScreenPointerOptions): () => void {
  const { canvas, trackpad, toLogicalPoint, toNorm, emitDirect, emitTrackpad, preview } = options;
  const direct = new DirectTouchGestureEngine();
  // The OS already accelerates a physical mouse or Mac trackpad. Map its
  // visible position once per paint, even when the touch mode is relative.
  let mouseFrame: number | undefined;
  let mouseTarget: Point | null = null;
  let insideDesktop = false;
  function clearMouse(): void {
    if (mouseFrame !== undefined) window.cancelAnimationFrame(mouseFrame);
    mouseFrame = undefined;
    mouseTarget = null;
    insideDesktop = false;
  }
  function queueMouse(point: Point | null): void {
    mouseTarget = point;
    if (mouseFrame !== undefined || !point) return;
    mouseFrame = window.requestAnimationFrame(() => {
      mouseFrame = undefined;
      if (mouseTarget) options.emitMousePosition(mouseTarget.x, mouseTarget.y);
      mouseTarget = null;
    });
  }

  bindDesktopMouse(canvas, (button, event) => {
    clearMouse();
    const pos = toNorm(event.clientX, event.clientY);
    if (pos) emitDirect([{ kind: "tap", button, normX: pos.x, normY: pos.y, clicks: 1 }]);
  }, (dx, dy, event) => {
    const pos = toNorm(event.clientX, event.clientY);
    if (!pos || (!dx && !dy)) return;
    clearMouse();
    options.emitMousePosition(pos.x, pos.y);
    emitDirect([{ kind: "scroll", dx, dy, dtMs: 0 }]);
  });
  function exitDesktop(ev: PointerEvent): void {
    if (!insideDesktop) return;
    // Fast movements may skip the last CSS pixel entirely. Send the edge
    // once on crossing, but ignore subsequent moves within a black bar.
    const edge = toNorm(ev.clientX, ev.clientY, "exit");
    clearMouse();
    if (edge) options.emitMousePosition(edge.x, edge.y);
  }
  canvas.addEventListener("pointerleave", ev => {
    if (ev.pointerType === "mouse" && !ev.buttons) exitDesktop(ev);
  });
  let holdTimer: number | undefined;
  function clearHold(): void {
    window.clearTimeout(holdTimer);
    holdTimer = undefined;
  }

  const cancel = () => {
    clearMouse();
    clearHold();
    preview(null, false);
    emitDirect(direct.cancel());
    emitTrackpad(trackpad.cancel());
  };

  canvas.addEventListener("pointerdown", ev => {
    clearMouse();
    canvas.setPointerCapture(ev.pointerId);
    const ts = eventTimeMs(ev);
    if (ev.pointerType !== "mouse" && options.useTrackpad()) {
      const pos = toLogicalPoint(ev.clientX, ev.clientY);
      emitTrackpad(trackpad.onPointerDown(ev.pointerId, pos.x, pos.y, ts));
      return;
    }

    clearHold();
    preview(null, false);
    const { pointerId, clientX, clientY, pointerType } = ev;
    emitDirect(direct.onPointerDown(pointerId, clientX, clientY, pointerType, ts, toNorm));
    if (pointerType !== "mouse" && ev.isPrimary) {
      holdTimer = window.setTimeout(() => {
        holdTimer = undefined;
        if (direct.onDragHoldTimer()) {
          preview({ x: clientX, y: clientY }, false);
          navigator.vibrate?.(10);
        }
      }, DIRECT_TOUCH_DRAG_HOLD_MS);
    }
  });

  canvas.addEventListener("pointermove", ev => {
    const ts = eventTimeMs(ev);
    if (ev.pointerType === "mouse" && ev.buttons === 0) {
      const point = toNorm(ev.clientX, ev.clientY, "hover");
      if (!point) return exitDesktop(ev);
      insideDesktop = true;
      queueMouse(point);
      return;
    }
    if (ev.pointerType !== "mouse" && options.useTrackpad()) {
      const pos = toLogicalPoint(ev.clientX, ev.clientY);
      emitTrackpad(trackpad.onPointerMove(ev.pointerId, pos.x, pos.y, ts));
      return;
    }

    const outputs = direct.onPointerMove(
      ev.pointerId, ev.clientX, ev.clientY, ts, options.rotation(), options.zoom(),
      trackpad.getPreferences().naturalScroll, toNorm,
    );
    if (!outputs.length) return;
    clearHold();
    if (ev.pointerType === "mouse") {
      for (const item of outputs) {
        if (item.kind === "drag" && item.phase === "move") {
          queueMouse({ x: item.normX, y: item.normY });
        } else {
          emitDirect([item]);
        }
      }
      return;
    }
    emitDirect(outputs);
    if (outputs.some(o => o.kind === "drag" && o.phase === "move")) {
      preview({ x: ev.clientX, y: ev.clientY }, true);
    }
  });

  const end = (ev: PointerEvent, cancelled: boolean) => {
    const ts = eventTimeMs(ev);
    clearMouse();
    if (ev.pointerType !== "mouse" && options.useTrackpad()) {
      emitTrackpad(cancelled ? trackpad.onPointerCancel(ev.pointerId) : trackpad.onPointerUp(ev.pointerId, ts));
      return;
    }
    clearHold();
    preview(null, false);
    emitDirect(direct.onPointerUp(ev.pointerId, ev.clientX, ev.clientY, cancelled, ts, toNorm));
  };

  canvas.addEventListener("pointerup", ev => end(ev, false));
  canvas.addEventListener("pointercancel", ev => end(ev, true));
  canvas.addEventListener("lostpointercapture", ev => end(ev, true));
  return cancel;
}
