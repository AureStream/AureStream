use std::fmt;

use serde::{Deserialize, Serialize};

/// High-level routing mode applied by kernel drivers.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutingMode {
    #[default]
    Smart,
    Global,
}

/// System traffic capture mode.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptureMode {
    #[default]
    Off,
    SystemProxy,
    Tun,
}

impl CaptureMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::SystemProxy => "systemProxy",
            Self::Tun => "tun",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "off" | "Off" | "OFF" => Some(Self::Off),
            "systemProxy" | "system_proxy" | "system-proxy" | "systemproxy" | "SystemProxy" => {
                Some(Self::SystemProxy)
            }
            "tun" | "Tun" | "TUN" => Some(Self::Tun),
            _ => None,
        }
    }
}

impl fmt::Display for CaptureMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Kernel-neutral routing policy compiled by each kernel driver.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoutePolicy {
    pub mode: RoutingMode,
    pub enable_ipv6: bool,
    pub control_plane_domains: Vec<String>,
    pub extra_direct_domains: Vec<String>,
    pub extra_direct_cidrs: Vec<String>,
    pub extra_proxy_domains: Vec<String>,
    pub extra_proxy_cidrs: Vec<String>,
}

impl Default for RoutePolicy {
    fn default() -> Self {
        Self {
            mode: RoutingMode::Smart,
            enable_ipv6: false,
            control_plane_domains: vec!["chilix.ccwu.cc".into()],
            extra_direct_domains: Vec::new(),
            extra_direct_cidrs: Vec::new(),
            extra_proxy_domains: Vec::new(),
            extra_proxy_cidrs: Vec::new(),
        }
    }
}

/// Cumulative byte counters for proxied outbound traffic.
#[derive(Debug, Default, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct TrafficStats {
    pub upload: u64,
    pub download: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_mode_default_and_serde() {
        assert_eq!(RoutingMode::default(), RoutingMode::Smart);
        assert_eq!(
            serde_json::to_string(&RoutingMode::Smart).unwrap(),
            "\"smart\""
        );
        assert_eq!(
            serde_json::to_string(&RoutingMode::Global).unwrap(),
            "\"global\""
        );
        assert_eq!(
            serde_json::from_str::<RoutingMode>("\"global\"").unwrap(),
            RoutingMode::Global
        );
    }

    #[test]
    fn capture_mode_default_parse_and_serde() {
        assert_eq!(CaptureMode::default(), CaptureMode::Off);
        assert_eq!(CaptureMode::Off.as_str(), "off");
        assert_eq!(CaptureMode::SystemProxy.as_str(), "systemProxy");
        assert_eq!(CaptureMode::Tun.as_str(), "tun");

        assert_eq!(CaptureMode::parse("off"), Some(CaptureMode::Off));
        assert_eq!(
            CaptureMode::parse("systemProxy"),
            Some(CaptureMode::SystemProxy)
        );
        assert_eq!(
            CaptureMode::parse("system_proxy"),
            Some(CaptureMode::SystemProxy)
        );
        assert_eq!(
            CaptureMode::parse("system-proxy"),
            Some(CaptureMode::SystemProxy)
        );
        assert_eq!(CaptureMode::parse(" tun "), Some(CaptureMode::Tun));
        assert_eq!(CaptureMode::parse("unknown"), None);

        assert_eq!(
            serde_json::to_string(&CaptureMode::SystemProxy).unwrap(),
            "\"systemProxy\""
        );
        assert_eq!(
            serde_json::from_str::<CaptureMode>("\"systemProxy\"").unwrap(),
            CaptureMode::SystemProxy
        );
    }

    #[test]
    fn route_policy_defaults_include_control_plane_domain() {
        let policy = RoutePolicy::default();
        assert_eq!(policy.mode, RoutingMode::Smart);
        assert!(!policy.enable_ipv6);
        assert_eq!(policy.control_plane_domains, vec!["chilix.ccwu.cc"]);
        assert!(policy.extra_direct_domains.is_empty());
        assert!(policy.extra_direct_cidrs.is_empty());
        assert!(policy.extra_proxy_domains.is_empty());
        assert!(policy.extra_proxy_cidrs.is_empty());

        let roundtrip: RoutePolicy =
            serde_json::from_str(&serde_json::to_string(&policy).unwrap()).unwrap();
        assert_eq!(roundtrip, policy);
    }

    #[test]
    fn traffic_stats_defaults_and_serde() {
        let stats = TrafficStats::default();
        assert_eq!(stats.upload, 0);
        assert_eq!(stats.download, 0);

        let sample = TrafficStats {
            upload: 123,
            download: 456,
        };
        let roundtrip: TrafficStats =
            serde_json::from_str(&serde_json::to_string(&sample).unwrap()).unwrap();
        assert_eq!(roundtrip, sample);
    }
}
