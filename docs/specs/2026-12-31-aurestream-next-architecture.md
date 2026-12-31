# AureStream-Next 架构设计规格

日期：2026-12-31  
状态：已确认（来自 `/grill-me` 设计评审 + 方案 1 Spike 实测验证）

## 1. 背景与目标

基于 `AureStream` 的跨平台经验，构建独立新项目 `AureStream-Next`（`/home/wangruiyu/IdeaProjects/AureStreamSpace/AureStream-Next`），以**可替换内核**为第一设计目标，覆盖 Windows / macOS / Linux 三端桌面使用，首发采用官方未修改 **`sing-box`** 二进制，并预留平滑接入 `mihomo` / `mihomo-smart` / `xray` 的插件边界。

## 2. 已确认的 9 项核心决策

| # | 维度 | 决策 |
|---|---|---|
| 1 | 产品定位与账号 | 强制登录的自家产品客户端；代码层以 `AccountProvider` 将账号/订阅与代理引擎解耦，直接对接现有 `AureStream-Worker`（第一版不改 Worker）。 |
| 2 | 项目与技术栈 | 独立目录 `AureStream-Next`，沿用 **Tauri v2 + React 19 + TypeScript + Tailwind CSS v4 + Rust Cargo Workspace**。 |
| 3 | 内核范围与信任边界 | 架构面向多内核（`KernelDriver` trait + `KernelRegistry` 白名单与 SHA-256 校验）；首发仅实现 `SingBoxDriver`（官方未修改 `sing-box` 二进制）。 |
| 4 | 订阅输入与配置编译 | **只支持标准分享链接**（Base64 / 纯文本 URI 行），由纯 Rust 解析为内核无关的 `ProxyNode` 中间模型，再由各内核驱动统一编译配置。 |
| 5 | 进程托管模式 | 双路径共享 Rust `ProcessSupervisor`：系统代理模式免提权由 App 直接托管内核；TUN 模式由三端内核无关特权 Helper 托管。 |
| 6 | 三端平台层策略 | 独立拷贝并重构 `AureStream` 的三端 `platform-proxy` / `platform-tun`（移除 `libXray` 与 Xray `config_patch.rs`），第一版对齐三端（Linux systemd / Windows SCM / macOS SMJobBless）代码与打包脚本。 |
| 7 | 分流策略与流量统计 | 不改 Worker；客户端内置 Smart / Global 分流 + 随包离线 `geosite-cn.srs` / `geoip-cn.srs`（预留内核无关 `RoutePolicy` 接口）；通过 `clash_api /connections` 按 `chains` 排除 `direct` 精确累计代理出站流量并上报 Worker。 |
| 8 | 节点切换与测速 | 已连接时通过 `clash_api`（`PUT /proxies/proxy`）**零重启热切节点**（未连接时仅更新预选节点并持久化）；测速全程统一走 **Rust 直连 TCP 握手**（TUN 下绑定物理出口网卡）。 |
| 9 | 前端 UI | 复用迁移 `AureStream` 精简中文 UI，保留登录/注册/找回密码、首页连接与模式切换、节点列表与 TCP 测速、用户信息与套餐流量，补充内核状态/版本管理区及不兼容节点提示。 |

## 3. 分层架构

```text
React 19 UI（登录 / 首页 / 节点 / 内核状态 / 个人中心）
        │ Tauri IPC
src-tauri（薄应用壳：会话、托盘、TCP 测速、日志、用量上报调度）
        │
┌───────┴────────────────────────────────────────────┐
│ aurestream-api-client     │ Worker 认证 / 订阅 / 上报 │
├───────────────────────────┼──────────────────────────┤
│ aurestream-model          │ ProxyNode / RoutePolicy  │
│ aurestream-sub-parser     │ 纯 Rust 分享链接解析     │
├───────────────────────────┼──────────────────────────┤
│ aurestream-kernel         │ KernelDriver trait       │
│                           │ KernelRegistry (SHA-256) │
│                           │ ProcessSupervisor        │
├───────────────────────────┼──────────────────────────┤
│ aurestream-kernel-singbox │ SingBoxDriver            │
├───────────────────────────┴──────────────────────────┤
│ aurestream-platform-proxy │ Win/macOS/Linux 系统代理 │
│ aurestream-platform-tun   │ 三端内核无关特权 Helper  │
└──────────────────────────────────────────────────────┘
```

## 4. 核心 Rust 接口契约

### 4.1 `aurestream-model`（内核无关 IR）

- `KernelId`：`SING_BOX = "sing-box"`，支持可扩展自定义 ID 及 serde 字符串序列化。
- `KernelCapabilities`：`supports_tun`、`supports_hot_switch`、`supported_protocols`、`supported_transports`。
- `KernelStatusInfo`：`id`、`display_name`、`version`、`installed`、`binary_path`、`active`、`capabilities`。
- `Protocol`：`Vless` / `Vmess` / `Trojan` / `Shadowsocks` / `Hysteria2` / `Tuic` / `Socks` / `Http`。
- `TlsConfig`：`enabled`、`server_name`、`insecure`、`alpn`、`fingerprint`、`reality: Option<RealityConfig { public_key, short_id }>`。
- `TransportConfig`：`Tcp` / `Ws { path, host, headers }` / `Grpc { service_name }` / `HttpUpgrade { path, host }` / `Http { path, host }` / `Xhttp { path, host, mode }` / `Unsupported(String)`。
- `NodeProtocolConfig`：强类型枚举承载各协议凭据与专属参数。
- `ProxyNode`：`id`（基于 FNV-1a 64-bit 的确定性 `stable_node_id(protocol, server, port, name)`）、`name`、`protocol`、`transport_label`、`server`、`port`、`config`。
- `RoutingMode`：`Smart` / `Global`；`CaptureMode`：`Off` / `SystemProxy` / `Tun`。
- `RoutePolicy`：`mode`、`enable_ipv6`、`control_plane_domains`、`extra_direct_domains`、`extra_direct_cidrs`、`extra_proxy_domains`、`extra_proxy_cidrs`。
- `TrafficStats`：`{ upload: u64, download: u64 }`。
- `EngineState` & `StateMachine`：`Idle → Starting → Running → Stopping → Idle`（任意活跃态可进入 `Failed { reason }`，`Failed` 可重试 `Starting` 或复位 `Idle`）。

### 4.2 `aurestream-sub-parser`（纯 Rust 分享链接解析）

- 入口：`parse_subscription(raw: &str) -> ParseSubscriptionResult { nodes: Vec<ProxyNode>, warnings: Vec<ParseWarning> }`。
- 自动识别 Base64 整段载荷（标准或 URL-safe，有/无填充）与明文按行分隔 URI。
- 首批支持协议：`vless://`、`vmess://`（兼容旧版 Base64 JSON 与 XTLS URL）、`trojan://`、`ss://`（SIP002、明文、旧版 Base64）、`hysteria2://`/`hy2://`、`tuic://`、`socks://`/`socks5://`、`http://`/`https://`。
- 对未知协议（如 `ssr://`）或畸形行生成 `ParseWarning` 并跳过，不中断整份订阅解析。

### 4.3 `aurestream-kernel`（插件驱动 + 监督器 + 注册表）

- `KernelDriver`（`#[async_trait] Send + Sync`）：
  - `id()` / `display_name()` / `capabilities()`
  - `supports_node(&ProxyNode) -> Result<(), String>`（拒绝不兼容协议/传输层时返回可读中文原因）
  - `compile_config(&[ProxyNode], selected_node_id, &RoutePolicy, &RuntimeOpts, out_path) -> Result<PreparedKernel, KernelError>`
  - `check_spec(config_path) -> CommandSpec`
  - `launch_spec(config_path) -> CommandSpec`
  - `check_ready(&PreparedKernel) -> Result<String, KernelError>`
  - `hot_switch_node(&PreparedKernel, node_id) -> Result<(), KernelError>`
  - `query_proxy_traffic(&PreparedKernel) -> Result<TrafficStats, KernelError>`
  - `reset_session_metrics(&self)`
- `KernelRegistry`：维护受信任 `KernelEntry { id, version, binary_path, expected_sha256: Option<String> }`，提供 `verify_binary_sha256`（`sha2::Sha256`）与按 `KernelId` 解析可执行路径。
- `ProcessSupervisor`：
  - 单飞锁（`tokio::sync::Mutex`）+ `generation: u64` + `StateMachine` + `broadcast::Sender<KernelExitEvent>`。
  - 启动前同步执行 `check_spec`（5s 超时）；失败直接转 `Failed` 并带回剥离 ANSI 后的错误文本。
  - Unix 独立进程组（`process_group(0)`）+ `kill_on_drop(true)`；Windows 配置 `CREATE_NO_WINDOW` 并预留 Job Object。
  - 异步接管 `stdout`/`stderr`，调用 `strip_ansi` 后写入 100 行环形日志缓冲。
  - 双条件就绪探测（检测提前退出快速失败 + `driver.check_ready()`）。
  - 优雅停机（`SIGTERM` → `-pgid` → 超时升级 `SIGKILL` → 等待端口释放）；`Drop` 兜底强杀残留进程组。
  - 外部托管钩子：`begin_external_start / finish_external_start / fail_external_start / finish_external_stop`。

### 4.4 `aurestream-kernel-singbox`（`SingBoxDriver`）

- 协议支持：支持 `Vless` / `Vmess` / `Trojan` / `Shadowsocks` / `Hysteria2` / `Tuic` / `Socks` / `Http` 及 `Tcp` / `Ws` / `Grpc` / `HttpUpgrade` / `Http` 传输；显式拒绝 `TransportConfig::Xhttp` 与 `TransportConfig::Unsupported`（返回中文说明）。
- 配置编译（`sing-box 1.12+` 现代语法）：
  - `log`: `{ level: "info" }`，并在 CLI 传入 `--disable-color`（`sing-box 1.14.12` 不接受 `log.disable_color` JSON 字段）。
  - `dns`: 新版 typed DoH（`remote`: `1.1.1.1` `detour: "proxy"`；`local`: `223.5.5.5` 直连），控制面域名与本地可用 `geosite-cn` 走 `local`。
  - `inbounds`: `mixed`（`127.0.0.1:<mixed_port>`）；TUN 模式下附加 `tun`（`address: ["172.19.0.1/30"]`、`auto_route: true`、`strict_route: true`）。
  - `outbounds`: 全部兼容节点（`tag = node.id`）+ `selector`（`tag: "proxy"`, `default: selected_node_id`）+ `direct`。
  - `route`: `auto_detect_interface: true`、`default_domain_resolver: "local"`、`final: "proxy"`、`sniff`、`hijack-dns`、控制面 `domain_suffix` 直连、`ip_is_private` 直连；Smart 模式下优先挂载本地离线 `geosite-cn.srs` / `geoip-cn.srs`（文件缺失时优雅省略规则，绝不生成死锁的远程 `download_detour`）。
  - `experimental.clash_api`: `{ external_controller: "127.0.0.1:<api_port>", secret }`。
- `clash_api` 客户端：显式 `.no_proxy()`、`Authorization: Bearer <secret>`、UTF-8 percent-encode；`ProxyTrafficTracker` 维护按连接 `id` 的上传/下载增量表，过滤掉 `chains` 为空或包含 `"direct"` 的连接，连接关闭后仍单调保留代理累计值。

## 5. 三端内核无关 TUN Helper 契约（Milestone 2）

三端特权 Helper 不再依赖 `libXray` 或任何具体内核配置补丁（如 Xray `config_patch.rs`），统一收敛为受信任二进制托管契约：

- **统一请求**：`TunStartRequest { kernel_id, config_path, check_args, run_args, ready_port, dns_strategy, caller_pid }`。
- **Helper 职责**：
  1. 校验 `kernel_id` 对应可执行文件位于受信任目录（Linux root-only `/usr/lib/AureStreamNext/`、Windows 受 ACL 保护 `ProgramData`、macOS 证书指纹签名的 `.app` 内部目录），必要时核对 SHA-256。
  2. 校验 `config_path` 位于调用者 AppData 白名单内且非符号链接。
  3. 提权启动内核，探测 `ready_port` 就绪后按 `dns_strategy` 配置系统 DNS（macOS 借鉴 Throne `sysdns_darwin.go`，修改前持久化原始 DNS 状态以支持崩溃后自愈恢复）。
  4. 监听调用者存活与内核退出，异常/停止时先恢复 DNS，再优雅 `SIGTERM` → 超时强杀内核并清理残留网卡。
- **三端提权机制**：Linux `systemd` socket + `SO_PEERCRED`；Windows SCM 服务（一次 UAC）；macOS `SMJobBless` + XPC（固定证书叶哈希校验）。

## 6. Tauri IPC 与事件契约（Milestone 2）

- **Commands**：
  - 认证：`auth_restore`、`auth_login`、`auth_logout`、`auth_register`、`auth_verify_register`、`auth_request_password_reset`、`auth_verify_password_reset`
  - 订阅：`subs_list`、`subs_sync`
  - 引擎与模式：`engine_get_state`、`engine_start`、`engine_stop`、`engine_select_node`（已连接热切，未连接仅更新预选并持久化）、`engine_set_routing_mode`、`engine_set_capture_mode`
  - 内核管理：`kernel_list`、`kernel_get_status`
  - 测速：`ping_nodes`（统一 Rust 直连 TCP 握手，TUN 下绑定物理出口网卡）
  - TUN 管理：`tun_probe`、`tun_ensure_installed`、`tun_uninstall`
- **Events**：`auth-changed`、`subs-updated`、`engine-state`、`traffic-local-updated`、`app-alert`、`kernel-status-changed`。

## 7. Spike 实测经验沉淀（2026-12-31）

- 官方 `sing-box 1.14.12` 的 `check` 耗时 ~63ms，启动并双探针就绪耗时 ~103ms，`SIGTERM` 优雅退出 ~10ms，`PUT /proxies/proxy` 零重启热切 ~0ms。
- 远程 `.srs` 若将 `download_detour` 指向 `urltest` 代理组，首节点超时会导致启动死锁；且 `download_detour` 在 `sing-box 1.14.0` 已标记弃用。因此 `SingBoxDriver` **必须优先使用本地离线 `.srs`**，缺失时优雅降级。
- `clash_api /connections` 的 `uploadTotal`/`downloadTotal` 在连接关闭后仍保留累计值，但**包含 `direct` 流量**；必须按连接 `id` 与 `chains` 过滤掉 `direct` 后累加增量。
- `clash_api` 客户端必须显式 `.no_proxy()`，且所有路径参数必须做 UTF-8 percent-encode。
- `sing-box` 输出含 ANSI 颜色码，必须在 `check`/`run` CLI 传入 `--disable-color` 并在 `ProcessSupervisor` 中再次剥离 ANSI 转义序列（实测 `sing-box 1.14.12` 拒绝 `log.disable_color` 字段）。

## 8. 交付里程碑

- **Milestone 1（当前）**：清理 Spike 临时文件、初始化仓库与设计文档、完成 5 个核心 Rust crate（`model` / `api-client` / `sub-parser` / `kernel` / `kernel-singbox`）并通过全部单元及 `sing-box` 实机集成测试。
- **Milestone 2**：拷贝并重构三端 `platform-proxy` 与内核无关 `platform-tun` Helper、`src-tauri` 应用壳（含绑定物理网卡 TCP 测速、托盘、按 `chains` 用量上报）、React 19 UI（含内核状态区）以及二进制/离线规则集下载与签名打包脚本。
