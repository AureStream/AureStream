# AureStream 基于 `libXray` 精简重构设计（阶段 1）

日期：2026-12-08  
分支：`feat/libxray-rewrite`（基于 `origin/main`）  
范围：阶段 1（底层引擎、`libXray` 集成、Rust 架构瘦身、托盘重写）；阶段 2（APP 前端交互优化）另行独立设计实施。

---

## 1. 目标与非目标

### 目标
1. 以 `XTLS/libXray` 动态库（`cgo_bridge` 产出的 `libXray.dylib` / `libXray.dll` / `libXray.so`）作为全平台**唯一内核产物**，彻底移除 `aurestream-core` sidecar 二进制。
2. 用 `libXray` 全面接管：
   - 订阅解码与分享链接解析（`convertShareLinksToXrayJson`），删除手写 `crates/aurestream-config`。
   - 代理延迟测速（`pingBatch`），替代 `ping_tcp`。
   - 进程内 Xray 启停（`runXray` / `stopXray` / `getXrayState` / `xrayVersion`）。
3. 完整保留：账号与订阅体系、远程路由策略（`XrayPolicy`）、实时流量统计（`/debug/vars`）、系统代理 + 三端 TUN（macOS / Windows / Linux）。
4. 删除并重写系统托盘（`src-tauri/src/tray.rs`），去掉历史冗余逻辑。
5. 精简清理：移除 `tauri-plugin-autostart` 及开机启动逻辑、移除 `subs.json` 订阅缓存落盘与 `persist.rs` 历史版本迁移兼容代码（改为启动自动拉取订阅、纯内存持有）。

### 非目标（阶段 1 不做）
- 不改写移动端（iOS / Android）客户端。
- 不做大规模 UI 改版（前端仅做必要的 IPC 字段适配，交互优化留到阶段 2）。
- 不重做 `aurestream-api-client` 与 `aurestream-platform-proxy` 的内部实现（两者小而独立，保持稳定）。

---

## 2. 目录与模块边界

```text
AureStream/
  crates/
    aurestream-api-client/        # 保留：账号登录/注册/重置密码、订阅与远程策略 HTTP 拉取
    aurestream-platform-proxy/    # 保留：Win/macOS/Linux 系统代理设置与清除
    aurestream-engine/            # 精简重写：LibXray FFI + 状态机 + 节点模型 + 配置拼装(含 XrayPolicy/TUN/metrics)
    aurestream-platform-tun/      # 改造：三端提权 helper 改由加载 libXray 动态库运行，去掉子进程 spawn
  src-tauri/
    src/
      tray.rs                     # 删除重写：极简托盘（显示主界面 / 系统代理 / 虚拟网卡 / 退出应用）
      persist.rs                  # 精简：仅读写当前 schema JSON，无历史版本迁移
      settings.rs                 # 精简：移除 autostart / silent_start 等开机启动项
      commands/                   # 适配新 engine / libXray 订阅解析与 pingBatch 测速
  scripts/
    build-libxray.ts              # 新增：锁定 libXray 版本编译当前平台动态库 + 下载 geoip/geosite
    sign-macos-bundle.ts          # 更新：用自签证书签名 libXray.dylib 及 app/helper
```

**直接删除**：
- `crates/aurestream-config/`（全部功能由 `libXray` 的 `convertShareLinksToXrayJson` 接管）
- `scripts/download-binaries.ts` 中下载 `aurestream-core` sidecar 的逻辑（保留或合并 geoip/geosite 下载到 `build-libxray.ts`）
- `src-tauri/tauri.conf.json` 中的 `bundle.externalBin: ["binaries/aurestream-core"]`
- `Cargo.toml` / `src-tauri/Cargo.toml` 中的 `tauri-plugin-autostart` 依赖与配置

---

## 3. `libXray` 构建与三端分发

1. **版本锁定**：`scripts/build-libxray.ts` 锁定 `XTLS/libXray` 固定 tag/commit（避免上游无 API 稳定性承诺导致构建漂移）。
2. **编译命令**（三端统一走 `cgo_bridge`，不使用 `desktop_bin`，避免 macOS 不支持问题）：
   - macOS：`CGO_ENABLED=1 go build -trimpath -ldflags "-s -w" -o src-tauri/resources/libXray.dylib -buildmode=c-shared ./cgo_bridge`
   - Linux：`CGO_ENABLED=1 go build -trimpath -ldflags "-s -w" -o src-tauri/resources/libXray.so -buildmode=c-shared ./cgo_bridge`
   - Windows：`CGO_ENABLED=1 go build -trimpath -ldflags "-s -w" -o src-tauri/resources/libXray.dll -buildmode=c-shared ./cgo_bridge`
3. **资源打包**：`libXray.{dylib,so,dll}` 与 `geoip.dat`、`geosite.dat` 统一打包在 `src-tauri/resources/`（开发态支持从 `src-tauri/resources/` 自动定位）。
4. **单 Go 运行时约束**：每个 OS 进程只加载一次 `libXray` 动态库（Tauri 主进程一次；TUN 提权 helper 进程一次，属于独立 OS 进程，互不冲突）。

---

## 4. `aurestream-engine` 精简设计

### 4.1 `LibXray` FFI 封装
使用 `libloading` 动态加载 `libXray.{dylib,so,dll}`，仅绑定两个 C 符号：
- `CGoInvoke(request_json: *const c_char) -> *mut c_char`
- `CGoFree(value: *mut c_char)`

封装极简安全调用接口（内部确保非空指针必经 `CGoFree` 释放，并检查 `success` / `error`）：
- `xray_version() -> Result<String>`
- `convert_share_links(text: &str) -> Result<Vec<ParsedOutbound>>`
- `ping_batch(items: &[PingItem], timeout_sec: u32, url: &str) -> Result<Vec<PingResult>>`
- `run_xray(xray_json: &str) -> Result<()>`
- `stop_xray() -> Result<()>`
- `get_xray_state() -> Result<bool>`

在调用 `run_xray` 前设置 `XRAY_LOCATION_ASSET`（或在 Xray JSON `env` 字段中传入 `xray.location.asset`），确保 geoip/geosite 路径正确。

### 4.2 核心主链路（点击启动即拉取订阅 → 合并规则 → 启动）
- **移除所有缓存与后台刷新复杂度**：取消 `subs.json` 落盘、`policy.json` 磁盘缓存、后台定时 `spawn_refresher`、窗口焦点刷新、`SUBS_SCHEMA_VERSION`、`bodies -> nodes` 重建与 `reconcile_persisted_state`。
- **磁盘持久化最小化**：仅保留 `auth-session.json`（登录态）与极简 `prefs.json`（上次选中的 `node_key`、捕获模式、路由模式）。
- **主链路（每次点击启动 / 托盘开启 / 切节点重启）**：
  1. **拉取订阅与远程策略**：并发拉取最新订阅原文与最新远程 `XrayPolicy`（若已连接需重连/切模式，先停旧连接再拉取，避免经由失效代理请求）；订阅拉取失败直接中止并弹窗报错，远程策略拉取失败则回落到内置默认分流规则并记日志。
  2. **解析与匹配节点**：调用 `libXray.convert_share_links(body)` 得到带 `tag` 的规范 `outbounds` JSON 列表并更新内存节点表（推送 `subs-updated`）；提取极简元数据 `{ key, name, protocol, server, port, outbound_json }`，按当前选中的 `node_key` 匹配节点（若原节点已下线则回落到首个节点）。
  3. **规则配置合并**：把选中节点的 `outbound_json` 与最新 `XrayPolicy`、本地入站（SOCKS/HTTP 或 TUN）、日志路径、`metrics` 合并生成最终 Xray JSON。
  4. **启动内核**：系统代理模式走主进程 `libXray.run_xray()` + 设置系统代理；TUN 模式交给提权 helper 加载 `libXray` 启动。
- **App 启动 / 登录后 / 节点页手动刷新**：同样复用第 1–2 步拉取最新订阅更新内存节点列表，供选节点与测速使用。

### 4.3 配置拼装（标准 Xray 远程 `dns`/`routing` + 硬保护规则 + `metrics` + TUN）
删除自定义 `XrayPolicy` schema 与 388 行 `policy.rs` 校验层。远程策略接口直接下发标准 Xray JSON 片段（按模式提供 `smart` / `global` 下的标准 `dns` 与 `routing.rules`，代理出口统一使用 `"proxy"`；建议与旧版客户端通过新版本字段/路径隔离）：
- `log`：`access` / `error` 直接指向应用日志目录下的 `aurestream-core-YYYY-MM-DD.log`（去掉子进程 stdout/stderr 管道转发）。
- `stats` + `metrics`（`listen: "127.0.0.1:<metrics_port>"`）+ `policy.system`（开启 outbound uplink/downlink 统计）；**移除 `api` 入站（`dokodemo-door`）与 `StatsService` gRPC 调用**。
- `inbounds`：
  - 系统代理模式：本地 `mixed`（SOCKS5 + HTTP）入站。
  - TUN 模式：本地 `mixed` + `tun-in` 入站（保留三端既有 TUN 配置与路由排除规则）。
- `outbounds`：`[selected_node.outbound_json (强制 tag="proxy"), dns-out (TUN 模式), direct, block]`。
- `routing.rules`（硬保护规则置顶 + 远程规则追加 + 兜底）：
  1. 客户端固定前置硬保护规则（不可被远程覆盖）：DNS 防回环、TUN 53 端口劫持与杂包拦截、局域网/私有 IP 直连、控制面域名 `chilix.ccwu.cc` 直连。
  2. 追加远程下发的标准 Xray `routing.rules`（若远程策略拉取失败，回落到极简内置默认规则：`geoip:private`/`geosite:cn`/`geoip:cn` 直连）。
  3. 末尾兜底：`tcp,udp` → `"proxy"`。
- `dns`：直接使用远程下发的标准 Xray `dns` 对象（若远程缺省或拉取失败，回落到内置默认 DNS）。

### 4.4 状态机
保留现有 `Idle -> Starting -> Running -> Stopping -> Idle`（及 `Failed`）状态机：
- 系统代理模式：主进程内调用 `libXray.run_xray()` → 设置系统代理；停止时先清系统代理，再 `libXray.stop_xray()`。
- TUN 模式：保持 `begin_external_start` / `finish_external_*` 外部状态托管，不双启内核。

---

## 5. 三端 TUN 提权改造（统一加载 `libXray`）

### 5.1 Linux（`aurestream-tun-helper`）
- 现有 Rust helper 二进制（systemd socket 激活）直接引入 `aurestream-engine` 的 `LibXray` FFI。
- 启动请求传入校验后的配置文件路径与资源目录 → helper 校验动态库位于可信安装路径（`/usr/lib/AureStream/` 或应用资源目录，且 root 不可被非特权用户篡改）→ 进程内调用 `run_xray`，停止时调用 `stop_xray` 并清理路由/DNS。

### 5.2 Windows（`tun-service.exe`）
- 现有 Rust SCM 服务二进制直接引入 `LibXray` FFI。
- 安装服务时将 `libXray.dll` 与 geo 资源一并复制到受保护的 `ProgramData\AureStream\` 目录（仅 SYSTEM/Administrators 可写），服务启动时从该目录加载 `libXray.dll` 并调用 `run_xray` / `stop_xray`，保留现有启动后 DNS 劫持与停止时恢复逻辑。

### 5.3 macOS（`com.root.aurestream.helper`，`main.m`）
- 保留现有 SMJobBless 架构、事务性 `utun233` 路由安装、代理节点 IP 直连排除与停止时 DNS 恢复逻辑。
- **动态库加载与安全校验**：
  - helper 从调用方已校验的 `SecCode` app bundle 推导出 `libXray.dylib` 路径（不信任客户端传入的任意路径）。
  - 使用现有自签证书 `AureStream Code Signing` 的 leaf hash（`certificate leaf = H"8cd4e1d490e21a4f412a8784393087d93ad15bbd"`）执行 `SecStaticCodeCheckValidity` 校验通过后，再 `dlopen` 加载并解析 `CGoInvoke` / `CGoFree`。
  - `scripts/sign-macos-bundle.ts` 同步签名 `libXray.dylib`（使用同一自签证书，无需 Apple Developer ID，用户仍通过 `xattr -cr` 放行 Gatekeeper）。
  - 变更 `macos-helper` 时同步递增 `Info.plist` 中的 `CFBundleShortVersionString` 与 `CFBundleVersion`。
- 启动/停止直接走进程内 `CGoInvoke("runXray")` / `CGoInvoke("stopXray")`，不再 `posix_spawn` 子进程。

---

## 6. 测速与实时流量统计

- **延迟测速**：后端提供基于 `libXray.ping_batch` 的测速命令（分批每批 ≤ 5 并发，带超时与测试 URL `https://www.gstatic.com/generate_204`），返回每节点真实代理延迟（ms）或失败状态；前端测速入口做最小兼容适配，复用现有节点列表延迟展示与排序。
- **实时流量统计**：删掉 Xray `api` (`StatsService` gRPC) 客户端与 `dokodemo-door` 入站，统一改为通过 HTTP GET 轮询 Xray `metrics` 端点（`http://127.0.0.1:<port>/debug/vars`）读取 `stats.outbound.proxy.{uplink,downlink}` 采样实时速率与累计流量，系统代理和 TUN 模式下一致工作。

---

## 7. 系统托盘重写（`src-tauri/src/tray.rs`）

删除现有 425 行托盘实现，重写为极简版本（目标 ≤ 150 行）：
- **菜单结构**：
  1. `显示主界面`
  2. 分隔线
  3. `系统代理`（CheckMenuItem）
  4. `虚拟网卡`（CheckMenuItem）
  5. 分隔线
  6. `退出应用`
- **交互与状态规则**：
  - 托盘自身不缓存代理模式，统一从 `EngineAppState` 读取并在 `engine-state` 变更时单向刷新勾选状态。
  - 点击已勾选的模式 → 断开连接；点击未勾选的模式 → 切换到该模式（若正在运行另一模式，先停止再启动）；切换过程加互斥防重入锁，失败通过 `app-alert` 弹窗并回弹菜单状态。
  - `退出应用`：先执行 `cleanup_on_exit`（清系统代理 / 停 TUN 并恢复 DNS / 停 `libXray`），完成后 `app.exit(0)`。
  - 左键点击托盘图标（非 macOS）或菜单“显示主界面”唤醒并聚焦主窗口；关闭主窗口仍隐藏到托盘。
  - `emit_error_alert` 抽离为轻量公共函数，不与托盘强耦合。

---

## 8. 精简清理清单

1. 删除 `crates/aurestream-config/` 及其 workspace 成员注册。
2. 移除 `tauri-plugin-autostart` 及 `settings.rs`、`lib.rs`、前端设置页中的开机启动与静默启动逻辑。
3. 精简 `src-tauri/src/persist.rs`、`state.rs` 与 `commands/policy.rs`，删除 `crates/aurestream-engine/src/xray/policy.rs`：去掉 `subs.json`、`policy.json` 落盘、后台定时 `spawn_refresher`、自定义 `XrayPolicy` schema 校验、旧版 schema 迁移、`bodies -> nodes` 重建、`reconcile_persisted_state` 与 `docs/persist-compat.md` 引用，仅保留 `auth-session.json` 与极简 `prefs.json` 原子读写。
4. 清理失效的 sidecar 集成测试（`smoke_sidecar.rs` / `xhttp_sidecar.rs` / `dns_srv_sidecar.rs`），替换为基于 `libXray` FFI 的单元测试与集成测试。

---

## 9. 验证标准

- `pnpm build-libxray`（或对应构建命令）在 macOS arm64 一次产出 `libXray.dylib` + geo 数据。
- `cargo test --workspace` 全部通过，覆盖：
  - `LibXray` FFI 调用与内存释放
  - `convertShareLinksToXrayJson` 多协议解析（VLESS/XHTTP/Reality/Trojan/SS/VMess/Hysteria2）
  - Xray 配置组装（含远程 `XrayPolicy`、metrics、TUN）
  - `pingBatch` 测速批处理
  - 状态机流转与精简 `persist.rs` 读写
- `pnpm test` 与 `pnpm build` 通过。
- macOS 本地实测：系统代理连接、真实流量统计刷新、节点代理测速、托盘切换与退出清理。
