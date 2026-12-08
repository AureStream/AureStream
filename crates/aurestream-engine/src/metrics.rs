//! Real-time traffic statistics via Xray's HTTP `metrics` (`/debug/vars`) endpoint.

use std::sync::OnceLock;
use std::time::Duration;

use serde_json::Value;

use crate::{EngineError, TrafficStats};

const METRICS_TIMEOUT: Duration = Duration::from_secs(3);

fn metrics_client() -> Result<&'static reqwest::Client, EngineError> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    let res = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .pool_max_idle_per_host(0)
            .timeout(METRICS_TIMEOUT)
            .build()
            .map_err(|e| format!("build metrics HTTP client: {e}"))
    });
    res.as_ref().map_err(|e| EngineError::io(e.clone()))
}

/// Query cumulative uplink/downlink bytes for the `"proxy"` outbound from
/// `http://127.0.0.1:{metrics_port}/debug/vars`.
pub async fn query_metrics_stats(metrics_port: u16) -> Result<TrafficStats, EngineError> {
    query_metrics_stats_for_tag(metrics_port, "proxy").await
}

/// Query cumulative uplink/downlink bytes for `outbound_tag` from Xray's
/// `/debug/vars` expvar endpoint. Missing counters default to 0.
pub async fn query_metrics_stats_for_tag(
    metrics_port: u16,
    outbound_tag: &str,
) -> Result<TrafficStats, EngineError> {
    let url = format!("http://127.0.0.1:{metrics_port}/debug/vars");
    let resp = metrics_client()?
        .get(&url)
        .send()
        .await
        .map_err(|e| EngineError::io(format!("query metrics {url}: {e}")))?;

    if !resp.status().is_success() {
        return Err(EngineError::io(format!(
            "metrics endpoint {url} returned HTTP {}",
            resp.status()
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| EngineError::io(format!("parse metrics JSON from {url}: {e}")))?;

    Ok(parse_outbound_stats(&body, outbound_tag))
}

fn parse_outbound_stats(body: &Value, outbound_tag: &str) -> TrafficStats {
    let outbound = body
        .get("stats")
        .and_then(|s| s.get("outbound"))
        .and_then(|o| o.get(outbound_tag));

    let upload = outbound
        .and_then(|o| o.get("uplink"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let download = outbound
        .and_then(|o| o.get("downlink"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    TrafficStats { upload, download }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_stats_and_defaults_missing_to_zero() {
        let body = json!({
            "stats": {
                "outbound": {
                    "proxy": { "uplink": 1234, "downlink": 5678 }
                }
            }
        });
        assert_eq!(
            parse_outbound_stats(&body, "proxy"),
            TrafficStats {
                upload: 1234,
                download: 5678,
            }
        );
        assert_eq!(
            parse_outbound_stats(&body, "missing"),
            TrafficStats {
                upload: 0,
                download: 0,
            }
        );
        assert_eq!(
            parse_outbound_stats(&json!({}), "proxy"),
            TrafficStats::default()
        );
    }
}
