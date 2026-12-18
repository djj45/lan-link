export interface AcceleratedDelta {
  dx: number;
  dy: number;
}

/**
 * Applies a velocity-aware pointer acceleration curve so slow finger movements
 * stay pixel-accurate while fast flicks traverse wide desktop monitors smoothly.
 */
export function applyPointerAcceleration(
  rawDx: number,
  rawDy: number,
  dtMs: number,
  sensitivity = 1.0,
): AcceleratedDelta {
  const safeDt = Math.max(dtMs, 4);
  const distance = Math.hypot(rawDx, rawDy);
  const velocityPxPerMs = distance / safeDt;
  const gain = Math.min(3.2, 0.85 + velocityPxPerMs * 0.75) * sensitivity;

  return {
    dx: Math.round(rawDx * gain),
    dy: Math.round(rawDy * gain),
  };
}
