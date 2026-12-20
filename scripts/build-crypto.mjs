// Maintainer-only rebuild. Ordinary Host builds embed the checked-in WebAssembly.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const cwd = fileURLToPath(new URL("../", import.meta.url));
const target = "wasm32-unknown-unknown";
const output = path.join(cwd, "web/vendor/lan-crypto");
const run = (cmd, args, env = process.env) => execFileSync(cmd, args, {
  cwd, env, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"],
});
const manifest = JSON.parse(run("cargo", [
  "metadata", "--locked", "--format-version", "1", "--filter-platform", target,
]));
const dependencies = new Set(run("cargo", [
  "tree", "--locked", "-p", "lan-crypto", "--target", target, "--prefix", "none",
  "--edges", "normal,no-proc-macro", "--format", "{p}",
]).trim().split("\n").map(line => line.replace(/ \(\*\)$/, "")));

// Cargo's cache path can contain the account name. Remap source locations
// embedded in diagnostics while preserving the builder's target flags.
const flags = process.env.CARGO_ENCODED_RUSTFLAGS?.split("\x1f") ??
  (process.env.RUSTFLAGS ?? process.env.CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS ?? "")
    .split(/\s+/).filter(Boolean);
const registries = new Set();
const notices = new Map();
for (const pkg of manifest.packages) {
  const label = `${pkg.name} v${pkg.version}`;
  if (!dependencies.has(label)) continue;
  const dir = path.dirname(pkg.manifest_path);
  registries.add(path.dirname(dir));
  const files = pkg.license === "BSD-3-Clause" ? ["LICENSE"] : ["LICENSE-MIT"];
  if (pkg.license.includes("Unicode-3.0")) files.push("LICENSE-UNICODE");
  for (const file of files) {
    const text = fs.readFileSync(path.join(dir, file), "utf8").trim().replace(/[ \t]+$/gm, "");
    if (!notices.has(text)) notices.set(text, []);
    notices.get(text).push(label);
  }
}
for (const dir of registries) flags.push(`--remap-path-prefix=${dir}=cargo`);
flags.push(`--remap-path-prefix=${path.resolve(cwd)}=.`);
// Both variants use exactly the same Rust code, public interface, and crypto
// suite. Keep the baseline for browsers without WebAssembly SIMD support.
function build(dir, simd) {
  const features = simd ? "+simd128" : "-simd128";
  const rustflags = [...flags, "-C", "target-feature=" + features];
  run("cargo", ["build", "--locked", "-p", "lan-crypto", "--target", target, "--profile", "browser"],
    { ...process.env, CARGO_ENCODED_RUSTFLAGS: rustflags.join("\x1f") });
  run("wasm-bindgen", ["--target", "web", "--out-dir", dir, "--remove-name-section",
    path.join(manifest.target_directory, target, "browser", "lan_crypto.wasm")]);
}
const accelerated = path.join(manifest.target_directory, target, "browser", "bindgen-simd");
build(output, false);
build(accelerated, true);
for (const file of ["lan_crypto.js", "lan_crypto.d.ts", "lan_crypto_bg.wasm.d.ts"]) {
  if (!fs.readFileSync(path.join(output, file)).equals(fs.readFileSync(path.join(accelerated, file)))) {
    throw new Error("SIMD interface differs from baseline: " + file);
  }
}
fs.copyFileSync(path.join(accelerated, "lan_crypto_bg.wasm"), path.join(output, "lan_crypto_simd.wasm"));
const sections = [...notices].map(([text, crates]) => crates.sort().join(", ") + "\n\n" + text);
fs.writeFileSync(path.join(output, "LICENSES.txt"),
  "LAN Control WebAssembly dependencies\n\n" + sections.sort().join("\n\n---\n\n") + "\n");
