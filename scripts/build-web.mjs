import fs from "node:fs";
import path from "node:path";
import { stripTypeScriptTypes } from "node:module";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const webRoot = path.join(repoRoot, "web");
const srcDir = path.join(webRoot, "src");
// Cargo may build several Windows architectures in parallel. Never let a
// target clear another target's embedded assets or the standalone npm build.
const cargo = process.argv[2] === "--cargo";
const distDir = cargo ? path.join(process.env.OUT_DIR, "remote") : path.join(webRoot, "dist");

function ensureCleanDir(dir) {
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(dir, { recursive: true });
}

function compileTsTree(currentSrc, currentOut) {
  fs.mkdirSync(currentOut, { recursive: true });
  for (const entry of fs.readdirSync(currentSrc, { withFileTypes: true })) {
    const srcPath = path.join(currentSrc, entry.name);
    if (entry.isDirectory()) {
      compileTsTree(srcPath, path.join(currentOut, entry.name));
    } else if (entry.isFile() && entry.name.endsWith(".ts")) {
      const rawTs = fs.readFileSync(srcPath, "utf8");
      const stripped = stripTypeScriptTypes(rawTs, { mode: "strip" });
      // Rewrite relative `.ts` module specifiers to `.js` for browser ES Modules
      const browserJs = stripped.replace(
        /((?:from\s+|import\(\s*)["']\.[^"']*?)\.ts(["'])/g,
        "$1.js$2",
      );
      const outName = entry.name.slice(0, -3) + ".js";
      fs.writeFileSync(path.join(currentOut, outName), browserJs, "utf8");
    }
  }
}

ensureCleanDir(distDir);
if (cargo) fs.writeFileSync(path.join(distDir, "package.json"), '{"type":"module"}\n');
const cryptoDir = "vendor/lan-crypto";
fs.mkdirSync(path.join(distDir, cryptoDir), { recursive: true });
for (const file of ["lan_crypto.js", "lan_crypto_bg.wasm", "lan_crypto_simd.wasm", "LICENSES.txt"]) {
  fs.copyFileSync(path.join(webRoot, cryptoDir, file), path.join(distDir, cryptoDir, file));
}
for (const staticFile of ["index.html", "styles.css", "manifest.webmanifest"]) {
  const full = path.join(webRoot, staticFile);
  if (fs.existsSync(full)) {
    fs.copyFileSync(full, path.join(distDir, staticFile));
  }
}
compileTsTree(srcDir, path.join(distDir, "assets"));
