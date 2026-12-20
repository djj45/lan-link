const assert = require("node:assert/strict");

async function remote(browser, destinations, desktop = false) {
  const page = await browser.newPage(desktop ? {viewport: {width: 1200, height: 900}} :
    { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  page.setDefaultTimeout(7000);
  const sessions = [];
  const requests = [];
  const errors = [];
  let socket;
  page.on("pageerror", e => errors.push(e.name));
  await page.route("**/*", async route => {
    const url = new URL(route.request().url());
    // WebKit also intercepts in-memory blob URLs. No LAN hop is necessary.
    if (url.protocol === "blob:" && destinations.has(url.origin)) return route.continue();
    requests.push(url.pathname);
    const origin = destinations.get(url.origin);
    if (!origin || url.hash || url.href.includes("ticket=") || url.href.includes("from=")) {
      errors.push("unexpected_resource");
      return route.abort();
    }
    // Translate both ends of the simulated LAN hop together. The real Host
    // checks the TCP destination and Origin and emits a matching WS policy.
    const headers = route.request().headers();
    if (headers.origin === url.origin) headers.origin = origin;
    const response = await route.fetch({ url: origin + url.pathname + url.search, headers, maxRedirects: 0 });
    const reply = response.headers();
    if (reply["content-security-policy"]) {
      reply["content-security-policy"] = reply["content-security-policy"]
        .replace("ws://" + new URL(origin).host + ";", "ws://" + url.host + ";");
    }
    await route.fulfill({ response, headers: reply });
  });
  await page.routeWebSocket("**/ws?*", route => {
    const url = new URL(route.url());
    const origin = destinations.get(url.origin.replace("ws:", "http:"));
    assert.ok(origin);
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

// A Windows cross-build can use the same local Chromium as the native build.
async function headlessChromium() {
  const { chromium } = require("playwright");
  const endpoint = process.env.LAN_CONTROL_TEST_CHROMIUM;
  if (!endpoint) return chromium.launch({ headless: true });
  const url = new URL(endpoint);
  assert.equal(url.protocol, "ws:");
  assert.equal(url.hostname, "127.0.0.1");
  return chromium.connect(endpoint);
}

module.exports = { headlessChromium, remote };
