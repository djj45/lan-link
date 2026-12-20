// Desktop-mode Android tablet, using a disposable loopback host and synthetic frames.
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const path = require("node:path");
const { headlessChromium } = require("./lan-browser.cjs");
const { touchInput } = require("./tablet.cjs");
const webkit = !!process.env.LAN_CONTROL_TEST_WEBKIT;

async function keyboard(page, immersive) {
  if (immersive) {
    await page.locator("#btn-float-menu-toggle").click();
    await page.locator("#btn-float-kb").click();
  } else await page.locator("#btn-screen-kb-toggle").click();
  await page.locator("#screen-quick-input:focus").waitFor();
  for (const [height, offset] of [[233, 0], [200, 81], [260, 12]]) {
    const result = await page.evaluate(async ([height, offset]) => {
      window.resizeVisual(height, offset);
      await new Promise(done => requestAnimationFrame(done));
      const bar = document.querySelector("#screen-mini-kb");
      const kb = bar.getBoundingClientRect();
      const stage = document.querySelector("#screen-stage").getBoundingClientRect();
      const reachable = [...bar.children].every(el => {
        const r = el.getBoundingClientRect();
        return r.top >= offset && r.bottom <= offset + height && r.width > 0 &&
          document.elementFromPoint(r.left + r.width/2, r.top + r.height/2) === el;
      });
      return { top:kb.top, bottom:kb.bottom, screen:stage.height, edge:stage.bottom, reachable,
        hidden: [".topbar", ".screen-toolbar", ".tabbar", ".screen-float-dock", ".screen-hud"].every(selector =>
          document.querySelector(selector).getClientRects().length === 0) };
    }, [height, offset]);
    const message = JSON.stringify({immersive, height, offset, ...result});
    assert.ok(result.reachable && result.hidden && result.bottom <= offset + height &&
      result.top >= result.edge && result.screen >= height - 80, message);
    if (height === 233 && process.env.LAN_CONTROL_TEST_PREVIEW) {
      await page.screenshot({ path:path.join(process.env.LAN_CONTROL_TEST_PREVIEW,
        "keyboard-" + (immersive ? "fullscreen" : "window") + ".png"),
        scale:"css", clip:{x:0,y:0,width:1244,height} });
    }
  }
  await page.keyboard.type("local");
  assert.equal(await page.locator("[data-native-keyboard]:visible").count(), 0);
  await page.locator("#btn-screen-kb-close").click();
  await page.locator("#screen-mini-kb").waitFor({state:"hidden",timeout:1500});
  await page.evaluate(() => {
    delete visualViewport.height;
    delete visualViewport.offsetTop;
    visualViewport.dispatchEvent(new Event("resize"));
  });
  await page.locator("body.kb-open").waitFor({state:"detached"});
  if (immersive) {
    if (await page.locator("#screen-float-menu").isVisible()) await page.locator("#btn-float-menu-toggle").click();
  } else await page.locator(".screen-toolbar").waitFor();
}

// Exercise the real GLSL on small synthetic images. A headless machine
// may only expose software WebGL, which the real viewer intentionally skips.
async function verifyFilters(page) {
  const result = await page.evaluate(async () => {
    const asset = document.querySelector('link[href*="/assets/app.js"]').href;
    const { Magnifier } = await import("/assets/capabilities/screen_magnifier.js" + new URL(asset).search);
    const get = HTMLCanvasElement.prototype.getContext;
    const source = document.createElement("canvas");
    source.width = 128; source.height = 64;
    const paint = source.getContext("2d");
    ["#ff0000","#00ff00","#0000ff","#ffff00"].forEach((color, i) => {
      paint.fillStyle = color;
      paint.fillRect(64*(i%2), 32*Math.floor(i/2), 64,32);
    });
    const output = document.createElement("canvas");
    document.body.append(output);
    const ctx = output.getContext("2d");
    const filter = new Magnifier(() => {});
    let supported = false;
    HTMLCanvasElement.prototype.getContext = function(type, options) {
      if (type !== "webgl2") return get.call(this,type,options);
      const gl = get.call(this,type,{...options,failIfMajorPerformanceCaveat:false});
      supported = !!gl;
      return gl;
    };
    try {
      filter.prepare();
      await new Promise(done => setTimeout(done, 550));
      if (!supported) return null;
      const check = (width, rot, detail) => {
        const height = width/2;
        const rect = {left:0,top:0,width,height};
        filter.draw(ctx, source, rect, width,height,128,64,detail,rot,true);
        const layer = filter.layer;
        if (!layer) return filter.mode;
        const canvas = document.createElement("canvas");
        canvas.width = layer.width; canvas.height = layer.height;
        const probe = canvas.getContext("2d");
        probe.drawImage(layer,0,0);
        const quadrants = [[1,1],[3,1],[1,3],[3,3]].map(([x,y]) => {
          const [r,g,b] = probe.getImageData(x*canvas.width/4, y*canvas.height/4, 1,1).data;
          return (r>200?4:0) + (g>200?2:0) + (b>200?1:0);
        });
        return [filter.mode, layer.width, layer.height, ...quadrants];
      };
      return [check(150,0),check(96,0),check(150,90),check(150,270),
        check(384,0,{x:0,y:0,width:128,height:64,previewWidth:0,previewHeight:0}), check(128,0)];
    } finally {
      HTMLCanvasElement.prototype.getContext = get;
      filter.clear();
      output.remove();
    }
  });
  if (result) assert.deepEqual(result, [
    ["sharp",150,75,4,2,1,6], ["sharp",96,48,4,2,1,6],
    ["sharp",75,150,1,4,6,2], ["sharp",75,150,2,6,4,1],
    ["sharp",384,192,4,2,1,6], "normal",
  ]);
  if (process.env.LAN_CONTROL_TEST_WEBGL) assert.ok(result, "No test WebGL 2 context available");
}

async function run() {
  const origin = process.argv[2];
  assert.equal(new URL(origin).hostname, "127.0.0.1");
  const browser = webkit ? await require("playwright").webkit.launch({headless:true}) : await headlessChromium();
  try {
    const page = await browser.newPage({
      viewport:{width:1244, height:818}, deviceScaleFactor:2.25, hasTouch:true, isMobile:true,
      userAgent:"Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/159.0 Safari/537.36 Edg/159.0",
    });
    const errors = [];
    page.setDefaultTimeout(12000);
    page.on("pageerror", e => errors.push(e.name));
    await page.goto(origin + "/host");
    await page.locator("#qr-box svg").waitFor();
    const hash = new URL(await page.locator("#pairing-url").textContent()).hash;
    await page.addInitScript(() => {
      Object.defineProperty(navigator, "maxTouchPoints", {value:sessionStorage.tablet ? 5 : 0});
      if (sessionStorage.tablet) {
        // The built-in pen reports any-pointer:fine even with no mouse.
        // Use real media query change events to simulate attaching a mouse
        // (1260px) or using a fine primary pointer (1280px) independently.
        const media = window.matchMedia.bind(window);
        window.matchMedia = query => media(query
          .replaceAll("(any-pointer: fine)", "(min-width: 0px)")
          .replaceAll("(any-hover: hover)", "(width: 1260px)")
          .replaceAll("(pointer: fine)", "(width: 1280px)"));
      }
      const vv = window.visualViewport;
      window.resizeVisual = (height, offsetTop) => {
        Object.defineProperties(vv, {
          height:{value:height, configurable:true}, offsetTop:{value:offsetTop, configurable:true},
        });
        vv.dispatchEvent(new Event("resize"));
      };
      // Only delay two JPEGs, to force overlap even on fast test machines.
      const send = Worker.prototype.postMessage;
      let n = 0;
      Worker.prototype.postMessage = function(message, ...args) {
        if (message instanceof Blob && message.type === "image/jpeg" && ++n <= 2) {
          setTimeout(() => send.call(this, message, ...args), n === 1 ? 380 : 160);
        } else send.call(this, message, ...args);
      };
      const get = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function(type, ...args) {
        const ctx = get.call(this, type, ...args);
        if (type === "webgl2") window.gpu = !!ctx;
        return ctx;
      };
    });
    // Pair once with the old default name, then reload as a touch device.
    await page.goto(origin + "/?join=1" + hash);
    const connected = page.getByText("已加密连接", {exact:true});
    await connected.waitFor();
    const old = await page.locator("#self-device-name").textContent();
    assert.match(old, /^Linux 电脑 · [\w-]{4}$/);
    await page.evaluate(() => { sessionStorage.tablet = "yes"; });
    await page.reload();
    await connected.waitFor();
    await page.waitForFunction(suffix => document.querySelector("#self-device-name").textContent ===
      "安卓平板 · " + suffix, old.slice(-4));
    await page.locator('[data-panel="screen"]').click();
    if (!await page.locator("#btn-exit-fullscreen").isVisible()) await page.locator("#btn-screen-fullscreen").click();
    await page.locator("#screen-hud").filter({hasText:"2800×1575"}).waitFor();
    const canvas = page.locator("#screen-canvas");
    const tools = page.locator("#btn-float-menu-toggle");
    assert.equal(await page.locator("[data-native-keyboard]:visible").count(), 0);
    await tools.click();
    await page.locator("#btn-float-cover").click();
    await page.locator("#screen-hud").filter({hasText:"117%"}).waitFor();
    // During uninterrupted motion the first zoom must still initialize the GPU.
    await page.waitForFunction(() => window.gpu !== undefined);
    if (await page.evaluate(() => window.gpu)) await page.locator(".screen-detail").waitFor();
    await page.locator("#btn-float-zoom-reset").click();
    await tools.click();
    const touch = await touchInput(page, canvas, 409);
    await touch("touchStart", 522, 722);
    await touch("touchMove", 322, 922);
    await touch("touchEnd");
    await page.locator("#screen-hud").filter({hasText:"300%"}).waitFor({state:"attached"});
    await page.waitForTimeout(850);
    await tools.click();
    await page.locator("#screen-float-menu [data-diagnostics]").click();
    const [file] = await Promise.all([page.waitForEvent("download"), page.locator("#diag-download").click()]);
    const log = JSON.parse(await fs.readFile(await file.path(), "utf8"));
    assert.deepEqual([log.platform, log.browser, log.major, log.touch], ["Android","Edge",159,true]);
    const samples = log.samples.filter(s => s.painted);
    const stats = samples.map(s => [s.frameThread, s.decodeThread, s.decodeWorkers, s.parallelDecodes,
      s.detailFrames, s.zoom, s.scaling, s.errors]);
    assert.ok(samples.some(s => s.decodeWorkers === 2 && s.parallelDecodes > 0 && !s.png), JSON.stringify(stats));
    assert.ok(samples.every(s => s.frameThread === "worker" && s.decodeThread === "worker" &&
      s.frameQueue === "pipeline" && !s.errors), JSON.stringify(stats));
    assert.ok(samples.some(s => s.zoom === 3 && s.detailFrames > 0 && s.scaling !== "normal"), JSON.stringify(stats));
    await page.locator("#diagnostics form button").click();
    await page.locator("#btn-float-zoom-reset").click();
    await tools.click();
    await keyboard(page, true);
    await page.locator("#btn-exit-fullscreen").click();
    await page.setViewportSize({width:1244,height:690});
    await page.locator("#btn-screen-kb-toggle").waitFor();
    await page.waitForFunction(() => !document.body.classList.contains("screen-immersive") && innerHeight === 690);
    await keyboard(page, false);
    for (const width of [1260, 1244, 1280, 1244]) {
      await page.setViewportSize({width, height:690});
      await page.waitForFunction(hidden => {
        const buttons = [...document.querySelectorAll("[data-native-keyboard]")];
        return buttons.length === 2 && buttons.every(b => b.hidden === hidden && b.getAttribute("aria-pressed") === "false");
      }, width === 1244);
    }
    await page.keyboard.press("Shift");
    await page.locator("[data-native-keyboard]:visible").waitFor();
    assert.equal(await page.locator("#native-keyboard-input:focus").count(), 0);
    await page.locator("#btn-screen-quality").click();
    assert.equal(await page.locator("[data-quality]:visible").count(), 6);
    await page.locator("#btn-screen-quality").click();
    await page.locator('[data-panel="pointer"]').click();
    await verifyFilters(page);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}
run().catch(error => {
  console.error(error.stack.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
