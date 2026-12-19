// Build and package the Host. The delivered exe has no Node runtime dependency.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const cwd = fileURLToPath(new URL("../", import.meta.url));
function run(name, args, directory = cwd, output = false) {
  return execFileSync(name, args, {
    cwd: directory, encoding: "utf8", stdio: ["ignore", output ? "pipe" : "inherit", "inherit"],
    maxBuffer: 16 * 1024 * 1024,
  });
}

const target = process.argv[2] ?? run("rustc", ["-vV"], cwd, true).match(/^host: (\S+)/m)?.[1];
if (!/^(x86_64|aarch64)-pc-windows-(msvc|gnu|gnullvm)$/.test(target)) {
  throw Error("Run on Windows or specify a configured Windows x64/ARM64 Rust target.");
}
const arch = target.startsWith("x86_64") ? "x64" : "ARM64";
const name = "LAN-Control-Windows-" + arch;
run("cargo", ["build", "--locked", "--release", "--target", target, "-p", "lan-control-host"]);
const manifest = JSON.parse(run("cargo", [
  "metadata", "--locked", "--format-version", "1", "--filter-platform", target,
], cwd, true));
const deps = new Set(run("cargo", [
  "tree", "--locked", "-p", "lan-control-host", "--target", target,
  "--prefix", "none", "--edges", "normal,no-proc-macro", "--format", "{p}",
], cwd, true).trim().split(/\r?\n/).map(s => s.replace(/ \(\*\)$/, "")));

const notices = new Map();
function addNotice(file, label) {
  const text = fs.readFileSync(file, "utf8").replace(/\r\n/g, "\n").trim();
  if (!notices.has(text)) notices.set(text, []);
  notices.get(text).push(label);
}
for (const pkg of manifest.packages) {
  const label = pkg.name + " v" + pkg.version;
  if (!deps.has(label) || !pkg.source) continue;
  const dir = path.dirname(pkg.manifest_path);
  const files = fs.readdirSync(dir, { withFileTypes: true }).filter(f =>
    f.isFile() && /^(licen[cs]e|notice|copying|copyright)/i.test(f.name));
  if (!files.length) throw Error("Missing license text for " + label);
  for (const file of files) addNotice(path.join(dir, file.name), label);
}
addNotice(path.join(cwd, "web/vendor/lan-crypto/LICENSES.txt"), "LAN Control WebAssembly");
const rustDocs = path.join(run("rustc", ["--print", "sysroot"], cwd, true).trim(), "share/doc/rust");
const rustLicense = path.join(rustDocs, "licenses/MIT.txt");
if (fs.existsSync(rustLicense)) addNotice(rustLicense, "Rust standard library");
if (process.env.LLVM_MINGW_LICENSE) addNotice(process.env.LLVM_MINGW_LICENSE, "LLVM-MinGW");

const release = path.join(manifest.target_directory, target, "release");
const dest = path.join(manifest.target_directory, "windows");
fs.mkdirSync(dest, { recursive: true });
const stage = fs.mkdtempSync(path.join(dest, "package-"));
const zip = path.join(dest, name + ".zip");
try {
  const exe = "lan-control-host.exe";
  fs.copyFileSync(path.join(release, exe), path.join(stage, exe));
  const help = fs.readFileSync(path.join(cwd, "docs/windows.md"), "utf8");
  fs.writeFileSync(path.join(stage, "README.txt"), "\ufeff" + help.replace(/\r?\n/g, "\r\n"));
  fs.writeFileSync(path.join(stage, "start-https.cmd"),
    '@echo off\r\n"%~dp0lan-control-host.exe" --https --open\r\nif errorlevel 1 pause\r\n', "ascii");
  const sections = [...notices].map(([text, labels]) => labels.sort().join(", ") + "\n\n" + text);
  fs.writeFileSync(path.join(stage, "THIRD-PARTY.txt"),
    "This software is based in part on the work of the Independent JPEG Group.\n\n" +
    sections.sort().join("\n\n---\n\n") + "\n");
  const files = [exe, "start-https.cmd", "README.txt", "THIRD-PARTY.txt"];
  // An explicit allowlist keeps local certificates, keys, logs and received files out of the ZIP.
  run("tar", ["-a", "-cf", "release.zip", ...files], stage);
  const archive = fs.readFileSync(path.join(stage, "release.zip"));
  if (archive.toString("ascii", 0, 2) !== "PK") throw Error("ZIP support in bsdtar is required");
  fs.renameSync(path.join(stage, "release.zip"), zip);
  const hash = createHash("sha256").update(archive).digest("hex");
  fs.writeFileSync(zip + ".sha256", hash + "  " + path.basename(zip) + "\n");
  console.log(zip, hash);
} finally {
  fs.rmSync(stage, { recursive: true, force: true });
}
