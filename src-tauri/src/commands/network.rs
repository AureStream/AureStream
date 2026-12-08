//! Node latency probe IPC via concurrent TCP connect (works while connected or idle).
//!
//! When macOS TUN (`utun233`) is active, binds probe sockets to the physical uplink
//! interface (`IP_BOUND_IF`) so packets bypass `utun233` instead of getting an instant
//! local 1ms SYN-ACK from Xray's userspace netstack.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::State;
use tokio::net::{lookup_host, TcpSocket, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::commands::engine::{CaptureMode, EngineAppState};
use crate::state::SubsState;

const DEFAULT_PING_TIMEOUT_SEC: u32 = 3;
const MAX_PING_TIMEOUT_SEC: u32 = 30;
const MAX_CONCURRENT_PROBES: usize = 5;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodePingResult {
    pub node_id: String,
    pub success: bool,
    pub delay_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn normalize_timeout_sec(timeout_sec: Option<u32>) -> u32 {
    timeout_sec
        .unwrap_or(DEFAULT_PING_TIMEOUT_SEC)
        .clamp(1, MAX_PING_TIMEOUT_SEC)
}

#[cfg(target_os = "macos")]
fn resolve_physical_ifindex() -> Option<u32> {
    let out = std::process::Command::new("route")
        .args(["-n", "get", "default"])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let iface = stdout.lines().find_map(|line| {
        line.trim()
            .strip_prefix("interface:")
            .map(str::trim)
            .filter(|name| !name.is_empty() && !name.starts_with("utun"))
    })?;
    let c_name = std::ffi::CString::new(iface).ok()?;
    let idx = unsafe { libc::if_nametoindex(c_name.as_ptr()) };
    (idx != 0).then_some(idx)
}

#[cfg(not(target_os = "macos"))]
fn resolve_physical_ifindex() -> Option<u32> {
    None
}

#[cfg(target_os = "macos")]
fn bind_socket_to_ifindex(socket: &TcpSocket, addr: SocketAddr, ifindex: u32) {
    use std::os::fd::AsRawFd;
    let fd = socket.as_raw_fd();
    let (level, opt) = match addr {
        SocketAddr::V4(_) => (libc::IPPROTO_IP, libc::IP_BOUND_IF),
        SocketAddr::V6(_) => (libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF),
    };
    unsafe {
        libc::setsockopt(
            fd,
            level,
            opt,
            &ifindex as *const u32 as *const libc::c_void,
            std::mem::size_of::<u32>() as libc::socklen_t,
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn bind_socket_to_ifindex(_socket: &TcpSocket, _addr: SocketAddr, _ifindex: u32) {}

async fn connect_addr(addr: SocketAddr, bind_ifindex: Option<u32>) -> std::io::Result<TcpStream> {
    let Some(ifindex) = bind_ifindex else {
        return TcpStream::connect(addr).await;
    };
    let socket = match addr {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    bind_socket_to_ifindex(&socket, addr, ifindex);
    socket.connect(addr).await
}

async fn probe_tcp(
    host: &str,
    port: u16,
    limit: Duration,
    bind_ifindex: Option<u32>,
) -> Result<i64, String> {
    let host = host.trim();
    if host.is_empty() {
        return Err("empty_host".into());
    }
    if port == 0 {
        return Err("invalid_port".into());
    }
    let addr = timeout(limit, lookup_host((host, port)))
        .await
        .map_err(|_| "timeout".to_string())?
        .map_err(|e| e.to_string())?
        .next()
        .ok_or_else(|| "no_address".to_string())?;

    let start = Instant::now();
    match timeout(limit, connect_addr(addr, bind_ifindex)).await {
        Ok(Ok(_stream)) => Ok((start.elapsed().as_millis() as i64).max(1)),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timeout".into()),
    }
}

/// Measure TCP connect RTT for the requested node IDs concurrently (max 5 at a time).
///
/// Works regardless of whether system proxy or TUN is active.
#[tauri::command]
pub async fn ping_nodes(
    subs: State<'_, SubsState>,
    engine: State<'_, EngineAppState>,
    node_ids: Vec<String>,
    timeout_sec: Option<u32>,
) -> Result<Vec<NodePingResult>, String> {
    if node_ids.is_empty() {
        return Ok(Vec::new());
    }

    let snap = subs.snapshot()?;
    let limit = Duration::from_secs(u64::from(normalize_timeout_sec(timeout_sec)));
    // shortcut: Linux/Windows TUN TCP probes still route through TUN; bind SO_BINDTODEVICE/IP_UNICAST_IF when needed.
    let bind_ifindex = if engine.capture_mode() == CaptureMode::Tun {
        resolve_physical_ifindex()
    } else {
        None
    };
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_PROBES));

    let mut out: Vec<Option<NodePingResult>> = vec![None; node_ids.len()];
    let mut set: JoinSet<(usize, NodePingResult)> = JoinSet::new();

    for (idx, node_id) in node_ids.into_iter().enumerate() {
        let Some(node) = snap.nodes.iter().find(|n| n.id == node_id) else {
            out[idx] = Some(NodePingResult {
                node_id,
                success: false,
                delay_ms: -1,
                error: Some("node_not_found".into()),
            });
            continue;
        };

        let host = node.server.clone();
        let port = node.port;
        let sem = Arc::clone(&sem);
        set.spawn(async move {
            let _permit = sem.acquire_owned().await;
            let res = match probe_tcp(&host, port, limit, bind_ifindex).await {
                Ok(delay_ms) => NodePingResult {
                    node_id,
                    success: true,
                    delay_ms,
                    error: None,
                },
                Err(err) => NodePingResult {
                    node_id,
                    success: false,
                    delay_ms: -1,
                    error: Some(err),
                },
            };
            (idx, res)
        });
    }

    while let Some(joined) = set.join_next().await {
        if let Ok((idx, res)) = joined {
            out[idx] = Some(res);
        }
    }

    Ok(out.into_iter().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn timeout_defaults_and_clamps() {
        assert_eq!(normalize_timeout_sec(None), DEFAULT_PING_TIMEOUT_SEC);
        assert_eq!(normalize_timeout_sec(Some(0)), 1);
        assert_eq!(
            normalize_timeout_sec(Some(MAX_PING_TIMEOUT_SEC + 10)),
            MAX_PING_TIMEOUT_SEC
        );
    }

    #[tokio::test]
    async fn probe_tcp_measures_reachable_listener_and_rejects_invalid() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accept = tokio::spawn(async move {
            let _ = listener.accept().await;
        });

        let rtt = probe_tcp("127.0.0.1", port, Duration::from_secs(2), None)
            .await
            .expect("reachable");
        assert!(rtt >= 1);
        let _ = accept.await;

        assert_eq!(
            probe_tcp("", 443, Duration::from_secs(1), None)
                .await
                .unwrap_err(),
            "empty_host"
        );
        assert_eq!(
            probe_tcp("127.0.0.1", 0, Duration::from_secs(1), None)
                .await
                .unwrap_err(),
            "invalid_port"
        );
    }
}
