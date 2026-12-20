const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const { headlessChromium } = require("./lan-browser.cjs");
const webkit = !!process.env.LAN_CONTROL_TEST_WEBKIT;

async function preview(page, name) {
  if (!process.env.LAN_CONTROL_TEST_PREVIEW) return;
  const path = require("node:path");
  await page.screenshot({path: path.join(process.env.LAN_CONTROL_TEST_PREVIEW, name + ".png")});
}

async function report(page) {
  const [download] = await Promise.all([
    page.waitForEvent("download"), page.locator("#diag-download").click(),
  ]);
  assert.ok(/^LAN-Control-.*\.json$/.test(download.suggestedFilename()));
  const raw = await fs.readFile(await download.path(), "utf8");
  assert.doesNotMatch(raw, /ticket|masterKey|deviceId|password|secret-value|127\.0\.0|blob:|#|https?:|Mozilla|AppleWebKit|fingerprint|clipboard/iu);
  return JSON.parse(raw);
}

async function verifyDesktopZoom(page) {
  const canvas = page.locator("#screen-canvas");
  const quality = page.locator("#btn-float-quality");
  const reset = page.locator("#btn-float-zoom-reset");
  const previous = await quality.textContent();
  await page.locator("#btn-exit-fullscreen").click();
  await page.waitForFunction(() => !document.fullscreenElement && !document.webkitFullscreenElement);
  await page.setViewportSize({ width: 1050, height: 650 });
  await page.locator("#btn-screen-fullscreen").click();
  await page.locator("#btn-float-menu-toggle").click();
  await page.waitForFunction(() => document.querySelector("#screen-canvas").width === 2100);
  const wheel = (fields) => canvas.evaluate((el, fields) => !el.dispatchEvent(new WheelEvent("wheel", {
    clientX: 262, clientY: 325, bubbles: true, cancelable: true, ...fields,
  })), fields);
  const gesture = (name, scale) => canvas.evaluate((el, [name, scale]) => {
    const event = new Event(name, { bubbles: true, cancelable: true });
    Object.assign(event, { clientX: 262, clientY: 325, scale });
    return !el.dispatchEvent(event);
  }, [name, scale]);
  const atZoom = percent => page.waitForFunction(percent =>
    document.getElementById("btn-float-zoom-reset").textContent.startsWith(percent + "%"), percent);

  // Pinch is local in both touch modes. Ordinary wheel is still remote.
  assert.equal(await wheel({ctrlKey: true, deltaY: -100 * Math.log(2)}), true);
  await atZoom(200);
  assert.equal(await wheel({metaKey: true, deltaY: 1}), false);
  assert.equal(await wheel({ctrlKey: true, deltaY: 100 * Math.log(2)}), true);
  await page.waitForFunction(() => !document.getElementById("btn-float-zoom-reset").textContent.includes("%"));
  await page.locator("#btn-float-mode").click();
  assert.ok(await gesture("gesturestart", 1));
  assert.ok(await gesture("gesturechange", 1.25));
  assert.ok(await wheel({ctrlKey: true, deltaY: -46}));
  assert.ok(await gesture("gesturechange", 1.5));
  assert.ok(await gesture("gestureend", 1.5));
  await atZoom(150);
  await reset.click();
  assert.ok(await wheel({deltaY: 48}));
  assert.deepEqual(await canvas.evaluate(el => {
    const {x,y,width,height} = el.getBoundingClientRect();
    return [x,y,width,height];
  }), [0,0,1050,650]);

  await quality.click();
  await page.locator('[data-quality="pixel"]').click();
  await atZoom(133);
  // The source has a sharp 100-pixel-wide blue block at source x=650.
  // A 2800px PNG in a 2100px backing store must crop exactly 350px per side.
  const block = () => canvas.evaluate(el => {
    const ctx = el.getContext("2d");
    const px = ctx.getImageData(0, el.height / 2 - 24, el.width, 1).data;
    const found = [];
    for (let i = 0; i < px.length; i += 4) {
      if (px[i] === 35 && px[i + 1] === 74 && px[i + 2] === 182) found.push(i / 4);
    }
    return [found[0], found.length, ctx.imageSmoothingEnabled];
  });
  assert.deepEqual(await block(), [300, 100, false]);
  await preview(page, "pixel-zoom");
  assert.ok(await wheel({altKey: true, deltaX: 40}));
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  assert.deepEqual(await block(), [220, 100, false]);
  await reset.click();
  assert.equal(await quality.textContent(), previous);
  await quality.click();
  await page.locator('[data-quality="pixel"]').click();
  await atZoom(133);
  await gesture("gesturestart", 1);
  await gesture("gesturechange", 1.2);
  await gesture("gesturechange", 1.5);
  await gesture("gestureend", 1.5);
  await atZoom(200);
  await reset.click();
}

async function run() {
  const origin = process.argv[2];
  assert.equal(new URL(origin).hostname, "127.0.0.1");
  const browser = webkit ? await require("playwright").webkit.launch({ headless: true }) : await headlessChromium();
  try {
    const page = await browser.newPage({
      viewport: { width: 1440, height: 903 }, deviceScaleFactor: 2,
      userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 " +
        (webkit ? "Version/18.2 Safari/605.1.15" : "Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0"),
    });
    page.setDefaultTimeout(8500);
    // The Windows test machine may itself have a 10-point touch panel.
    await page.addInitScript(() => Object.defineProperty(navigator, "maxTouchPoints", { get: () => 0 }));
    const errors = [];
    page.on("pageerror", e => errors.push(e.name));
    await page.goto(origin + "/host");
    await page.locator("#qr-box svg").waitFor();
    const qr = new URL(await page.locator("#pairing-url").textContent());
    await page.goto(origin + "/?join=1&secret-value=test" + qr.hash);
    await page.getByText("已加密连接", { exact: true }).waitFor();
    await page.locator('[data-panel="screen"]').click();
    await page.locator("#btn-exit-fullscreen").waitFor();
    const canvas = page.locator("#screen-canvas");
    await page.waitForFunction(() => {
      const c = document.querySelector("#screen-canvas");
      return c.width > 2700 && c.clientWidth === innerWidth && c.clientHeight === innerHeight;
    });
    if (!webkit) {
      const data = await page.evaluate(() => ({
        enabled: document.fullscreenEnabled, native: !!document.fullscreenElement,
        retry: !document.querySelector("#btn-retry-fullscreen").classList.contains("hidden"),
        fine: matchMedia("(pointer: fine)").matches, maxTouch: navigator.maxTouchPoints,
      }));
      assert.ok(data.native, JSON.stringify(data));
    }
    const box = await canvas.boundingBox();
    const midY = box.y + box.height / 2;
    const bottom = midY + box.width * 9 / 32;
    await page.mouse.move(360, midY);
    await page.waitForTimeout(90);
    await page.locator("#btn-float-menu-toggle").click();
    await page.locator("#btn-float-mode").click();
    await preview(page, "desktop");
    await page.mouse.move(720, midY);
    await page.mouse.move(720, bottom - 1);
    await page.waitForTimeout(90);
    await page.mouse.move(720, bottom + 12);
    await page.mouse.click(1080, midY, { button: "right" });
    await page.mouse.move(360, midY);
    await page.mouse.down();
    await page.mouse.move(540, midY, { steps: 3 });
    await page.waitForTimeout(85);
    await page.mouse.move(720, midY, { steps: 3 });
    await page.mouse.up();
    await page.waitForTimeout(100);
    await page.locator("#screen-float-menu [data-diagnostics]").click();
    await page.locator("#diag-mark").click();
    await preview(page, "diagnostics");
    const log = await report(page);
    assert.equal(log.platform, "macOS");
    assert.equal(log.browser, webkit ? "Safari" : "Edge");
    assert.ok(log.events.some(e => e.event === "fullscreen_request"));
    assert.ok(log.events.some(e => e.event === "mark"));
    assert.ok(log.samples.some(s => s.absolute && s.bottomEdge), JSON.stringify(log.samples));
    assert.match(log.webBuild, /^[0-9a-f]{10}$/);
    assert.ok(log.samples.some(s => s.png > 0 && s.painted > 0));
    assert.ok(log.samples.some(s => s.quality === "native" && s.painted > 0));
    const sample = log.samples.find(s => s.painted > 0);
    assert.equal(sample.wasm, "simd");
    const host = process.platform === "darwin" ? "macos" : process.platform === "win32" ? "windows" : "unknown";
    assert.equal(sample.hostPlatform, host);
    assert.ok(log.samples.some(s => s.painted && s.quality === "native" &&
      s.requestedViewport?.[0] === 2880 && s.requestedViewport[1] === 1806));
    assert.equal(sample.frameThread, "worker");
    assert.equal(sample.decodeThread, "worker");
    await page.locator("#diag-pause").click();
    await page.locator("#diag-clear").click();
    assert.deepEqual((await report(page)).events, []);
    await page.locator("#diagnostics form button").click();
    await verifyDesktopZoom(page);
    await page.locator("#btn-exit-fullscreen").click();
    await page.locator("#btn-screen-fullscreen").waitFor();
    await page.setViewportSize({width: 1120, height: 725});
    await page.waitForTimeout(320);
    assert.equal(await page.locator("#btn-exit-fullscreen").isVisible(), false);

    // Simulate a browser policy denial. An in-page retry should preserve the stream.
    await page.evaluate(() => {
      const root = document.documentElement;
      root.requestFullscreen = async () => { throw new DOMException("blocked"); };
    });
    await page.locator("#btn-screen-fullscreen").click();
    await page.locator("#btn-retry-fullscreen").waitFor();
    await page.evaluate(() => { delete document.documentElement.requestFullscreen; });
    await page.locator("#btn-retry-fullscreen").click();
    if (!webkit) await page.waitForFunction(() => !!document.fullscreenElement);
    await page.locator("#btn-exit-fullscreen").click();
    assert.deepEqual(errors, []);
    await page.close();

    for (const width of [320, 820]) {
      const mobile = await browser.newPage({ viewport: {width, height: 900}, isMobile: true, hasTouch: true });
      mobile.setDefaultTimeout(7000);
      await mobile.goto(origin + "/?join=1");
      await mobile.locator("#latency-pill").click();
      await mobile.locator("#diagnostics").waitFor();
      await preview(mobile, "mobile-" + width);
      const info = await mobile.evaluate(() => ({
        points: navigator.maxTouchPoints, coarse: matchMedia("(pointer: coarse)").matches, event: "ontouchstart" in window
      }));
      assert.equal((await report(mobile)).touch, true, JSON.stringify(info));
      await mobile.close();
    }
  } finally {
    await browser.close();
  }
}

run().catch(e => {
  console.error(e.stack.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
