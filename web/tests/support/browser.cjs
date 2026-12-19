// Optional real-browser regression. Node handles only the network relay so
// Chromium sees an ordinary HTTP origin while the Host stays on loopback.
const assert = require("node:assert/strict");
const { createHash, X509Certificate } = require("node:crypto");
const fs = require("node:fs");
const { chromium } = require("playwright");
const origin = process.argv[2];
const phoneOrigin = origin.replace("127.0.0.1", "mobile.lan-control.test");

async function phone(browser) {
  const page = await browser.newPage({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  page.setDefaultTimeout(7000);
  const sessions = [];
  const requests = [];
  const errors = [];
  let socket;
  page.on("pageerror", e => errors.push(e.name));
  await page.route("**/*", async route => {
    const url = new URL(route.request().url());
    requests.push(url.pathname);
    if (url.origin !== phoneOrigin || url.hash || url.href.includes("ticket=")) {
      errors.push("unexpected_resource");
      return route.abort();
    }
    const response = await route.fetch({ url: origin + url.pathname + url.search, maxRedirects: 0 });
    await route.fulfill({ response });
  });
  await page.routeWebSocket("**/ws?*", route => {
    const url = new URL(route.url());
    sessions.push(url.searchParams.get("sid"));
    const wire = new WebSocket(origin.replace("http:", "ws:") + "/ws" + url.search);
    socket = wire;
    const pending = [];
    wire.binaryType = "arraybuffer";
    wire.onopen = () => pending.forEach(message => wire.send(message));
    wire.onmessage = e => route.send(Buffer.from(e.data));
    wire.onclose = () => route.close().catch(() => {});
    route.onMessage(message => {
      if (wire.readyState === WebSocket.CONNECTING) pending.push(message);
      else if (wire.readyState === WebSocket.OPEN) wire.send(message);
    });
    route.onClose(() => wire.close());
    page.once("close", () => wire.close());
  });

  async function connected() {
    await page.getByText("已加密连接", { exact: true }).waitFor();
    assert.equal(new URL(page.url()).hash, "");
    const info = await page.evaluate(() => ({
      secure: isSecureContext,
      subtle: typeof crypto.subtle,
      pairing: JSON.parse(localStorage.getItem("lan_control_session_v2")),
    }));
    assert.equal(info.secure, false);
    assert.equal(info.subtle, "undefined");
    assert.deepEqual(Object.keys(info.pairing).sort(), ["deviceId", "deviceLabel", "hostFingerprint", "masterKeyB64"]);
    assert.match(sessions.at(-1), /^[A-Za-z0-9_-]{22}$/);
    assert.deepEqual(errors, []);
    return info.pairing.deviceId;
  }

  return { page, requests, sessions, connected, disconnect: () => socket.close(), errors };
}

async function main() {
  const browser = await chromium.launch({ headless: true });
  try {
    const host = await browser.newPage();
    host.setDefaultTimeout(7000);
    async function scanURL() {
      await host.goto(origin + "/host");
      await host.locator("#qr-box svg").waitFor();
      const url = new URL(await host.locator("#pairing-url").textContent());
      assert.ok(url.hash.includes("ticket="));
      return phoneOrigin + "/" + url.hash;
    }

    const alice = await phone(browser);
    await alice.page.goto(await scanURL());
    const id = await alice.connected();
    await alice.page.locator("#e2ee-pill").click();
    await alice.page.getByText(/已启用前向保密/).waitFor();
    await alice.page.locator("#security-details button").click();
    await alice.page.reload();
    assert.equal(await alice.connected(), id);
    const reopen = alice.page.waitForRequest("**/api/session/open");
    alice.disconnect();
    await reopen;
    assert.equal(await alice.connected(), id);
    assert.equal(new Set(alice.sessions).size, 3);
    assert.equal(alice.requests.filter(path => path === "/api/pair").length, 1);

    const bob = await phone(browser);
    await bob.page.goto(await scanURL());
    const idB = await bob.connected();
    assert.notEqual(idB, id);
    await alice.page.locator('[data-panel="clipboard"]').click();
    await alice.page.locator(`[data-target-id="${idB}"]`).click();
    await alice.page.locator("#clipboard-text").fill("前向保密测试");
    await alice.page.locator("#btn-peer-send-text").click();
    await bob.page.getByText("前向保密测试", { exact: true }).first().waitFor();
    await alice.page.locator("#input-file-picker").setInputFiles({
      name: "roundtrip.bin", mimeType: "application/octet-stream", buffer: Buffer.alloc(270111, 0x38),
    });
    await alice.page.locator("#upload-speed-label").getByText("完成", { exact: true }).waitFor();
    assert.deepEqual([...alice.errors, ...bob.errors], []);

    await host.reload();
    await host.locator(".device-row").filter({ hasText: idB }).getByRole("button", { name: "解除授权" }).click();
    await bob.page.getByText("授权已失效", { exact: true }).waitFor();
    assert.equal(await bob.page.evaluate(() => localStorage.getItem("lan_control_session_v2")), null);
    assert.equal(await alice.connected(), id);

    const offline = await phone(browser);
    await offline.page.route("**/lan_crypto_bg.wasm", route => route.abort());
    const unusedTicket = await scanURL();
    await offline.page.goto(unusedTicket);
    await offline.page.locator("#pairing-banner").getByText(/WebAssembly/).waitFor();
    assert.equal(new URL(offline.page.url()).hash, "");
    assert.ok(!offline.requests.some(path => path.startsWith("/api/")));
    assert.deepEqual(offline.errors, []);

    // A disabled storage API must not prevent pairing or in-memory reconnect.
    const privateTab = await phone(browser);
    await privateTab.page.addInitScript(() => {
      Object.defineProperty(window, "localStorage", {
        get() { throw new DOMException("Storage disabled", "SecurityError"); },
      });
    });
    await privateTab.page.goto(unusedTicket);
    await privateTab.page.getByText("已加密连接", { exact: true }).waitFor();
    const retry = privateTab.page.waitForRequest("**/api/session/open");
    privateTab.disconnect();
    await retry;
    await privateTab.page.getByText("已加密连接", { exact: true }).waitFor();
    assert.equal(new Set(privateTab.sessions).size, 2);
    assert.equal(privateTab.requests.filter(path => path === "/api/pair").length, 1);
    assert.deepEqual(privateTab.errors, []);

    // Switch using the same console tab. Nothing should be installed on the browser.
    const plain = new URL(await host.locator("#pairing-url").textContent());
    assert.equal(plain.protocol, "http:");
    const disconnected = alice.page.waitForRequest("**/api/session/epoch");
    await host.locator("#mode-https").click();
    await host.locator('#mode-https[aria-pressed="true"]').waitFor();
    const secure = new URL(await host.locator("#pairing-url").textContent());
    assert.equal(secure.protocol, "https:");
    assert.ok(plain.hash !== secure.hash);
    const downloadReady = host.waitForEvent("download");
    await host.locator("#download-ca").click();
    const download = await downloadReady;
    assert.match(download.suggestedFilename(), /\.cer$/);
    const der = fs.readFileSync(await download.path());
    assert.equal(new X509Certificate(der).ca, true);
    const fingerprint = createHash("sha256").update(der).digest("hex").toUpperCase();
    assert.equal((await host.locator("#tls-fingerprint").textContent()).replace(/\s/g, ""), fingerprint);
    await host.reload();
    await host.locator('#mode-https[aria-pressed="true"]').waitFor();
    await disconnected;
    host.once("dialog", d => d.accept());
    await host.locator("#mode-http").click();
    await host.locator('#mode-http[aria-pressed="true"]').waitFor();
    assert.equal(new URL(await host.locator("#pairing-url").textContent()).protocol, "http:");
    assert.equal(await host.locator("#download-ca").isVisible(), false);
    assert.equal(await alice.connected(), id);
  } finally {
    await browser.close();
  }
}

main().catch(error => {
  console.error(error.message.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
