import { execFileSync, spawnSync } from "node:child_process";
import { join } from "node:path";

// The npm installer depends on tar 7 and cannot extract archives with tar 8.
const version = "0.15.1";
const root = join("target", "wasm-pack");
const local = join(root, "bin", "wasm-pack");

function matchesVersion(binary) {
  const result = spawnSync(binary, ["--version"], { encoding: "utf8" });
  return result.status === 0 && result.stdout.trim() === `wasm-pack ${version}`;
}

const wasmPack = matchesVersion("wasm-pack") ? "wasm-pack" : local;
if (wasmPack === local && !matchesVersion(local)) {
  execFileSync(
    "cargo",
    ["install", "--locked", "--version", version, "--root", root, "wasm-pack"],
    { stdio: "inherit" },
  );
}

execFileSync(
  wasmPack,
  ["build", "--target", "web", "--out-dir", "pkg", "--no-opt", ...process.argv.slice(2), "--", "--locked"],
  { stdio: "inherit" },
);
