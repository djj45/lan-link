// Optional real-browser regression. Node handles only the network relay so
// Chromium sees an ordinary HTTP origin while the Host stays on loopback.
const assert = require("node:assert/strict");
const { createHash, X509Certificate } = require("node:crypto");
const { buffer: readDownload } = require("node:stream/consumers");
const origin = process.argv[2];
// The test Host advertises a wired network and a phone hotspot. Keep all
// traffic on loopback while running the browser at the hotspot IP origin.
const phoneOrigin = origin.replace("127.0.0.1", "172.20.10.2");

const { headlessChromium, remote } = require("./lan-browser.cjs");
const phone = (browser, desktop = false) => remote(browser, new Map([[phoneOrigin, origin]]), desktop);

async function sendFile(from, to, target, name, buffer, drop = false) {
  await from.locator(`[data-target-id="${target}"]`).click();
  if (drop) {
    await from.locator(".file-hero").evaluate((el, {name, bytes}) => {
      const dataTransfer = new DataTransfer();
      dataTransfer.items.add(new File([new Uint8Array(bytes)],name));
      el.dispatchEvent(new DragEvent("drop", { dataTransfer, bubbles: true, cancelable: true }));
    }, {name, bytes:[...buffer]});
  } else {
    await from.locator("#input-file-picker").setInputFiles({
      name, mimeType: "application/octet-stream", buffer,
    });
  }
  await from.locator("#upload-speed-label").getByText("完成", { exact: true }).waitFor();
  const file = to.locator(".shared-file-row").filter({ hasText: name });
  const downloaded = to.waitForEvent("download");
  await file.locator(".download-pill").click();
  const downloadedFile = await downloaded;
  assert.equal(downloadedFile.suggestedFilename(), name);
  assert.ok((await readDownload(await downloadedFile.createReadStream())).equals(buffer));
}

async function main() {
  const browser = await headlessChromium();
  try {
    const host = await browser.newPage();
    host.setDefaultTimeout(7000);
    async function scanURL(access = "control") {
      await host.goto(origin + "/host");
      await host.locator("#qr-box svg").waitFor();
      await host.locator("#nic-tabs button").filter({ hasText: "172.20.10.2" }).click();
      if (await host.locator("#ticket-access").inputValue() !== access) {
        const issued = host.waitForResponse("**/api/host/ticket?access=" + access);
        await host.selectOption("#ticket-access", access);
        assert.equal((await issued).status(), 200);
        await host.locator("#ticket-access:enabled").waitFor();
      }
      const url = new URL(await host.locator("#pairing-url").textContent());
      assert.equal(url.origin, phoneOrigin);
      assert.ok(url.hash.includes("ticket="));
      return url.href;
    }

    const alice = await phone(browser);
    const used = await scanURL();
    await alice.page.goto(used);
    const id = await alice.connected();
    const windows = process.platform === "win32";
    assert.equal(await host.locator("#windows-help").isVisible(), windows);
    assert.equal(await alice.page.locator('[data-mod="meta"]').textContent(), windows ? "Win" : "Cmd ⌘");
    assert.equal(await alice.page.locator('[data-mod="alt"]').textContent(), windows ? "Alt" : "Opt ⌥");
    assert.equal(await alice.page.locator("#screen-perm-card").textContent().then(s => s.includes("解锁 Windows")), windows);
    assert.equal(await alice.page.locator('#deck-grid [data-action="mission_control"]').textContent(), windows ? "任务视图" : "调度中心");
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

    // A failed scan must not silently reuse the old connection. The original
    // credential remains usable on a normal reload without a QR fragment.
    await alice.page.goto(used);
    await alice.page.getByText("配对未完成", { exact: true }).waitFor();
    assert.match(await alice.page.locator("#pairing-banner").textContent(), /过期/);
    assert.equal(alice.sessions.length, 3);
    await alice.page.reload();
    assert.equal(await alice.connected(), id);

    const bob = await phone(browser);
    await bob.page.goto(await scanURL());
    const idB = await bob.connected();
    assert.notEqual(idB, id);
    await alice.page.locator('[data-panel="clipboard"]').click();
    await alice.page.locator(`[data-target-id="${idB}"]`).click();
    await alice.page.locator("#clipboard-text").fill("前向保密测试");
    await alice.page.locator("#btn-peer-send-text").click();
    await bob.page.getByText("前向保密测试", { exact: true }).first().waitFor();
    await bob.page.locator('[data-panel="clipboard"]').click();
    await sendFile(alice.page, bob.page, idB, "roundtrip.bin", Buffer.alloc(270111, 0x38));
    await sendFile(bob.page, alice.page, id, "reply.bin", Buffer.alloc(5189, 0x6b));
    assert.deepEqual([...alice.errors, ...bob.errors], []);

    const pc = await phone(browser, true);
    await pc.page.goto(await scanURL("transfer"));
    const desktopId = await pc.connected();
    await pc.page.locator("#panel-clipboard").waitFor();
    assert.equal(await pc.page.locator("#tabbar").isVisible(), false);
    assert.equal(await pc.page.locator("#btn-clip-pull").isVisible(), false);
    await sendFile(pc.page, bob.page, idB, "desktop.bin", Buffer.alloc(33003, 0x5c), true);
    await host.reload();
    await host.locator(`#host-target option[value="${desktopId}"]`).waitFor({state: "attached"});
    await host.selectOption("#host-target", desktopId);
    await host.locator("#host-file-input").setInputFiles({
      name: "pc-to-pc.txt", mimeType: "text/plain", buffer: Buffer.from("private to PC"),
    });
    await pc.page.locator(".shared-file-row").filter({hasText:"pc-to-pc.txt"}).waitFor();
    await alice.page.locator("#btn-refresh-files").click();
    assert.equal(await alice.page.getByText("pc-to-pc.txt", {exact:true}).count(), 0);
    await pc.page.reload();
    assert.equal(await pc.connected(), desktopId);
    assert.equal(await pc.page.locator("#tabbar").isVisible(), false);
    assert.deepEqual(pc.errors, []);
    await host.locator(".device-row").filter({ hasText: desktopId }).getByRole("button", { name: "解除授权" }).click();
    await pc.page.getByText("授权已失效", { exact: true }).waitFor();
    assert.equal(await host.locator("#host-target").inputValue(), desktopId);
    assert.deepEqual(await host.locator("#host-target").evaluate(select => ({
      disabled:select.selectedOptions[0]?.disabled, missing:select.selectedOptions[0]?.text.includes("不可用"),
    })), {disabled:true, missing:true});
    await host.locator("#host-file-input").setInputFiles({
      name: "not-shared.txt", mimeType: "text/plain", buffer: Buffer.from("must not broadcast"),
    });
    await host.locator("#host-upload-status").getByText(/重新选择/).waitFor();

    await host.reload();
    await host.locator(".device-row").filter({ hasText: idB }).getByRole("button", { name: "解除授权" }).click();
    await bob.page.getByText("授权已失效", { exact: true }).waitFor();
    assert.equal(await bob.page.evaluate(() => localStorage.getItem("lan_control_session_v2")), null);
    assert.equal(await alice.connected(), id);

    const offline = await phone(browser);
    await offline.page.route(url => /\/lan_crypto_\w+\.wasm$/.test(url.pathname), route => route.abort());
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
    await Promise.all([alice.page.waitForRequest("**/api/session/epoch"), host.locator("#mode-https").click()]);
    await host.locator('#mode-https[aria-pressed="true"]').waitFor();
    const secure = new URL(await host.locator("#pairing-url").textContent());
    assert.equal(secure.protocol, "https:");
    assert.equal(secure.hostname, "172.20.10.2");
    assert.ok(plain.hash !== secure.hash);
    const downloadReady = host.waitForEvent("download");
    await host.locator("#download-ca").click();
    const download = await downloadReady;
    assert.match(download.suggestedFilename(), /\.cer$/);
    const der = await readDownload(await download.createReadStream());
    assert.equal(new X509Certificate(der).ca, true);
    const fingerprint = createHash("sha256").update(der).digest("hex").toUpperCase();
    assert.equal((await host.locator("#tls-fingerprint").textContent()).replace(/\s/g, ""), fingerprint);
    await host.reload();
    await host.locator('#mode-https[aria-pressed="true"]').waitFor();
    assert.equal(new URL(await host.locator("#pairing-url").textContent()).hostname, "172.20.10.2");
    host.once("dialog", d => d.accept());
    await host.locator("#mode-http").click();
    await host.locator('#mode-http[aria-pressed="true"]').waitFor();
    assert.equal(new URL(await host.locator("#pairing-url").textContent()).protocol, "http:");
    assert.equal(await host.locator("#download-ca").isVisible(), false);
    assert.equal(await alice.connected(), id);
    // Simulate the next real status response after losing the last LAN NIC.
    await host.route("**/api/host/status", async route => {
      const response = await route.fetch();
      await route.fulfill({response, json: {...await response.json(), nics: []}});
    });
    await host.locator("#no-lan").waitFor();
    assert.equal(await host.locator("#pairing-url").textContent(), "");
    assert.equal(await host.locator("#qr-box svg").count(), 0);
  } finally {
    await browser.close();
  }
}

main().catch(error => {
  console.error(error.message.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
