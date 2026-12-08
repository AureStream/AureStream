//! Node latency probe IPC via concurrent TCP connect (works while connected or idle).

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::State;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::state::SubsState;

const DEFAULT_PING_TIMEOUT_SEC: u32 = 3;
const MAX_PING_TIMEOUT_SEC: u32 = 30;
const MAX_CONCURRENT_PROBES: usize = 16;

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

async fn probe_tcp(host: &str, port: u16, limit: Duration) -> Result<i64, String> {
    let host = host.trim();
    if host.is_empty() {
        return Err("empty_host".into());
    }
    if port == 0 {
        return Err("invalid_port".into());
    }
    let start = Instant::now();
    match timeout(limit, TcpStream::connect((host, port))).await {
        Ok(Ok(_stream)) => Ok((start.elapsed().as_millis() as i64).max(1)),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timeout".into()),
    }
}

/// Measure TCP connect RTT for the requested node IDs concurrently.
///
/// Works regardless of whether system proxy or TUN is active.
#[tauri::command]
pub async fn ping_nodes(
    subs: State<'_, SubsState>,
    node_ids: Vec<String>,
    timeout_sec: Option<u32>,
) -> Result<Vec<NodePingResult>, String> {
    if node_ids.is_empty() {
        return Ok(Vec::new());
    }

    let snap = subs.snapshot()?;
    let limit = Duration::from_secs(u64::from(normalize_timeout_sec(timeout_sec)));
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
            let res = match probe_tcp(&host, port, limit).await {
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

        let rtt = probe_tcp("127.0.0.1", port, Duration::from_secs(2))
            .await
            .expect("reachable");
        assert!(rtt >= 1);
        let _ = accept.await;

        assert_eq!(
            probe_tcp("", 443, Duration::from_secs(1)).await.unwrap_err(),
            "empty_host"
        );
        assert_eq!(
            probe_tcp("127.0.0.1", 0, Duration::from_secs(1))
                .await
                .unwrap_err(),
            "invalid_port"
        );
    }
}
