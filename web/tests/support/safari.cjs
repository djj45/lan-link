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
    const page = await browser.newPage({
      viewport: { width: 1400, height: 880 }, deviceScaleFactor: 2,
      userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/18.2 Safari/605.1.15",
    });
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
      const samples = log.samples.filter(s => s.regions > 0);
      assert.ok(samples.length > 0);
      assert.ok(samples.every(s => s.quality === "native" && s.sizeChanges === 0 &&
        s.wasm === (fallback ? "baseline" : "simd") && s.frameThread === (fallback ? "page" : "worker") &&
        s.frameQueue === (fallback ? "latest" : "pipeline") && s.indexedFrames === 0 &&
        s.indexedBytes === 0 && s.indexedDecryptMs === 0 && s.indexedDecodeMs === 0 &&
        s.decodeThread === (fallback ? "page" : "worker")));
      assert.equal(log.samples.reduce((sum,s) => sum+s.errors,0), 1);
      await page.locator("#diag-send").click();
      await page.locator("#diag-status").filter({hasText: "已发到主机互传目录"}).waitFor();
      await page.goto("about:blank");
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
