const assert = require("node:assert/strict");

// Playwright's page.routeWebSocket does not see a dedicated worker's
// socket. Route both contexts through the same per-page loopback listener.
// Only the disposable hosts supplied by this test can receive traffic.
const http = require("node:http");
async function remote(browser, destinations, desktop = false) {
  for (const address of destinations.values()) assert.equal(new URL(address).hostname, "127.0.0.1");
  const sessions = [];
  const requests = [];
  const errors = [];
  let socket;
  const relay = http.createServer();
  const forward = (req, response, head) => {
    const land = "http://" + req.headers.host;
    const target = destinations.get(land);
    const url = new URL(req.url, land);
    const upgrade = head !== undefined;
    if (!target || url.host !== req.headers.host || url.hash ||
        url.href.includes("ticket=") || url.href.includes("from=") ||
        (upgrade && (url.pathname !== "/ws" || req.headers.origin !== land))) {
      errors.push("unexpected_resource");
      return response.destroy();
    }
    const local = new URL(target);
    const headers = { ...req.headers, host: local.host };
    delete headers["proxy-connection"];
    if (headers.origin === land) headers.origin = target;
    const upstream = http.request({
      hostname: local.hostname, port: local.port, method: req.method,
      path: url.pathname + url.search, headers,
    });
    upstream.on("error", () => response.destroy());
    if (!upgrade) {
      requests.push(url.pathname);
      upstream.on("response", reply => {
        const policy = reply.headers["content-security-policy"];
        if (policy) reply.headers["content-security-policy"] =
          policy.replace("ws://" + local.host + ";", "ws://" + url.host + ";");
        response.writeHead(reply.statusCode, reply.headers);
        reply.pipe(response);
      });
      req.pipe(upstream);
      return;
    }
    sessions.push(url.searchParams.get("sid"));
    socket = response;
    upstream.on("response", () => response.destroy());
    upstream.on("upgrade", (reply, wire, extra) => {
      const headers = Object.entries(reply.headers).map(([key, value]) => key + ": " + value);
      response.write(["HTTP/1.1 101 Switching Protocols", ...headers, "", ""].join("\r\n"));
      if (extra.length) response.write(extra);
      if (head.length) wire.write(head);
      wire.on("error", () => response.destroy());
      response.on("error", () => wire.destroy());
      response.on("close", () => wire.destroy());
      wire.pipe(response).pipe(wire);
    });
    upstream.end();
  };
  relay.on("request", forward);
  relay.on("upgrade", forward);
  relay.on("connect", (req, client, head) => {
    if (!destinations.has("http://" + req.url) || head.length) return client.destroy();
    client.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    relay.emit("connection", client);
  });
  await new Promise(resolve => relay.listen(0, "127.0.0.1", resolve));
  relay.unref();
  const proxy = { server: "http://127.0.0.1:" + relay.address().port };
  const page = await browser.newPage(desktop ? {proxy, viewport: {width: 1200, height: 900}} :
    { proxy, viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  page.setDefaultTimeout(7000);
  page.once("close", () => { socket?.destroy(); relay.close(); });
  page.on("pageerror", e => errors.push(e.name));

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

  return { page, requests, sessions, connected, disconnect: () => socket.destroy(), errors };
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
