//! Windows TUN via SCM service `AureStreamTunService` (one-time UAC install).

#![cfg(target_os = "windows")]

mod dns;
mod elevate;
pub(crate) mod outbound_if;
pub mod scm;
pub mod service;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{not_installed_error, TunError, TunServiceState, TunStartSpec};

pub const SERVICE_NAME: &str = "AureStreamTunService";
pub const SERVICE_DISPLAY_NAME: &str = "AureStream TUN Service";

const READY_TIMEOUT: Duration = Duration::from_secs(25);
const POLL: Duration = Duration::from_millis(150);

pub fn probe() -> TunServiceState {
    match scm::query_state() {
        scm::QueriedState::NotInstalled => TunServiceState::NotInstalled,
        scm::QueriedState::Running | scm::QueriedState::StartPending => TunServiceState::Running,
        scm::QueriedState::Stopped | scm::QueriedState::StopPending | scm::QueriedState::Other => {
            TunServiceState::Ready
        }
    }
}

/// Resolve bundled `tun-service.exe`.
pub fn resolve_tun_service_path() -> Result<PathBuf, TunError> {
    if let Ok(p) = std::env::var("AURESTREAM_TUN_SERVICE_PATH") {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Ok(path);
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in [
                "tun-service.exe",
                "tun-service-x86_64-pc-windows-msvc.exe",
                "tun-service-aarch64-pc-windows-msvc.exe",
            ] {
                let c = dir.join(name);
                if c.is_file() {
                    return Ok(c);
                }
            }
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let s = e.file_name().to_string_lossy().into_owned();
                    if s.starts_with("tun-service") && s.ends_with(".exe") && e.path().is_file() {
                        return Ok(e.path());
                    }
                }
            }
        }
    }

    for dir in [
        PathBuf::from("src-tauri/binaries"),
        PathBuf::from("../src-tauri/binaries"),
        PathBuf::from("../../src-tauri/binaries"),
    ] {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let s = e.file_name().to_string_lossy().into_owned();
                if s.starts_with("tun-service") && s.ends_with(".exe") && e.path().is_file() {
                    return Ok(e.path());
                }
            }
        }
    }

    Err(TunError::not_installed(
        "未找到 tun-service.exe。请使用带 TUN 组件的安装包，或运行 pnpm build-tun 后重试。",
    ))
}

fn resolve_bundled_core_path() -> Result<PathBuf, TunError> {
    if let Ok(p) = std::env::var("AURESTREAM_SINGBOX_PATH") {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Ok(path);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for candidate in [
                dir.join("resources").join("kernels").join("sing-box.exe"),
                dir.join("kernels").join("sing-box.exe"),
                dir.join("sing-box.exe"),
            ] {
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }
    for candidate in [
        "src-tauri/resources/kernels/sing-box.exe",
        "../src-tauri/resources/kernels/sing-box.exe",
    ] {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Ok(path);
        }
    }
    Err(TunError::not_installed(
        "未找到 sing-box.exe，请运行 pnpm download-kernels 后重试。",
    ))
}

fn resolve_asset_dir_for_core(core: &Path) -> Option<PathBuf> {
    let parent = core.parent()?;
    let arch_wintun = match std::env::consts::ARCH {
        "aarch64" => "wintun-aarch64-pc-windows-msvc.dll",
        _ => "wintun-x86_64-pc-windows-msvc.dll",
    };
    [
        parent.to_path_buf(),
        parent.parent()?.to_path_buf(),
        parent.join("resources"),
        PathBuf::from("src-tauri/resources"),
    ]
    .into_iter()
    .find(|dir| dir.join("wintun.dll").is_file() || dir.join(arch_wintun).is_file())
}

pub fn ensure_installed() -> Result<TunServiceState, TunError> {
    let core = resolve_bundled_core_path()?;
    let assets = resolve_asset_dir_for_core(&core);
    ensure_installed_with_core(&core, assets.as_deref())
}

fn ensure_installed_with_core(
    core: &Path,
    asset_dir: Option<&Path>,
) -> Result<TunServiceState, TunError> {
    let bundled = resolve_tun_service_path()?;
    let service_freshness = scm::check_freshness(&bundled);
    let core_freshness = scm::check_core_freshness(core);
    let wintun_installed = scm::program_data_dir().join("wintun.dll").is_file();
    match (service_freshness, core_freshness, wintun_installed) {
        (scm::Freshness::UpToDate, scm::Freshness::UpToDate, true) => {
            log::info!("[tun/win] tun-service up to date");
        }
        (scm::Freshness::MissingBinary, _, _) => {
            return Err(TunError::not_installed(format!(
                "bundled tun-service missing: {}",
                bundled.display()
            )));
        }
        (_, scm::Freshness::MissingBinary, _) => {
            return Err(TunError::not_installed(format!(
                "bundled kernel missing: {}",
                core.display()
            )));
        }
        state => {
            log::info!(
                "[tun/win] privileged runtime needs install/upgrade ({state:?}); elevating UAC"
            );
            elevate::run_elevated_install(&bundled, core, asset_dir).map_err(|e| {
                TunError::failed(
                    "tun_install_failed",
                    format!("安装虚拟网卡服务失败（需管理员授权）: {e}"),
                )
            })?;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        scm::write_app_exe_marker(&exe);
    }
    Ok(probe())
}

pub fn start_tun(spec: &TunStartSpec<'_>) -> Result<(), TunError> {
    if spec.kernel_id != "sing-box" {
        return Err(TunError::failed(
            "unsupported_kernel",
            format!("Windows TUN 服务暂不支持内核: {}", spec.kernel_id),
        ));
    }

    let state = ensure_installed_with_core(spec.binary_path, spec.asset_dir)?;
    if matches!(state, TunServiceState::NotInstalled) {
        return Err(not_installed_error());
    }

    let config = spec
        .config_path
        .to_str()
        .ok_or_else(|| TunError::failed("bad_path", "config path is not UTF-8"))?;
    let dns = spec
        .dns_hijack
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("8.8.8.8");

    if let Some(app_exe) = std::env::current_exe().ok().filter(|p| p.is_file()) {
        scm::write_app_exe_marker(&app_exe);
    }

    let app_pid = std::process::id().to_string();
    log::info!(
        "[tun/win] StartService config={config} dns={dns} kernel={} app_pid={app_pid}",
        spec.kernel_id
    );
    scm::start_service_with_args(&[config, dns, &app_pid])
        .map_err(|e| TunError::failed("tun_service_start", format!("启动虚拟网卡服务失败: {e}")))?;

    let ready_port = if spec.ready_port > 0 {
        spec.ready_port
    } else {
        std::fs::read_to_string(spec.config_path)
            .ok()
            .and_then(|raw| crate::parse_clash_api_port(&raw))
            .unwrap_or(9090)
    };

    if !wait_api(ready_port) {
        let _ = scm::stop_service();
        return Err(TunError::failed(
            "tun_start_timeout",
            format!("虚拟网卡内核启动超时（API :{ready_port} 未就绪）"),
        ));
    }

    Ok(())
}

pub fn stop_tun() -> Result<(), TunError> {
    log::info!("[tun/win] stop_service");
    scm::stop_service()
        .map_err(|e| TunError::failed("tun_service_stop", format!("停止虚拟网卡服务失败: {e}")))?;
    Ok(())
}

fn wait_api(port: u16) -> bool {
    use std::net::TcpStream;
    let deadline = Instant::now() + READY_TIMEOUT;
    while Instant::now() < deadline {
        if TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(80))
            .is_ok()
        {
            return true;
        }
        if matches!(
            scm::query_state(),
            scm::QueriedState::Stopped | scm::QueriedState::NotInstalled
        ) {
            std::thread::sleep(POLL);
            if matches!(
                scm::query_state(),
                scm::QueriedState::Stopped | scm::QueriedState::NotInstalled
            ) {
                return false;
            }
        }
        std::thread::sleep(POLL);
    }
    false
}

pub(super) fn elevate_uninstall(bundled: &Path) -> Result<(), super::TunError> {
    elevate::run_elevated_uninstall(bundled).map_err(|e| {
        super::TunError::failed("tun_uninstall_failed", format!("卸载虚拟网卡服务失败: {e}"))
    })
}
