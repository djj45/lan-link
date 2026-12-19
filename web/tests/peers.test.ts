import test from "node:test";
import assert from "node:assert/strict";

import {
  extractSafeHttpUrl,
  filterOtherOnlinePeers,
  formatDistinctDeviceLabel,
  formatFileProvenanceBadge,
  isPreviewableImageName,
  distinguishPeerLabels,
  resolveTransferTarget,
} from "../src/capabilities/peers.ts";

test("duplicate computer names are distinct in the recipient picker and delivery hint", () => {
  const peers = [
    { deviceId: "rem_101abcd", deviceLabel: "电脑" },
    { deviceId: "rem_201abcd", deviceLabel: "电脑" },
    { deviceId: "rem_77", deviceLabel: "工作手机" },
  ];
  const sorted = distinguishPeerLabels(peers);
  assert.equal(new Set(sorted.map(peer => peer.deviceLabel)).size, 3);
  assert.equal(sorted[2]?.deviceLabel, "工作手机");
  assert.ok(resolveTransferTarget("rem_201abcd", sorted)?.hint.includes(sorted[1]!.deviceLabel));
  assert.equal(peers[0]!.deviceLabel, "电脑");
});

test("generates distinct default labels for multiple same-OS phones and filters self from targets", () => {
  assert.equal(
    formatDistinctDeviceLabel("Android Browser", "rem_8f3a1c"),
    "Android · 3a1c",
  );
  assert.equal(
    formatDistinctDeviceLabel("iPhone Safari", "rem_009b2d"),
    "iPhone · 9b2d",
  );

  const peers = [
    { deviceId: "rem_1111", deviceLabel: "小米 15" },
    { deviceId: "rem_2222", deviceLabel: "iPhone 16" },
  ];
  assert.deepEqual(filterOtherOnlinePeers(peers, "rem_1111"), [
    { deviceId: "rem_2222", deviceLabel: "iPhone 16" },
  ]);
});

test("detects previewable photo extensions, formats provenance, and blocks non-HTTP XSS schemes", () => {
  assert.equal(isPreviewableImageName("Photo_20261219.JPG"), true);
  assert.equal(isPreviewableImageName("screen.webp"), true);
  assert.equal(isPreviewableImageName("archive.zip"), false);

  assert.equal(
    formatFileProvenanceBadge("rem_1", "小米 15", "rem_2", "iPhone 16", "rem_2"),
    "小米 15 → 发给你",
  );
  assert.equal(
    formatFileProvenanceBadge("host", "💻 电脑端", undefined, undefined, "rem_2"),
    "来自 💻 电脑端",
  );

  assert.equal(
    extractSafeHttpUrl("看看这个链接 https://example.com/docs?q=1 很有用"),
    "https://example.com/docs?q=1",
  );
  assert.equal(extractSafeHttpUrl("javascript:alert(document.cookie)"), null);
  assert.equal(extractSafeHttpUrl("data:text/html,<script>alert(1)</script>"), null);
});

test("an unavailable recipient never becomes a broadcast and host-only never routes to phones", () => {
  const others = [{ deviceId: "phone", deviceLabel: "手机" }];
  assert.equal(resolveTransferTarget("phone", others)?.phoneTarget, "phone");
  assert.equal(resolveTransferTarget("phone", []), null);
  assert.equal(resolveTransferTarget("", others), null);
  assert.equal(resolveTransferTarget("host", others)?.phoneTarget, null);
  assert.equal(resolveTransferTarget("all", others)?.phoneTarget, "all");
});
