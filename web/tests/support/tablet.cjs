// Exercise real Chromium touch events, the embedded Remote and the encrypted
// WebSocket against an isolated Host. The desktop is entirely synthetic.
const assert = require("node:assert/strict");
const path = require("node:path");
const { headlessChromium } = require("./lan-browser.cjs");

async function makeFrame(page) {
  const url = await page.evaluate(png => {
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
    return canvas.toDataURL(png ? "image/png" : "image/jpeg", 0.94);
  }, process.argv[2] === "--png");
  process.stdout.write(Buffer.from(url.split(",")[1], "base64"));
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
  const cdp = await page.context().newCDPSession(page);
  const touch = (type, ...positions) => cdp.send("Input.dispatchTouchEvent", {
    type, touchPoints: positions.map((x, i) => ({ x, y: 368, id: i + 1 })),
  });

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

async function main() {
  const browser = process.env.LAN_CONTROL_TEST_WEBKIT
    ? await require("playwright").webkit.launch({ headless: true }) : await headlessChromium();
  try {
    if (["--frame", "--png"].includes(process.argv[2])) await makeFrame(await browser.newPage());
    else await tablet(browser, process.argv[2]);
  } finally {
    await browser.close();
  }
}

main().catch(error => {
  console.error(error.stack.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
