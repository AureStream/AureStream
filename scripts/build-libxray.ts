import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const LIBXRAY_REPO = "https://github.com/XTLS/libXray.git";
// Pinned to verified XTLS/libXray main HEAD (includes v26.11.9 + pingBatch warm delay & resetConnections).
const LIBXRAY_REF =
  process.env.LIBXRAY_REF?.trim() || "69def19be2028c4f7f2b638dc46c359808bae525";
const ROOT = process.cwd();
const CACHE_DIR = path.join(ROOT, ".cache", "libXray");
const RESOURCES_DIR = path.join(ROOT, "src-tauri", "resources");

function libFilename(): string {
  if (process.platform === "darwin") return "libXray.dylib";
  if (process.platform === "win32") return "libXray.dll";
  return "libXray.so";
}

function run(cmd: string, args: string[], cwd: string, env = process.env) {
  execFileSync(cmd, args, { cwd, env, stdio: "inherit" });
}

async function downloadIfMissing(url: string, dest: string, force: boolean) {
  if (!force && fs.existsSync(dest) && fs.statSync(dest).size > 0) return;
  const res = await fetch(url);
  if (!res.ok) throw new Error(`Failed to fetch ${url}: ${res.status}`);
  fs.writeFileSync(dest, Buffer.from(await res.arrayBuffer()));
}

function stageWindowsWintun() {
  const rustTarget = process.env.AURESTREAM_RUST_TARGET?.trim();
  const isArm64 = rustTarget
    ? rustTarget.includes("aarch64")
    : process.arch === "arm64";
  const archTriple = isArm64
    ? "aarch64-pc-windows-msvc"
    : "x86_64-pc-windows-msvc";
  const src = path.join(RESOURCES_DIR, `wintun-${archTriple}.dll`);
  const dest = path.join(RESOURCES_DIR, "wintun.dll");
  if (!fs.existsSync(src)) {
    throw new Error(`Missing Windows Wintun DLL: ${src}`);
  }
  fs.copyFileSync(src, dest);
}

async function main() {
  const force = process.argv.includes("--force");
  fs.mkdirSync(path.dirname(CACHE_DIR), { recursive: true });
  fs.mkdirSync(RESOURCES_DIR, { recursive: true });

  if (!fs.existsSync(path.join(CACHE_DIR, ".git"))) {
    fs.rmSync(CACHE_DIR, { recursive: true, force: true });
    run("git", ["clone", "--depth", "1", LIBXRAY_REPO, CACHE_DIR], ROOT);
  }

  const currentHead = execFileSync("git", ["rev-parse", "HEAD"], {
    cwd: CACHE_DIR,
    encoding: "utf8",
  }).trim();
  if (currentHead !== LIBXRAY_REF) {
    run("git", ["fetch", "--depth", "1", "origin", LIBXRAY_REF], CACHE_DIR);
    run("git", ["checkout", "FETCH_HEAD"], CACHE_DIR);
  }

  const outPath = path.join(RESOURCES_DIR, libFilename());
  run(
    "go",
    [
      "build",
      "-trimpath",
      "-ldflags",
      "-s -w",
      "-buildmode=c-shared",
      `-o=${outPath}`,
      "./cgo_bridge",
    ],
    CACHE_DIR,
    { ...process.env, CGO_ENABLED: "1" },
  );

  const headerPath = outPath.replace(/\.(dylib|so|dll)$/, ".h");
  if (fs.existsSync(headerPath)) fs.rmSync(headerPath);

  await downloadIfMissing(
    "https://github.com/Loyalsoldier/v2ray-rules-dat/releases/latest/download/geoip.dat",
    path.join(RESOURCES_DIR, "geoip.dat"),
    force,
  );
  await downloadIfMissing(
    "https://github.com/Loyalsoldier/v2ray-rules-dat/releases/latest/download/geosite.dat",
    path.join(RESOURCES_DIR, "geosite.dat"),
    force,
  );
  if (process.platform === "win32") {
    stageWindowsWintun();
  }
  console.log(`Built ${outPath} and verified geo assets.`);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
