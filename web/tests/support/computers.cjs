const assert = require("node:assert/strict");
const { headlessChromium, remote } = require("./lan-browser.cjs");

// Each loopback Host has its own independent grants and input recorder.
// Route only the advertised test addresses, never the real network.
async function readHost(consoleOrigin) {
  const html = await (await fetch(consoleOrigin + "/host")).text();
  const token = html.match(/name="console-token" content="([^"]+)"/)?.[1];
  const status = async () => (await fetch(consoleOrigin + "/api/host/status", {
    headers: { "X-Console-Token": token, Origin: consoleOrigin },
  })).json();
  const qr = new URL((await status()).nics[0].pairingUrl);
  return { consoleOrigin, qr, status };
}

async function main() {
  const [a, b] = await Promise.all(process.argv.slice(2).map(readHost));
  const destinations = new Map([[a.qr.origin, a.consoleOrigin], [b.qr.origin, b.consoleOrigin]]);
  const browser = await headlessChromium();
  try {
    const phone = await remote(browser, destinations);
    const { page } = phone;
    await page.goto(a.qr.href);
    const idA = await phone.connected();
    await page.locator("#btn-left-click").click();
    // Simulate a separate native camera scan. Both sessions are now saved
    // in this browser context, each at its own origin.
    await page.goto(b.qr.href);
    const idB = await phone.connected();
    assert.notEqual(idA, idB);
    await page.locator("#open-computers").click();
    assert.equal(await page.locator("#current-computer").textContent(), b.qr.origin);
    await page.locator("#computer-address").fill(a.qr.href);
    await page.locator("#save-computer").click();
    await page.locator("#computer-message").getByText(/不要粘贴/).waitFor();
    assert.equal(await page.evaluate(() => localStorage.getItem("lan_control_computers_v1")), null);
    await page.locator("#computer-address").fill(a.qr.host);
    await page.locator("#computer-label").fill("书房");
    await page.locator("#save-computer").click();
    assert.deepEqual(await page.evaluate(() => JSON.parse(localStorage.getItem("lan_control_computers_v1"))),
      [{origin: a.qr.origin, label: "书房"}]);
    await page.reload();
    assert.equal(await phone.connected(), idB);
    await page.locator("#btn-right-click").click();
    await page.locator("#open-computers").click();
    await page.locator(".computer-link").filter({hasText:"书房"}).click();
    await page.waitForURL(url => url.origin === a.qr.origin);
    assert.equal(await phone.connected(), idA);
    await page.locator("#btn-left-click").click();
    await page.locator("#btn-drag-lock").click();
    await page.locator("#open-computers").click();
    await page.locator(".computer-link").filter({hasText:"返回上一台"}).click();
    await page.waitForURL(url => url.origin === b.qr.origin);
    assert.equal(await phone.connected(), idB);
    await page.locator("#open-computers").click();
    await page.getByRole("button", { name: "移除 " + a.qr.origin }).click();
    assert.equal(await page.locator(".computer-link").count(), 0);
    assert.equal(await phone.connected(), idB);
    assert.equal(phone.requests.filter(p => p === "/api/pair").length, 2);
    assert.equal((await a.status()).devices.length, 1);
    assert.equal((await b.status()).devices.length, 1);
    assert.deepEqual(phone.errors, []);
    // PC-to-PC in a separate desktop browser. Exercise physical mouse
    // events over the same wire protocol and the mock input sink.
    const desktop = await remote(browser, destinations, true);
    const next = (await a.status()).nics[0].pairingUrl;
    await desktop.page.goto(next);
    await desktop.connected();
    const pad = desktop.page.locator("#touchpad-surface");
    await pad.click({button: "right"});
    await pad.click({button: "middle"});
    await pad.hover();
    await desktop.page.mouse.wheel(0, 48);
    await desktop.page.locator('[data-panel="keyboard"]').click();
    const copy = desktop.page.locator('#quick-shortcuts [data-key="c"]');
    assert.equal(await copy.getAttribute("data-modifiers"), process.platform === "win32" ? "ctrl" : "meta");
    await copy.click();
    await desktop.page.locator("#ime-input").fill("电脑间输入");
    await desktop.page.locator("#btn-key-enter").click();
    assert.deepEqual(desktop.errors, []);
  } finally {
    await browser.close();
  }
}
main().catch(error => {
  console.error(error.message.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
