// Real encrypted subscriptions to the Windows encoder, using only synthetic pixels.
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const {headlessChromium} = require("./lan-browser.cjs");

async function run() {
  const origin = process.argv[2];
  assert.equal(new URL(origin).hostname, "127.0.0.1");
  const webkit = !!process.env.LAN_CONTROL_TEST_WEBKIT;
  const browser = webkit ? await require("playwright").webkit.launch({headless:true}) : await headlessChromium();
  try {
    const page = await browser.newPage({
      viewport: {width: 1400, height: 880}, deviceScaleFactor: 2,
      userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 " +
        (webkit ? "Version/18.2 Safari/605.1.15" : "Chrome/135.0.0.0 Safari/537.36 Edg/135.0.0.0"),
    });
    page.setDefaultTimeout(12000);
    const errors = [];
    page.on("pageerror", e => errors.push(e.name));
    await page.goto(origin + "/host");
    await page.locator("#qr-box svg").waitFor();
    const fragment = new URL(await page.locator("#pairing-url").textContent()).hash;
    await page.addInitScript(() => {
      Object.defineProperty(navigator, "maxTouchPoints", {value: 0});
      globalThis.crops = 0;
      globalThis.midCrops = 0;
      globalThis.full = 0;
      globalThis.gpuStarts = 0;
      const context = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function (type,...args) {
        const result = context.call(this,type,...args);
        if (type === "webgl2" && args.length) {
          globalThis.gpuStarts++;
          globalThis.zoomGpu = !!result;
        }
        return result;
      };
      const inspect = image => {
        if (!(image instanceof ImageBitmap)) return;
        if (image.width === 2800) globalThis.full++;
        if (image.width < 1300) globalThis.crops++;
        if (image.width >= 1600 && image.width < 2700) globalThis.midCrops++;
      };
      const draw = CanvasRenderingContext2D.prototype.drawImage;
      CanvasRenderingContext2D.prototype.drawImage = function (image, ...args) {
        inspect(image);
        return draw.call(this, image, ...args);
      };
      if (globalThis.WebGL2RenderingContext) {
        const upload = WebGL2RenderingContext.prototype.texImage2D;
        WebGL2RenderingContext.prototype.texImage2D = function (...args) {
          inspect(args.at(-1));
          return upload.apply(this, args);
        };
      }
    });
    await page.goto(origin + "/?join=1" + fragment);
    await page.getByText("已加密连接", {exact:true}).waitFor();
    await page.locator('[data-panel="screen"]').click();
    await page.waitForFunction(() => globalThis.full > 0);
    await page.locator("[data-native-keyboard]:enabled:visible").click();
    await page.locator("#native-keyboard-input:focus").waitFor();
    const canvas = page.locator("#screen-canvas");
    const read = () => page.evaluate(() => {
      const layer = document.querySelector(".screen-detail");
      const bitmap = layer ?? document.querySelector("#screen-canvas");
      const sample = document.createElement("canvas");
      sample.width = bitmap.width;
      sample.height = 1;
      const ctx = sample.getContext("2d");
      ctx.drawImage(bitmap, 0, 794, bitmap.width, 1, 0, 0, bitmap.width, 1);
      const px = ctx.getImageData(0, 0, sample.width, 1).data;
      const found = [];
      for (let i = 0; i < px.length; i += 4) {
        if (px[i] === 35 && px[i+1] === 74 && px[i+2] === 182) found.push(i/4);
      }
      return [found[0], found.at(-1), document.elementFromPoint(350,440)?.id, !!layer];
    });
    const pinch = scale => canvas.evaluate((el, scale) => {
      for (const name of ["gesturestart", "gesturechange", "gestureend"]) {
        const event = new Event(name, {bubbles:true, cancelable:true});
        Object.assign(event, {clientX:350, clientY:440, scale: name === "gesturestart" ? 1 : scale});
        if (el.dispatchEvent(event)) return false;
      }
      return true;
    }, scale);
    // The very first pinch reuses a context prepared while idle.
    await page.waitForFunction(() => globalThis.gpuStarts === 1);
    // Only the exact-size desktop Safari canvas should skip compositor filtering.
    assert.equal(await canvas.evaluate(c => c.style.imageRendering), webkit ? "pixelated" : "");
    // An earlier full image must support GPU scaling even before a new
    // crop exists. A 105% pinch leaves a horizontal letterbox strip.
    assert.equal(await pinch(1.05), true);
    await page.evaluate(() => new Promise(done => requestAnimationFrame(() => done())));
    const edge = await page.evaluate(() => {
      const layer = document.querySelector(".screen-detail");
      const c = document.createElement("canvas").getContext("2d");
      c.drawImage(layer ?? document.querySelector("#screen-canvas"), 1400, 2, 1, 1, 0, 0, 1, 1);
      return [!!globalThis.zoomGpu, !!layer, ...c.getImageData(0,0,1,1).data];
    });
    assert.equal(edge[0], edge[1]);
    assert.deepEqual(edge.slice(2), [6,8,12,255]);
    assert.equal(await canvas.evaluate(c => c.style.imageRendering), "");
    assert.equal(await pinch(1.30 / 1.05), true);
    await page.waitForFunction(() => globalThis.midCrops > 0);
    await page.evaluate(() => { globalThis.midCrops = 0; });
    assert.equal(await pinch(1.49 / 1.30), true);
    await page.waitForFunction(() => globalThis.midCrops > 0);
    assert.equal(await pinch(3 / 1.49), true);
    await page.waitForFunction(() => globalThis.crops > 0);
    const check = async start => {
      const [first,last,target] = await read();
      // One source pixel at either edge can blend with the background.
      assert.ok(Math.abs(first-start) <= 2 && Math.abs(last-(start+299)) <= 2,
        JSON.stringify({first,last,start}));
      assert.equal(target, "screen-canvas");
    };
    await check(550);
    await page.evaluate(() => { globalThis.full = 0; });
    assert.equal(await pinch(1 / 3), true);
    await page.waitForFunction(() => globalThis.full > 0 && !document.querySelector(".screen-detail"));
    // An earlier crop may have been in flight before the full-frame ACK.
    await page.evaluate(() => { globalThis.crops = 0; });
    assert.equal(await pinch(3), true);
    await page.waitForFunction(() => globalThis.crops > 0);
    await check(550);
    assert.equal(await page.evaluate(() => globalThis.gpuStarts),1);
    await page.locator("#native-keyboard-input:focus").waitFor();
    await page.mouse.move(350,440);
    await page.waitForTimeout(90);
    await canvas.evaluate(el => {
      globalThis.crops = 0;
      el.dispatchEvent(new WheelEvent("wheel", {
        bubbles:true, cancelable:true, clientX:350, clientY:440, altKey:true, deltaX:200,
      }));
    });
    // Multiple fresh crops ensure the pan has actually reached the host.
    await page.waitForFunction(() => globalThis.crops >= 3);
    await check(150);
    await page.mouse.click(150,440,{button:"right"});
    const lost = await page.evaluate(() => {
      const layer = document.querySelector(".screen-detail");
      const ext = layer?.getContext("webgl2")?.getExtension("WEBGL_lose_context");
      ext?.loseContext();
      return !!ext;
    });
    if (lost) {
      await page.waitForFunction(() => !document.querySelector(".screen-detail"));
      await check(150);
    }
    // Cross the guard band in one motion. The far right contains a dense
    // stripe pattern which the host sends as a full-chroma detail JPEG.
    await canvas.evaluate(el => {
      globalThis.crops = 0;
      el.dispatchEvent(new WheelEvent("wheel", {
        bubbles:true, cancelable:true, clientX:350, clientY:440, altKey:true, deltaX:3000,
      }));
    });
    await page.waitForFunction(() => globalThis.crops >= 3);
    const [r,g,b] = await canvas.evaluate(el => {
      const sample = document.createElement("canvas");
      sample.width = sample.height = 1;
      const ctx = sample.getContext("2d");
      ctx.drawImage(document.querySelector(".screen-detail") ?? el,1400,880,1,1,0,0,1,1);
      return [...ctx.getImageData(0,0,1,1).data];
    });
    assert.ok(r < 60 && g >= 113 && g <= 160 && b >= 150 && b <= 205, JSON.stringify({r,g,b}));
    await page.locator("#btn-float-menu-toggle").click();
    await page.evaluate(() => { globalThis.full = 0; });
    await page.locator("#btn-float-zoom-reset").click();
    await page.waitForFunction(() => globalThis.full > 0 && !document.querySelector(".screen-detail"));
    const toggle = page.locator("#screen-float-menu [data-diagnostics]");
    if (!await toggle.isVisible()) await page.locator("#btn-float-menu-toggle").click();
    await toggle.click();
    const [download] = await Promise.all([
      page.waitForEvent("download"), page.locator("#diag-download").click(),
    ]);
    const raw = await fs.readFile(await download.path(),"utf8");
    assert.doesNotMatch(raw, /ticket|masterKey|deviceId|fingerprint|127\.0\.0|https?:|X-Lan-|auth=|previewWidth|previewHeight/iu);
    const samples = JSON.parse(raw).samples;
    assert.ok(samples.some(s => s.detailFrames > 0 && s.quality === "native" &&
      s.frame[0] === 2800 && s.frame[1] === 1575));
    assert.ok(samples.some(s => s.detailFrames > 0 && s.decoded > s.png));
    assert.ok(samples.every(s => s.errors === 0 && s.sizeChanges === 0 && Number.isFinite(s.gpuSetupMs)));
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}

run().catch(error => {
  console.error(error.stack.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
