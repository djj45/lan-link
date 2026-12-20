import test from "node:test";
import assert from "node:assert/strict";
import {
  buildScreenSubscribeCommand, decodeScreenFrame, desktopZoomViewport, ScreenViewportTransform, snapRectToDevicePixels,
  supportsNativeZoomFilter,
} from "../src/capabilities/screen.ts";
import { detailRect, useDetail, visibleDetail } from "../src/capabilities/screen_detail.ts";
import { ScreenSurface } from "../src/capabilities/screen_surface.ts";
import { Magnifier } from "../src/capabilities/screen_magnifier.ts";

const layout = {x:1360, y:728, width:1120, height:704, previewWidth:480, previewHeight:270};
const rect = {left:-4320, top:-2337, width:11520, height:6480};

function packet(png = true) {
  // Include an offset so all DataView accesses and image slices must be relative.
  const bytes = new Uint8Array(64).subarray(7);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
  bytes.set([16, 0, 1, png ? 5 : 4]);
  view.setUint16(4, 3840);
  view.setUint16(6, 2160);
  view.setUint32(8, 42);
  Object.values(layout).forEach((n, i) => view.setUint16(12 + i * 2,n));
  if (png) {
    bytes.set([137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82],24);
    view.setUint32(40,1120);
    view.setUint32(44,974);
  } else {
    bytes.set([255,216,255,224,0,4,0,0,255,192,0,17,8],24);
    view.setUint16(37,974);
    view.setUint16(39,1120);
  }
  return bytes;
}

test("Retina pinch requests outward-rounded bounds without changing the inverse mouse transform", () => {
  const view = new ScreenViewportTransform();
  const bounds = () => view.computeImageRect(1440,903,3840,2160);
  assert.equal(visibleDetail(bounds(),1440,903), undefined);
  view.applyPinchAndPan(4,0,0,1440,903,3840,2160);
  assert.deepEqual(snapRectToDevicePixels(bounds(),1440,903,2880,1806),rect);
  assert.equal(visibleDetail(bounds(),1440,903),"3750,3606,6250,6394");
  assert.deepEqual(detailRect(layout,rect,3840,2160),{left:-240,top:-153,width:3360,height:2112});
  assert.deepEqual(view.clientToNormalized(720,451.5,1440,903,3840,2160),{x:0.5,y:0.5});
  view.applyPinchAndPan(1,9000,-9000,1440,903,3840,2160);
  assert.equal(visibleDetail(bounds(),1440,903),"0,7212,2500,10000");
  assert.equal(visibleDetail({...rect,left:Number.NaN},1440,903),undefined);
  assert.equal(visibleDetail({...rect,width:0},1440,903),undefined);
  assert.equal(visibleDetail({...rect,left:1441},1440,903),undefined);
});

test("intermediate Retina zoom can use a bounded crop while smaller windows keep exact device pixels", () => {
  const view = new ScreenViewportTransform();
  view.zoom = 1.49;
  assert.equal(useDetail(view.zoom,4291,2414),true);
  assert.equal(useDetail(view.zoom,2874,1617),false);
  assert.equal(useDetail(1.01,4250,2200),false);
  assert.equal(useDetail(2,3200,1800),true);
  const bounds = view.computeImageRect(1440,903,3840,2160);
  assert.equal(visibleDetail(bounds,1440,903), "1644,1259,8356,8741");
});

test("Retina chooses a bounded crop at 130% and excludes the window's unused black bars", () => {
  const view = new ScreenViewportTransform();
  const full = {width:2880,height:1806};
  const win = {width:2828,height:1085};
  const at = (size: typeof full, zoom: number) => {
    view.zoom = zoom;
    const rect = view.computeImageRect(size.width/2, size.height/2, 3840, 2160);
    return desktopZoomViewport(rect, size.width/2, size.height/2, size, view.zoom);
  };
  assert.equal(at(full,1.05)?.width,3024);
  assert.equal(at(full,1.29)?.detail,undefined);
  assert.equal(at(full,1.30)?.detail,"1153,712,8847,9288");
  for (const zoom of [1.36,1.43,1.44,1.49,1.8,1.99,2,3,4]) assert.ok(at(full,zoom)?.detail, "zoom "+zoom);
  // 2828 x 1.49 exceeds 4096 but the projected image itself is only 2874 pixels across.
  assert.deepEqual(at(win,1.49), {width:2874,height:1617,stretch:false});
  assert.ok(at(win,1.95)?.detail);
});

test("native viewers request a crop without downscaling first and keep their cursor policy", () => {
  const vp = {width:2880,height:1806,stretch:false,detail:"3750,3606,6250,6394"};
  const mac = {desktop:true,macSafari:true};
  for (const viewer of [mac,{...mac,macSafari:false},{desktop:false,macSafari:false}]) {
    const args = buildScreenSubscribeCommand("1","native",0,vp,viewer,true).args;
    assert.equal(args.detail,vp.detail);
    assert.equal(args.vw,undefined);
    assert.equal(args.vh,undefined);
    assert.equal(args.flow,"ack");
    assert.equal(args.cursor, viewer.desktop ? "local" : undefined);
    assert.equal(args.still,"png");
  }
  for (const quality of ["pixel","hd","auto","balanced","eco"] as const) {
    assert.equal(buildScreenSubscribeCommand("2",quality,0,vp,mac).args.detail,undefined);
  }
  assert.equal(buildScreenSubscribeCommand("3","native",0,vp).args.detail,undefined);
});

test("the packed JPEG or PNG must have the declared dimensions and fit the original desktop", () => {
  for (const png of [true,false]) {
    const bytes = packet(png);
    const frame = decodeScreenFrame(bytes)!;
    assert.deepEqual(frame.detail,layout);
    assert.deepEqual(frame.jpegBytes,bytes.subarray(24));
    assert.equal(frame.width,3840);
    assert.equal(frame.height,2160);
    assert.equal(!!frame.png,png);
    assert.equal(frame.region,undefined);
    for (let n=0;n<(png?48:51);n++) assert.equal(decodeScreenFrame(bytes.subarray(0,n)),null);
    for (const index of [3,4,6,12,14,16,18,20,22,24,...(png?[36,40,47]:[28,33,37,39])]) {
      const copy = bytes.slice();
      copy[index] ^= 255;
      assert.equal(decodeScreenFrame(copy),null,"invalid header at "+index);
    }
  }
});

test("a failed decode or a stray region cannot overwrite the current detail image", () => {
  const surface = new ScreenSurface();
  const closed: number[] = [];
  const image = (id: number, width: number, height: number) =>
    ({width, height, close() {closed.push(id);}}) as ImageBitmap;
  const frame = decodeScreenFrame(packet())!;
  const first = image(1,1120,974);
  surface.apply(frame,first);
  assert.throws(()=>surface.apply(frame,image(2,1120,973)),/invalid_detail_dimensions/);
  const region = {base:42,x:0,y:0,width:40,height:40};
  assert.throws(()=>surface.apply({...frame,detail:undefined,region},image(3,40,40)),/missing_screen_reference/);
  assert.equal(surface.image,first);
  assert.deepEqual(surface.detail,layout);
  surface.apply({...frame,detail:undefined},image(4,3840,2160));
  assert.equal(surface.detail,undefined);
  surface.clear();
  assert.deepEqual(closed,[2,3,1,4]);
});

test("a pan beyond the guard band fills exposed desktop from this frame and keeps 1:1 unchanged", () => {
  const draws: unknown[][] = [];
  const ctx = {drawImage: (...args: unknown[])=>draws.push(args)} as unknown as CanvasRenderingContext2D;
  const bitmap = {} as ImageBitmap;
  const m = new Magnifier(()=>{});
  const r = {left:-1600,top:-800,width:3840,height:2160};
  m.draw(ctx,bitmap,r,1440,903,3840,2160,layout);
  assert.deepEqual(draws,[
    [bitmap,0,704,480,270,-1600,-800,3840,2160],
    [bitmap,0,0,1120,704,-240,-72,1120,704],
  ]);
  m.draw(ctx,bitmap,r,1440,903,3840,2160);
  assert.deepEqual(draws[2],[bitmap,-1600,-800,3840,2160]);
  assert.equal(m.mode,"normal");
});

test("macOS and Windows native streams both enable sharp zoom magnification while fixed presets do not", () => {
  assert.equal(supportsNativeZoomFilter("macos", "native"), true);
  assert.equal(supportsNativeZoomFilter("windows", "native"), true);
  for (const quality of ["pixel", "auto", "hd", "balanced", "eco"] as const) {
    assert.equal(supportsNativeZoomFilter("macos", quality), false);
    assert.equal(supportsNativeZoomFilter("windows", quality), false);
  }
  assert.equal(supportsNativeZoomFilter(undefined, "native"), false);
});
