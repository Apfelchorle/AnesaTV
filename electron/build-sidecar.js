/*
 * Builds the anesa-core desktop sidecar binary and copies it into electron/bin/
 * so electron-packager can unpack it alongside the Electron app.
 *
 * Usage:
 *   node electron/build-sidecar.js [--debug] [--target <rust-triple>]
 */
const { spawnSync } = require("child_process");
const fs = require("fs");
const path = require("path");

const rootDir = path.resolve(__dirname, "..");
const coreDir = path.join(rootDir, "anesa-core");
const outDir = path.join(__dirname, "bin");

const argv = process.argv.slice(2);
const debug = argv.includes("--debug");
let target = "";
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === "--target" && argv[i + 1]) {
    target = argv[i + 1];
    i++;
  } else if (argv[i].startsWith("--target=")) {
    target = argv[i].slice("--target=".length);
  }
}

const cargo = process.env.CARGO || "cargo";
const cargoArgs = ["build", "--features", "sidecar", "--bin", "anesa-sidecar"];
if (!debug) cargoArgs.push("--release");
if (target) cargoArgs.push("--target", target);

console.log("[build-sidecar]", cargo, cargoArgs.join(" "));
const result = spawnSync(cargo, cargoArgs, {
  cwd: coreDir,
  stdio: "inherit",
});
if (result.error) {
  console.error("[build-sidecar] failed to run cargo:", result.error.message);
  process.exit(1);
}
if (result.status !== 0) {
  process.exit(result.status || 1);
}

const isWinTarget = target ? target.includes("windows") : process.platform === "win32";
const exe = isWinTarget ? "anesa-sidecar.exe" : "anesa-sidecar";
const profile = debug ? "debug" : "release";
const src = target
  ? path.join(coreDir, "target", target, profile, exe)
  : path.join(coreDir, "target", profile, exe);

if (!fs.existsSync(src)) {
  console.error("[build-sidecar] expected binary not found:", src);
  process.exit(1);
}

fs.mkdirSync(outDir, { recursive: true });
// Remove stale opposite-platform binary if switching targets.
for (const name of ["anesa-sidecar", "anesa-sidecar.exe"]) {
  if (name !== exe) {
    const stale = path.join(outDir, name);
    if (fs.existsSync(stale)) fs.unlinkSync(stale);
  }
}
const dst = path.join(outDir, exe);
fs.copyFileSync(src, dst);
if (!isWinTarget) {
  fs.chmodSync(dst, 0o755);
}
console.log("[build-sidecar] copied to", dst);
