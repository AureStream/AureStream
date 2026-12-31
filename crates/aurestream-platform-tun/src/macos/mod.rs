//! macOS TUN via SMJobBless privileged helper (`com.root.aurestream.helper`).
//!
//! Requires a signed app bundle with the helper embedded under
//! `Contents/Library/LaunchServices/` and `sing-box` under
//! `Contents/Resources/kernels/sing-box`.

#![cfg(target_os = "macos")]

mod dns_watcher;
mod helper;
mod privilege;
mod tun_ops;

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{TunError, TunServiceState, TunStartSpec};

const READY_TIMEOUT: Duration = Duration::from_secs(25);
const POLL: Duration = Duration::from_millis(150);

pub fn probe() -> TunServiceState {
    match privilege::probe_helper() {
        Ok(_) => TunServiceState::Ready,
        Err(_) => TunServiceState::NotInstalled,
    }
}

pub fn ensure_installed() -> Result<TunServiceState, TunError> {
    privilege::ensure_helper_installed().map_err(|e| {
        if e.contains("未找到") || e.contains("not found") || e.contains("Helper") {
            TunError::not_installed(e)
        } else {
            TunError::failed("helper_install", e)
        }
    })?;
    Ok(probe())
}

pub fn start_tun(spec: &TunStartSpec<'_>) -> Result<(), TunError> {
    if spec.kernel_id != "sing-box" {
        return Err(TunError::failed(
            "unsupported_kernel",
            format!("macOS TUN Helper 暂不支持内核: {}", spec.kernel_id),
        ));
    }

    ensure_installed()?;

    let config = spec
        .config_path
        .to_str()
        .ok_or_else(|| TunError::failed("bad_path", "config path is not UTF-8"))?
        .to_string();
    let config = std::fs::canonicalize(&config)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(config);

    let log_path = core_log_path();
    if let Some(parent) = Path::new(&log_path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let dns = spec
        .dns_hijack
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("8.8.8.8")
        .trim();

    let (original_dns, _suffixes) = tun_ops::snapshot_system_dns();
    let dns_state_path = dns_state_path();
    let _ = crate::dns_state::DnsSnapshot::new("default", original_dns).save(&dns_state_path);

    log::info!(
        "[tun/mac] helper start-core kernel={} config={} log={} dns={}",
        spec.kernel_id,
        config,
        log_path,
        dns
    );

    helper::exit_bridge_ensure_callback();

    let pid = tun_ops::start_core_via_helper(&config, &log_path, false).map_err(|e| {
        TunError::failed("helper_start", format!("启动特权内核失败: {e}"))
    })?;
    log::info!("[tun/mac] core pid={pid}");

    let ready_port = if spec.ready_port > 0 {
        spec.ready_port
    } else {
        std::fs::read_to_string(spec.config_path)
            .ok()
            .and_then(|raw| crate::parse_clash_api_port(&raw))
            .unwrap_or(9090)
    };

    if !wait_api(ready_port) {
        let _ = helper::api::stop_sing_box();
        crate::dns_state::DnsSnapshot::clear(&dns_state_path);
        let hint = helper_log_tail(&log_path, 8);
        return Err(TunError::failed(
            "tun_start_timeout",
            format!(
                "虚拟网卡内核启动超时（API :{ready_port} 未就绪）{}",
                if hint.is_empty() {
                    String::new()
                } else {
                    format!("\n--- helper 日志 ---\n{hint}")
                }
            ),
        ));
    }

    if let Err(e) = tun_ops::apply_system_dns_override(dns) {
        log::warn!("[tun/mac] DNS override failed (continuing): {e}");
    } else {
        log::info!("[tun/mac] DNS override applied -> {dns}");
    }
    dns_watcher::ensure_started();

    Ok(())
}

pub fn stop_tun() -> Result<(), TunError> {
    log::info!("[tun/mac] stop_tun");
    let res = tun_ops::stop_tun_sync().map_err(|e| TunError::failed("helper_stop", e));
    crate::dns_state::DnsSnapshot::clear(&dns_state_path());
    res
}

pub fn uninstall_helper() -> Result<(), String> {
    privilege::uninstall_privileged_helper()
}

fn core_log_path() -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let dir = PathBuf::from(home)
        .join("Library")
        .join("Logs")
        .join("com.root.aurestream");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("aurestream-core-helper.log")
        .to_string_lossy()
        .into_owned()
}

fn dns_state_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("com.root.aurestream")
        .join("dns-state.json")
}

fn wait_api(port: u16) -> bool {
    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if TcpStream::connect_timeout(
            &([127, 0, 0, 1], port).into(),
            Duration::from_millis(80),
        )
        .is_ok()
        {
            return true;
        }
        std::thread::sleep(POLL);
    }
    false
}

fn helper_log_tail(path: &str, max_lines: usize) -> String {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = raw.lines().rev().take(max_lines).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join("\n")
}
