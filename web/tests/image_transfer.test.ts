import test from "node:test";
import assert from "node:assert/strict";
import { IMAGE_LIMIT, pastedImages, rasterType } from "../src/capabilities/image_transfer.ts";

const date = new Date("2026-12-20T06:00:00.002Z");
const png = new File([Uint8Array.from([137, 80, 78, 71, 13, 10, 26, 10])], "secret.png", {type:"image/png"});
const text = new File(["hello"], "readme.txt", {type:"text/plain"});
const svg = new File(["<svg/>"], "file.svg", {type:"image/svg+xml"});
const item = {kind:"file", getAsFile: () => png};

test("paste handles FileList or WebKit items once, without HTML or user filenames", () => {
  const clipboard = (files: File[], items: unknown[]) => ({files, items}) as unknown as DataTransfer;
  assert.deepEqual(pastedImages(null), []);
  assert.deepEqual(pastedImages(clipboard([text, svg], [{kind:"string"}])), []);
  const pasted = pastedImages(clipboard([text, png], [item]), date);
  assert.equal(pasted.length, 1);
  assert.equal(pasted[0]?.name, "Paste_20261220060000002.png");
  assert.equal(pasted[0]?.size, png.size);
  assert.equal(pastedImages(clipboard([], [item]), date)[0]?.name, pasted[0]?.name);
  const multi = pastedImages(clipboard([png, png], []), date);
  assert.notEqual(multi[0]?.name, multi[1]?.name);
});

test("preview only accepts supported raster signatures within the size cap", async () => {
  assert.equal(await rasterType(png), "image/png");
  assert.equal(await rasterType(svg), null);
  assert.equal(await rasterType(new Blob(["<svg>"], { type: "image/png" })), null);
  assert.equal(await rasterType(new Blob([png, new Uint8Array(IMAGE_LIMIT)])), null);
  assert.equal(await rasterType(new Blob(["RIFF0000WEBP"])), "image/webp");
  assert.equal(await rasterType(new Blob([new Uint8Array([255, 216, 255])])), "image/jpeg");
});
