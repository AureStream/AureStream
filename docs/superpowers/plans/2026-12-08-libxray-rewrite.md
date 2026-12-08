# AureStream `libXray` 精简重构（阶段 1）Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Re-implement AureStream's proxy engine, subscription parsing, latency testing, traffic stats, three-platform TUN core hosting, and system tray around a single `XTLS/libXray` shared library (`libXray.{dylib,so,dll}`), removing `aurestream-config`, `aurestream-core` sidecar, `tauri-plugin-autostart`, and legacy persistence migration.

**Architecture:** `scripts/build-libxray.ts` compiles a pinned `XTLS/libXray` commit via `cgo_bridge` into `src-tauri/resources/libXray.{dylib,so,dll}` alongside `geoip.dat` and `geosite.dat`. `crates/aurestream-engine` wraps `CGoInvoke`/`CGoFree` via `libloading`, builds Xray JSON by combining `libXray`-parsed outbound JSON with fixed hard-protection rules, remote standard Xray `dns`/`routing` fragments, and `metrics` (`/debug/vars`), and drives both in-process system proxy and three-platform privileged TUN helpers. Every connect action in `src-tauri` runs a single straight pipeline: fetch subscription + remote policy -> parse & merge -> start, with no `subs.json`/`policy.json` disk caches.

**Tech Stack:** Rust (Tauri v2, Tokio, `libloading`, `reqwest`, `serde_json`), Go (`XTLS/libXray` `cgo_bridge`), Objective-C (macOS SMJobBless helper), TypeScript/React (Vite 7, Vitest).

**Spec:** `docs/superpowers/specs/2026-12-08-libxray-rewrite-design.md`

## Global Constraints

- New features and refactors stay strictly in root `src/`, `src-tauri/`, and `crates/aurestream-*`.
- Single `libXray` shared library artifact per platform (`libXray.dylib` / `libXray.so` / `libXray.dll`); do NOT use `libXray/desktop_bin` (unsupported on macOS) and do NOT bundle `aurestream-core` sidecar.
- Single Go runtime per OS process (main Tauri app loads `libXray` once; each elevated TUN helper is a separate OS process and loads `libXray` once).
- macOS code signing uses self-issued `"AureStream Code Signing"` cert (leaf hash `8cd4e1d490e21a4f412a8784393087d93ad15bbd`), no Apple Developer ID; `macos-helper/Info.plist` must bump both `CFBundleShortVersionString` and `CFBundleVersion`.
- Start/stop must clear system proxy on failure/stop; TUN stop must restore DNS (best-effort) and preserve macOS transactional `utun233` route installation + rollback.
- UI copy remains Chinese-only; keep `aurestream-api-client` and `aurestream-platform-proxy` intact.
- Ponytail mode active: smallest complete change, deletion beats addition, no unrequested abstractions.

---

## File Structure

- **Create**:
  - `scripts/build-libxray.ts` — pinned `XTLS/libXray` build (`cgo_bridge`) + `geoip.dat`/`geosite.dat` download into `src-tauri/resources/`
  - `crates/aurestream-engine/src/libxray.rs` — `libloading` FFI wrapper (`CGoInvoke`/`CGoFree`) for `xrayVersion`, `convertShareLinksToXrayJson`, `pingBatch`, `runXray`, `stopXray`, `getXrayState`
  - `crates/aurestream-engine/src/node.rs` — minimal `ParsedNode` (`id`, `name`, `protocol`, `server`, `port`, `outbound_json`) extracted from `libXray` outbound JSON
  - `crates/aurestream-engine/src/metrics.rs` — HTTP GET `/debug/vars` traffic counter reader
  - `src-tauri/src/alert.rs` — standalone `emit_error_alert` helper decoupled from tray
- **Modify**:
  - `Cargo.toml`, `package.json`, `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json`
  - `scripts/sign-macos-bundle.ts` — sign `Contents/Resources/libXray.dylib` with the same self-issued cert
  - `crates/aurestream-engine/Cargo.toml`, `crates/aurestream-engine/src/lib.rs`, `crates/aurestream-engine/src/xray/config.rs`, `crates/aurestream-engine/src/xray/mod.rs`
  - `crates/aurestream-platform-tun/Cargo.toml`, `crates/aurestream-platform-tun/src/linux/service.rs`, `crates/aurestream-platform-tun/src/windows/service.rs`, `crates/aurestream-platform-tun/src/windows/scm.rs`, `crates/aurestream-platform-tun/macos-helper/Sources/main.m`, `crates/aurestream-platform-tun/macos-helper/Info.plist`, `crates/aurestream-platform-tun/src/macos/mod.rs`
  - `src-tauri/src/lib.rs`, `src-tauri/src/state.rs`, `src-tauri/src/persist.rs`, `src-tauri/src/settings.rs`, `src-tauri/src/tray.rs`
  - `src-tauri/src/commands/mod.rs`, `src-tauri/src/commands/subs.rs`, `src-tauri/src/commands/engine.rs`, `src-tauri/src/commands/network.rs`
  - `src/lib/ipc.ts`, `src/lib/node-speed-test.ts`, `src/lib/node-speed-test.test.ts`, `src/components/SettingsPage.tsx`, `src/lib/settings.test.ts`
- **Delete**:
  - `crates/aurestream-config/` (entire crate)
  - `crates/aurestream-engine/src/xray/policy.rs`
  - `crates/aurestream-engine/tests/smoke_sidecar.rs`, `xhttp_sidecar.rs`, `dns_srv_sidecar.rs`
  - `src-tauri/src/commands/policy.rs`, `src-tauri/src/commands/subs_parse.rs`
  - `scripts/download-binaries.ts`

---

### Task 1: Build Script & Packaging for `libXray` Shared Library

**Files:**
- Create: `scripts/build-libxray.ts`
- Delete: `scripts/download-binaries.ts`
- Modify: `package.json:6-20`
- Modify: `src-tauri/tauri.conf.json:31-41`
- Modify: `scripts/sign-macos-bundle.ts`

**Interfaces:**
- Produces: `src-tauri/resources/libXray.dylib` (macOS), `libXray.so` (Linux), `libXray.dll` (Windows), plus `src-tauri/resources/geoip.dat` and `src-tauri/resources/geosite.dat`.
- Produces npm script: `pnpm build-libxray`.

- [ ] **Step 1: Write `scripts/build-libxray.ts`**

Create `scripts/build-libxray.ts` that:
1. Clones or updates `https://github.com/XTLS/libXray.git` into `.cache/libXray` and checks out a pinned commit/tag (`LIBXRAY_REF`, default `"main"` pinned to verified commit from spike or latest verified CalVer tag).
2. Runs `go build -trimpath -ldflags "-s -w" -buildmode=c-shared -o <out> ./cgo_bridge` with `CGO_ENABLED=1` into `src-tauri/resources/libXray.{dylib,so,dll}` and removes the generated `.h` file from `resources/`.
3. Downloads `geoip.dat` and `geosite.dat` from `Loyalsoldier/v2ray-rules-dat` if missing (skip if already present unless `--force`).

```ts
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const LIBXRAY_REPO = "https://github.com/XTLS/libXray.git";
const LIBXRAY_REF = process.env.LIBXRAY_REF ?? "v26.11.9"; // fallback to pinned SHA if tag absent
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

async function main() {
  const force = process.argv.includes("--force");
  fs.mkdirSync(path.dirname(CACHE_DIR), { recursive: true });
  fs.mkdirSync(RESOURCES_DIR, { recursive: true });

  if (!fs.existsSync(CACHE_DIR)) {
    run("git", ["clone", "--depth", "1", LIBXRAY_REPO, CACHE_DIR], ROOT);
  }
  if (process.env.LIBXRAY_REF) {
    run("git", ["fetch", "--depth", "1", "origin", LIBXRAY_REF], CACHE_DIR);
    run("git", ["checkout", "FETCH_HEAD"], CACHE_DIR);
  }

  const outPath = path.join(RESOURCES_DIR, libFilename());
  run(
    "go",
    ["build", "-trimpath", "-ldflags", "-s -w", "-buildmode=c-shared", `-o=${outPath}`, "./cgo_bridge"],
    CACHE_DIR,
    { ...process.env, CGO_ENABLED: "1" }
  );

  const headerPath = outPath.replace(/\.(dylib|so|dll)$/, ".h");
  if (fs.existsSync(headerPath)) fs.rmSync(headerPath);

  await downloadIfMissing(
    "https://github.com/Loyalsoldier/v2ray-rules-dat/releases/latest/download/geoip.dat",
    path.join(RESOURCES_DIR, "geoip.dat"),
    force
  );
  await downloadIfMissing(
    "https://github.com/Loyalsoldier/v2ray-rules-dat/releases/latest/download/geosite.dat",
    path.join(RESOURCES_DIR, "geosite.dat"),
    force
  );
  console.log(`Built ${outPath} and verified geo assets.`);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
```

- [ ] **Step 2: Update `package.json`, `tauri.conf.json`, `sign-macos-bundle.ts`, and delete `scripts/download-binaries.ts`**

1. In `package.json`: replace `"download-binaries"` with `"build-libxray": "tsx scripts/build-libxray.ts"`, and update `"release"` to use `pnpm build-libxray`.
2. In `src-tauri/tauri.conf.json`: remove `"externalBin": ["binaries/aurestream-core"]` (keep `"resources": ["resources/**/*"]`).
3. In `scripts/sign-macos-bundle.ts`: ensure `Contents/Resources/libXray.dylib` is signed with the same `"AureStream Code Signing"` identity before signing the outer `.app` bundle.
4. Delete `scripts/download-binaries.ts` and add `.cache/` to `.gitignore` if not already ignored.

- [ ] **Step 3: Run `pnpm build-libxray` and verify artifacts**

Run: `pnpm build-libxray && ls -lh src-tauri/resources/libXray.* src-tauri/resources/geo*.dat`
Expected: `libXray.dylib` (~28M), `geoip.dat`, `geosite.dat` exist in `src-tauri/resources/`.

- [ ] **Step 4: Commit**

```bash
git add scripts/build-libxray.ts scripts/sign-macos-bundle.ts package.json src-tauri/tauri.conf.json .gitignore
git rm scripts/download-binaries.ts
git commit -m "build: compile libXray shared library into resources and drop sidecar"
```

---

### Task 2: Rewrite `crates/aurestream-engine` Around `LibXray` FFI & Delete `aurestream-config`

**Files:**
- Delete: `crates/aurestream-config/` (entire directory)
- Delete: `crates/aurestream-engine/src/xray/policy.rs`, `crates/aurestream-engine/tests/smoke_sidecar.rs`, `crates/aurestream-engine/tests/xhttp_sidecar.rs`, `crates/aurestream-engine/tests/dns_srv_sidecar.rs`
- Modify: `Cargo.toml` (remove `crates/aurestream-config` from workspace members)
- Modify: `crates/aurestream-engine/Cargo.toml` (remove `aurestream-config`, add `libloading = "0.8"`, `reqwest = { version = "0.12", default-features = false, features = ["json"] }`)
- Create: `crates/aurestream-engine/src/libxray.rs`
- Create: `crates/aurestream-engine/src/node.rs`
- Create: `crates/aurestream-engine/src/metrics.rs`
- Modify: `crates/aurestream-engine/src/lib.rs`
- Modify: `crates/aurestream-engine/src/xray/config.rs`
- Modify: `crates/aurestream-engine/src/xray/mod.rs`
- Test: `crates/aurestream-engine/tests/libxray_integration.rs`

**Interfaces:**
- Produces (`aurestream_engine`):
  - `pub struct LibXray` with `LibXray::load(path: &Path) -> Result<Self, EngineError>`, `xray_version(&self) -> Result<String, EngineError>`, `convert_share_links(&self, text: &str) -> Result<Vec<ParsedNode>, EngineError>`, `ping_batch(&self, items: &[PingBatchItem], timeout_sec: u32, url: &str) -> Result<Vec<PingBatchResult>, EngineError>`, `run_xray(&self, xray_json: &str, asset_dir: Option<&Path>) -> Result<(), EngineError>`, `stop_xray(&self) -> Result<(), EngineError>`, `get_xray_state(&self) -> Result<bool, EngineError>`
  - `pub struct ParsedNode { pub id: String, pub name: String, pub protocol: String, pub server: String, pub port: u16, pub outbound_json: Value }`
  - `pub struct RemoteRoutingPolicy { pub dns: Option<Value>, pub rules: Option<Vec<Value>> }` + `extract_remote_policy(raw: &Value, smart_routing: bool) -> RemoteRoutingPolicy`
  - `pub fn build_xray_config(node: &ParsedNode, opts: BuildOptions, remote: Option<&RemoteRoutingPolicy>) -> Result<Value, EngineError>` (with `metrics_port: u16`, `log_path: Option<&Path>`, no `api` inbound)
  - `pub async fn query_metrics_stats(metrics_port: u16) -> Result<TrafficStats, EngineError>`
  - `pub fn resolve_libxray_path() -> Result<PathBuf, EngineError>` and `pub fn resolve_asset_dir() -> Option<PathBuf>`
  - `pub struct XrayEngine` / `SharedXrayEngine` using `LibXray` in-process for system proxy and `begin_external_start` / `finish_external_*` for TUN.

- [ ] **Step 1: Write failing integration tests in `crates/aurestream-engine/tests/libxray_integration.rs`**

```rust
use std::path::PathBuf;
use aurestream_engine::{
    build_xray_config, extract_remote_policy, query_metrics_stats, BuildOptions, LibXray,
    PingBatchItem,
};
use serde_json::json;

fn dev_libxray_path() -> PathBuf {
    let name = if cfg!(target_os = "macos") {
        "libXray.dylib"
    } else if cfg!(target_os = "windows") {
        "libXray.dll"
    } else {
        "libXray.so"
    };
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/resources")
        .join(name)
}

#[test]
fn libxray_version_and_convert_share_links() {
    let lib = LibXray::load(&dev_libxray_path()).expect("load libXray");
    let ver = lib.xray_version().expect("xray version");
    assert!(!ver.is_empty());

    let links = concat!(
        "vless://11111111-1111-1111-1111-111111111111@example.com:443?encryption=none&security=reality&sni=www.example.com&fp=chrome&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=0102&type=xhttp&path=%2Fxhttp&mode=auto#VLESS-Node\n",
        "trojan://secret@trojan.example.com:443?security=tls#Trojan-Node"
    );
    let nodes = lib.convert_share_links(links).expect("convert links");
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].name, "VLESS-Node");
    assert_eq!(nodes[0].protocol, "vless");
    assert_eq!(nodes[0].server, "example.com");
    assert_eq!(nodes[0].port, 443);
}

#[test]
fn build_config_merges_hard_protection_remote_rules_and_metrics() {
    let lib = LibXray::load(&dev_libxray_path()).expect("load libXray");
    let nodes = lib
        .convert_share_links("trojan://secret@trojan.example.com:443?security=tls#Test")
        .unwrap();
    let remote_raw = json!({
        "modes": {
            "smart": {
                "dns": { "servers": ["1.1.1.1"] },
                "rules": [{ "type": "field", "domain": ["domain:custom.test"], "outboundTag": "proxy" }]
            }
        }
    });
    let remote = extract_remote_policy(&remote_raw, true);
    let opts = BuildOptions::system_proxy(10808, 18992);
    let cfg = build_xray_config(&nodes[0], opts, Some(&remote)).expect("build config");

    assert_eq!(cfg["metrics"]["listen"], "127.0.0.1:18992");
    assert!(cfg.get("api").is_none());
    let rules = cfg["routing"]["rules"].as_array().unwrap();
    assert!(rules.iter().any(|r| r["domain"] == json!(["domain:chilix.ccwu.cc"])));
    assert!(rules.iter().any(|r| r["domain"] == json!(["domain:custom.test"])));
    assert_eq!(cfg["dns"]["servers"], json!(["1.1.1.1"]));
}

#[tokio::test]
async fn libxray_run_metrics_stop_lifecycle() {
    let lib = LibXray::load(&dev_libxray_path()).expect("load libXray");
    let cfg = json!({
        "log": {"loglevel": "warning"},
        "stats": {},
        "metrics": {"tag": "metrics_out", "listen": "127.0.0.1:18993"},
        "policy": {"system": {"statsOutboundUplink": true, "statsOutboundDownlink": true}},
        "inbounds": [{"tag": "mixed-in", "listen": "127.0.0.1", "port": 18994, "protocol": "mixed"}],
        "outbounds": [{"tag": "proxy", "protocol": "freedom"}]
    });
    lib.run_xray(&cfg.to_string(), None).expect("runXray");
    assert!(lib.get_xray_state().expect("state"));
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let stats = query_metrics_stats(18993).await.expect("query metrics");
    assert_eq!(stats.upload, 0);
    assert_eq!(stats.download, 0);
    lib.stop_xray().expect("stopXray");
    assert!(!lib.get_xray_state().expect("stopped"));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p aurestream-engine --test libxray_integration`
Expected: FAIL (missing `LibXray`, `extract_remote_policy`, `query_metrics_stats`).

- [ ] **Step 3: Implement `libxray.rs`, `node.rs`, `metrics.rs`, simplify `xray/config.rs` & `xray/mod.rs`, delete `aurestream-config`**

1. `crates/aurestream-engine/src/libxray.rs`:
   - Holds `Arc<libloading::Library>` and resolves `CGoInvoke` + `CGoFree`.
   - `invoke_json(&self, method: &str, payload: Value) -> Result<Value, EngineError>` serializes `{ "apiVersion": 3, "method": method, "payload": payload }`, calls `CGoInvoke`, converts response, always calls `CGoFree`, parses `{ success, data, error }`.
   - Implements `xray_version`, `convert_share_links`, `ping_batch` (chunks > 5 items automatically since `libXray` caps `pingBatch` at 5), `run_xray` (sets `XRAY_LOCATION_ASSET` env when `asset_dir` is `Some`), `stop_xray`, `get_xray_state`.
2. `crates/aurestream-engine/src/node.rs`:
   - `ParsedNode` with deterministic `id` derived from SHA/FNV hash of `(protocol, server, port, name)` so node selection persists cleanly across syncs.
   - Extracts `server`/`port` from `outbound["settings"]` (`address`/`port`, or `vnext[0]`, or `servers[0]`).
3. `crates/aurestream-engine/src/metrics.rs`:
   - HTTP GET `http://127.0.0.1:{metrics_port}/debug/vars`, parses `stats.outbound.proxy.{uplink,downlink}` (defaulting to 0 if no traffic yet).
4. `crates/aurestream-engine/src/xray/config.rs`:
   - Replaces `ProxyNode` mapping with cloning `node.outbound_json` and forcing `outbound["tag"] = json!("proxy")`.
   - Removes `api` (`dokodemo-door`) inbound and `api` section; adds `"metrics": { "tag": "metrics_out", "listen": format!("127.0.0.1:{}", opts.metrics_port) }`.
   - Sets `"log": { "loglevel": "warning", "error": log_path, "access": "none" }` when `opts.log_path` is provided.
   - `routing.rules`: hard-protection rules first (DNS loop guard, TUN port 53 + link-local/NetBIOS, LAN CIDR direct, `domain:chilix.ccwu.cc` direct) → remote `rules` (or minimal built-in CN/private fallback when `remote` is `None`) → catch-all `proxy`.
   - `dns`: uses `remote.dns` directly when present, otherwise built-in default DNS.
5. `crates/aurestream-engine/src/xray/mod.rs`:
   - `XrayEngine` holds `Arc<LibXray>` (lazily loaded once per process via `OnceLock` so only one Go runtime is ever loaded).
   - `start()` builds config JSON and calls `lib.run_xray(&json, asset_dir)` in-process; `stop()` calls `lib.stop_xray()`.
   - Removes child-process spawning, `Child`, stdout/stderr pipe readers, and `aurestream-core` path resolution.
6. Remove `crates/aurestream-config` from `Cargo.toml` and delete its directory; delete `crates/aurestream-engine/src/xray/policy.rs` and obsolete sidecar tests.

- [ ] **Step 4: Run `aurestream-engine` tests**

Run: `cargo test -p aurestream-engine`
Expected: PASS (all unit + `libxray_integration` tests pass).

- [ ] **Step 5: Commit**

```bash
git add -A Cargo.toml crates/aurestream-engine crates/aurestream-config
git commit -m "feat(engine): replace sidecar and aurestream-config with libXray FFI and metrics"
```

---

### Task 3: Migrate Three-Platform TUN Helpers to Load `libXray` In-Process

**Files:**
- Modify: `crates/aurestream-platform-tun/Cargo.toml`
- Modify: `crates/aurestream-platform-tun/src/lib.rs`
- Modify: `crates/aurestream-platform-tun/src/linux/service.rs`
- Modify: `crates/aurestream-platform-tun/src/linux/client.rs`
- Modify: `crates/aurestream-platform-tun/src/windows/scm.rs`
- Modify: `crates/aurestream-platform-tun/src/windows/service.rs`
- Modify: `crates/aurestream-platform-tun/macos-helper/Sources/main.m`
- Modify: `crates/aurestream-platform-tun/macos-helper/Info.plist`
- Modify: `crates/aurestream-platform-tun/src/macos/mod.rs`
- Modify: `src-tauri/tauri.conf.json` (Linux deb/rpm files: install `libXray.so` alongside `/usr/lib/AureStream/aurestream-tun-helper`)

**Interfaces:**
- Consumes: `aurestream_engine::LibXray` (Linux/Windows helpers), `CGoInvoke`/`CGoFree` via `dlopen` (macOS helper).
- Produces: `TunBackend::start(config_path, asset_dir, ...)` and `TunBackend::stop()` using `libXray.{dylib,so,dll}` instead of `aurestream-core` executable.

- [ ] **Step 1: Update `KernelLaunchSpec` and `aurestream-platform-tun` common types**

Update `KernelLaunchSpec` (in `aurestream-engine` / `aurestream-platform-tun`) so `executable: PathBuf` becomes `libxray_path: PathBuf` (pointing to `libXray.{dylib,so,dll}`).

- [ ] **Step 2: Update Linux TUN helper (`crates/aurestream-platform-tun/src/linux/service.rs`)**

1. Replace `Command::new(core_path)` child spawning with `LibXray::load(&trusted_lib_path)` (validating `libXray.so` lives under root-owned `/usr/lib/AureStream/` or verified dev path) → `lib.run_xray(&config_json, asset_dir)` on `Start` and `lib.stop_xray()` on `Stop`.
2. Update `src-tauri/tauri.conf.json` deb/rpm `files` to ship `/usr/lib/AureStream/libXray.so`.

- [ ] **Step 3: Update Windows TUN SCM service (`crates/aurestream-platform-tun/src/windows/scm.rs` & `service.rs`)**

1. In `windows_scm_ensure_installed`: copy `libXray.dll` (instead of `aurestream-core.exe`) + `geoip.dat` + `geosite.dat` + `wintun.dll` into `C:\ProgramData\AureStream\`.
2. In `service.rs`: load `C:\ProgramData\AureStream\libXray.dll` via `LibXray::load` and call `run_xray` / `stop_xray` in-process; keep NameServer hijack to `1.1.1.1` after core ready and DNS restore on stop.

- [ ] **Step 4: Update macOS SMJobBless helper (`crates/aurestream-platform-tun/macos-helper/Sources/main.m` & `Info.plist`)**

1. Add `verifyLibXraySignature(NSString *dylibPath)` using `SecStaticCodeCreateWithPath` + `SecStaticCodeCheckValidity` against `certificate leaf = H"8cd4e1d490e21a4f412a8784393087d93ad15bbd"`.
2. Derive `libXray.dylib` strictly from the verified caller `SecCode` app bundle (`Contents/Resources/libXray.dylib`), verify signature, `dlopen` once, resolve `CGoInvoke` and `CGoFree`.
3. Replace `posix_spawn` in `startSingBoxWithConfigPath` with:
   - Read validated `configPath` JSON, set `XRAY_LOCATION_ASSET` to `<bundle>/Contents/Resources`, call `CGoInvoke({"apiVersion":3,"method":"runXray","payload":{"xrayJson":...}})`, check `"success":true`.
   - Keep existing transactional `utun233` route installation + proxy endpoint exclusion + rollback (`stopXray` + route removal on failure).
4. Replace `kill(pid)` in `stopSingBoxWithReply` with `CGoInvoke({"apiVersion":3,"method":"stopXray"})` (keeping DNS restore before stop and route cleanup).
5. Bump `CFBundleShortVersionString` and `CFBundleVersion` in `crates/aurestream-platform-tun/macos-helper/Info.plist`.

- [ ] **Step 5: Verify compilation and tests**

Run: `cargo check --workspace && cargo test -p aurestream-platform-tun`
Expected: PASS (zero compile errors; Linux socket and config_patch tests pass).

- [ ] **Step 6: Commit**

```bash
git add crates/aurestream-platform-tun src-tauri/tauri.conf.json
git commit -m "feat(tun): run libXray in-process inside macOS, Windows, and Linux TUN helpers"
```

---

### Task 4: Simplify `src-tauri` Core Pipeline, Persistence, Metrics, and `pingBatch`

**Files:**
- Delete: `src-tauri/src/commands/policy.rs`, `src-tauri/src/commands/subs_parse.rs`
- Modify: `src-tauri/Cargo.toml` (remove `aurestream-config`, `tauri-plugin-autostart`)
- Modify: `src-tauri/src/lib.rs` (remove autostart plugin, `reconcile_persisted_state`, `PolicyState`, `spawn_refresher`, focus refresh, silent launch)
- Modify: `src-tauri/src/persist.rs` (remove legacy migration/compat scaffolding, keep simple atomic `read_json_opt`/`write_json`)
- Modify: `src-tauri/src/state.rs` (remove `subs.json` persistence, `SUBS_SCHEMA_VERSION`, `bodies` -> `nodes` rebuild; `SubsState` becomes pure in-memory `Mutex<SubsSnapshot>` + `prefs.json` for `selected_node_id`, `capture_mode`, `smart_routing`)
- Modify: `src-tauri/src/settings.rs` (remove `autostart` / `silent_start` fields and OS autostart sync)
- Modify: `src-tauri/src/commands/subs.rs` (parse subscription body via `LibXray::convert_share_links`, store in memory, emit `subs-updated`)
- Modify: `src-tauri/src/commands/engine.rs` (every `engine_start` runs: stop if running -> concurrently fetch subscription + remote policy -> parse & match node -> merge config -> start; replace `StatsService` sampler with `query_metrics_stats(metrics_port)`)
- Modify: `src-tauri/src/commands/network.rs` (replace `ping_tcp` internals or add `ping_nodes` calling `LibXray::ping_batch` with up to 5 concurrent items)

**Interfaces:**
- Consumes: `aurestream_engine::{LibXray, ParsedNode, build_xray_config, extract_remote_policy, query_metrics_stats}`.
- Produces Tauri IPC commands:
  - `subs_sync`, `subs_list` (in-memory snapshot)
  - `engine_start`, `engine_stop`, `engine_select_node`, `engine_get_state`, `engine_probe_tun`, `engine_uninstall_helper`
  - `ping_nodes(node_ids: Vec<String>, timeout_sec: Option<u32>) -> Result<Vec<NodePingResult>, String>` (and keep or replace `ping_tcp` cleanly with frontend in Task 6)
  - `settings_get`, `settings_set` (without `autostart` / `silentStart`)

- [ ] **Step 1: Write unit tests for simplified `SubsState` (in-memory) and `prefs.json` persistence**

In `src-tauri/src/state.rs` `#[cfg(test)]`:
- Test `SubsState::default()` starts empty and updates in-memory without creating `subs.json`.
- Test `Prefs::load` / `Prefs::save` round-trips `selected_node_id`, `capture_mode`, `smart_routing`.

- [ ] **Step 2: Implement `persist.rs`, `state.rs`, `settings.rs`, and remove `commands/policy.rs` & `commands/subs_parse.rs`**

1. Remove `tauri-plugin-autostart` and `aurestream-config` from `src-tauri/Cargo.toml`.
2. Trim `src-tauri/src/state.rs` to:
   - `AuthState` (keeps `auth-session.json` + token refresh gate)
   - `SubsState` (pure in-memory `SubsSnapshot { subscriptions, active_id, nodes: Vec<ParsedNode> }` + async operation lock)
3. Trim `src-tauri/src/settings.rs` to remove `autostart`, `silent_start`, `sync_os_autostart`, and `tauri_plugin_autostart`.
4. Update `src-tauri/src/commands/subs.rs`:
   - `fetch_and_parse_subs(auth, subs, libxray)` pulls Worker subscriptions, downloads provider bodies, calls `libxray.convert_share_links(&combined_body)`, updates in-memory `SubsState`, emits `subs-updated`.
5. Update `src-tauri/src/commands/engine.rs`:
   - In `engine_start`: if currently running, stop cleanly first; then `tokio::join!(fetch_and_parse_subs(...), fetch_remote_policy(&client, &token))` (subscription error aborts start; policy error logs warning and falls back to `None`); match `selected_node_id` (fallback to first node); call `build_xray_config`; start via `LibXray` (SystemProxy) or `TunBackend` (TUN).
   - In `spawn_traffic_sampler`: poll `query_metrics_stats(metrics_port)` instead of gRPC `StatsService`.
   - On app startup (in `lib.rs` `.setup`): if `auth_state.access_token().is_some()`, spawn background `fetch_and_parse_subs` so the node list populates immediately.
6. Update `src-tauri/src/commands/network.rs`:
   - Add `ping_nodes(node_ids, timeout_sec)` using `LibXray::ping_batch` against `SubsState`'s `ParsedNode.outbound_json` with URL `"https://www.gstatic.com/generate_204"`.

- [ ] **Step 3: Run `cargo test --workspace`**

Run: `cargo test --workspace`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add -A src-tauri/
git commit -m "refactor(tauri): connect-time sub+policy fetch, /debug/vars metrics, pingBatch, drop autostart/compat"
```

---

### Task 5: Delete and Rewrite System Tray (`src-tauri/src/tray.rs`)

**Files:**
- Create: `src-tauri/src/alert.rs`
- Rewrite: `src-tauri/src/tray.rs`
- Modify: `src-tauri/src/lib.rs`, `src-tauri/src/commands/engine.rs` (update `emit_error_alert` import)

**Interfaces:**
- Produces: `alert::emit_error_alert(app: &AppHandle, title: &'static str, message: impl Into<String>)`
- Produces: `tray::TrayState`, `tray::setup_tray(app: &App)`, `tray::refresh_tray(app: &AppHandle)`

- [ ] **Step 1: Create `src-tauri/src/alert.rs` and rewrite `src-tauri/src/tray.rs` (≤ 150 lines)**

1. Move `emit_error_alert` to `src-tauri/src/alert.rs`.
2. Rewrite `src-tauri/src/tray.rs` from scratch with:
   - Menu items only: `显示主界面` | separator | `系统代理` (CheckMenuItem) | `虚拟网卡` (CheckMenuItem) | separator | `退出应用`.
   - `refresh_tray(app)`: reads `EngineAppState::capture_mode()` and updates menu checkmarks (called whenever `engine-state` changes).
   - Single `tokio::sync::Mutex<()>` re-entrancy guard around tray mode toggles:
     - Clicking the already-checked mode calls `engine_stop`.
     - Clicking an unchecked mode calls `engine_start` with that mode (which stops the previous mode cleanly first).
     - On error: `emit_error_alert` + `refresh_tray(app)` to revert checkmark.
   - `退出应用`: awaits `cleanup_on_exit(&app)` then calls `app.exit(0)`.
   - Left-click on non-macOS calls `show_main_window`.

- [ ] **Step 2: Verify build and unit tests**

Run: `cargo check --workspace && cargo test -p aurestream`
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
git add src-tauri/src/alert.rs src-tauri/src/tray.rs src-tauri/src/lib.rs src-tauri/src/commands/engine.rs
git commit -m "refactor(tray): delete and rewrite minimal system tray"
```

---

### Task 6: Minimal Frontend IPC Adaptation & Full Verification

**Files:**
- Modify: `src/lib/ipc.ts` (remove `autostart`/`silentStart` from `AppSettings`, add `pingNodes` wrapper)
- Modify: `src/lib/node-speed-test.ts` (switch from `ping_tcp` to `ping_nodes` batch call via `libXray.pingBatch`)
- Modify: `src/lib/node-speed-test.test.ts`
- Modify: `src/components/SettingsPage.tsx` (remove autostart & silentStart toggle rows)
- Modify: `src/lib/settings.test.ts`

**Interfaces:**
- Consumes: `ping_nodes`, `settings_get`, `settings_set` from Task 4.

- [ ] **Step 1: Update frontend tests (`src/lib/node-speed-test.test.ts`, `src/lib/settings.test.ts`)**

Update expectations to match `ping_nodes` and the trimmed `AppSettings` (without `autostart`/`silentStart`).

- [ ] **Step 2: Run `pnpm test` to verify tests fail before code changes**

Run: `pnpm test`
Expected: FAIL on `node-speed-test.test.ts` and `settings.test.ts`.

- [ ] **Step 3: Update `src/lib/ipc.ts`, `src/lib/node-speed-test.ts`, and `src/components/SettingsPage.tsx`**

1. Remove `autostart` and `silentStart` from `AppSettings` / `AppSettingsUpdate` in `src/lib/ipc.ts` and remove their UI switches from `src/components/SettingsPage.tsx`.
2. Add `pingNodes(nodeIds: string[], timeoutSec?: number)` in `src/lib/ipc.ts` and update `src/lib/node-speed-test.ts` to batch-call `ping_nodes` (returning `-1` on failed items, ms latency on success).

- [ ] **Step 4: Run full verification suite**

Run: `pnpm test && pnpm build && cargo test --workspace`
Expected: All Vitest tests, TypeScript + Vite build, and Cargo workspace tests PASS with zero errors.

- [ ] **Step 5: Commit**

```bash
git add src/
git commit -m "feat(ui): adapt frontend IPC to ping_nodes and trimmed settings"
```
