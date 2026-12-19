import test from "node:test";
import assert from "node:assert/strict";

import {
  formatFileSize,
  normalizeUploadFileName,
} from "../src/capabilities/files.ts";

test("renames generic mobile camera capture names with chronological timestamp while preserving explicit names", () => {
  const fixedDate = new Date(2026, 11, 18, 23, 56, 34); // 2026-12-18 23:56:34

  // Generic iOS Safari / Android WebView camera capture filenames get timestamped
  assert.equal(
    normalizeUploadFileName("image.jpg", true, fixedDate),
    "Photo_20261218_235634.jpg",
  );
  assert.equal(
    normalizeUploadFileName("photo.HEIC", true, fixedDate),
    "Photo_20261218_235634.heic",
  );

  // Already-timestamped native camera file (e.g. Android IMG_20261218_235634.jpg) or normal file picker name is preserved
  assert.equal(
    normalizeUploadFileName("IMG_20261218_235634.jpg", true, fixedDate),
    "IMG_20261218_235634.jpg",
  );
  assert.equal(
    normalizeUploadFileName("报销发票_12月.pdf", false, fixedDate),
    "报销发票_12月.pdf",
  );
});

test("formats file sizes", () => {
  assert.equal(formatFileSize(512), "512 B");
  assert.equal(formatFileSize(2048), "2.0 KB");
  assert.equal(formatFileSize(5 * 1024 * 1024), "5.00 MB");
});
