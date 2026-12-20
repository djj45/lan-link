import test from "node:test";
import assert from "node:assert/strict";
import { browserInfo, Diagnostics } from "../src/capabilities/diagnostics.ts";
import { buildScreenSubscribeCommand, decodeScreenFrame, fitCanvasToSource, ScreenDecoder, viewerProfile } from "../src/capabilities/screen.ts";

const safari = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/18.4 Safari/605.1.15";
const edge = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Chrome/135.0.0.0 Safari/537.36 Edg/135.0";

test("diagnostics only export the platform, coarse browser version and touch capability", () => {
  assert.deepEqual(browserInfo(safari + " token-secret", 0),
    { platform: "macOS", browser: "Safari", major: 18, touch: false });
  assert.equal(browserInfo(safari, 5).platform, "iPadOS");
  assert.equal(browserInfo(edge, 0).browser, "Edge");
  const desktopUA = "Mozilla/5.0 (X11; Linux x86_64) Chrome/159 Safari/537.36 Edg/159";
  assert.deepEqual(browserInfo(desktopUA, 5), { platform: "Android", browser: "Edge", major: 159, touch: true });
  for (const points of [0, 1]) assert.equal(browserInfo(desktopUA, points).platform, "Other");
  assert.equal(browserInfo("X11; CrOS x86_64", 5).platform, "Other");
  assert.equal(browserInfo("Android unknown build 888 #ticket=secret", 3).platform, "Android");
  assert.deepEqual(browserInfo("Some private device label 192.0.2.11", 0),
    { platform: "Other", browser: "Other", major: 0, touch: false });
});

test("all worker presets pipeline and touch requests lossless updates with a host cursor", () => {
  const mac = viewerProfile(safari, 0, true);
  const tablet = viewerProfile(safari, 5, true);
  const chrome = viewerProfile(edge, 0, true);
  assert.deepEqual(mac, { desktop: true, macSafari: true });
  assert.deepEqual(tablet, { desktop: false, macSafari: false });
  assert.deepEqual(chrome, { desktop: true, macSafari: false });
  assert.equal(viewerProfile(safari, 0, false).desktop, false);
  const vp = { width: 2880, height: 1806, stretch: false };
  const args = { preset: "native", display: "0", flow: "ack", vw: "2880", vh: "1806" };
  assert.deepEqual(buildScreenSubscribeCommand("1", "native", 0, vp, tablet).args,
    { ...args, still: "png", regions: "png" });
  assert.deepEqual(buildScreenSubscribeCommand("1", "pixel", 0, vp, tablet, true).args,
    { preset: "native", display: "0", flow: "ack", still: "png", regions: "png" });
  assert.deepEqual(buildScreenSubscribeCommand("1", "auto", 0, vp, tablet, true).args,
    { ...args, still: "png", motion: "1080" });
  assert.deepEqual(buildScreenSubscribeCommand("1", "native", 0, vp, chrome).args,
    { ...args, cursor: "local", still: "png" });
  assert.deepEqual(buildScreenSubscribeCommand("1", "auto", 0, vp, mac).args,
    { ...args, cursor: "local", still: "png", motion: "1080", queue: "latest" });
  assert.deepEqual(buildScreenSubscribeCommand("1", "native", 0, vp, mac).args,
    { ...args, cursor: "local", still: "png", regions: "png", queue: "latest" });
  assert.deepEqual(buildScreenSubscribeCommand("1", "native", 0, vp, mac, true).args,
    { ...args, cursor: "local", still: "png", regions: "png" });
  for (const preset of ["native", "pixel", "auto", "balanced", "hd", "eco"] as const) {
    const {args} = buildScreenSubscribeCommand("1", preset, 0, vp, mac, true);
    assert.equal(args.queue, undefined, preset);
    assert.equal(args.flow, "ack");
    assert.equal(buildScreenSubscribeCommand("2", preset, 0, vp, mac).args.queue, "latest");
    const touch = buildScreenSubscribeCommand("3", preset, 0, vp, tablet, true).args;
    assert.equal(touch.queue, undefined);
    assert.equal(touch.cursor, undefined);
    assert.equal(touch.flow, "ack");
  }
  assert.equal(buildScreenSubscribeCommand("1", "auto", 0, vp, chrome).args.queue, "latest");
  assert.equal(buildScreenSubscribeCommand("1", "auto", 0, vp, chrome, true).args.motion, "1080");
  assert.equal(buildScreenSubscribeCommand("1", "balanced", 0, undefined, mac).args.still, undefined);
});

test("diagnostics distinguish indexed motion, true-colour PNG and JPEG in transferred views", async () => {
  const types: Array<{ bytes: number; decryptMs: number } | undefined> = [];
  const stats = new Diagnostics();
  stats.decoded = (...args) => { types.push(args[6]); };
  const decoder = new ScreenDecoder(() => {}, async () => ({} as ImageBitmap), undefined, stats);
  for (const [flag, type] of [[1, 3], [1, 2], [0, 3]]) {
    // Large authenticated socket frames retain the original header before
    // their payload. The image offset must include the typed array offset.
    const packet = new Uint8Array(64).subarray(9);
    packet.set([16, 0, 1, flag, 7, 137, 4, 61, 0, 0, 0, 1]);
    packet[12 + 25] = type;
    decoder.push(packet, 3.25);
    await Promise.resolve();
  }
  assert.deepEqual(types, [{bytes: 55, decryptMs: 3.25}, undefined, undefined]);
});

test("indexed costs follow the decoded frame when the intermediate frame is dropped", async () => {
  const stats = new Diagnostics();
  const seen: Array<{ bytes: number; decryptMs: number } | undefined> = [];
  const counts: string[] = [];
  stats.decoded = (...args) => { seen.push(args[6]); };
  stats.count = key => { counts.push(key); };
  const decoder = new ScreenDecoder(() => {}, async () => ({} as ImageBitmap), undefined, stats);
  for (const seq of [1, 2, 3]) {
    const packet = new Uint8Array(64 + seq);
    packet.set([16, 0, 1, 1, 7, 137, 4, 61, 0, 0, 0, seq]);
    packet[12 + 25] = 3;
    decoder.push(packet, seq * 2);
  }
  await Promise.resolve();
  await Promise.resolve();
  assert.deepEqual(counts, ["skipped"]);
  assert.deepEqual(seen, [{bytes: 65, decryptMs: 2}, {bytes: 67, decryptMs: 6}]);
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
