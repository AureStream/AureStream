//! Linux TUN: unprivileged client + elevated systemd helper over a Unix socket.

mod client;
mod iface;
mod protocol;
mod service;

pub use service::helper_main;

use super::{not_installed_error, TunError, TunServiceState, TunStartSpec};
use std::path::{Path, PathBuf};

pub const HELPER_PATH: &str = "/usr/lib/AureStream/aurestream-tun-helper";
const TRUSTED_SINGBOX_PATHS: [&str; 2] = [
    "/usr/lib/AureStream/kernels/sing-box",
    "/usr/lib/AureStream/sing-box",
];
const SOCKET_UNIT: &str = "/etc/systemd/system/aurestream-tun.socket";

pub fn probe() -> TunServiceState {
    if !helper_path().is_file() {
        return TunServiceState::NotInstalled;
    }
    let status = client::status();
    if matches!(status.as_deref(), Ok("running")) {
        return TunServiceState::Running;
    }
    if !TRUSTED_SINGBOX_PATHS
        .iter()
        .any(|path| Path::new(path).is_file())
    {
        return TunServiceState::NotInstalled;
    }
    match status {
        Ok(_) => TunServiceState::Ready,
        Err(_) if control_plane_installed() => TunServiceState::Ready,
        Err(_) => TunServiceState::NotInstalled,
    }
}

fn helper_path() -> PathBuf {
    if let Ok(p) = std::env::var("AURESTREAM_TUN_HELPER") {
        let path = PathBuf::from(p);
        if path.is_file() {
            return path;
        }
    }
    PathBuf::from(HELPER_PATH)
}

fn control_plane_installed() -> bool {
    protocol::socket_path().exists() || Path::new(SOCKET_UNIT).is_file()
}

pub fn start_tun(spec: &TunStartSpec<'_>) -> Result<(), TunError> {
    if !helper_path().is_file() {
        return Err(not_installed_error());
    }
    if spec.kernel_id != "sing-box" {
        return Err(TunError::failed(
            "unsupported_kernel",
            format!("Linux TUN Helper 暂不支持内核: {}", spec.kernel_id),
        ));
    }
    if !TRUSTED_SINGBOX_PATHS
        .iter()
        .any(|path| Path::new(path).is_file())
    {
        return Err(TunError::failed(
            "kernel_missing",
            "受信任目录中未找到 sing-box 内核。请运行 scripts/install-linux-tun-helper.sh 或使用 deb/rpm 安装包。",
        ));
    }
    if !control_plane_installed() {
        return Err(TunError::failed(
            "tun_socket_missing",
            "虚拟网卡控制服务未安装。请重新运行 scripts/install-linux-tun-helper.sh 或使用 deb/rpm 安装包。",
        ));
    }

    let iface = detect_active_iface().map_err(|e| {
        TunError::failed(
            "tun_outbound_interface",
            format!("无法确定物理出口网卡: {e}"),
        )
    })?;

    let original_dns = match capture_original_dns(&iface) {
        Ok(dns) => {
            log::info!("[tun/linux] captured DNS iface={iface} original={dns}");
            dns.split_whitespace()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        }
        Err(e) => {
            log::warn!("[tun/linux] DNS capture failed (continuing): {e}");
            Vec::new()
        }
    };

    let config = spec
        .config_path
        .to_str()
        .ok_or_else(|| TunError::failed("bad_path", "config path is not UTF-8"))?;

    let ready_port = if spec.ready_port > 0 {
        spec.ready_port
    } else {
        std::fs::read_to_string(spec.config_path)
            .ok()
            .and_then(|raw| crate::parse_clash_api_port(&raw))
            .ok_or_else(|| {
                TunError::failed("missing_ready_port", "无法确定内核就绪检测端口")
            })?
    };

    let dns_target = spec
        .dns_hijack
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("8.8.8.8")
        .to_string();

    log::info!(
        "[tun/linux] socket start-tun kernel={} config={} ready_port={} dns={} iface={}",
        spec.kernel_id,
        config,
        ready_port,
        dns_target,
        iface
    );

    client::start(protocol::TunRequest::Start {
        kernel_id: spec.kernel_id.to_string(),
        config: config.to_string(),
        caller_pid: std::process::id(),
        ready_port,
        dns: dns_target,
        iface,
        original_dns,
    })?;

    if let Ok(status) = std::process::Command::new("resolvectl")
        .arg("flush-caches")
        .status()
    {
        if !status.success() {
            log::warn!("[tun/linux] resolvectl flush-caches exit={status}");
        }
    }
    Ok(())
}

pub fn stop_tun() -> Result<(), TunError> {
    match client::status() {
        Ok(state) if state != "running" => return Ok(()),
        Ok(_) => {}
        Err(_) if !control_plane_installed() => return Ok(()),
        Err(_) => {}
    }
    client::stop()
}

pub fn uninstall_helper() -> Result<(), TunError> {
    let helper = helper_path();
    if !helper.is_file() {
        log::info!("[tun/linux] helper not installed, nothing to uninstall");
        return Ok(());
    }
    log::info!("[tun/linux] pkexec uninstall {}", helper.display());
    let output = std::process::Command::new("pkexec")
        .arg(helper.as_os_str())
        .arg("uninstall")
        .output()
        .map_err(|e| TunError::failed("helper_uninstall", format!("pkexec spawn failed: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(TunError::failed(
            "helper_uninstall",
            format!(
                "卸载虚拟网卡 Helper 失败（需授权）: {}{}",
                stderr.trim(),
                stdout.trim()
            ),
        ));
    }
    Ok(())
}

fn detect_active_iface() -> Result<String, String> {
    let default_text = run_ip(&["-o", "route", "show", "default"]).unwrap_or_default();
    let get_text = run_ip(&["route", "get", "1.1.1.1"]).unwrap_or_default();
    let mut devs = iface::parse_route_devs(&default_text);
    for dev in iface::parse_route_devs(&get_text) {
        if !devs.contains(&dev) {
            devs.push(dev);
        }
    }
    iface::pick_physical_dev(&devs).ok_or_else(|| "no default physical interface".into())
}

fn run_ip(args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("ip")
        .args(args)
        .output()
        .map_err(|e| format!("ip {} failed: {e}", args.join(" ")))?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn capture_original_dns(iface: &str) -> Result<String, String> {
    if let Ok(out) = std::process::Command::new("nmcli")
        .args(["-t", "-f", "IP4.DNS", "dev", "show", iface])
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let servers: Vec<&str> = stdout
            .lines()
            .filter_map(|l| l.split(':').nth(1))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if !servers.is_empty() {
            return Ok(servers.join(" "));
        }
    }

    if let Ok(out) = std::process::Command::new("resolvectl")
        .args(["status", iface])
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            let line = line.trim();
            if line.starts_with("DNS Servers:") || line.starts_with("Current DNS Server:") {
                if let Some(servers) = line.split(':').nth(1) {
                    let s = servers.trim();
                    if !s.is_empty() {
                        return Ok(s.to_string());
                    }
                }
            }
        }
    }

    let contents = std::fs::read_to_string("/etc/resolv.conf")
        .map_err(|e| format!("read resolv.conf: {e}"))?;
    let nameservers: Vec<&str> = contents
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            trimmed.strip_prefix("nameserver").map(|s| s.trim())
        })
        .filter(|s| !s.is_empty() && *s != "198.18.0.1" && *s != "172.19.0.1")
        .collect();
    if !nameservers.is_empty() {
        return Ok(nameservers.join(" "));
    }
    Err(format!("could not determine original DNS for {iface}"))
}
