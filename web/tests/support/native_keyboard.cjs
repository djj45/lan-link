const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const { headlessChromium } = require("./lan-browser.cjs");

const webkit = !!process.env.LAN_CONTROL_TEST_WEBKIT;
const origin = process.argv[2];
const active = "#native-keyboard-input:focus";
const toggle = "[data-native-keyboard]:visible";

async function preview(page, name) {
  if (!process.env.LAN_CONTROL_TEST_PREVIEW) return;
  const path = require("node:path");
  await page.screenshot({ path: path.join(process.env.LAN_CONTROL_TEST_PREVIEW, name + ".png") });
}

async function testKeyboard(browser, tablet) {
  const host = await browser.newPage();
  await host.goto(origin + "/host");
  await host.locator("#qr-box svg").waitFor();
  const fragment = new URL(await host.locator("#pairing-url").textContent()).hash;
  const page = await browser.newPage({
    viewport: tablet ? {width: 820, height: 1180} : {width: 1440, height: 903},
    isMobile: tablet, hasTouch: tablet,
    userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/18.2 " +
      (tablet ? "Mobile/15E148 " : "") + "Safari/605.1.15",
  });
  const errors = [];
  page.on("pageerror", e => errors.push(e.name));
  page.setDefaultTimeout(8000);
  if (!tablet) await page.addInitScript(() => Object.defineProperty(navigator, "maxTouchPoints", { get: () => 0 }));
  await page.goto(origin + "/?join=1" + fragment);
  await page.getByText("已加密连接", { exact: true }).waitFor();
  assert.equal(new URL(page.url()).hash, "");

  // Opening the bare origin uses a new handshake for this paired browser.
  const verified = page.waitForResponse("**/api/session/verify");
  await page.goto(origin + "/");
  assert.equal((await verified).status(), 200);
  await page.getByText("已加密连接", { exact: true }).waitFor();

  const click = async selector => tablet ? page.locator(selector).tap() : page.locator(selector).click();
  await click('[data-panel="screen"]');
  await page.locator("[data-native-keyboard]:enabled").first().waitFor({ state: "attached" });
  if (tablet && !await page.evaluate(() => matchMedia("(pointer: fine), (any-hover: hover)").matches)) {
    assert.equal(await page.locator(toggle).count(), 0);
    await page.keyboard.press("Shift");
  }
  await page.locator("[data-native-keyboard]:enabled:visible").waitFor();
  await click("#screen-canvas");
  await page.keyboard.type("off");
  assert.equal(await page.locator(active).count(), 0);
  await click(toggle);
  await page.locator(active).waitFor();
  await click("#screen-canvas");
  await page.locator(active).waitFor();
  await preview(page, tablet ? "native-tablet" : "native-desktop");
  await page.keyboard.type(tablet ? "t" : "m");
  if (!webkit && !tablet) {
    // Real browser composition (including pre-edit revisions), in addition
    // to both simulated orderings of the final IME events below.
    const ime = await page.context().newCDPSession(page);
    for (const text of ["zh", "zhong"]) {
      await ime.send("Input.imeSetComposition", {text, selectionStart: text.length, selectionEnd: text.length});
    }
    await ime.send("Input.insertText", {text: "中文🙂"});
    await ime.detach();
  } else {
    await page.keyboard.insertText("中文🙂");
  }
  await page.keyboard.press("Meta+c");
  await page.keyboard.press("Meta+v");
  await page.keyboard.press("Control+Shift+z");
  await page.keyboard.press("Shift+Tab");
  await page.keyboard.press("Enter");
  await page.keyboard.press("Backspace");
  await page.keyboard.down("ArrowRight");
  await page.keyboard.down("ArrowRight");
  await page.keyboard.up("ArrowRight");

  await page.locator(active).evaluate(el => {
    const emit = (type, data) => el.dispatchEvent(new CompositionEvent(type, { bubbles: true, data }));
    const input = (value, isComposing) => {
      el.value = value;
      el.dispatchEvent(new InputEvent("input", { data: value, bubbles: true, isComposing,
        inputType: isComposing ? "insertCompositionText" : "insertText" }));
    };
    emit("compositionstart", "");
    input("ce", true);
    el.dispatchEvent(new KeyboardEvent("keydown", {key: "Enter", bubbles: true}));
    input("测", true);
    emit("compositionend", "测");
    input("测", false);
    emit("compositionstart", "");
    input("discarded", true);
    emit("compositionend", "");
    if (el.value) throw new Error("composition retained");
    const paste = new Event("paste", { bubbles: true, cancelable: true });
    if (el.dispatchEvent(paste)) throw new Error("local paste enabled");
    if (el.dispatchEvent(new InputEvent("beforeinput", {
      inputType: "deleteContentBackward", bubbles: true, cancelable: true,
    }))) throw new Error("virtual backspace missed");
  });

  // Losing focus during a composition must cancel any pending draft.
  await page.locator(active).evaluate(el => {
    el.dispatchEvent(new CompositionEvent("compositionstart"));
    el.value = "private-draft";
    window.dispatchEvent(new Event("blur"));
    el.dispatchEvent(new CompositionEvent("compositionend", { data: "private-draft" }));
  });
  assert.equal(await page.locator("#native-keyboard-input").inputValue(), "");
  assert.equal(await page.locator(active).count(), 0);
  await page.keyboard.type("local");
  await click("#screen-canvas");
  await page.locator(active).waitFor();
  await page.keyboard.press("Control+v");
  await click(toggle);
  assert.equal(await page.locator(toggle).getAttribute("aria-pressed"), "false", "keyboard switch failed to turn off");
  assert.equal(await page.locator(active).count(), 0, "switch failed to clear focus");
  await page.keyboard.type("disabled");
  await click("#screen-canvas");
  assert.equal(await page.locator(active).count(), 0);
  await click(toggle);
  await page.locator(active).waitFor();

  if (!tablet) {
    await click("#btn-float-menu-toggle");
    await click("#screen-float-menu [data-diagnostics]");
    await page.keyboard.type("dialog");
    const download = page.waitForEvent("download");
    await click("#diag-download");
    const report = await fs.readFile(await (await download).path(), "utf8");
    assert.doesNotMatch(report, /private-draft|中文|测|ArrowRight|Backspace|Meta\+|discarded|ticket=/u);
    await click("#diagnostics form button");
    await click("#btn-exit-fullscreen");
    await page.locator("#btn-screen-fullscreen").waitFor();
  }
  await click("#btn-screen-kb-toggle");
  await page.locator("#screen-quick-input").fill("local-draft");
  assert.equal(await page.locator(toggle).getAttribute("aria-pressed"), "false");
  await click(toggle);
  await page.locator(active).waitFor();
  assert.equal(await page.locator("#screen-mini-kb").isVisible(), false);
  await page.keyboard.press("Tab");
  await page.keyboard.press("Control+Alt+k");
  assert.equal(await page.locator(toggle).getAttribute("aria-pressed"), "false");
  assert.equal(await page.locator(active).count(), 0);
  await click(toggle);
  await click('[data-panel="pointer"]');
  await page.keyboard.type("anotherpanel");
  assert.equal(await page.locator(active).count(), 0);
  await click('[data-panel="screen"]');
  await page.locator("[data-native-keyboard]:enabled:visible").waitFor();
  await click("#screen-canvas");
  await page.locator(active).waitFor();

  // Only the isolated test host issues and revokes these disposable credentials.
  await host.reload();
  await host.getByRole("button", { name: "解除授权", exact: true }).click();
  await page.getByText("授权已失效", { exact: true }).waitFor();
  assert.equal(await page.locator(active).count(), 0);
  assert.ok(await page.locator(toggle).isDisabled());
  await page.keyboard.type("revoked");
  await page.goto(origin + "/");
  await page.getByText("未配对", { exact: true }).waitFor();
  assert.equal(await page.evaluate(() => !!localStorage.getItem("lan_control_session_v2")), false);
  assert.deepEqual(errors, []);
  await page.close();
  await host.close();
}

async function run() {
  assert.equal(new URL(origin).hostname, "127.0.0.1");
  const browser = webkit ? await require("playwright").webkit.launch({ headless: true }) : await headlessChromium();
  try {
    const fresh = await browser.newPage();
    await fresh.goto(origin + "/");
    await fresh.getByText("未配对", { exact: true }).waitFor({ timeout: 6000 });
    await fresh.locator('[data-panel="screen"]').click();
    assert.ok(await fresh.locator(toggle).isDisabled());
    await fresh.keyboard.type("unpaired");
    await fresh.close();
    await testKeyboard(browser, false);
    await testKeyboard(browser, true);
  } finally {
    await browser.close();
  }
}

run().catch(e => {
  console.error(e.stack.replace(/(ticket|auth)=[^\s]+/g, "$1=[hidden]"));
  process.exitCode = 1;
});
