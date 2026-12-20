// Synthetic Retina desktop through the real host, encrypted worker and canvas.
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const { headlessChromium } = require("./lan-browser.cjs");

async function run() {
  const origin = process.argv[2];
  assert.equal(new URL(origin).hostname, "127.0.0.1");
  const browser = process.env.LAN_CONTROL_TEST_WEBKIT
    ? await require("playwright").webkit.launch({headless:true}) : await headlessChromium();
  try {
    const context = await browser.newContext({
      viewport: { width: 1400, height: 880 }, deviceScaleFactor: 2,
      userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/18.2 Safari/605.1.15",
    });
    const page = await context.newPage();
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on("pageerror", e => errors.push(e.name));
    await page.goto(origin + "/host");
    await page.locator("#qr-box svg").waitFor();
    const fragment = new URL(await page.locator("#pairing-url").textContent()).hash;
    await page.addInitScript(() => {
      Object.defineProperty(navigator, "maxTouchPoints", {value: 0});
      const draw = CanvasRenderingContext2D.prototype.drawImage;
      const observations = globalThis.observedFrames = [];
      CanvasRenderingContext2D.prototype.drawImage = function (image, ...args) {
        if (image.width === 40 && !observations.includes("reject")) {
          observations.push("reject");
          throw new Error("synthetic_composition_failure");
        }
        if (image instanceof ImageBitmap) observations.push(image.width);
        return draw.call(this, image, ...args);
      };
    });

    // A plain reload with sibling tabs must resolve the same release in
    // modulepreload, app imports and both dedicated workers.
    const resources = [];
    page.on("request", request => {
      const url = new URL(request.url());
      if (url.origin === origin && /\.(?:js|wasm|css)$/.test(url.pathname)) resources.push(url);
    });
    const siblings = await Promise.all([context.newPage(), context.newPage()]);
    await Promise.all(siblings.map(tab => tab.goto(origin + "/")));
    await page.bringToFront();

    for (const fallback of [false, true]) {
      if (fallback) {
        await page.addInitScript(() => {
          globalThis.Worker = class { constructor() { throw new DOMException("denied"); } };
          WebAssembly.validate = () => false;
        });
      }
      await page.goto(origin + (fallback ? "/" : "/?join=1" + fragment));
      await page.getByText("已加密连接", {exact:true}).waitFor();
      assert.equal(new URL(page.url()).hash, "");
      if (!fallback) {
        resources.length = 0;
        await page.reload();
        await page.getByText("已加密连接", {exact:true}).waitFor();
      }
      await page.locator('[data-panel="screen"]').click();
      await page.waitForFunction(() => {
        const obs = globalThis.observedFrames;
        return obs.filter(w => w === 40).length >= 2;
      });
      const frames = await page.evaluate(() => globalThis.observedFrames);
      assert.equal(frames[frames.indexOf("reject")+1], 2800, JSON.stringify(frames));
      await page.waitForFunction(() => {
        const c = document.querySelector("#screen-canvas");
        const context = c.getContext("2d");
        const x = Math.floor(c.width / 2), y = Math.floor(c.height / 2);
        const center = context.getImageData(x,y,1,1).data;
        const untouched = context.getImageData(x + 120,y,1,1).data;
        if (untouched[0] !== 197 || untouched[1] !== 213 || untouched[2] !== 246) return false;
        const colors = globalThis.colors ??= new Set();
        colors.add([...center].slice(0,3).join(","));
        return colors.has("33,184,87") && colors.has("216,55,92");
      });
      assert.equal(await page.locator("#screen-canvas").evaluate(c => c.style.imageRendering), "pixelated");
      await page.locator("#btn-float-menu-toggle").click();
      await page.locator("#screen-float-menu [data-diagnostics]").click();
      const [download] = await Promise.all([
        page.waitForEvent("download"), page.locator("#diag-download").click(),
      ]);
      const raw = await fs.readFile(await download.path(), "utf8");
      assert.doesNotMatch(raw, /ticket|masterKey|deviceId|fingerprint|127\.0\.0|https?:|X-Lan-|auth=/iu);
      const log = JSON.parse(raw);
      assert.match(log.webBuild,/^[0-9a-f]{10}$/);
      assert.ok(resources.some(url => url.pathname === "/assets/app.js"));
      assert.ok(resources.some(url => url.pathname === "/assets/capabilities/diagnostics.js"));
      for (const url of resources) assert.equal(url.search, "?v=" + log.webBuild, url.pathname);
      if (!fallback) {
        const paths = page.workers().map(worker => new URL(worker.url()));
        for (const worker of ["protocol/session_worker.js", "capabilities/bitmap_worker.js"]) {
          const url = paths.find(item => item.pathname === "/assets/" + worker);
          assert.equal(url?.search, "?v=" + log.webBuild, worker);
        }
      }
      const samples = log.samples.filter(s => s.regions > 0);
      assert.ok(samples.length > 0);
      assert.ok(samples.every(s => s.quality === "native" && s.sizeChanges === 0 &&
        s.wasm === (fallback ? "baseline" : "simd") && s.frameThread === (fallback ? "page" : "worker") &&
        s.frameQueue === (fallback ? "latest" : "pipeline") && Number.isFinite(s.gpuSetupMs) && s.indexedFrames === 0 &&
        s.indexedBytes === 0 && s.indexedDecryptMs === 0 && s.indexedDecodeMs === 0 &&
        s.decodeWorkers === (fallback ? 0 : 1) && s.parallelDecodes === 0 && s.regionBytes > 24 * s.regions &&
        s.decodeThread === (fallback ? "page" : "worker")));
      assert.equal(log.samples.reduce((sum,s) => sum+s.errors,0), 1);
      await page.locator("#diag-send").click();
      await page.locator("#diag-status").filter({hasText: "已发到主机互传目录"}).waitFor();
      if (!fallback) {
        // The Host must attribute the stream to the paired Mac, not the
        // host OS, a generic phone, or another tab that is merely online.
        const host = siblings[0];
        const status = host.waitForResponse(origin + "/api/host/status");
        await host.goto(origin + "/host");
        const state = await (await status).json();
        const viewers = state.devices.filter(d => d.screenConnections > 0);
        assert.equal(state.screenSubscribers, 1);
        assert.equal(viewers.length, 1);
        assert.match(viewers[0].deviceLabel, /^Mac · /);
        const row = host.locator("#device-list .device-row").filter({hasText: viewers[0].deviceLabel});
        await row.getByText(/正在观看画面/).waitFor({timeout: 5000});
        if (state.permissions.screenCaptureGranted) {
          assert.equal(await host.locator("#screen-perm-badge").textContent(),
            "录屏画面串流中（1 台设备） · " + viewers[0].deviceLabel);
        }
      }
      await page.goto("about:blank");
      if (!fallback) {
        await siblings[0].locator("#device-list .device-sub").filter({hasText: "离线"}).waitFor({timeout: 7000});
        assert.doesNotMatch(await siblings[0].locator("#screen-perm-badge").textContent(), /串流中/);
      }
    }
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}
run().catch(error => {
  console.error(error.stack.replace(/(ticket|auth)=[^\s]+/g,"$1=[hidden]"));
  process.exitCode = 1;
});
