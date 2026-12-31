use std::collections::HashMap;

use aurestream_model::TrafficStats;
use serde::Deserialize;

/// A single active connection entry returned by sing-box `clash_api /connections`.
#[derive(Debug, Clone, Deserialize)]
pub struct ConnectionItem {
    pub id: String,
    pub upload: u64,
    pub download: u64,
    #[serde(default)]
    pub chains: Vec<String>,
}

/// Payload returned by sing-box `clash_api /connections`.
#[derive(Debug, Clone, Deserialize)]
pub struct ConnectionsResponse {
    #[serde(default)]
    pub connections: Vec<ConnectionItem>,
}

/// Monotonic proxy-only traffic accumulator built on top of `clash_api /connections`.
///
/// Connections whose `chains` are empty or contain `"direct"` (case-insensitive)
/// are excluded. Per-connection byte deltas are summed into `total` so closed
/// connections keep contributing without losing previously observed bytes.
#[derive(Debug, Default)]
pub struct ProxyTrafficTracker {
    per_conn: HashMap<String, (u64, u64)>,
    total: TrafficStats,
}

impl ProxyTrafficTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, connections: &[ConnectionItem]) -> TrafficStats {
        let mut active = HashMap::with_capacity(connections.len());

        for item in connections {
            if is_direct_or_unclassified(&item.chains) {
                continue;
            }

            let (prev_up, prev_down) = active
                .get(&item.id)
                .copied()
                .or_else(|| self.per_conn.get(&item.id).copied())
                .unwrap_or((0, 0));

            self.total.upload = self
                .total
                .upload
                .saturating_add(item.upload.saturating_sub(prev_up));
            self.total.download = self
                .total
                .download
                .saturating_add(item.download.saturating_sub(prev_down));

            active.insert(item.id.clone(), (item.upload, item.download));
        }

        self.per_conn = active;
        self.total
    }

    pub fn total(&self) -> TrafficStats {
        self.total
    }

    pub fn reset(&mut self) {
        self.per_conn.clear();
        self.total = TrafficStats::default();
    }
}

fn is_direct_or_unclassified(chains: &[String]) -> bool {
    chains.is_empty()
        || chains
            .iter()
            .any(|chain| chain.eq_ignore_ascii_case("direct"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(id: &str, upload: u64, download: u64, chains: &[&str]) -> ConnectionItem {
        ConnectionItem {
            id: id.into(),
            upload,
            download,
            chains: chains.iter().map(|s| (*s).into()).collect(),
        }
    }

    #[test]
    fn excludes_direct_and_empty_chains() {
        let mut tracker = ProxyTrafficTracker::new();
        let stats = tracker.record(&[
            conn("direct-1", 500, 1000, &["direct"]),
            conn("direct-2", 200, 300, &["Direct", "proxy"]),
            conn("empty-1", 100, 400, &[]),
            conn("proxy-1", 40, 80, &["node-a", "proxy"]),
        ]);

        assert_eq!(
            stats,
            TrafficStats {
                upload: 40,
                download: 80,
            }
        );
    }

    #[test]
    fn accumulates_deltas_monotonically_and_retains_closed_connections() {
        let mut tracker = ProxyTrafficTracker::new();

        // Tick 1: two proxy connections active.
        assert_eq!(
            tracker.record(&[
                conn("c1", 100, 200, &["node-a", "proxy"]),
                conn("c2", 50, 60, &["node-b", "proxy"]),
            ]),
            TrafficStats {
                upload: 150,
                download: 260,
            }
        );

        // Tick 2: c1 grows, c2 closes, c3 opens.
        assert_eq!(
            tracker.record(&[
                conn("c1", 180, 350, &["node-a", "proxy"]),
                conn("c3", 25, 75, &["node-a", "proxy"]),
            ]),
            TrafficStats {
                upload: 255,
                download: 485,
            }
        );

        // Tick 3: all connections closed; total remains preserved.
        assert_eq!(
            tracker.record(&[]),
            TrafficStats {
                upload: 255,
                download: 485,
            }
        );
        assert_eq!(
            tracker.total(),
            TrafficStats {
                upload: 255,
                download: 485,
            }
        );
    }

    #[test]
    fn handles_decreasing_counters_and_resets_cleanly() {
        let mut tracker = ProxyTrafficTracker::new();
        tracker.record(&[conn("c1", 200, 400, &["node-a", "proxy"])]);

        // Counter drops below previous value: saturating_sub adds 0.
        assert_eq!(
            tracker.record(&[conn("c1", 100, 300, &["node-a", "proxy"])]),
            TrafficStats {
                upload: 200,
                download: 400,
            }
        );

        // Growing from the new baseline adds only the new delta.
        assert_eq!(
            tracker.record(&[conn("c1", 130, 350, &["node-a", "proxy"])]),
            TrafficStats {
                upload: 230,
                download: 450,
            }
        );

        tracker.reset();
        assert_eq!(tracker.total(), TrafficStats::default());
        assert_eq!(
            tracker.record(&[conn("c1", 10, 20, &["node-a", "proxy"])]),
            TrafficStats {
                upload: 10,
                download: 20,
            }
        );
    }

    #[test]
    fn handles_duplicate_connection_ids_in_single_snapshot() {
        let mut tracker = ProxyTrafficTracker::new();
        let stats = tracker.record(&[
            conn("dup", 100, 200, &["node-a", "proxy"]),
            conn("dup", 150, 250, &["node-a", "proxy"]),
        ]);
        assert_eq!(
            stats,
            TrafficStats {
                upload: 150,
                download: 250,
            }
        );
    }
}
