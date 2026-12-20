import test from "node:test";
import assert from "node:assert/strict";
import {
  computerOrigin,
  parseShortcuts,
  returnOrigin,
  switchUrl,
} from "../src/capabilities/computers.ts";
import { detectMobileDeviceLabel } from "../src/protocol/session_client.ts";
import { correctedTabletLabel, formatDistinctDeviceLabel } from "../src/capabilities/peers.ts";

test("desktop-mode Android tablets replace only their own generated Linux label", () => {
  const ua = "Mozilla/5.0 (X11; Linux x86_64) Chrome/159.0 Safari/537.36 Edg/159";
  assert.equal(detectMobileDeviceLabel(ua, 0), "Linux 电脑");
  assert.equal(detectMobileDeviceLabel(ua, 1), "Linux 电脑");
  assert.equal(detectMobileDeviceLabel(ua, 5), "安卓平板");
  assert.equal(detectMobileDeviceLabel("X11; CrOS x86_64", 10), "Chromebook");
  assert.equal(detectMobileDeviceLabel("Linux; Android 14; Mobile", 5), "Android Browser");
  assert.equal(detectMobileDeviceLabel("Macintosh; Intel Mac OS X", 5), "iPad Safari");
  const deviceId = "rem_example_ABcd";
  const old = { deviceId, deviceLabel: formatDistinctDeviceLabel("Linux 电脑", deviceId) };
  assert.equal(correctedTabletLabel(old, ua, 5), "安卓平板 · ABcd");
  assert.equal(correctedTabletLabel(old, ua, 0), undefined);
  for (const deviceLabel of ["我的平板", "Linux 电脑", "Linux 电脑 · abcd", "安卓平板 · ABcd"]) {
    assert.equal(correctedTabletLabel({ deviceId, deviceLabel }, ua, 5), undefined);
  }
});

test("computer shortcuts accept only private LAN endpoints and HTTPS DNS names", () => {
  assert.equal(computerOrigin(" 192.168.1.2 ", "http:"), "http://192.168.1.2:9845");
  assert.equal(computerOrigin("172.20.10.4:9999", "https:"), "https://172.20.10.4:9999");
  assert.equal(computerOrigin("10.0.1.3", "https:"), "https://10.0.1.3:9845");
  assert.equal(computerOrigin("https://Work.Example.test:9845/"), "https://work.example.test:9845");
  assert.equal(computerOrigin("https://pc.lan:443"), "https://pc.lan");
  assert.equal(computerOrigin("http://192.168.0.12:80"), "http://192.168.0.12");
  for (const input of [
    "file:///home", "javascript:alert(1)", "//10.0.1.2", "http://127.0.0.1:9845", "https://localhost",
    "https://[::1]/", "10.0.1.3:65536", "10.0.1.3:0", "10.0.1.3:1234:56", "012.0.1.2",
    "https://127.1", "https://0x7f000001", "https://192.168.300.1", "198.18.0.2", "172.32.0.3",
    "http://outside.example.test", "https://8.8.8.8", "http://10.0.0.2@10.0.0.3:9845",
    "http://10.0.0.3:9845/#ticket=private&pk=private", "https://work.test/host", "10.0.0.3/?auth=secret",
    "https://office.example.test/../", "https://office.example.test\\@other.test", "https://a.b.localhost",
  ]) assert.equal(computerOrigin(input), null, input);
});

test("switching carries only a return origin and cannot import a returned ticket", () => {
  const a = "https://192.168.43.2:9845";
  const b = "https://192.168.43.3:9845";
  const target = new URL(switchUrl(b, a));
  assert.equal(target.origin, b);
  assert.equal(target.pathname, "/");
  assert.equal(target.search, "");
  assert.equal(returnOrigin(target.hash, b), a);
  assert.equal(returnOrigin(target.hash, a), null);
  assert.equal(returnOrigin("#from=javascript:bad", b), null);
  assert.equal(returnOrigin("#from=" + encodeURIComponent(a + "/#ticket=abc"), b), null);
  assert.equal(returnOrigin("#ticket=abc&from=" + encodeURIComponent(a), b), null);
  assert.equal(switchUrl(b, a + "/#ticket=secret"), b + "/");
  assert.throws(() => switchUrl("javascript:alert(1)", a));
});

test("a damaged shortcut list cannot introduce executable links or persist session data", () => {
  const origin = "http://10.0.1.2:9845";
  const safe = {origin, label: "书房"};
  assert.deepEqual(parseShortcuts(JSON.stringify([
    null, true, {origin: "data:text/html,x", label: "fake"},
    { ...safe, label: "书\u202e房", masterKeyB64: "secret", ticket: "secret" },
    { ...safe, label: "duplicate" },
  ])), [safe]);
  assert.deepEqual(parseShortcuts("broken"), []);
  assert.deepEqual(parseShortcuts("{}"), []);
  assert.deepEqual(parseShortcuts(null), []);
});

test("desktop browsers get distinct platform labels while tablets stay recognizable", () => {
  assert.equal(detectMobileDeviceLabel("Mozilla/5.0 (Macintosh; Intel Mac OS X)"), "Mac");
  assert.equal(detectMobileDeviceLabel("Mozilla/5.0 (Macintosh) Mobile/15E148"), "iPad Safari");
  assert.equal(detectMobileDeviceLabel("Mozilla/5.0 (Windows NT 10.0)"), "Windows 电脑");
  assert.equal(detectMobileDeviceLabel("Mozilla/5.0 (X11; Linux x86_64)"), "Linux 电脑");
  assert.equal(detectMobileDeviceLabel("Mozilla/5.0 (Linux; Android 12)"), "Android Browser");
});
