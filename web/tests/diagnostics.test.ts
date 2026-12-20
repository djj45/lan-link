import test from "node:test";
import assert from "node:assert/strict";
import { browserInfo } from "../src/capabilities/diagnostics.ts";
import { buildScreenSubscribeCommand, decodeScreenFrame, fitCanvasToSource, viewerProfile } from "../src/capabilities/screen.ts";

const safari = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/18.4 Safari/605.1.15";
const edge = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Chrome/135.0.0.0 Safari/537.36 Edg/135.0";

test("diagnostics only export the platform, coarse browser version and touch capability", () => {
  assert.deepEqual(browserInfo(safari + " token-secret", 0),
    { platform: "macOS", browser: "Safari", major: 18, touch: false });
  assert.equal(browserInfo(safari, 5).platform, "iPadOS");
  assert.equal(browserInfo(edge, 0).browser, "Edge");
  assert.equal(browserInfo("Android unknown build 888 #ticket=secret", 3).platform, "Android");
  assert.deepEqual(browserInfo("Some private device label 192.0.2.11", 0),
    { platform: "Other", browser: "Other", major: 0, touch: false });
});

test("desktop Safari can pipeline native frames without changing tablet and adaptive queues", () => {
  const mac = viewerProfile(safari, 0, true);
  const tablet = viewerProfile(safari, 5, true);
  const chrome = viewerProfile(edge, 0, true);
  assert.deepEqual(mac, { desktop: true, macSafari: true });
  assert.deepEqual(tablet, { desktop: false, macSafari: false });
  assert.deepEqual(chrome, { desktop: true, macSafari: false });
  assert.equal(viewerProfile(safari, 0, false).desktop, false);
  const vp = { width: 2880, height: 1806, stretch: false };
  const args = { preset: "native", display: "0", flow: "ack", vw: "2880", vh: "1806" };
  assert.deepEqual(buildScreenSubscribeCommand("1", "native", 0, vp, tablet).args, args);
  assert.deepEqual(buildScreenSubscribeCommand("1", "native", 0, vp, chrome).args,
    { ...args, cursor: "local", still: "png" });
  assert.deepEqual(buildScreenSubscribeCommand("1", "auto", 0, vp, mac).args,
    { ...args, cursor: "local", still: "png", motion: "1080", queue: "latest" });
  assert.deepEqual(buildScreenSubscribeCommand("1", "native", 0, vp, mac).args,
    { ...args, cursor: "local", still: "png", regions: "png", queue: "latest" });
  assert.deepEqual(buildScreenSubscribeCommand("1", "native", 0, vp, mac, true).args,
    { ...args, cursor: "local", still: "png", regions: "png" });
  assert.equal(buildScreenSubscribeCommand("1", "pixel", 0, vp, mac, true).args.queue, undefined);
  assert.equal(buildScreenSubscribeCommand("1", "auto", 0, vp, mac, true).args.queue, "latest");
  assert.equal(buildScreenSubscribeCommand("1", "balanced", 0, undefined, mac).args.still, undefined);
});

test("Retina backing stores match motion or still source and preserve black bars", () => {
  assert.deepEqual(fitCanvasToSource(2880, 1806, 1920, 1080), {width: 1920, height: 1204});
  assert.deepEqual(fitCanvasToSource(2880, 1806, 2880, 1620), {width: 2880, height: 1806});
  assert.deepEqual(fitCanvasToSource(2880, 1806, 3840, 2160), {width: 2880, height: 1806});
  const frame = decodeScreenFrame(Uint8Array.from([16, 0, 1, 1, 11, 64, 6, 84, 0, 0, 0, 9, 137, 80, 78, 71]));
  assert.equal(frame?.png, true);
  assert.equal(frame?.seq, 9);
  assert.equal(frame?.width, 2880);
  assert.equal(frame?.height, 1620);
});
