//! Kernel-agnostic OS-level TUN capture (virtual NIC).
//!
//! - **Linux**: systemd `aurestream-tun.socket` + helper over a Unix socket
//!   (`SO_PEERCRED`). Install once via deb/rpm / `scripts/install-linux-tun-helper.sh`.
//! - **Windows**: SCM service `AureStreamTunService` (`tun-service.exe`, one-time UAC).
//! - **macOS**: SMJobBless helper `com.root.aurestream.helper` (signed bundle).

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub mod dns_state;

/// Kernel-agnostic parameters passed to the elevated TUN helper.
#[derive(Debug, Clone, Copy)]
pub struct TunStartSpec<'a> {
    pub kernel_id: &'a str,
    pub config_path: &'a Path,
    pub binary_path: &'a Path,
    pub ready_port: u16,
    pub dns_hijack: Option<&'a str>,
    pub asset_dir: Option<&'a Path>,
}

/// Installation / readiness of the elevated TUN helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TunServiceState {
    NotInstalled,
    Ready,
    Running,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunError {
    pub code: String,
    pub message: String,
}

impl TunError {
    pub fn not_installed(message: impl Into<String>) -> Self {
        Self {
            code: "tun_not_installed".into(),
            message: message.into(),
        }
    }

    pub fn failed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for TunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for TunError {}

/// Parse the `clash_api` external controller port (`127.0.0.1:PORT`) from a sing-box JSON config.
pub fn parse_clash_api_port(raw: &str) -> Option<u16> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let controller = v
        .get("experimental")?
        .get("clash_api")?
        .get("external_controller")?
        .as_str()?;
    let (_, port_str) = controller.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;
    (port > 0).then_some(port)
}

/// Resolve fixed, safe CLI arguments for an allowlisted kernel binary.
///
/// Helpers must derive argv from `kernel_id` rather than trusting arbitrary IPC flags.
pub fn safe_kernel_run_args(kernel_id: &str, config_path: &str) -> Result<Vec<String>, String> {
    match kernel_id {
        "sing-box" => Ok(vec![
            "--disable-color".into(),
            "run".into(),
            "-c".into(),
            config_path.into(),
        ]),
        other => Err(format!("unsupported TUN kernel id: {other}")),
    }
}

/// Probe elevated TUN helper availability (no side effects).
pub fn probe() -> TunServiceState {
    #[cfg(target_os = "linux")]
    {
        return linux::probe();
    }
    #[cfg(target_os = "windows")]
    {
        return windows::probe();
    }
    #[cfg(target_os = "macos")]
    {
        return macos::probe();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        TunServiceState::NotInstalled
    }
}

/// Ensure elevated helper/service is installed when possible.
pub fn ensure_installed() -> Result<TunServiceState, TunError> {
    #[cfg(target_os = "windows")]
    {
        return windows::ensure_installed();
    }
    #[cfg(target_os = "macos")]
    {
        return macos::ensure_installed();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let state = probe();
        match state {
            TunServiceState::Ready | TunServiceState::Running => Ok(state),
            TunServiceState::NotInstalled => Err(not_installed_error()),
        }
    }
}

/// Start TUN capture using the elevated platform helper.
pub fn start_tun(spec: &TunStartSpec<'_>) -> Result<(), TunError> {
    let _dns = spec.dns_hijack.unwrap_or("8.8.8.8");
    #[cfg(target_os = "linux")]
    {
        return linux::start_tun(spec);
    }
    #[cfg(target_os = "windows")]
    {
        return windows::start_tun(spec);
    }
    #[cfg(target_os = "macos")]
    {
        return macos::start_tun(spec);
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = (spec, _dns);
        Err(not_installed_error())
    }
}

/// Windows service binary entry helpers (used by `tun-service` bin).
#[cfg(target_os = "windows")]
pub fn windows_scm_ensure_installed(
    bundled: &Path,
    kernel_bin: &Path,
    assets: Option<&Path>,
) -> Result<(), String> {
    windows::scm::ensure_installed(bundled, kernel_bin, assets)
}

#[cfg(target_os = "windows")]
pub fn windows_scm_uninstall() -> Result<(), String> {
    windows::scm::uninstall()
}

#[cfg(target_os = "windows")]
pub fn windows_orphan_check() -> bool {
    windows::scm::orphan_check_and_cleanup()
}

#[cfg(target_os = "windows")]
pub fn windows_service_run_dispatcher() -> i32 {
    windows::service::run_dispatcher()
}

#[cfg(target_os = "windows")]
pub fn windows_uninstall_service() -> Result<(), TunError> {
    let bundled = windows::resolve_tun_service_path()?;
    windows::elevate_uninstall(&bundled)
}

/// Uninstall the elevated TUN helper/service (best-effort stop first).
pub fn uninstall_elevated() -> Result<(), TunError> {
    let _ = stop_tun();
    #[cfg(target_os = "macos")]
    {
        return macos::uninstall_helper().map_err(|e| TunError::failed("helper_uninstall", e));
    }
    #[cfg(target_os = "windows")]
    {
        return windows_uninstall_service();
    }
    #[cfg(target_os = "linux")]
    {
        return linux::uninstall_helper();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Err(TunError::failed(
            "helper_uninstall",
            "当前平台没有可卸载的虚拟网卡组件。",
        ))
    }
}

/// Stop TUN capture and restore DNS (best-effort).
pub fn stop_tun() -> Result<(), TunError> {
    #[cfg(target_os = "linux")]
    {
        return linux::stop_tun();
    }
    #[cfg(target_os = "windows")]
    {
        return windows::stop_tun();
    }
    #[cfg(target_os = "macos")]
    {
        return macos::stop_tun();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Ok(())
    }
}

#[allow(dead_code)]
fn not_installed_error() -> TunError {
    #[cfg(target_os = "windows")]
    {
        TunError::not_installed(
            "虚拟网卡服务尚未安装。请使用带 TUN 组件的安装包，或暂时切换为系统代理。",
        )
    }
    #[cfg(target_os = "macos")]
    {
        TunError::not_installed(
            "macOS 虚拟网卡需要已签名安装包中的特权 Helper。当前环境不可用，请使用系统代理。",
        )
    }
    #[cfg(target_os = "linux")]
    {
        TunError::not_installed(
            "Linux 虚拟网卡需要 deb/rpm 安装的 systemd 服务（aurestream-tun.socket）。也可运行 scripts/install-linux-tun-helper.sh 安装开发用 helper。",
        )
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        TunError::not_installed("当前平台不支持虚拟网卡。")
    }
}

#[cfg(target_os = "linux")]
mod linux;

/// Linux helper binary entry (`aurestream-tun-helper serve|uninstall|...`).
#[cfg(target_os = "linux")]
pub fn linux_helper_main(args: &[String]) -> i32 {
    linux::helper_main(args)
}

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "windows")]
pub fn windows_physical_ifindex() -> Option<u32> {
    windows::outbound_if::resolve_physical_ifindex()
}

#[cfg(target_os = "windows")]
pub fn windows_bind_socket_to_ifindex(
    raw_socket: usize,
    is_v6: bool,
    ifindex: u32,
) -> std::io::Result<()> {
    windows::outbound_if::bind_socket_to_ifindex(raw_socket, is_v6, ifindex)
}

#[cfg(target_os = "macos")]
mod macos;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_clash_api_port_from_singbox_config() {
        let cfg = r#"{"experimental":{"clash_api":{"external_controller":"127.0.0.1:29090","secret":"s"}}}"#;
        assert_eq!(parse_clash_api_port(cfg), Some(29090));
        assert_eq!(parse_clash_api_port("{}"), None);
        assert_eq!(
            parse_clash_api_port(r#"{"experimental":{"clash_api":{"external_controller":"127.0.0.1:0"}}}"#),
            None
        );
    }

    #[test]
    fn derives_safe_kernel_args_for_allowlisted_kernels_only() {
        let args = safe_kernel_run_args("sing-box", "/run/cfg.json").unwrap();
        assert_eq!(args, vec!["--disable-color", "run", "-c", "/run/cfg.json"]);
        assert!(safe_kernel_run_args("arbitrary-bin", "/run/cfg.json").is_err());
    }
}
