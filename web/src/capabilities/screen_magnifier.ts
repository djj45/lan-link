import type { ContainedRect, ScreenRotationDeg } from "./screen.ts";
import { detailRect, type DetailLayout } from "./screen_detail.ts";

// A larger drawImage can still be bilinear at "high" quality. Interpolate
// from source pixels only, and restrict contrast correction to the four
// surrounding colours so small dark type gets no overshoot or bright halo.
const vertex = `#version 300 es
void main() {
  vec2 p = vec2(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0);
  gl_Position = vec4(p, 0., 1.);
}`;
const fragment = `#version 300 es
precision highp float;
uniform highp sampler2D source;
uniform vec2 crop;
uniform vec2 preview;
uniform vec4 desktop;
uniform vec2 origin;
uniform vec2 stepSize;
uniform vec2 viewport;
uniform int rotation;
out vec4 pixel;

vec3 sampleAt(vec2 p) {
  vec2 uv = (clamp(p, vec2(0.), crop - 1.) + 0.5) / vec2(textureSize(source,0));
  return texture(source, uv).rgb;
}
void main() {
  // Invert the same quarter turn as the input canvas. The overlay and
  // the local drag magnifier always stay in physical screen orientation.
  vec2 point = vec2(gl_FragCoord.x, viewport.y - gl_FragCoord.y);
  if (rotation == 90) point = viewport - gl_FragCoord.yx;
  else if (rotation == 270) point = gl_FragCoord.yx;
  vec2 pos = origin + point * stepSize - 0.5;
  // Panning can reveal pixels outside this crop before a new one arrives.
  // Keep the same filter on the overlap and fill only the newly exposed strip.
  vec2 local = pos + 0.5;
  if (any(lessThan(local,vec2(0.))) || any(greaterThanEqual(local,crop))) {
    vec2 world = desktop.xy + local;
    if (any(lessThan(world,vec2(0.))) || any(greaterThanEqual(world,desktop.zw)) || preview.x == 0.) {
      pixel = vec4(6.,8.,12.,255.) / 255.;
      return;
    }
    vec2 overview = world * preview / desktop.zw;
    vec2 uv = clamp(overview,vec2(0.5),preview - 0.5) + vec2(0.,crop.y);
    pixel = textureLod(source,uv / vec2(textureSize(source,0)),0.);
    return;
  }
  vec2 base = floor(pos);
  vec2 f = fract(pos);
  vec2 dx = vec2(1., 0.), dy = vec2(0., 1.);
  vec3 a = sampleAt(base), b = sampleAt(base+dx);
  vec3 c = sampleAt(base+dy), d = sampleAt(base+dx+dy);
  vec3 low = min(min(a,b),min(c,d));
  vec3 high = max(max(a,b),max(c,d));
  vec3 luma = vec3(0.299,0.587,0.114);
  // A shared desktop may have more pixels than the tablet. Widen the
  // sample footprint towards a 2x2 box as the reduction approaches 2:1.
  if (max(stepSize.x,stepSize.y) > 1.) {
    vec2 halfSpan = max(stepSize - 1., vec2(0.)) * 0.5;
    vec2 diag = vec2(halfSpan.x, -halfSpan.y);
    vec3 avg = (sampleAt(pos-halfSpan) + sampleAt(pos+halfSpan)
              + sampleAt(pos-diag) + sampleAt(pos+diag)) * 0.25;
    vec3 centre = sampleAt(pos);
    float edge = clamp(dot(centre-avg,luma)*0.35,-0.06,0.06);
    pixel = vec4(clamp(avg+edge,low,high),1.);
    return;
  }
  float contrast = smoothstep(0.04,0.40,dot(high-low,luma));
  // Favour the diagonal with similar end points to preserve slanted strokes.
  float e1 = abs(dot(a-d,luma)), e2 = abs(dot(b-c,luma));
  float slope = (e2-e1)/(0.16+e1+e2);
  vec2 t = mix(f,smoothstep(vec2(0.),vec2(1.),f),0.74*contrast*(1.0-abs(slope)));
  vec3 value = mix(mix(a,b,t.x),mix(c,d,t.x),t.y);
  float y = slope > 0.0 ? t.y : 1.0-t.y;
  value += (a+d-b-c) * (min(t.x,y)-t.x*y) * slope * 0.72;
  vec2 p = base+t;
  vec3 around = (sampleAt(p-dx)+sampleAt(p+dx)+sampleAt(p-dy)+sampleAt(p+dy))*0.25;
  float sharp = clamp(dot(value-around,luma)*0.77,-0.12,0.12);
  pixel = vec4(clamp(value+contrast*sharp,low,high),1.);
}`;

type Image = ImageBitmap | HTMLCanvasElement;

function createFilter(onLost: () => void) {
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = 1;
  const gl = canvas.getContext("webgl2", {
    alpha: false, depth: false, stencil: false, antialias: false,
    // Keep the latest frame available to the small, local drag preview.
    preserveDrawingBuffer: true, failIfMajorPerformanceCaveat: true, powerPreference: "low-power",
  });
  if (!gl) return;
  canvas.className = "screen-detail";
  canvas.setAttribute("aria-hidden", "true");
  const program = gl.createProgram();
  const texture = gl.createTexture();
  if (!program || !texture) return;
  for (const [type, code] of [[gl.VERTEX_SHADER,vertex],[gl.FRAGMENT_SHADER,fragment]] as const) {
    const shader = gl.createShader(type);
    if (!shader) return;
    gl.shaderSource(shader,code);
    gl.compileShader(shader);
    gl.attachShader(program,shader);
    gl.deleteShader(shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program,gl.LINK_STATUS)) return;
  gl.useProgram(program);
  gl.bindTexture(gl.TEXTURE_2D,texture);
  gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_WRAP_S,gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_WRAP_T,gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MIN_FILTER,gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D,gl.TEXTURE_MAG_FILTER,gl.LINEAR);
  gl.disable(gl.DITHER);
  const uniform = (name: string) => gl.getUniformLocation(program, name);
  const crop = uniform("crop"), origin = uniform("origin"), step = uniform("stepSize");
  const viewport = uniform("viewport"), rotation = uniform("rotation");
  const desktop = uniform("desktop"), preview = uniform("preview");
  const max = Math.min(gl.getParameter(gl.MAX_TEXTURE_SIZE),gl.getParameter(gl.MAX_RENDERBUFFER_SIZE));
  let last: Image | undefined;
  const releaseImage = () => {
    last = undefined;
    canvas.remove();
    canvas.width = canvas.height = 1;
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
  };
  // Exercise the pipeline on one blank pixel while idle. The first real
  // pinch then needs only the normal texture upload and viewport change.
  releaseImage();
  gl.viewport(0, 0, 1, 1);
  gl.uniform2f(crop, 1, 1);
  gl.drawArrays(gl.TRIANGLES, 0, 3);
  gl.flush();
  canvas.addEventListener("webglcontextlost", onLost);
  return {
    canvas, releaseImage,
    draw(image: Image, area: ContainedRect, vw: number, vh: number, fw: number, fh: number, detail: DetailLayout, rot: ScreenRotationDeg) {
      if (gl.isContextLost() || Math.max(image.width,image.height,vw,vh) > max) return false;
      const width = rot ? vh : vw, height = rot ? vw : vh;
      if (canvas.width !== width || canvas.height !== height) {
        canvas.width = width;
        canvas.height = height;
        gl.viewport(0,0,width,height);
      }
      // Region updates mutate the same source canvas between draws.
      if (image !== last || "getContext" in image) {
        gl.texImage2D(gl.TEXTURE_2D,0,gl.RGBA,gl.RGBA,gl.UNSIGNED_BYTE,image);
        last = image;
      }
      const sx = detail.width / area.width, sy = detail.height / area.height;
      gl.uniform2f(crop,detail.width,detail.height);
      gl.uniform2f(preview,detail.previewWidth,detail.previewHeight);
      gl.uniform4f(desktop,detail.x,detail.y,fw,fh);
      gl.uniform2f(origin,-area.left*sx,-area.top*sy);
      gl.uniform2f(step,sx,sy);
      gl.uniform2f(viewport,vw,vh);
      gl.uniform1i(rotation,rot);
      gl.drawArrays(gl.TRIANGLES,0,3);
      if (gl.getError() !== gl.NO_ERROR || gl.isContextLost()) return false;
      return gl.drawingBufferWidth === width && gl.drawingBufferHeight === height;
    },
    dispose() {
      canvas.removeEventListener("webglcontextlost", onLost);
      canvas.remove();
      last = undefined;
      gl.deleteTexture(texture);
      gl.deleteProgram(program);
      canvas.width = canvas.height = 1;
      gl.getExtension("WEBGL_lose_context")?.loseContext();
    },
  };
}

export class Magnifier {
  mode: "normal" | "sharp" | "crisp" | "smooth" = "normal";
  private stage?: CanvasRenderingContext2D;
  private staged?: Image;
  private filter?: ReturnType<typeof createFilter>;
  private unavailable = false;
  private slow = 0;
  private timer?: number;
  private lastDraw = 0;
  setupMs = 0;

  private readonly onLost = () => {
    this.unavailable = true;
    this.invalidate();
  };
  private readonly invalidate: () => void;

  constructor(invalidate: () => void) {
    this.invalidate = invalidate;
  }

  get layer() { return this.mode === "sharp" ? this.filter?.canvas : undefined; }

  // Creating a WebGL context can stall Safari for hundreds of milliseconds.
  // Do that once, after a quiet period, never in a gesture or frame callback.
  prepare(): void {
    if (this.timer !== undefined || this.filter || this.unavailable) return;
    const deadline = performance.now() + 1500;
    const initialize = () => {
      this.timer = undefined;
      if (document.hidden || this.unavailable) return;
      // A continuous stream may never go idle. Once a zoom actually needs
      // the filter, bound the wait so it can still become sharp mid-scroll.
      if (performance.now() - this.lastDraw < 180 && (this.mode === "normal" || performance.now() < deadline)) {
        this.timer = window.setTimeout(initialize, 200);
        return;
      }
      const start = performance.now();
      try {
        this.filter = createFilter(this.onLost);
      } catch { /* WebGL is optional. */ }
      this.setupMs = Math.round(performance.now() - start);
      this.unavailable = !this.filter;
      if (this.filter && this.mode !== "normal") this.invalidate();
    };
    this.timer = window.setTimeout(initialize, 350);
  }

  private releaseStage(): void {
    if (this.stage) this.stage.canvas.width = this.stage.canvas.height = 1;
    this.stage = this.staged = undefined;
  }

  clear(): void {
    if (this.timer !== undefined) window.clearTimeout(this.timer);
    this.timer = undefined;
    this.releaseStage();
    this.filter?.dispose();
    this.filter = undefined;
    this.slow = 0;
    this.mode = "normal";
  }

  draw(ctx: CanvasRenderingContext2D, image: Image, rect: ContainedRect,
    vw: number, vh: number, fw: number, fh: number, detail?: DetailLayout, rot: ScreenRotationDeg = 0,
    filterFull = false): void {
    if (this.timer !== undefined) this.lastDraw = performance.now();
    // The gesture moves locally before the host can deliver the new crop.
    // Treat the previous complete frame as a texture with no overview.
    // Preserve true 1:1 pixels. Let the browser resample reductions beyond
    // the filter's two-pixel footprint and very large backing stores.
    const resample = (rect.width !== fw || rect.height !== fh) && vw * vh <= 10_000_000 &&
      rect.width * 2 >= fw && rect.height * 2 >= fh;
    if (!detail && !(filterFull && resample)) {
      // Erase desktop pixels but keep the compiled program until the screen
      // session ends. Pinching back and forth should not recreate WebGL.
      if (this.mode !== "normal") {
        this.releaseStage();
        this.filter?.releaseImage();
        this.slow = 0;
      }
      this.mode = "normal";
      ctx.drawImage(image,rect.left,rect.top,rect.width,rect.height);
      return;
    }
    const layout = detail ?? {x:0, y:0, width:fw, height:fh, previewWidth:0, previewHeight:0};
    const area = detail ? detailRect(detail,rect,fw,fh) : rect;
    const covers = (r: ContainedRect) =>
      r.left <= 0 && r.top <= 0 && r.left + r.width >= vw && r.top + r.height >= vh;
    if (resample && !this.filter) this.prepare();
    if (resample && this.filter && !this.unavailable) {
      const started = performance.now();
      try {
        if (this.filter.draw(image, area, vw, vh, fw, fh, layout, rot)) {
          this.releaseStage();
          // Present directly. Copying WebGL back into the 2D canvas makes
          // WebKit wait for every Retina-sized frame to finish on the GPU.
          const layer = this.filter.canvas;
          if (!layer.isConnected) {
            ctx.canvas.after(layer);
            ctx.clearRect(0, 0, vw, vh);
          }
          this.mode = "sharp";
          this.slow = performance.now()-started > 24 ? this.slow+1 : 0;
          if (this.slow < 3) return;
        }
      } catch { /* GPU disabled or lost. The original crop is still available. */ }
      this.clear();
      this.unavailable = true;
    }
    if (this.filter && this.unavailable) this.clear();
    this.filter?.canvas.remove();
    this.mode = "smooth";
    if (detail && !covers(area)) {
      // During a pinch or a pan the old crop can leave the viewport.
      // Fill exposed edges with the overview from the same capture.
      ctx.imageSmoothingQuality = "low";
      ctx.drawImage(image,0,detail.height,detail.previewWidth,detail.previewHeight,
        rect.left,rect.top,rect.width,rect.height);
    }
    // Low quality is bilinear on enlargement. At high zoom a 2x nearest
    // pass first narrows the blur without requiring WebGL or pixel readback.
    const {width, height} = layout;
    if (area.width >= width * 2.4 && width * height <= 2_000_000) {
      const stage = this.stage ??= document.createElement("canvas").getContext("2d", {alpha: false}) ?? undefined;
      if (stage) {
        if (this.staged !== image || "getContext" in image) {
          if (stage.canvas.width !== 2*width || stage.canvas.height !== 2*height) {
            stage.canvas.width = 2*width;
            stage.canvas.height = 2*height;
          }
          stage.imageSmoothingEnabled = false;
          stage.drawImage(image, 0, 0, width, height, 0, 0, 2*width, 2*height);
          this.staged = image;
        }
        this.mode = "crisp";
        ctx.imageSmoothingQuality = "low";
        ctx.drawImage(stage.canvas, area.left, area.top, area.width, area.height);
        return;
      }
    }
    ctx.drawImage(image, 0, 0, width, height, area.left, area.top, area.width, area.height);
  }
}
