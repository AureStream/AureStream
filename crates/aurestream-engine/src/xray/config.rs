//! Assemble a runnable Xray JSON config from a Worker template (or minimal
//! built-in default) with 4 minimal client-side overrides.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::{EngineError, ParsedNode};

const CONTROL_PLANE_DOMAIN: &str = "domain:chilix.ccwu.cc";
const TUN_INTERFACE_NAME: &str = "utun233";
const TUN_GATEWAY_CIDR: &str = "198.18.0.1/30";
const TUN_DNS_SERVERS: &[&str] = &["1.1.1.1", "8.8.8.8"];
const TUN_MTU: u16 = 1400;

/// IPv4 complement of private/LAN ranges for `autoSystemRoutingTable`
/// (routes everything except 10/8, 172.16/12, 192.168/16, 127/8, 169.254/16).
const IPV4_EXCLUDING_LAN: &[&str] = &[
    "0.0.0.0/5", "8.0.0.0/7", "11.0.0.0/8", "12.0.0.0/6", "16.0.0.0/4", "32.0.0.0/3",
    "64.0.0.0/3", "96.0.0.0/4", "112.0.0.0/5", "120.0.0.0/6", "124.0.0.0/7", "126.0.0.0/8",
    "128.0.0.0/3", "160.0.0.0/5", "168.0.0.0/8", "169.0.0.0/9", "169.128.0.0/10",
    "169.192.0.0/11", "169.224.0.0/12", "169.240.0.0/13", "169.248.0.0/14", "169.252.0.0/15",
    "169.255.0.0/16", "170.0.0.0/7", "172.0.0.0/12", "172.32.0.0/11", "172.64.0.0/10",
    "172.128.0.0/9", "173.0.0.0/8", "174.0.0.0/7", "176.0.0.0/4", "192.0.0.0/9",
    "192.128.0.0/11", "192.160.0.0/13", "192.169.0.0/16", "192.170.0.0/15", "192.172.0.0/14",
    "192.176.0.0/12", "192.192.0.0/10", "193.0.0.0/8", "194.0.0.0/7", "196.0.0.0/6",
    "200.0.0.0/5", "208.0.0.0/4", "224.0.0.0/3",
];

/// Local runtime options for [`build_xray_config`].
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub socks_port: u16,
    pub metrics_port: u16,
    pub enable_tun: bool,
    pub enable_ipv6: bool,
    /// When true with TUN: route `0.0.0.0/0` into tunnel. Default false excludes LAN.
    pub bypass_router: bool,
    /// Selects `modes.smart` vs `modes.global` in remote template (and built-in fallback).
    pub smart_routing: bool,
    /// Optional `log.error` destination path (e.g. `aurestream-core-YYYY-MM-DD.log`).
    pub log_path: Option<PathBuf>,
}

impl BuildOptions {
    pub fn system_proxy(socks_port: u16, metrics_port: u16) -> Self {
        Self {
            socks_port,
            metrics_port,
            enable_tun: false,
            enable_ipv6: false,
            bypass_router: false,
            smart_routing: true,
            log_path: None,
        }
    }

    pub fn tun(socks_port: u16, metrics_port: u16) -> Self {
        Self {
            socks_port,
            metrics_port,
            enable_tun: true,
            enable_ipv6: false,
            bypass_router: false,
            smart_routing: true,
            log_path: None,
        }
    }

    pub fn with_log_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.log_path = Some(path.into());
        self
    }
}

/// Build an Xray JSON config from `remote_template` (or a minimal built-in
/// default when `None`), applying 4 minimal overrides:
/// 1. Replace/insert `proxy` outbound from `node.outbound_json` and ensure `direct` + `block`.
/// 2. Inject `stats`, `metrics`, `policy.system` counters, optional `log.error`, and strip `api`.
/// 3. Adapt `mixed` inbound port; in TUN mode ensure `tun-in` and `dns-out`.
/// 4. Prepend `domain:chilix.ccwu.cc -> direct` at `routing.rules[0]`.
pub fn build_xray_config(
    node: &ParsedNode,
    opts: BuildOptions,
    remote_template: Option<&Value>,
) -> Result<Value, EngineError> {
    if !node.outbound_json.is_object() {
        return Err(EngineError::config("node outbound_json must be a JSON object"));
    }

    let mut cfg = select_base_template(remote_template, &opts);
    let root = cfg
        .as_object_mut()
        .ok_or_else(|| EngineError::config("xray template root must be a JSON object"))?;

    // Normalize shorthand `{ "rules": [...] }` inside a mode template into `routing.rules`.
    if let Some(top_rules) = root.remove("rules") {
        if top_rules.is_array() {
            let routing = root
                .entry("routing")
                .or_insert_with(|| json!({ "domainStrategy": "IPIfNonMatch" }));
            if let Some(obj) = routing.as_object_mut() {
                obj.entry("rules").or_insert(top_rules);
            }
        }
    }

    apply_outbounds(root, node, &opts);
    apply_runtime_metrics_and_log(root, &opts);
    apply_inbounds(root, &opts);
    apply_control_plane_rule(root, &opts);

    Ok(cfg)
}

/// Build and write formatted Xray JSON config to `path`.
pub fn write_xray_config(
    path: &Path,
    node: &ParsedNode,
    opts: BuildOptions,
    remote_template: Option<&Value>,
) -> Result<(), EngineError> {
    let cfg = build_xray_config(node, opts, remote_template)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                EngineError::io(format!("create config dir {}: {e}", parent.display()))
            })?;
        }
    }
    let body = serde_json::to_string_pretty(&cfg)
        .map_err(|e| EngineError::config(format!("serialize xray config: {e}")))?;
    fs::write(path, body)
        .map_err(|e| EngineError::io(format!("write {}: {e}", path.display())))?;
    Ok(())
}

fn select_base_template(remote_template: Option<&Value>, opts: &BuildOptions) -> Value {
    if let Some(raw) = remote_template {
        if let Some(modes) = raw.get("modes") {
            let mode_key = if opts.smart_routing { "smart" } else { "global" };
            if let Some(mode_obj) = modes.get(mode_key).filter(|v| v.is_object()) {
                return mode_obj.clone();
            }
            return default_template(opts);
        }
        if raw.is_object() {
            return raw.clone();
        }
    }
    default_template(opts)
}

fn default_template(opts: &BuildOptions) -> Value {
    let mut rules = vec![json!({
        "type": "field",
        "ip": ["geoip:private"],
        "outboundTag": "direct"
    })];
    if opts.smart_routing {
        rules.push(json!({
            "type": "field",
            "domain": [
                "geosite:google",
                "geosite:youtube",
                "domain:googleapis.com",
                "domain:gstatic.com",
                "domain:googlevideo.com",
                "domain:youtube.com",
                "domain:github.com",
                "domain:githubusercontent.com"
            ],
            "outboundTag": "proxy"
        }));
        rules.push(json!({
            "type": "field",
            "domain": ["geosite:cn"],
            "outboundTag": "direct"
        }));
        rules.push(json!({
            "type": "field",
            "ip": ["geoip:cn"],
            "outboundTag": "direct"
        }));
    }
    rules.push(json!({
        "type": "field",
        "network": "tcp,udp",
        "outboundTag": "proxy"
    }));

    let domain_strategy = if opts.smart_routing {
        "IPIfNonMatch"
    } else {
        "AsIs"
    };

    json!({
        "log": { "loglevel": "warning" },
        "routing": {
            "domainStrategy": domain_strategy,
            "rules": rules
        }
    })
}

fn default_dns_config(opts: &BuildOptions) -> Value {
    let query_strategy = if opts.enable_ipv6 { "UseIP" } else { "UseIPv4" };
    let hosts = json!({
        "cloudflare-dns.com": "1.1.1.1",
        "dns.google": "8.8.8.8",
        "dns.alidns.com": "223.5.5.5"
    });
    if !opts.smart_routing {
        return json!({
            "tag": "dns-proxy",
            "queryStrategy": query_strategy,
            "enableParallelQuery": true,
            "serveStale": true,
            "serveExpiredTTL": 3600,
            "hosts": hosts,
            "servers": [
                { "address": "https://cloudflare-dns.com/dns-query", "tag": "dns-proxy", "timeoutMs": 3000 },
                { "address": "https://dns.google/dns-query", "tag": "dns-proxy", "timeoutMs": 3000 }
            ]
        });
    }
    json!({
        "tag": "dns-proxy",
        "queryStrategy": query_strategy,
        "enableParallelQuery": false,
        "serveStale": true,
        "serveExpiredTTL": 3600,
        "hosts": hosts,
        "servers": [
            {
                "address": "119.29.29.29",
                "tag": "dns-direct",
                "domains": ["geosite:cn", "domain:chilix.ccwu.cc", "domain:alidns.com"],
                "expectIPs": ["geoip:cn"],
                "timeoutMs": 2000
            },
            {
                "address": "223.5.5.5",
                "tag": "dns-direct",
                "domains": ["geosite:cn", "domain:chilix.ccwu.cc", "domain:alidns.com"],
                "expectIPs": ["geoip:cn"],
                "timeoutMs": 2000
            },
            { "address": "https://cloudflare-dns.com/dns-query", "tag": "dns-proxy", "timeoutMs": 3000 },
            { "address": "https://dns.google/dns-query", "tag": "dns-proxy", "timeoutMs": 3000 }
        ]
    })
}

fn apply_outbounds(root: &mut Map<String, Value>, node: &ParsedNode, opts: &BuildOptions) {
    let mut proxy = node.outbound_json.clone();
    if let Some(obj) = proxy.as_object_mut() {
        obj.insert("tag".into(), Value::String("proxy".into()));
    }

    let outbounds = root
        .entry("outbounds")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !outbounds.is_array() {
        *outbounds = Value::Array(Vec::new());
    }
    let list = outbounds.as_array_mut().unwrap();

    if let Some(existing) = list
        .iter_mut()
        .find(|ob| ob.get("tag").and_then(Value::as_str) == Some("proxy"))
    {
        *existing = proxy;
    } else {
        list.insert(0, proxy);
    }

    if !list
        .iter()
        .any(|ob| ob.get("tag").and_then(Value::as_str) == Some("direct"))
    {
        let strategy = if opts.enable_ipv6 { "UseIP" } else { "UseIPv4" };
        list.push(json!({
            "tag": "direct",
            "protocol": "freedom",
            "settings": { "domainStrategy": strategy }
        }));
    }
    if !list
        .iter()
        .any(|ob| ob.get("tag").and_then(Value::as_str) == Some("block"))
    {
        list.push(json!({ "tag": "block", "protocol": "blackhole" }));
    }
    if opts.enable_tun
        && !list
            .iter()
            .any(|ob| ob.get("tag").and_then(Value::as_str) == Some("dns-out"))
    {
        list.push(json!({
            "tag": "dns-out",
            "protocol": "dns",
            "settings": {
                "rules": [
                    { "qType": "1,28", "action": "hijack" },
                    { "action": "direct" }
                ]
            },
            "streamSettings": { "sockopt": { "dialerProxy": "proxy" } }
        }));
    }
}

fn apply_runtime_metrics_and_log(root: &mut Map<String, Value>, opts: &BuildOptions) {
    root.remove("api");
    root.insert("stats".into(), json!({}));
    root.insert(
        "metrics".into(),
        json!({
            "tag": "metrics_out",
            "listen": format!("127.0.0.1:{}", opts.metrics_port)
        }),
    );

    let policy = root
        .entry("policy")
        .or_insert_with(|| Value::Object(Map::new()));
    if !policy.is_object() {
        *policy = Value::Object(Map::new());
    }
    let system = policy
        .as_object_mut()
        .unwrap()
        .entry("system")
        .or_insert_with(|| Value::Object(Map::new()));
    if !system.is_object() {
        *system = Value::Object(Map::new());
    }
    let sys_obj = system.as_object_mut().unwrap();
    sys_obj.insert("statsOutboundUplink".into(), Value::Bool(true));
    sys_obj.insert("statsOutboundDownlink".into(), Value::Bool(true));

    if let Some(log_path) = &opts.log_path {
        let log_val = root
            .entry("log")
            .or_insert_with(|| json!({ "loglevel": "warning" }));
        if !log_val.is_object() {
            *log_val = json!({ "loglevel": "warning" });
        }
        let log_obj = log_val.as_object_mut().unwrap();
        log_obj
            .entry("loglevel")
            .or_insert_with(|| Value::String("warning".into()));
        log_obj.insert(
            "error".into(),
            Value::String(log_path.to_string_lossy().into_owned()),
        );
    }
}

fn apply_inbounds(root: &mut Map<String, Value>, opts: &BuildOptions) {
    let inbounds = root
        .entry("inbounds")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !inbounds.is_array() {
        *inbounds = Value::Array(Vec::new());
    }
    let list = inbounds.as_array_mut().unwrap();

    // Remove legacy gRPC API inbound if present in template.
    list.retain(|ib| ib.get("tag").and_then(Value::as_str) != Some("api"));

    if let Some(mixed) = list
        .iter_mut()
        .find(|ib| ib.get("protocol").and_then(Value::as_str) == Some("mixed"))
    {
        if let Some(obj) = mixed.as_object_mut() {
            obj.insert("port".into(), json!(opts.socks_port));
        }
    } else {
        list.insert(
            0,
            json!({
                "tag": "mixed-in",
                "listen": "127.0.0.1",
                "port": opts.socks_port,
                "protocol": "mixed",
                "settings": { "udp": true },
                "sniffing": {
                    "enabled": true,
                    "destOverride": ["http", "tls", "quic"],
                    "routeOnly": false
                }
            }),
        );
    }

    if opts.enable_tun
        && !list
            .iter()
            .any(|ib| ib.get("tag").and_then(Value::as_str) == Some("tun-in"))
    {
        let mut route_table: Vec<&str> = if opts.bypass_router {
            vec!["0.0.0.0/0"]
        } else {
            IPV4_EXCLUDING_LAN.to_vec()
        };
        if opts.enable_ipv6 {
            route_table.push("::/0");
        }
        list.push(json!({
            "tag": "tun-in",
            "protocol": "tun",
            "settings": {
                "name": TUN_INTERFACE_NAME,
                "desc": "AureStream TUN",
                "mtu": TUN_MTU,
                "gateway": [TUN_GATEWAY_CIDR],
                "dns": TUN_DNS_SERVERS,
                "autoSystemRoutingTable": route_table,
                "autoOutboundsInterface": "auto"
            },
            "sniffing": {
                "enabled": true,
                "destOverride": ["http", "tls", "quic"],
                "routeOnly": false
            }
        }));
    }
}

fn apply_control_plane_rule(root: &mut Map<String, Value>, opts: &BuildOptions) {
    if (opts.enable_tun || opts.smart_routing)
        && !root.get("dns").is_some_and(Value::is_object)
    {
        root.insert("dns".into(), default_dns_config(opts));
    }
    let has_dns = root.get("dns").is_some_and(Value::is_object);

    let routing = root
        .entry("routing")
        .or_insert_with(|| json!({ "domainStrategy": "IPIfNonMatch", "rules": [] }));
    if !routing.is_object() {
        *routing = json!({ "domainStrategy": "IPIfNonMatch", "rules": [] });
    }
    let rules = routing
        .as_object_mut()
        .unwrap()
        .entry("rules")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !rules.is_array() {
        *rules = Value::Array(Vec::new());
    }
    let list = rules.as_array_mut().unwrap();

    // Strip any legacy api routing rule.
    list.retain(|r| r.get("outboundTag").and_then(Value::as_str) != Some("api"));

    if opts.enable_tun
        && !list
            .iter()
            .any(|r| r.get("outboundTag").and_then(Value::as_str) == Some("dns-out"))
    {
        list.insert(
            0,
            json!({
                "type": "field",
                "inboundTag": ["tun-in"],
                "port": "53",
                "network": "udp,tcp",
                "outboundTag": "dns-out"
            }),
        );
    }

    if has_dns {
        if !list
            .iter()
            .any(|r| r.get("inboundTag") == Some(&json!(["dns-proxy"])))
        {
            list.insert(
                0,
                json!({
                    "type": "field",
                    "inboundTag": ["dns-proxy"],
                    "outboundTag": "proxy"
                }),
            );
        }
        if !list
            .iter()
            .any(|r| r.get("inboundTag") == Some(&json!(["dns-intranet", "dns-direct"])))
        {
            list.insert(
                0,
                json!({
                    "type": "field",
                    "inboundTag": ["dns-intranet", "dns-direct"],
                    "outboundTag": "direct"
                }),
            );
        }
    }

    let already_first = list.first().is_some_and(|r| {
        r.get("outboundTag").and_then(Value::as_str) == Some("direct")
            && r.get("domain") == Some(&json!([CONTROL_PLANE_DOMAIN]))
    });
    if !already_first {
        list.insert(
            0,
            json!({
                "type": "field",
                "domain": [CONTROL_PLANE_DOMAIN],
                "outboundTag": "direct"
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_node() -> ParsedNode {
        ParsedNode::from_outbound(json!({
            "tag": "HK-01",
            "protocol": "vless",
            "settings": { "vnext": [{ "address": "hk.example.com", "port": 443 }] }
        }))
        .unwrap()
    }

    #[test]
    fn fallback_default_template_has_control_plane_and_metrics() {
        let cfg = build_xray_config(&sample_node(), BuildOptions::system_proxy(10808, 18990), None)
            .unwrap();
        assert_eq!(cfg["metrics"]["listen"], "127.0.0.1:18990");
        assert_eq!(cfg["outbounds"][0]["tag"], "proxy");
        assert_eq!(
            cfg["routing"]["rules"][0]["domain"],
            json!(["domain:chilix.ccwu.cc"])
        );
        assert_eq!(cfg["routing"]["rules"][0]["outboundTag"], "direct");
    }

    #[test]
    fn supports_top_level_template_and_replaces_existing_proxy() {
        let tpl = json!({
            "outbounds": [
                { "tag": "proxy", "protocol": "freedom" },
                { "tag": "direct", "protocol": "freedom" }
            ],
            "routing": {
                "rules": [{ "type": "field", "domain": ["domain:example.org"], "outboundTag": "proxy" }]
            }
        });
        let cfg = build_xray_config(
            &sample_node(),
            BuildOptions::system_proxy(10808, 18990),
            Some(&tpl),
        )
        .unwrap();
        let outbounds = cfg["outbounds"].as_array().unwrap();
        assert_eq!(
            outbounds
                .iter()
                .filter(|o| o["tag"] == "proxy")
                .count(),
            1
        );
        assert_eq!(outbounds[0]["protocol"], "vless");
        assert!(cfg["dns"].is_object());
        assert_eq!(
            cfg["routing"]["rules"][0]["domain"],
            json!(["domain:chilix.ccwu.cc"])
        );
        assert!(cfg["routing"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["domain"] == json!(["domain:example.org"])));
    }

    #[test]
    fn bypass_router_uses_default_route() {
        let mut opts = BuildOptions::tun(10808, 18990);
        opts.bypass_router = true;
        let cfg = build_xray_config(&sample_node(), opts, None).unwrap();
        let tun = cfg["inbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|ib| ib["tag"] == "tun-in")
            .unwrap();
        assert_eq!(
            tun["settings"]["autoSystemRoutingTable"],
            json!(["0.0.0.0/0"])
        );
    }

    #[test]
    fn modes_wrapper_missing_requested_mode_falls_back_to_default() {
        let tpl = json!({
            "modes": {
                "smart": {
                    "dns": { "servers": ["1.1.1.1"] }
                }
            }
        });
        let mut opts = BuildOptions::system_proxy(10808, 18990);
        opts.smart_routing = false; // requests "global", which is absent
        let cfg = build_xray_config(&sample_node(), opts, Some(&tpl)).unwrap();
        assert!(cfg.get("modes").is_none(), "must not leak outer modes wrapper");
        assert!(cfg.get("dns").is_none(), "must not use smart mode template");
        assert_eq!(
            cfg["routing"]["rules"][0]["domain"],
            json!(["domain:chilix.ccwu.cc"])
        );
    }
}
