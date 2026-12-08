//! Node latency probe IPC via `libXray`'s `pingBatch`.

use std::sync::Arc;

use aurestream_engine::{ParsedNode, PingBatchItem};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::State;

use crate::commands::subs::load_shared_libxray;
use crate::state::SubsState;

const PING_URL: &str = "https://www.gstatic.com/generate_204";
const DEFAULT_PING_TIMEOUT_SEC: u32 = 5;
const MAX_PING_TIMEOUT_SEC: u32 = 30;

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

fn build_ping_item(node: &ParsedNode) -> PingBatchItem {
    let mut outbound = node.outbound_json.clone();
    if let Some(obj) = outbound.as_object_mut() {
        obj.insert("tag".into(), Value::String("proxy".into()));
    }
    PingBatchItem {
        xray_json: json!({ "outbounds": [outbound] }).to_string(),
        outbound_tag: "proxy".to_string(),
    }
}

/// Measure real proxy RTT for the requested node IDs using `libXray::ping_batch`.
///
/// Rejects cleanly if an in-process Xray core is currently running (system-proxy mode),
/// because `libXray`'s `pingBatch` cannot run concurrently with `coreServer`.
#[tauri::command]
pub async fn ping_nodes(
    subs: State<'_, SubsState>,
    node_ids: Vec<String>,
    timeout_sec: Option<u32>,
) -> Result<Vec<NodePingResult>, String> {
    if node_ids.is_empty() {
        return Ok(Vec::new());
    }

    let libxray = load_shared_libxray()?;
    let lib_for_state = Arc::clone(&libxray);
    let core_running = tokio::task::spawn_blocking(move || {
        lib_for_state.get_xray_state().unwrap_or(false)
    })
    .await
    .map_err(|e| format!("ping state check panicked: {e}"))?;
    if core_running {
        return Err("请先断开连接后再测速".into());
    }

    let snap = subs.snapshot()?;
    let mut items: Vec<PingBatchItem> = Vec::new();
    let mut index_map: Vec<Option<usize>> = Vec::with_capacity(node_ids.len());

    for id in &node_ids {
        if let Some(node) = snap.nodes.iter().find(|n| &n.id == id) {
            let idx = items.len();
            items.push(build_ping_item(node));
            index_map.push(Some(idx));
        } else {
            index_map.push(None);
        }
    }

    let timeout = normalize_timeout_sec(timeout_sec);
    let batch_results = if items.is_empty() {
        Vec::new()
    } else {
        tokio::task::spawn_blocking(move || libxray.ping_batch(&items, timeout, PING_URL))
            .await
            .map_err(|e| format!("ping_batch task panicked: {e}"))?
            .map_err(|e| e.to_string())?
    };

    let mut out = Vec::with_capacity(node_ids.len());
    for (node_id, slot) in node_ids.into_iter().zip(index_map) {
        match slot.and_then(|idx| batch_results.get(idx)) {
            Some(res) => out.push(NodePingResult {
                node_id,
                success: res.success,
                delay_ms: res.delay_ms,
                error: res.error.clone(),
            }),
            None => out.push(NodePingResult {
                node_id,
                success: false,
                delay_ms: -1,
                error: Some("node_not_found".into()),
            }),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_defaults_and_clamps() {
        assert_eq!(normalize_timeout_sec(None), DEFAULT_PING_TIMEOUT_SEC);
        assert_eq!(normalize_timeout_sec(Some(0)), 1);
        assert_eq!(
            normalize_timeout_sec(Some(MAX_PING_TIMEOUT_SEC + 10)),
            MAX_PING_TIMEOUT_SEC
        );
    }

    #[test]
    fn build_ping_item_forces_proxy_tag() {
        let node = ParsedNode::from_outbound(json!({
            "tag": "HK-01",
            "protocol": "vless",
            "settings": { "vnext": [{ "address": "hk.example.com", "port": 443 }] }
        }))
        .unwrap();
        let item = build_ping_item(&node);
        assert_eq!(item.outbound_tag, "proxy");
        let parsed: Value = serde_json::from_str(&item.xray_json).unwrap();
        assert_eq!(parsed["outbounds"][0]["tag"], "proxy");
        assert_eq!(parsed["outbounds"][0]["protocol"], "vless");
    }
}
