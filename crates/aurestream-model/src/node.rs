use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Supported proxy protocols in the kernel-neutral IR.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Vless,
    Vmess,
    Trojan,
    Shadowsocks,
    Hysteria2,
    Tuic,
    Socks,
    Http,
}

impl Protocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Vless => "vless",
            Self::Vmess => "vmess",
            Self::Trojan => "trojan",
            Self::Shadowsocks => "shadowsocks",
            Self::Hysteria2 => "hysteria2",
            Self::Tuic => "tuic",
            Self::Socks => "socks",
            Self::Http => "http",
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// REALITY TLS extension settings.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RealityConfig {
    pub public_key: String,
    pub short_id: Option<String>,
}

/// Kernel-neutral TLS settings for outbound connections.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TlsConfig {
    pub enabled: bool,
    pub server_name: Option<String>,
    pub insecure: bool,
    pub alpn: Vec<String>,
    pub fingerprint: Option<String>,
    pub reality: Option<RealityConfig>,
}

/// Transport layer configuration for stream-based proxy protocols.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportConfig {
    #[default]
    Tcp,
    Ws {
        path: String,
        host: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    Grpc {
        service_name: String,
    },
    HttpUpgrade {
        path: String,
        host: Option<String>,
    },
    Http {
        path: String,
        host: Option<String>,
    },
    Xhttp {
        path: String,
        host: Option<String>,
        mode: Option<String>,
    },
    Unsupported(String),
}

impl TransportConfig {
    pub fn label(&self) -> &str {
        match self {
            Self::Tcp => "tcp",
            Self::Ws { .. } => "ws",
            Self::Grpc { .. } => "grpc",
            Self::HttpUpgrade { .. } => "httpupgrade",
            Self::Http { .. } => "http",
            Self::Xhttp { .. } => "xhttp",
            Self::Unsupported(name) => name.as_str(),
        }
    }
}

/// Strongly typed protocol-specific credentials and parameters.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeProtocolConfig {
    Vless {
        uuid: String,
        flow: Option<String>,
        encryption: Option<String>,
        tls: TlsConfig,
        transport: TransportConfig,
    },
    Vmess {
        uuid: String,
        alter_id: u16,
        security: String,
        tls: TlsConfig,
        transport: TransportConfig,
    },
    Trojan {
        password: String,
        tls: TlsConfig,
        transport: TransportConfig,
    },
    Shadowsocks {
        method: String,
        password: String,
    },
    Hysteria2 {
        password: String,
        tls: TlsConfig,
        obfs: Option<String>,
        obfs_password: Option<String>,
        up_mbps: Option<u32>,
        down_mbps: Option<u32>,
    },
    Tuic {
        uuid: String,
        password: String,
        tls: TlsConfig,
        congestion_control: Option<String>,
        udp_relay_mode: Option<String>,
    },
    Socks {
        username: Option<String>,
        password: Option<String>,
        version: Option<String>,
    },
    Http {
        username: Option<String>,
        password: Option<String>,
        tls: TlsConfig,
    },
}

impl NodeProtocolConfig {
    pub fn protocol(&self) -> Protocol {
        match self {
            Self::Vless { .. } => Protocol::Vless,
            Self::Vmess { .. } => Protocol::Vmess,
            Self::Trojan { .. } => Protocol::Trojan,
            Self::Shadowsocks { .. } => Protocol::Shadowsocks,
            Self::Hysteria2 { .. } => Protocol::Hysteria2,
            Self::Tuic { .. } => Protocol::Tuic,
            Self::Socks { .. } => Protocol::Socks,
            Self::Http { .. } => Protocol::Http,
        }
    }

    pub fn transport(&self) -> Option<&TransportConfig> {
        match self {
            Self::Vless { transport, .. }
            | Self::Vmess { transport, .. }
            | Self::Trojan { transport, .. } => Some(transport),
            Self::Shadowsocks { .. }
            | Self::Hysteria2 { .. }
            | Self::Tuic { .. }
            | Self::Socks { .. }
            | Self::Http { .. } => None,
        }
    }
}

/// Kernel-neutral intermediate representation of a proxy node.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProxyNode {
    pub id: String,
    pub name: String,
    pub protocol: Protocol,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_label: Option<String>,
    pub server: String,
    pub port: u16,
    pub config: NodeProtocolConfig,
}

impl ProxyNode {
    /// Construct a `ProxyNode`, automatically deriving `id` and `transport_label`.
    pub fn new(
        name: impl Into<String>,
        server: impl Into<String>,
        port: u16,
        config: NodeProtocolConfig,
    ) -> Self {
        let name = name.into();
        let server = server.into();
        let protocol = config.protocol();
        let id = stable_node_id(protocol.as_str(), &server, port, &name);
        let transport_label = config.transport().and_then(|transport| match transport {
            TransportConfig::Tcp => None,
            other => Some(other.label().to_owned()),
        });

        Self {
            id,
            name,
            protocol,
            transport_label,
            server,
            port,
            config,
        }
    }
}

/// Deterministic FNV-1a 64-bit node identifier formatted as 16 lowercase hex chars.
pub fn stable_node_id(protocol: &str, server: &str, port: u16, name: &str) -> String {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    const SEPARATOR: u8 = 0xff;

    let mut hash = FNV_OFFSET_BASIS;
    let feed = |hash: &mut u64, bytes: &[u8]| {
        for &byte in bytes {
            *hash ^= u64::from(byte);
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
    };

    let port_str = port.to_string();
    feed(&mut hash, protocol.as_bytes());
    feed(&mut hash, &[SEPARATOR]);
    feed(&mut hash, server.as_bytes());
    feed(&mut hash, &[SEPARATOR]);
    feed(&mut hash, port_str.as_bytes());
    feed(&mut hash, &[SEPARATOR]);
    feed(&mut hash, name.as_bytes());

    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_node_id_is_deterministic_16_hex_and_sensitive() {
        let base = stable_node_id("vless", "example.com", 443, "HK-01");
        assert_eq!(base, stable_node_id("vless", "example.com", 443, "HK-01"));
        assert_eq!(base.len(), 16);
        assert!(base
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        assert_ne!(base, stable_node_id("trojan", "example.com", 443, "HK-01"));
        assert_ne!(base, stable_node_id("vless", "example.org", 443, "HK-01"));
        assert_ne!(base, stable_node_id("vless", "example.com", 8443, "HK-01"));
        assert_ne!(base, stable_node_id("vless", "example.com", 443, "HK-02"));
    }

    #[test]
    fn stable_node_id_separates_adjacent_fields() {
        assert_ne!(
            stable_node_id("vless", "a.com", 44, "3hk"),
            stable_node_id("vless", "a.com", 443, "hk")
        );
    }

    #[test]
    fn proxy_node_new_computes_id_and_transport_label() {
        let tcp_node = ProxyNode::new(
            "TCP Node",
            "1.2.3.4",
            443,
            NodeProtocolConfig::Vless {
                uuid: "11111111-1111-1111-1111-111111111111".into(),
                flow: Some("xtls-rprx-vision".into()),
                encryption: Some("none".into()),
                tls: TlsConfig {
                    enabled: true,
                    server_name: Some("example.com".into()),
                    reality: Some(RealityConfig {
                        public_key: "pub".into(),
                        short_id: Some("abcd".into()),
                    }),
                    ..TlsConfig::default()
                },
                transport: TransportConfig::Tcp,
            },
        );
        assert_eq!(tcp_node.protocol, Protocol::Vless);
        assert_eq!(tcp_node.transport_label, None);
        assert_eq!(
            tcp_node.id,
            stable_node_id("vless", "1.2.3.4", 443, "TCP Node")
        );

        let tcp_json = serde_json::to_value(&tcp_node).unwrap();
        assert!(tcp_json.get("transport_label").is_none());
        let tcp_roundtrip: ProxyNode = serde_json::from_value(tcp_json).unwrap();
        assert_eq!(tcp_roundtrip, tcp_node);

        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".into(), "AureStream".into());
        let ws_node = ProxyNode::new(
            "WS Node",
            "ws.example.com",
            443,
            NodeProtocolConfig::Vmess {
                uuid: "22222222-2222-2222-2222-222222222222".into(),
                alter_id: 0,
                security: "auto".into(),
                tls: TlsConfig::default(),
                transport: TransportConfig::Ws {
                    path: "/ws".into(),
                    host: Some("cdn.example.com".into()),
                    headers,
                },
            },
        );
        assert_eq!(ws_node.protocol, Protocol::Vmess);
        assert_eq!(ws_node.transport_label.as_deref(), Some("ws"));
        let ws_json = serde_json::to_string(&ws_node).unwrap();
        let ws_roundtrip: ProxyNode = serde_json::from_str(&ws_json).unwrap();
        assert_eq!(ws_roundtrip, ws_node);

        let ss_node = ProxyNode::new(
            "SS Node",
            "ss.example.com",
            8388,
            NodeProtocolConfig::Shadowsocks {
                method: "aes-256-gcm".into(),
                password: "secret".into(),
            },
        );
        assert_eq!(ss_node.protocol, Protocol::Shadowsocks);
        assert_eq!(ss_node.transport_label, None);

        let xhttp_node = ProxyNode::new(
            "XHTTP Node",
            "x.example.com",
            443,
            NodeProtocolConfig::Trojan {
                password: "pwd".into(),
                tls: TlsConfig::default(),
                transport: TransportConfig::Xhttp {
                    path: "/x".into(),
                    host: None,
                    mode: Some("auto".into()),
                },
            },
        );
        assert_eq!(xhttp_node.transport_label.as_deref(), Some("xhttp"));
        assert_eq!(
            TransportConfig::HttpUpgrade {
                path: "/up".into(),
                host: None,
            }
            .label(),
            "httpupgrade"
        );
        assert_eq!(TransportConfig::Unsupported("kcp".into()).label(), "kcp");
    }
}
