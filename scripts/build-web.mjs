import { createHash } from "node:crypto";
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

// Identify the actual page and Wasm served by this build, including releases
// built outside a Git checkout. Keep paths and machine details out of reports.
const digest = createHash("sha256");
for (const file of fs.readdirSync(distDir, { recursive: true }).sort()) {
  if (!/\.(js|css|html|wasm)$/.test(file)) continue;
  const pathName = path.join(distDir, file);
  digest.update(file.replaceAll("\\", "/") + "\0");
  digest.update(file.endsWith(".wasm") ? fs.readFileSync(pathName)
    : fs.readFileSync(pathName, "utf8").replaceAll("\r\n", "\n"));
}
const diagnostics = path.join(distDir, "assets/capabilities/diagnostics.js");
const code = fs.readFileSync(diagnostics, "utf8");
if (!code.includes("__REMOTE_BUILD__")) throw new Error("Missing Remote build marker");
fs.writeFileSync(diagnostics, code.replace("__REMOTE_BUILD__", digest.digest("hex").slice(0, 10)));
