import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import unzipper from "unzipper";

const SINGBOX_VERSION = process.env.SINGBOX_VERSION?.trim() || "1.14.12";
const ROOT = process.cwd();
const RESOURCES_DIR = path.join(ROOT, "src-tauri", "resources");
const KERNELS_DIR = path.join(RESOURCES_DIR, "kernels");

function platformAssetSuffix(): {
  suffix: string;
  isZip: boolean;
  binName: string;
  rustTarget: string | null;
} {
  const rustTarget = process.env.AURESTREAM_RUST_TARGET?.trim() || null;
  if (rustTarget) {
    const isArm = rustTarget.startsWith("aarch64");
    const arch = isArm ? "arm64" : "amd64";
    if (rustTarget.includes("windows")) {
      return { suffix: `windows-${arch}.zip`, isZip: true, binName: "sing-box.exe", rustTarget };
    }
    if (rustTarget.includes("apple-darwin")) {
      return { suffix: `darwin-${arch}.tar.gz`, isZip: false, binName: "sing-box", rustTarget };
    }
    return { suffix: `linux-${arch}.tar.gz`, isZip: false, binName: "sing-box", rustTarget };
  }

  const arch = process.arch === "arm64" ? "arm64" : "amd64";
  if (process.platform === "win32") {
    return { suffix: `windows-${arch}.zip`, isZip: true, binName: "sing-box.exe", rustTarget: null };
  }
  if (process.platform === "darwin") {
    return { suffix: `darwin-${arch}.tar.gz`, isZip: false, binName: "sing-box", rustTarget: null };
  }
  return { suffix: `linux-${arch}.tar.gz`, isZip: false, binName: "sing-box", rustTarget: null };
}

async function downloadBuffer(url: string): Promise<Buffer> {
  const res = await fetch(url);
  if (!res.ok) {
    throw new Error(`Download failed (${res.status}) for ${url}`);
  }
  return Buffer.from(await res.arrayBuffer());
}

async function downloadIfMissing(url: string, dest: string, force: boolean) {
  if (!force && fs.existsSync(dest) && fs.statSync(dest).size > 0) {
    console.log(`Using cached ${dest}`);
    return;
  }
  console.log(`Downloading ${url} -> ${dest}`);
  fs.writeFileSync(dest, await downloadBuffer(url));
}

function sha256Hex(filePath: string): string {
  const hash = crypto.createHash("sha256");
  hash.update(fs.readFileSync(filePath));
  return hash.digest("hex");
}

function findFileRecursive(dir: string, targetName: string): string | null {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      const found = findFileRecursive(full, targetName);
      if (found) return found;
    } else if (entry.name === targetName) {
      return full;
    }
  }
  return null;
}

async function extractBinaryFromZip(archivePath: string, binName: string, destBin: string) {
  const directory = await unzipper.Open.file(archivePath);
  const entry = directory.files.find((file) => {
    const normalized = file.path.replace(/\\/g, "/");
    return file.type === "File" && (normalized === binName || normalized.endsWith(`/${binName}`));
  });
  if (!entry) {
    throw new Error(`Could not locate ${binName} inside ${path.basename(archivePath)}`);
  }
  fs.writeFileSync(destBin, await entry.buffer());
}

function stageWindowsWintun(rustTarget: string | null) {
  const target =
    rustTarget ||
    (process.platform === "win32"
      ? process.arch === "arm64"
        ? "aarch64-pc-windows-msvc"
        : "x86_64-pc-windows-msvc"
      : null);
  if (!target || !target.includes("windows")) return;
  const src = path.join(RESOURCES_DIR, `wintun-${target}.dll`);
  const dest = path.join(RESOURCES_DIR, "wintun.dll");
  if (fs.existsSync(src)) {
    fs.copyFileSync(src, dest);
    console.log(`Staged ${src} -> ${dest}`);
  } else {
    console.warn(`Warning: ${src} not found`);
  }
}

async function main() {
  const force = process.argv.includes("--force");
  fs.mkdirSync(KERNELS_DIR, { recursive: true });

  const { suffix, isZip, binName, rustTarget } = platformAssetSuffix();
  const destBin = path.join(KERNELS_DIR, binName);
  const shaPath = destBin.replace(/(\.exe)?$/, ".sha256");

  if (force || !fs.existsSync(destBin) || fs.statSync(destBin).size === 0) {
    const archiveName = `sing-box-${SINGBOX_VERSION}-${suffix}`;
    const url = `https://github.com/SagerNet/sing-box/releases/download/v${SINGBOX_VERSION}/${archiveName}`;
    const tmpDir = fs.mkdtempSync(path.join(ROOT, ".tmp-singbox-"));
    try {
      const archivePath = path.join(tmpDir, archiveName);
      console.log(`Downloading ${url}`);
      fs.writeFileSync(archivePath, await downloadBuffer(url));
      if (isZip) {
        await extractBinaryFromZip(archivePath, binName, destBin);
      } else {
        execFileSync("tar", ["-xzf", archivePath, "-C", tmpDir]);
        const extracted = findFileRecursive(tmpDir, binName);
        if (!extracted) {
          throw new Error(`Could not locate ${binName} inside ${archiveName}`);
        }
        fs.copyFileSync(extracted, destBin);
      }
      if (process.platform !== "win32") {
        fs.chmodSync(destBin, 0o755);
      }
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  }

  const digest = sha256Hex(destBin);
  fs.writeFileSync(shaPath, `${digest}  ${binName}\n`, "utf8");
  console.log(`Verified ${destBin} (sha256=${digest})`);

  await downloadIfMissing(
    "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-cn.srs",
    path.join(RESOURCES_DIR, "geosite-cn.srs"),
    force,
  );
  await downloadIfMissing(
    "https://raw.githubusercontent.com/SagerNet/sing-geoip/rule-set/geoip-cn.srs",
    path.join(RESOURCES_DIR, "geoip-cn.srs"),
    force,
  );

  stageWindowsWintun(rustTarget);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
