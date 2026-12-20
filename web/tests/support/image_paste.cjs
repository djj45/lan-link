const assert = require("node:assert/strict");
const { headlessChromium, remote } = require("./lan-browser.cjs");
const webkit = !!process.env.LAN_CONTROL_TEST_WEBKIT;

async function paste(page, type = "image/png", target = "body") {
  return page.locator(target).evaluate(async (el, type) => {
    const canvas = document.createElement("canvas");
    canvas.width = 14;
    canvas.height = 12;
    const ctx = canvas.getContext("2d");
    ctx.fillStyle = "#00aaff";
    ctx.fillRect(0, 0, 14, 12);
    const blob = await new Promise(resolve => canvas.toBlob(resolve, "image/png"));
    const files = type ? [new File([blob], "secret-value.png", { type })] : [];
    const event = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(event, "clipboardData", { value: {
      files, items: files.map(file => ({kind: "file", getAsFile: () => file})),
    }});
    return !el.dispatchEvent(event);
  }, type);
}
async function run() {
  const origin = process.argv[2];
  assert.equal(new URL(origin).hostname, "127.0.0.1");
  const phone = origin.replace("127.0.0.1", "172.20.10.2");
  const browser = webkit ? await require("playwright").webkit.launch({ headless: true }) : await headlessChromium();
  try {
    const host = await browser.newPage();
    host.setDefaultTimeout(9500);
    const issues = [];
    host.on("pageerror", e => issues.push(e.name));
    // Keep the real system clipboard untouched, even on a loopback secure origin.
    await host.addInitScript(() => {
      Object.defineProperty(navigator, "clipboard", {value: {write: async items => {
        const image = await items[0].getType("image/png");
        window.testCopied = [image.type, image.size > 0];
      }}});
    });
    await host.goto(origin + "/host");
    await host.locator("#qr-box svg").waitFor();
    await host.locator("#nic-tabs button").filter({hasText: "172.20.10.2"}).click();
    // WebKit's Playwright route.fetch drops XHR Blob bodies. Exercise a
    // real un-intercepted WebKit socket and the HTTP clipboard fallback.
    const alice = webkit ? { page: await browser.newPage(), requests: [], errors: [] }
      : await remote(browser, new Map([[phone, origin]]), true);
    const {page} = alice;
    const http = [];
    page.on("response", r => {
      const path = new URL(r.url()).pathname;
      if (path === "/api/files/upload") http.push([r.status(), r.request().postDataBuffer()?.length]);
    });
    const link = new URL(await host.locator("#pairing-url").textContent());
    if (webkit) {
      page.setDefaultTimeout(8000);
      page.on("pageerror", e => alice.errors.push(e.name));
      page.on("request", r => alice.requests.push(new URL(r.url()).pathname));
      await page.addInitScript(() => Object.defineProperty(navigator, "clipboard", {value: undefined}));
    }
    await page.goto(webkit ? origin + "/?join=1" + link.hash : link.href);
    await page.getByText("已加密连接", {exact: true}).waitFor();
    if (!webkit) assert.equal(await page.evaluate(() => isSecureContext), false);
    assert.equal(await paste(page), false);
    await page.locator('[data-panel="clipboard"]').click();
    assert.equal(await paste(page, null, "#clipboard-text"), false);
    assert.equal(await paste(page, "image/svg+xml", "#clipboard-text"), false);
    await page.locator('[data-target-id="host"]').click();
    assert.equal(await paste(page, "image/png", "#clipboard-text"), true);
    await page.locator(".image-dialog img").waitFor();
    assert.equal(await page.locator(".image-dialog img").count(), 1);
    assert.match(await page.locator(".image-dialog h2").textContent(), /主机/);
    await page.getByText("取消", {exact: true}).click();
    await page.locator(".image-dialog").waitFor({state: "detached"});
    assert.equal(alice.requests.includes("/api/files/upload"), false);

    // No automatic fallback to a different recipient when selection changes.
    await paste(page);
    await page.locator(".image-dialog img").waitFor();
    await page.locator('[data-target-id="all"]').evaluate(b => b.click());
    await page.getByText("发送图片", {exact: true}).click();
    await page.locator(".image-dialog").waitFor({state: "detached"});
    assert.equal(alice.requests.includes("/api/files/upload"), false);
    await page.locator('[data-target-id="host"]').click();
    await paste(page);
    await page.getByText("发送图片", {exact: true}).click();
    await page.locator("#upload-speed-label").filter({ hasText: /完成|请重试/ }).waitFor();
    assert.equal(await page.locator("#upload-speed-label").textContent(), "完成", JSON.stringify({http, errors: alice.errors}));
    assert.equal(alice.requests.filter(p => p === "/api/files/upload").length, 1);
    const first = host.locator("#host-file-list .device-row").filter({hasText: "Paste_"});
    await first.waitFor();
    await first.getByText("复制图片", {exact: true}).click();
    await host.getByText("复制到剪贴板", {exact: true}).click();
    await host.getByText(/已复制，可以直接粘贴/).waitFor();
    assert.deepEqual(await host.evaluate(() => window.testCopied), ["image/png", true]);
    await host.locator(".image-dialog").getByText("关闭", {exact: true}).click();

    await host.locator("#host-target option").nth(1).waitFor({state: "attached"});
    await host.locator("#host-target").selectOption({index: 1});
    assert.equal(await paste(host), true);
    await host.getByText("发送图片", {exact: true}).click();
    const toast = page.locator("#peer-drop-toast");
    await toast.locator("img").waitFor();
    await toast.getByText("复制图片", {exact: true}).click();
    await page.locator(".image-dialog").getByText(/右键或长按/).waitFor();
    assert.equal(await page.locator(".image-dialog img").evaluate(img => img.naturalWidth), 14);
    await page.locator(".image-dialog").getByText("关闭", {exact: true}).click();
    await page.locator(".image-dialog").waitFor({state: "detached"});
    await page.locator("#btn-close-peer-toast").click();
    await page.locator("#latency-pill").click();
    await page.locator("#diag-send").click();
    await page.locator("#diag-status").getByText("已发到主机互传目录", {exact: true}).waitFor();
    await host.locator("#host-file-list").getByText(/LAN-Control-.*\.json/).waitFor();
    assert.deepEqual(issues, []);
    assert.deepEqual(alice.errors, []);
  } finally {
    await browser.close();
  }
}
run().catch(e => {
  console.error(e.stack.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
