//! Validated subset of the Worker Xray policy contract.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::EngineError;

const MAX_POLICY_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct XrayPolicy {
    pub schema_version: u8,
    pub modes: PolicyModes,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyModes {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smart: Option<PolicyMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global: Option<PolicyMode>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyMode {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dns: Option<PolicyDns>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<PolicyRule>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PolicyDns {
    pub servers: Vec<PolicyDnsServer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hosts: Option<BTreeMap<String, PolicyHostValue>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_parallel_query: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PolicyDnsServer {
    Address(String),
    Detailed(PolicyDnsServerDetails),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PolicyDnsServerDetails {
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domains: Option<Vec<String>>,
    #[serde(rename = "expectedIPs", skip_serializing_if = "Option::is_none")]
    pub expect_ips: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_fallback: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PolicyHostValue {
    Address(String),
    Addresses(Vec<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PolicyRule {
    #[serde(rename = "type")]
    pub rule_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Vec<String>>,
    pub outbound_tag: String,
}

impl Default for PolicyDns {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            hosts: None,
            enable_parallel_query: None,
        }
    }
}

impl Default for XrayPolicy {
    fn default() -> Self {
        Self {
            schema_version: 1,
            modes: PolicyModes::default(),
        }
    }
}

impl XrayPolicy {
    pub fn from_json(json: &str) -> Result<Self, EngineError> {
        if json.len() > MAX_POLICY_BYTES {
            return Err(invalid("policy exceeds 16 KiB"));
        }
        let policy: Self =
            serde_json::from_str(json).map_err(|e| invalid(format!("invalid policy JSON: {e}")))?;
        policy.validate()?;
        Ok(policy)
    }

    pub fn from_value(value: Value) -> Result<Self, EngineError> {
        let bytes =
            serde_json::to_vec(&value).map_err(|e| invalid(format!("serialize policy: {e}")))?;
        if bytes.len() > MAX_POLICY_BYTES {
            return Err(invalid("policy exceeds 16 KiB"));
        }
        Self::from_json(std::str::from_utf8(&bytes).expect("JSON is UTF-8"))
    }

    /// Check even values constructed directly or deserialized without `from_json`.
    pub fn validate(&self) -> Result<(), EngineError> {
        if self.schema_version != 1 {
            return Err(invalid("unsupported schemaVersion"));
        }
        let bytes =
            serde_json::to_vec(self).map_err(|e| invalid(format!("serialize policy: {e}")))?;
        if bytes.len() > MAX_POLICY_BYTES {
            return Err(invalid("policy exceeds 16 KiB"));
        }
        for mode in [self.modes.smart.as_ref(), self.modes.global.as_ref()]
            .into_iter()
            .flatten()
        {
            if let Some(dns) = &mode.dns {
                if dns.servers.is_empty() || dns.servers.len() > 16 {
                    return Err(invalid("DNS servers must contain 1-16 entries"));
                }
                for server in &dns.servers {
                    match server {
                        PolicyDnsServer::Address(address) => check_text(address)?,
                        PolicyDnsServer::Detailed(detail) => {
                            check_text(&detail.address)?;
                            if detail.tag.as_deref().is_some_and(|tag| {
                                !matches!(tag, "dns-proxy" | "dns-direct" | "dns-intranet")
                            }) {
                                return Err(invalid("unsupported DNS server tag"));
                            }
                            if detail.port == Some(0) {
                                return Err(invalid("invalid DNS port"));
                            }
                            if let Some(domains) = &detail.domains {
                                check_list(domains, 64)?;
                            }
                            if let Some(ips) = &detail.expect_ips {
                                check_list(ips, 64)?;
                            }
                        }
                    }
                }
                if let Some(hosts) = &dns.hosts {
                    if hosts.len() > 128 {
                        return Err(invalid("too many DNS hosts"));
                    }
                    for (key, value) in hosts {
                        check_text(key)?;
                        if matches!(key.as_str(), "__proto__" | "constructor" | "prototype") {
                            return Err(invalid("reserved DNS host key"));
                        }
                        match value {
                            PolicyHostValue::Address(address) => check_text(address)?,
                            PolicyHostValue::Addresses(addresses) => check_list(addresses, 64)?,
                        }
                    }
                }
            }
            if let Some(rules) = &mode.rules {
                if rules.len() > 64 {
                    return Err(invalid("too many routing rules"));
                }
                for rule in rules {
                    if rule.rule_type != "field" {
                        return Err(invalid("unsupported rule type"));
                    }
                    if !matches!(rule.outbound_tag.as_str(), "proxy" | "direct" | "block") {
                        return Err(invalid("unsupported outboundTag"));
                    }
                    if rule.domain.is_none()
                        && rule.ip.is_none()
                        && rule.port.is_none()
                        && rule.network.is_none()
                        && rule.protocol.is_none()
                    {
                        return Err(invalid("routing rule requires a match field"));
                    }
                    if let Some(domain) = &rule.domain {
                        check_list(domain, 64)?;
                    }
                    if let Some(ip) = &rule.ip {
                        check_list(ip, 64)?;
                    }
                    if let Some(port) = &rule.port {
                        check_port(port)?;
                    }
                    if let Some(network) = &rule.network {
                        if !matches!(network.as_str(), "tcp" | "udp" | "tcp,udp") {
                            return Err(invalid("unsupported network"));
                        }
                    }
                    if let Some(protocol) = &rule.protocol {
                        if protocol.is_empty()
                            || protocol.len() > 4
                            || !protocol.iter().all(|p| {
                                matches!(p.as_str(), "http" | "tls" | "bittorrent" | "quic")
                            })
                        {
                            return Err(invalid("unsupported protocol"));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn mode(&self, smart_routing: bool) -> Option<&PolicyMode> {
        if smart_routing {
            self.modes.smart.as_ref()
        } else {
            self.modes.global.as_ref()
        }
    }
}

impl PolicyDns {
    pub(crate) fn into_xray(&self, mut base: Value) -> Value {
        let servers = self
            .servers
            .iter()
            .map(|server| {
                let (address, mut value) = match server {
                    PolicyDnsServer::Address(address) => {
                        (address.as_str(), serde_json::json!({ "address": address }))
                    }
                    PolicyDnsServer::Detailed(detail) => {
                        let mut value = serde_json::json!({ "address": detail.address });
                        if let Some(tag) = &detail.tag {
                            value["tag"] = tag.clone().into();
                        }
                        if let Some(port) = detail.port {
                            value["port"] = port.into();
                        }
                        if let Some(domains) = &detail.domains {
                            value["domains"] = serde_json::json!(domains);
                        }
                        if let Some(ips) = &detail.expect_ips {
                            value["expectedIPs"] = serde_json::json!(ips);
                        }
                        if let Some(skip) = detail.skip_fallback {
                            value["skipFallback"] = skip.into();
                        }
                        (detail.address.as_str(), value)
                    }
                };
                // DNS server traffic must match the reserved DNS routing rules. Local
                // resolvers must never be sent into the proxy tunnel.
                if value.get("tag").is_none() {
                    value["tag"] = if address == "localhost"
                        || address.starts_with("tcp+local://")
                        || address.starts_with("udp+local://")
                    {
                        "dns-direct".into()
                    } else {
                        "dns-proxy".into()
                    };
                }
                value
            })
            .collect();
        base["servers"] = Value::Array(servers);
        if let Some(hosts) = &self.hosts {
            let map = base["hosts"]
                .as_object_mut()
                .expect("base DNS hosts object");
            for (key, value) in hosts {
                map.insert(
                    key.clone(),
                    serde_json::to_value(value).expect("validated host value"),
                );
            }
        }
        if let Some(parallel) = self.enable_parallel_query {
            base["enableParallelQuery"] = parallel.into();
        }
        base
    }
}

impl PolicyRule {
    pub(crate) fn into_xray(&self, proxy_tag: &str) -> Value {
        let mut value = serde_json::json!({
            "type": "field",
            "outboundTag": if self.outbound_tag == "proxy" { proxy_tag } else { &self.outbound_tag }
        });
        if let Some(domain) = &self.domain {
            value["domain"] = serde_json::json!(domain);
        }
        if let Some(ip) = &self.ip {
            value["ip"] = serde_json::json!(ip);
        }
        if let Some(port) = &self.port {
            value["port"] = port.clone().into();
        }
        if let Some(network) = &self.network {
            value["network"] = network.clone().into();
        }
        if let Some(protocol) = &self.protocol {
            value["protocol"] = serde_json::json!(protocol);
        }
        value
    }
}

fn invalid(message: impl Into<String>) -> EngineError {
    EngineError::config(message)
}

fn check_text(value: &str) -> Result<(), EngineError> {
    let len = value.encode_utf16().count();
    if len == 0 || len > 256 || value.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') {
        return Err(invalid("invalid policy text"));
    }
    Ok(())
}

fn check_list(values: &[String], max: usize) -> Result<(), EngineError> {
    if values.is_empty() || values.len() > max {
        return Err(invalid("invalid policy list size"));
    }
    for value in values {
        check_text(value)?;
    }
    Ok(())
}

fn check_port(value: &str) -> Result<(), EngineError> {
    if value.is_empty() || value.encode_utf16().count() > 256 {
        return Err(invalid("invalid routing port"));
    }
    for segment in value.split(',') {
        let mut parts = segment.split('-');
        let first = parse_port(parts.next().unwrap_or(""))?;
        if let Some(end) = parts.next() {
            if parse_port(end)? < first {
                return Err(invalid("invalid routing port range"));
            }
        }
        if parts.next().is_some() {
            return Err(invalid("invalid routing port range"));
        }
    }
    Ok(())
}

fn parse_port(value: &str) -> Result<u16, EngineError> {
    if value.is_empty() || value.len() > 5 || !value.bytes().all(|c| c.is_ascii_digit()) {
        return Err(invalid("invalid routing port"));
    }
    let port = value
        .parse::<u16>()
        .map_err(|_| invalid("invalid routing port"))?;
    if port == 0 {
        return Err(invalid("invalid routing port"));
    }
    Ok(port)
}
