export const POINTER_FRAME_BYTES = 9;

export const POINTER_OP = {
  MOVE: 0x01,
  SCROLL: 0x02,
  ABSOLUTE: 0x03,
} as const;

export type PointerOpCode = (typeof POINTER_OP)[keyof typeof POINTER_OP];

export function absoluteAxis(norm: number): number {
  if (!Number.isFinite(norm)) throw new RangeError("Invalid absolute pointer coordinate");
  return Math.round(Math.max(0, Math.min(1, norm)) * 32767);
}

export interface PointerFrameSample {
  op: PointerOpCode;
  dx: number;
  dy: number;
  dtMs: number;
}

export interface CommandEnvelope {
  id: string;
  cap: string;
  action: string;
  args: Record<string, string>;
}

function clampInt16(value: number): number {
  const rounded = Math.round(value);
  return Math.max(-32768, Math.min(32767, rounded));
}

export function encodePointerFrame(sample: PointerFrameSample): Uint8Array {
  const buffer = new ArrayBuffer(POINTER_FRAME_BYTES);
  const view = new DataView(buffer);
  view.setUint8(0, sample.op);
  view.setInt16(1, clampInt16(sample.dx), false);
  view.setInt16(3, clampInt16(sample.dy), false);
  view.setUint32(5, Math.max(0, Math.round(sample.dtMs)) >>> 0, false);
  return new Uint8Array(buffer);
}

export function decodePointerFrame(bytes: Uint8Array): PointerFrameSample {
  if (bytes.byteLength !== POINTER_FRAME_BYTES) {
    throw new RangeError(`Expected ${POINTER_FRAME_BYTES} bytes, got ${bytes.byteLength}`);
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const op = view.getUint8(0);
  if (op !== POINTER_OP.MOVE && op !== POINTER_OP.SCROLL && op !== POINTER_OP.ABSOLUTE) {
    throw new Error(`Unknown pointer opcode: ${op}`);
  }
  if (op === POINTER_OP.ABSOLUTE && (view.getInt16(1, false) < 0 || view.getInt16(3, false) < 0)) {
    throw new RangeError("Invalid absolute pointer position");
  }
  return {
    op,
    dx: view.getInt16(1, false),
    dy: view.getInt16(3, false),
    dtMs: view.getUint32(5, false),
  };
}

export function createCommand(
  id: string,
  cap: string,
  action: string,
  args: Record<string, string> = {},
): CommandEnvelope {
  return { id, cap, action, args };
}
