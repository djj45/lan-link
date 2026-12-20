// Optional end-to-end measurement. No desktop capture or live pairings.
// The isolated release Host publishes one synthetic 2800x1575 JPEG every 16 ms.
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const path = require("node:path");
const { headlessChromium } = require("./lan-browser.cjs");

async function measure(browser, origin, reference) {
  const page = await browser.newPage({
    viewport: {width: 1400, height: 880}, deviceScaleFactor: 2,
    userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/18.2 Safari/605.1.15",
  });
  page.setDefaultTimeout(15000);
  try {
    await page.addInitScript(() => Object.defineProperty(navigator, "maxTouchPoints", {value:0}));
    await page.goto(origin + "/host");
    await page.locator("#qr-box svg").waitFor();
    const fragment = new URL(await page.locator("#pairing-url").textContent()).hash;
    if (reference) {
      // Compare the same server and image with a trusted local dist build.
      await page.route(origin + "/**", route => {
        const file = new URL(route.request().url()).pathname;
        if (!/^\/(?:assets\/(?:capabilities\/|protocol\/)?[\w-]+\.js|vendor\/lan-crypto\/[\w-]+\.(?:js|wasm))$/.test(file)) {
          return route.continue();
        }
        return route.fulfill({ path: path.join(reference,file), contentType: file.endsWith(".wasm") ?
          "application/wasm" : "application/javascript" });
      });
    }
    await page.goto(origin + "/?join=1" + fragment);
    await page.getByText("已加密连接", {exact:true}).waitFor();
    await page.locator('[data-panel="screen"]').click();
    await page.locator("#btn-float-menu-toggle").click();
    const quality = page.locator("#btn-float-quality");
    if (!(await quality.textContent()).includes("原生超清")) {
      await quality.click();
      await page.locator('[data-quality="native"]').click();
    }
    await page.locator("#screen-float-menu [data-diagnostics]").click();
    await page.waitForTimeout(1800);
    await page.locator("#diag-clear").click();
    await page.waitForTimeout(6500);
    const [download] = await Promise.all([page.waitForEvent("download"), page.locator("#diag-download").click()]);
    const log = JSON.parse(await fs.readFile(await download.path(),"utf8"));
    const s = log.samples.filter(sample => sample.frames > 0);
    const sum = k => s.reduce((total,v) => total + v[k],0);
    assert.ok(s.length && s.every(v => v.quality === "native" && v.frame.join("x") === "2800x1575"));
    assert.equal(sum("errors"),0);
    const round = n => Math.round(n*10)/10;
    console.log(JSON.stringify({
      build: reference ? "reference" : "current", variant: s[0].wasm, thread: s[0].frameThread, decoder: s[0].decodeThread,
      frames: sum("frames"), frameKB: round(sum("bytes")/sum("frames")/1000),
      decryptMs: round(sum("decryptMs")/sum("frames")), decodeMs: round(sum("decodeMs")/sum("decoded")),
      MBps: round(sum("bytes")/sum("decryptMs")/1000), paintedFps: round(sum("painted")*1000/sum("duration")),
    }));
  } finally {
    await page.close();
  }
}

async function main() {
  const origin = process.argv[2];
  assert.equal(new URL(origin).hostname,"127.0.0.1");
  const browser = process.env.LAN_CONTROL_TEST_WEBKIT
    ? await require("playwright").webkit.launch({headless:true}) : await headlessChromium();
  try {
    const reference = process.env.LAN_CONTROL_BENCH_REFERENCE;
    if (reference) await measure(browser,origin,reference);
    await measure(browser,origin);
  } finally {
    await browser.close();
  }
}
main().catch(error => {
  console.error(error.stack.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
