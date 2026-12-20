// Exercise real Chromium touch events, the embedded Remote and the encrypted
// WebSocket against an isolated Host. The desktop is entirely synthetic.
const assert = require("node:assert/strict");
const path = require("node:path");
const { headlessChromium } = require("./lan-browser.cjs");

async function makeFrame(page) {
  const urls = await page.evaluate(format => {
    const canvas = document.createElement("canvas");
    canvas.width = 2800;
    canvas.height = 1575;
    const ctx = canvas.getContext("2d");
    ctx.fillStyle = "#f6f7fa";
    ctx.fillRect(0, 0, 2800, 1575);
    ctx.font = "22px sans-serif";
    for (let y = 50; y < 1575; y += 60) {
      if (Math.abs(y - 788) < 120) continue;
      ctx.fillStyle = "#203456";
      ctx.fillText("桌面文字显示测试   0123456789   ABCDEFG   " + y, 120, y);
      ctx.fillStyle = "#ccd7ea";
      ctx.fillRect(100, y + 13, 2600, 2);
    }
    ctx.fillStyle = "#c5d5f6";
    ctx.fillRect(650, 748, 1500, 80);
    ctx.fillStyle = "#234ab6";
    ctx.fillRect(650, 738, 100, 100);
    ctx.fillStyle = "#fff";
    ctx.font = "36px sans-serif";
    ctx.fillText("→", 682, 800);
    if (format === "--zoom") {
      // A fine texture at the right edge exercises the cropped JPEG encoder.
      for (let x = 1840; x < 2800; x++) {
        ctx.fillStyle = x%2 ? "#2d91ba" : "#187fa8";
        ctx.fillRect(x,0,1,1575);
      }
      return [canvas.toDataURL()];
    }
    if (format === "--bench") {
      // Recreate a busy high-DPI desktop deterministically without reading
      // the test machine's screen. Keep the JPEG close to 430 KiB.
      const strip = ctx.createImageData(2800, 96);
      let state = 5;
      for (let i = 0; i < strip.data.length; i += 4) {
        state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
        strip.data[i] = state & 255;
        strip.data[i + 1] = (state >>> 8) & 255;
        strip.data[i + 2] = (state >>> 16) & 255;
        strip.data[i + 3] = 255;
      }
      ctx.putImageData(strip, 0, 0);
      return [canvas.toDataURL("image/jpeg", 0.86)];
    }
    if (format === "--regions") {
      const region = document.createElement("canvas");
      region.width = region.height = 40;
      return ["#21b857", "#d8375c"].flatMap(color => {
        const paint = region.getContext("2d");
        paint.fillStyle = color;
        paint.fillRect(0, 0, 40, 40);
        ctx.drawImage(region, 1380, 768);
        return [canvas.toDataURL(), region.toDataURL()];
      });
    }
    return [canvas.toDataURL(format === "--png" ? "image/png" : "image/jpeg", 0.94)];
  }, process.argv[2]);
  for (const url of urls) {
    const bytes = Buffer.from(url.split(",")[1], "base64");
    if (urls.length > 1) {
      const len = Buffer.alloc(4);
      len.writeUInt32BE(bytes.length);
      process.stdout.write(len);
    }
    process.stdout.write(bytes);
  }
}

async function tablet(browser, origin) {
  const page = await browser.newPage({
    viewport: { width: 1120, height: 736 }, deviceScaleFactor: 2.5, hasTouch: true, isMobile: true,
  });
  page.setDefaultTimeout(7500);
  const errors = [];
  page.on("pageerror", e => errors.push(e.name));
  page.on("console", m => {
    if (m.type() === "error" && /Content Security Policy/i.test(m.text())) errors.push("CSP");
  });
  await page.goto(origin + "/host");
  await page.locator("#qr-box svg").waitFor();
  const qr = new URL(await page.locator("#pairing-url").textContent());
  await page.goto(origin + "/" + qr.hash);
  await page.getByText("已加密连接", { exact: true }).waitFor();
  await page.locator('[data-panel="screen"]').click();
  if (!await page.locator("#btn-exit-fullscreen").isVisible()) {
    await page.locator("#btn-screen-fullscreen").click();
  }
  const canvas = page.locator("#screen-canvas");
  const lens = page.locator("#screen-drag-preview");
  const hud = page.locator("#screen-hud");
  await hud.filter({ hasText: "2800×1575" }).waitFor();
  await page.waitForFunction(() => {
    const el = document.querySelector("#screen-canvas");
    return el.width === 2800 && el.height === 1840;
  });
  const capture = async name => {
    if (process.env.LAN_CONTROL_TEST_PREVIEW) {
      await page.screenshot({ path: path.join(process.env.LAN_CONTROL_TEST_PREVIEW, name + ".png") });
    }
  };
  const touch = await touchInput(page, canvas, 368);

  // The mock capture source resets when the fullscreen viewport changes.
  // Wait for a fresh batch after that resize, just as a tablet would.
  await hud.filter({ hasText: "fps" }).waitFor();
  // Hold longer than both old right-click thresholds before moving.
  await touch("touchStart", 280);
  await lens.waitFor();
  await page.waitForTimeout(470);
  const box = await lens.boundingBox();
  assert.ok(box && box.y + box.height < 368 && box.x < 280 && box.x + box.width > 280);
  await capture("hold");
  await touch("touchMove", 336);
  await touch("touchMove", 560);
  await page.locator("#screen-drag-preview.dragging").waitFor();
  await touch("touchEnd");
  await lens.waitFor({ state: "hidden" });
  assert.equal(await lens.evaluate(el => el.width), 1);
  assert.equal(await page.evaluate(() => getSelection().toString()), "");

  // A quiet hold and a tap in the black bar must send no clicks.
  await touch("touchStart", 280);
  await lens.waitFor();
  await touch("touchEnd");
  await page.touchscreen.tap(320, 30);
  await touch("touchStart", 280, 400);
  await touch("touchEnd");
  await page.touchscreen.tap(840, 368);
  await page.touchscreen.tap(840, 368);

  await touch("touchStart", 280);
  await lens.waitFor();
  await touch("touchMove", 560);
  await touch("touchCancel");
  await lens.waitFor({ state: "hidden" });

  // Headless Chromium keeps every tab visible. Drive the visibility signal
  // explicitly, and let an additional frame arrive during the hidden period.
  await page.evaluate(() => {
    Object.defineProperty(document, "hidden", { value: true, configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await page.waitForTimeout(400);
  assert.deepEqual(await canvas.evaluate(el =>
    Array.from(el.getContext("2d").getImageData(700, 920, 1, 1).data)), [6, 8, 12, 255]);
  await page.evaluate(() => {
    delete document.hidden;
    document.dispatchEvent(new Event("visibilitychange"));
  });
  await hud.filter({ hasText: "2800×1575" }).waitFor();

  await page.locator("#btn-float-menu-toggle").click();
  await page.locator("#screen-gesture-hint").waitFor();
  await capture("menu");
  await page.locator("#btn-float-cover").click();
  await hud.filter({ hasText: "117%" }).waitFor();
  await page.locator("#btn-float-menu-toggle").click();
  await hud.waitFor({ state: "hidden" });
  await page.locator("#screen-stage.controls-over-image").waitFor();
  await capture("cover");
  await page.locator("#btn-exit-fullscreen").click();
  await page.locator('[data-panel="pointer"]').click();
  assert.equal(await canvas.isVisible(), false);
  assert.deepEqual(errors, []);
}

async function touchInput(page, canvas, y) {
  const cdp = process.env.LAN_CONTROL_TEST_WEBKIT ? null : await page.context().newCDPSession(page);
  let fingers = [];
  return async (type, ...positions) => {
    if (cdp) return cdp.send("Input.dispatchTouchEvent", {
      type, touchPoints: positions.map((x, i) => ({ x, y, id: i + 1 })),
    });
    // Playwright exposes no WebKit CDP touch stream. Exercise the same
    // pointer controller with DOM events for holds, multi-touch and cancel.
    const pointType = {touchStart:"pointerdown", touchMove:"pointermove", touchEnd:"pointerup", touchCancel:"pointercancel"}[type];
    const points = positions.length ? positions : fingers;
    fingers = positions;
    await canvas.evaluate((el, {pointType, points, y}) => {
      // Untrusted DOM events have no OS contact to capture.
      const capture = el.setPointerCapture;
      el.setPointerCapture = () => {};
      try {
        points.forEach((x,i) => el.dispatchEvent(new PointerEvent(pointType, {
          pointerId: i+100, pointerType: "touch", clientX: x, clientY: y, isPrimary: i === 0,
          bubbles: true, cancelable: true, buttons: ["pointerdown","pointermove"].includes(pointType) ? 1 : 0,
        })));
      } finally {
        el.setPointerCapture = capture;
      }
    }, {pointType, points, y});
  };
}

module.exports = { touchInput };

async function main() {
  const browser = process.env.LAN_CONTROL_TEST_WEBKIT
    ? await require("playwright").webkit.launch({ headless: true }) : await headlessChromium();
  try {
    if (["--frame", "--png", "--zoom", "--regions", "--bench"].includes(process.argv[2])) await makeFrame(await browser.newPage());
    else await tablet(browser, process.argv[2]);
  } finally {
    await browser.close();
  }
}

if (require.main === module) main().catch(error => {
  console.error(error.stack.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
