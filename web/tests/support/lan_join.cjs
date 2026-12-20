// The two isolated Hosts run on ephemeral loopback ports with mock input.
const assert = require("node:assert/strict");
const { headlessChromium } = require("./lan-browser.cjs");

async function run() {
  const [target, local] = process.argv.slice(2).map(u => new URL(u));
  for (const u of [target, local]) assert.equal(u.hostname, "127.0.0.1");
  const browser = process.env.LAN_CONTROL_TEST_WEBKIT
    ? await require("playwright").webkit.launch({ headless: true })
    : await headlessChromium();
  try {
    const left = await browser.newPage();
    const context = await browser.newContext();
    context.setDefaultTimeout(9000);
    const right = await context.newPage();
    left.setDefaultTimeout(9000);
    const issues = [];
    context.on("page", page => {
      page.on("pageerror", e => issues.push(e.name));
      page.on("response", r => {
        if (r.status() >= 400) issues.push(new URL(r.url()).pathname + " " + r.status());
      });
    });
    await Promise.all([left.goto(target.origin + "/host"), right.goto(local.origin + "/host")]);
    await left.locator("#btn-lan-join-open").click();
    await left.locator("#btn-lan-join-close").waitFor();
    await right.locator("#lan-join-ip").fill(target.hostname);
    await right.locator("#lan-join-port").fill(target.port);
    await right.locator("#btn-lan-join-manual").click();
    const code = await right.locator("#lan-outgoing-box .sas-code").textContent();
    assert.ok(/^\d{3} \d{3}$/.test(code));
    assert.ok(await left.locator("#pending-join-list .sas-code").textContent() === code);
    await left.getByText("同意（控制与互传）", {exact: true}).click();
    const open = right.getByText("打开对方页面", {exact: true});
    await open.waitFor();
    const link = await open.getAttribute("href");
    const home = right.getByText("打开配对首页", {exact: true});
    const entry = target.href + "?join=1";
    assert.equal(await home.getAttribute("href"), entry);
    assert.ok(link.startsWith(entry + "#ticket="));
    // A blank browser document consumes no ticket. A retry must still point
    // at the actual one-time link, even after the old 800 ms timer.
    await context.route(entry, route => route.fulfill({
      contentType: "text/html", body: "<!doctype html><title>Blank</title>",
    }), {times: 1});
    const [blank] = await Promise.all([context.waitForEvent("page"), open.click()]);
    await blank.waitForLoadState();
    assert.equal(await blank.title(), "Blank");
    await blank.close();
    await right.waitForTimeout(950);
    const retry = right.getByText("重试一次性链接", {exact: true});
    assert.ok(await retry.getAttribute("href") === link);
    const [page] = await Promise.all([context.waitForEvent("page"), retry.click()]);
    await page.getByText("已加密连接", {exact: true}).waitFor();
    assert.equal(page.url(), entry);
    await page.close();

    // A different browser uses a fresh link. The URL stays credential-free
    // through input validation, pairing, and a subsequent reload.
    const other = await browser.newPage();
    other.setDefaultTimeout(9000);
    let requests = 0;
    other.on("request", req => {
      const u = new URL(req.url());
      if (u.pathname === "/api/pair") requests++;
      if (u.search.includes("ticket") || u.hash) issues.push("credential in request URL");
    });
    await other.goto(await home.getAttribute("href"));
    const field = other.locator("#pairing-link");
    const pair = other.locator("#pairing-manual button");
    const fresh = await left.locator("#pairing-url").textContent();
    assert.equal(new URL(fresh).search, "?join=1");
    const localLink = entry + new URL(fresh).hash;
    await field.fill(fresh);
    await pair.click();
    assert.equal(await field.inputValue(), "");
    await other.locator("#pairing-banner").filter({hasText:"须与当前页面一致"}).waitFor();
    assert.equal(requests, 0);
    await field.fill(link);
    await pair.click();
    await other.getByText("配对未完成", {exact: true}).waitFor();
    assert.equal(await field.inputValue(), "");
    await field.fill(localLink);
    await field.press("Enter");
    await other.getByText("已加密连接", {exact: true}).waitFor();
    assert.equal(requests, 2);
    assert.equal(await field.isVisible(), false);
    assert.equal(await field.inputValue(), "");
    assert.equal(other.url(), target.href + "?join=1");
    assert.equal(await other.evaluate(() => /tkt_/.test(JSON.stringify([localStorage, sessionStorage]))), false);
    await other.reload();
    await other.getByText("已加密连接", {exact: true}).waitFor();
    assert.equal(requests, 2);
    assert.deepEqual(issues, []);
  } finally {
    await browser.close();
  }
}

run().catch(e => {
  console.error(e.stack.replace(/(ticket|auth|pk)=[^\s&]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
