//! Proxy node metadata extracted from a `libXray`-parsed outbound JSON object.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::EngineError;

/// A single proxy node decoded by `libXray.convertShareLinksToXrayJson`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ParsedNode {
    pub id: String,
    pub name: String,
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    pub server: String,
    pub port: u16,
    pub outbound_json: Value,
}

impl ParsedNode {
    /// Extract display/routing metadata from a single Xray outbound JSON object.
    pub fn from_outbound(outbound: Value) -> Result<Self, EngineError> {
        let protocol = outbound
            .get("protocol")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| EngineError::config("outbound missing protocol"))?
            .to_ascii_lowercase();

        let transport = extract_transport(&outbound, &protocol);
        let (server, port) = extract_server_port(&outbound);
        let raw_tag = outbound
            .get("tag")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let name = if raw_tag.is_empty() {
            if server.is_empty() {
                protocol.clone()
            } else {
                format!("{server}:{port}")
            }
        } else {
            raw_tag.to_string()
        };

        let id = stable_node_id(&protocol, &server, port, &name);
        Ok(Self {
            id,
            name,
            protocol,
            transport,
            server,
            port,
            outbound_json: outbound,
        })
    }
}

fn extract_transport(outbound: &Value, protocol: &str) -> Option<String> {
    let network = outbound
        .get("streamSettings")
        .and_then(|s| s.get("network"))
        .and_then(Value::as_str)?
        .trim()
        .to_ascii_lowercase();
    if network.is_empty() || network == protocol {
        return None;
    }
    Some(network)
}

fn extract_server_port(outbound: &Value) -> (String, u16) {
    let Some(settings) = outbound.get("settings") else {
        return (String::new(), 0);
    };

    // 1. Flat address/port (VLESS/Trojan/Hysteria newer format)
    if let Some((addr, port)) = read_addr_port(settings) {
        return (addr, port);
    }
    // 2. vnext[0] (VLESS/VMess)
    if let Some(first) = settings.get("vnext").and_then(|v| v.get(0)) {
        if let Some((addr, port)) = read_addr_port(first) {
            return (addr, port);
        }
    }
    // 3. servers[0] (Trojan/Shadowsocks/SOCKS/HTTP)
    if let Some(first) = settings.get("servers").and_then(|v| v.get(0)) {
        if let Some((addr, port)) = read_addr_port(first) {
            return (addr, port);
        }
    }
    // 4. peers[0].endpoint (WireGuard: "host:port" or "[ipv6]:port")
    if let Some(endpoint) = settings
        .get("peers")
        .and_then(|v| v.get(0))
        .and_then(|p| p.get("endpoint"))
        .and_then(Value::as_str)
    {
        if let Some((host, port)) = split_host_port(endpoint) {
            return (host, port);
        }
    }

    (String::new(), 0)
}

fn read_addr_port(obj: &Value) -> Option<(String, u16)> {
    let addr = obj.get("address").and_then(Value::as_str)?.trim();
    if addr.is_empty() {
        return None;
    }
    let port = obj
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(0);
    Some((addr.to_string(), port))
}

fn split_host_port(endpoint: &str) -> Option<(String, u16)> {
    let trimmed = endpoint.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, port_part) = rest.split_once("]:")?;
        let port = port_part.parse::<u16>().ok()?;
        return Some((host.to_string(), port));
    }
    let (host, port_part) = trimmed.rsplit_once(':')?;
    let port = port_part.parse::<u16>().ok()?;
    Some((host.to_string(), port))
}

/// Deterministic FNV-1a 64-bit hash so node selection persists across syncs.
fn stable_node_id(protocol: &str, server: &str, port: u16, name: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [protocol, server, &port.to_string(), name] {
        for &b in part.as_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_vnext_servers_flat_and_wireguard() {
        let vless = ParsedNode::from_outbound(json!({
            "tag": "V1",
            "protocol": "vless",
            "settings": { "vnext": [{ "address": "v.example.com", "port": 443 }] }
        }))
        .unwrap();
        assert_eq!((vless.server.as_str(), vless.port), ("v.example.com", 443));

        let trojan = ParsedNode::from_outbound(json!({
            "tag": "T1",
            "protocol": "trojan",
            "settings": { "servers": [{ "address": "t.example.com", "port": 8443 }] }
        }))
        .unwrap();
        assert_eq!((trojan.server.as_str(), trojan.port), ("t.example.com", 8443));

        let flat = ParsedNode::from_outbound(json!({
            "tag": "H1",
            "protocol": "hysteria",
            "settings": { "address": "h.example.com", "port": 443 }
        }))
        .unwrap();
        assert_eq!((flat.server.as_str(), flat.port), ("h.example.com", 443));

        let wg = ParsedNode::from_outbound(json!({
            "tag": "WG",
            "protocol": "wireguard",
            "settings": { "peers": [{ "endpoint": "[2001:db8::1]:51820" }] }
        }))
        .unwrap();
        assert_eq!((wg.server.as_str(), wg.port), ("2001:db8::1", 51820));
    }

    #[test]
    fn id_is_deterministic_and_sensitive_to_fields() {
        let a = stable_node_id("vless", "example.com", 443, "HK");
        let b = stable_node_id("vless", "example.com", 443, "HK");
        let c = stable_node_id("vless", "example.com", 443, "JP");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn extracts_transport_from_stream_settings() {
        let ws = ParsedNode::from_outbound(json!({
            "tag": "V-WS",
            "protocol": "vless",
            "settings": { "vnext": [{ "address": "v.example.com", "port": 443 }] },
            "streamSettings": { "network": "WS" }
        }))
        .unwrap();
        assert_eq!(ws.transport.as_deref(), Some("ws"));

        let xhttp = ParsedNode::from_outbound(json!({
            "tag": "V-XHTTP",
            "protocol": "vless",
            "settings": { "vnext": [{ "address": "v.example.com", "port": 443 }] },
            "streamSettings": { "network": "xhttp" }
        }))
        .unwrap();
        assert_eq!(xhttp.transport.as_deref(), Some("xhttp"));

        let same_as_proto = ParsedNode::from_outbound(json!({
            "tag": "H1",
            "protocol": "hysteria",
            "settings": { "address": "h.example.com", "port": 443 },
            "streamSettings": { "network": "hysteria" }
        }))
        .unwrap();
        assert_eq!(same_as_proto.transport, None);
    }
}
