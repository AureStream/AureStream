use std::collections::HashSet;
use std::path::Path;

use aurestream_kernel::{KernelError, RuntimeOpts};
use aurestream_model::{
    NodeProtocolConfig, ProxyNode, RoutePolicy, RoutingMode, TlsConfig, TransportConfig,
};
use serde_json::{Map, Value, json};

pub const PROXY_SELECTOR_TAG: &str = "proxy";
const DIRECT_OUTBOUND_TAG: &str = "direct";
const GEOSITE_CN_FILE: &str = "geosite-cn.srs";
const GEOIP_CN_FILE: &str = "geoip-cn.srs";
const GEOSITE_CN_TAG: &str = "geosite-cn";
const GEOIP_CN_TAG: &str = "geoip-cn";

/// Validates whether `sing-box` supports the given proxy node.
pub fn check_node_support(node: &ProxyNode) -> Result<(), String> {
    if let Some(transport) = node.config.transport() {
        match transport {
            TransportConfig::Tcp
            | TransportConfig::Ws { .. }
            | TransportConfig::Grpc { .. }
            | TransportConfig::HttpUpgrade { .. }
            | TransportConfig::Http { .. } => Ok(()),
            TransportConfig::Xhttp { .. } => Err("sing-box 不支持 xhttp 传输协议".into()),
            TransportConfig::Unsupported(t) => Err(format!("sing-box 不支持传输协议: {t}")),
        }
    } else {
        Ok(())
    }
}

/// Compiles kernel-neutral nodes and policy into a modern `sing-box 1.12+` JSON config.
///
/// Returns `(config_json, compatible_node_ids, skipped_nodes)` where each skipped
/// entry is `(node.id, reason)`.
pub fn compile_singbox_config(
    nodes: &[ProxyNode],
    selected_node_id: &str,
    policy: &RoutePolicy,
    opts: &RuntimeOpts,
) -> Result<(Value, Vec<String>, Vec<(String, String)>), KernelError> {
    let mut compatible_nodes = Vec::new();
    let mut compatible_ids = Vec::new();
    let mut skipped_nodes = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut selected_found = false;

    for node in nodes {
        let is_selected = node.id == selected_node_id;
        if is_selected {
            selected_found = true;
        }
        if !seen_ids.insert(node.id.clone()) {
            continue;
        }
        match check_node_support(node) {
            Ok(()) => {
                compatible_ids.push(node.id.clone());
                compatible_nodes.push(node);
            }
            Err(reason) => {
                if is_selected {
                    return Err(KernelError::unsupported_node(format!(
                        "选中节点 `{}` 不受 sing-box 支持: {reason}",
                        node.name
                    )));
                }
                skipped_nodes.push((node.id.clone(), reason));
            }
        }
    }

    if !selected_found {
        return Err(KernelError::unsupported_node(format!(
            "未找到选中节点: {selected_node_id}"
        )));
    }

    if compatible_nodes.is_empty() {
        return Err(KernelError::unsupported_node("没有兼容 sing-box 的节点"));
    }

    let (geosite_cn_path, geoip_cn_path) = if policy.mode == RoutingMode::Smart {
        resolve_local_rule_sets(opts.assets_dir.as_deref())
    } else {
        (None, None)
    };

    let dns = build_dns_config(policy, geosite_cn_path.is_some());
    let inbounds = build_inbounds(policy, opts);
    let outbounds = build_outbounds(&compatible_nodes, &compatible_ids, selected_node_id);
    let route = build_route_config(policy, geosite_cn_path.as_deref(), geoip_cn_path.as_deref());

    let config = json!({
        "log": {
            "level": "info",
        },
        "dns": dns,
        "inbounds": inbounds,
        "outbounds": outbounds,
        "route": route,
        "experimental": {
            "clash_api": {
                "external_controller": format!("127.0.0.1:{}", opts.api_port),
                "secret": opts.api_secret,
            }
        }
    });

    Ok((config, compatible_ids, skipped_nodes))
}

fn resolve_local_rule_sets(assets_dir: Option<&Path>) -> (Option<String>, Option<String>) {
    let Some(dir) = assets_dir else {
        return (None, None);
    };
    let geosite = resolve_existing_file(&dir.join(GEOSITE_CN_FILE));
    let geoip = resolve_existing_file(&dir.join(GEOIP_CN_FILE));
    (geosite, geoip)
}

fn resolve_existing_file(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    Some(resolved.to_string_lossy().into_owned())
}

fn clean_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn build_dns_config(policy: &RoutePolicy, has_geosite_cn: bool) -> Value {
    let strategy = if policy.enable_ipv6 {
        "prefer_ipv4"
    } else {
        "ipv4_only"
    };

    let mut rules = Vec::new();

    let control_plane = clean_list(&policy.control_plane_domains);
    if !control_plane.is_empty() {
        rules.push(json!({
            "domain_suffix": control_plane,
            "server": "local",
        }));
    }

    let extra_direct = clean_list(&policy.extra_direct_domains);
    if !extra_direct.is_empty() {
        rules.push(json!({
            "domain_suffix": extra_direct,
            "server": "local",
        }));
    }

    if policy.mode == RoutingMode::Smart && has_geosite_cn {
        rules.push(json!({
            "rule_set": GEOSITE_CN_TAG,
            "server": "local",
        }));
    }

    json!({
        "strategy": strategy,
        "servers": [
            {
                "type": "https",
                "tag": "remote",
                "server": "8.8.8.8",
                "detour": PROXY_SELECTOR_TAG,
            },
            {
                "type": "https",
                "tag": "local",
                "server": "223.5.5.5",
            }
        ],
        "rules": rules,
        "final": "remote",
    })
}

fn build_inbounds(policy: &RoutePolicy, opts: &RuntimeOpts) -> Vec<Value> {
    let mut inbounds = vec![json!({
        "type": "mixed",
        "tag": "mixed-in",
        "listen": "127.0.0.1",
        "listen_port": opts.mixed_port,
    })];

    if opts.enable_tun {
        let mut addresses = vec!["172.19.0.1/30"];
        if policy.enable_ipv6 {
            addresses.push("fdfe:dcba:9876::1/126");
        }
        inbounds.push(json!({
            "type": "tun",
            "tag": "tun-in",
            "address": addresses,
            "auto_route": true,
            "strict_route": true,
        }));
    }

    inbounds
}

fn build_outbounds(
    compatible_nodes: &[&ProxyNode],
    compatible_ids: &[String],
    selected_node_id: &str,
) -> Vec<Value> {
    let mut outbounds = Vec::with_capacity(compatible_nodes.len() + 2);

    outbounds.push(json!({
        "type": "selector",
        "tag": PROXY_SELECTOR_TAG,
        "outbounds": compatible_ids,
        "default": selected_node_id,
    }));

    for node in compatible_nodes {
        outbounds.push(compile_outbound(node));
    }

    outbounds.push(json!({
        "type": DIRECT_OUTBOUND_TAG,
        "tag": DIRECT_OUTBOUND_TAG,
    }));

    outbounds
}

fn compile_outbound(node: &ProxyNode) -> Value {
    let mut map = Map::new();
    map.insert("tag".into(), Value::String(node.id.clone()));
    map.insert("server".into(), Value::String(node.server.clone()));
    map.insert("server_port".into(), Value::from(node.port));

    match &node.config {
        NodeProtocolConfig::Vless {
            uuid,
            flow,
            encryption: _,
            tls,
            transport,
        } => {
            map.insert("type".into(), Value::String("vless".into()));
            map.insert("uuid".into(), Value::String(uuid.clone()));
            insert_non_empty(&mut map, "flow", flow.as_deref());
            if tls.enabled {
                map.insert("tls".into(), build_tls_value(tls));
            }
            if let Some(transport_val) = build_transport_value(transport) {
                map.insert("transport".into(), transport_val);
            }
        }
        NodeProtocolConfig::Vmess {
            uuid,
            alter_id,
            security,
            tls,
            transport,
        } => {
            map.insert("type".into(), Value::String("vmess".into()));
            map.insert("uuid".into(), Value::String(uuid.clone()));
            map.insert("alter_id".into(), Value::from(*alter_id));
            let sec = if security.trim().is_empty() {
                "auto"
            } else {
                security.trim()
            };
            map.insert("security".into(), Value::String(sec.into()));
            if tls.enabled {
                map.insert("tls".into(), build_tls_value(tls));
            }
            if let Some(transport_val) = build_transport_value(transport) {
                map.insert("transport".into(), transport_val);
            }
        }
        NodeProtocolConfig::Trojan {
            password,
            tls,
            transport,
        } => {
            map.insert("type".into(), Value::String("trojan".into()));
            map.insert("password".into(), Value::String(password.clone()));
            if tls.enabled {
                map.insert("tls".into(), build_tls_value(tls));
            }
            if let Some(transport_val) = build_transport_value(transport) {
                map.insert("transport".into(), transport_val);
            }
        }
        NodeProtocolConfig::Shadowsocks { method, password } => {
            map.insert("type".into(), Value::String("shadowsocks".into()));
            map.insert("method".into(), Value::String(method.clone()));
            map.insert("password".into(), Value::String(password.clone()));
        }
        NodeProtocolConfig::Hysteria2 {
            password,
            tls,
            obfs,
            obfs_password,
            up_mbps,
            down_mbps,
        } => {
            map.insert("type".into(), Value::String("hysteria2".into()));
            map.insert("password".into(), Value::String(password.clone()));
            let mut forced_tls = tls.clone();
            forced_tls.enabled = true;
            map.insert("tls".into(), build_tls_value(&forced_tls));
            if let Some(obfs_type) = obfs.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let mut obfs_map = Map::new();
                obfs_map.insert("type".into(), Value::String(obfs_type.into()));
                insert_non_empty(&mut obfs_map, "password", obfs_password.as_deref());
                map.insert("obfs".into(), Value::Object(obfs_map));
            }
            if let Some(up) = up_mbps {
                map.insert("up_mbps".into(), Value::from(*up));
            }
            if let Some(down) = down_mbps {
                map.insert("down_mbps".into(), Value::from(*down));
            }
        }
        NodeProtocolConfig::Tuic {
            uuid,
            password,
            tls,
            congestion_control,
            udp_relay_mode,
        } => {
            map.insert("type".into(), Value::String("tuic".into()));
            map.insert("uuid".into(), Value::String(uuid.clone()));
            map.insert("password".into(), Value::String(password.clone()));
            let mut forced_tls = tls.clone();
            forced_tls.enabled = true;
            map.insert("tls".into(), build_tls_value(&forced_tls));
            insert_non_empty(
                &mut map,
                "congestion_control",
                congestion_control.as_deref(),
            );
            insert_non_empty(&mut map, "udp_relay_mode", udp_relay_mode.as_deref());
        }
        NodeProtocolConfig::Socks {
            username,
            password,
            version,
        } => {
            map.insert("type".into(), Value::String("socks".into()));
            insert_non_empty(&mut map, "version", version.as_deref());
            insert_non_empty(&mut map, "username", username.as_deref());
            insert_non_empty(&mut map, "password", password.as_deref());
        }
        NodeProtocolConfig::Http {
            username,
            password,
            tls,
        } => {
            map.insert("type".into(), Value::String("http".into()));
            insert_non_empty(&mut map, "username", username.as_deref());
            insert_non_empty(&mut map, "password", password.as_deref());
            if tls.enabled {
                map.insert("tls".into(), build_tls_value(tls));
            }
        }
    }

    Value::Object(map)
}

fn build_tls_value(tls: &TlsConfig) -> Value {
    let mut map = Map::new();
    map.insert("enabled".into(), Value::Bool(true));
    insert_non_empty(&mut map, "server_name", tls.server_name.as_deref());

    if tls.insecure {
        map.insert("insecure".into(), Value::Bool(true));
    }

    let alpn = clean_list(&tls.alpn);
    if !alpn.is_empty() {
        map.insert(
            "alpn".into(),
            Value::Array(alpn.into_iter().map(Value::String).collect()),
        );
    }

    if let Some(fp) = tls
        .fingerprint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert(
            "utls".into(),
            json!({
                "enabled": true,
                "fingerprint": fp,
            }),
        );
    }

    if let Some(reality) = &tls.reality {
        let mut reality_map = Map::new();
        reality_map.insert("enabled".into(), Value::Bool(true));
        reality_map.insert(
            "public_key".into(),
            Value::String(reality.public_key.clone()),
        );
        insert_non_empty(&mut reality_map, "short_id", reality.short_id.as_deref());
        map.insert("reality".into(), Value::Object(reality_map));
    }

    Value::Object(map)
}

fn build_transport_value(transport: &TransportConfig) -> Option<Value> {
    match transport {
        TransportConfig::Tcp => None,
        TransportConfig::Ws {
            path,
            host,
            headers,
        } => {
            let mut map = Map::new();
            map.insert("type".into(), Value::String("ws".into()));
            map.insert("path".into(), Value::String(normalize_path(path)));

            let mut header_map = Map::new();
            for (k, v) in headers {
                header_map.insert(k.clone(), Value::String(v.clone()));
            }
            if let Some(h) = host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let has_host = header_map
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("host"));
                if !has_host {
                    header_map.insert("Host".into(), Value::String(h.into()));
                }
            }
            if !header_map.is_empty() {
                map.insert("headers".into(), Value::Object(header_map));
            }

            Some(Value::Object(map))
        }
        TransportConfig::Grpc { service_name } => Some(json!({
            "type": "grpc",
            "service_name": service_name,
        })),
        TransportConfig::HttpUpgrade { path, host } => {
            let mut map = Map::new();
            map.insert("type".into(), Value::String("httpupgrade".into()));
            map.insert("path".into(), Value::String(normalize_path(path)));
            insert_non_empty(&mut map, "host", host.as_deref());
            Some(Value::Object(map))
        }
        TransportConfig::Http { path, host } => {
            let mut map = Map::new();
            map.insert("type".into(), Value::String("http".into()));
            map.insert("path".into(), Value::String(normalize_path(path)));
            if let Some(h) = host.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                map.insert("host".into(), Value::Array(vec![Value::String(h.into())]));
            }
            Some(Value::Object(map))
        }
        TransportConfig::Xhttp { .. } | TransportConfig::Unsupported(_) => None,
    }
}

fn build_route_config(
    policy: &RoutePolicy,
    geosite_cn_path: Option<&str>,
    geoip_cn_path: Option<&str>,
) -> Value {
    let mut rules = vec![
        json!({ "action": "sniff" }),
        json!({ "protocol": "dns", "action": "hijack-dns" }),
        json!({ "protocol": "quic", "action": "reject" }),
    ];

    let control_plane = clean_list(&policy.control_plane_domains);
    if !control_plane.is_empty() {
        rules.push(json!({
            "domain_suffix": control_plane,
            "outbound": DIRECT_OUTBOUND_TAG,
        }));
    }

    let extra_direct_domains = clean_list(&policy.extra_direct_domains);
    if !extra_direct_domains.is_empty() {
        rules.push(json!({
            "domain_suffix": extra_direct_domains,
            "outbound": DIRECT_OUTBOUND_TAG,
        }));
    }

    let extra_direct_cidrs = clean_list(&policy.extra_direct_cidrs);
    if !extra_direct_cidrs.is_empty() {
        rules.push(json!({
            "ip_cidr": extra_direct_cidrs,
            "outbound": DIRECT_OUTBOUND_TAG,
        }));
    }

    let extra_proxy_domains = clean_list(&policy.extra_proxy_domains);
    if !extra_proxy_domains.is_empty() {
        rules.push(json!({
            "domain_suffix": extra_proxy_domains,
            "outbound": PROXY_SELECTOR_TAG,
        }));
    }

    let extra_proxy_cidrs = clean_list(&policy.extra_proxy_cidrs);
    if !extra_proxy_cidrs.is_empty() {
        rules.push(json!({
            "ip_cidr": extra_proxy_cidrs,
            "outbound": PROXY_SELECTOR_TAG,
        }));
    }

    rules.push(json!({
        "ip_is_private": true,
        "outbound": DIRECT_OUTBOUND_TAG,
    }));

    let mut rule_sets = Vec::new();
    let mut rule_set_tags = Vec::new();

    if policy.mode == RoutingMode::Smart {
        if let Some(path) = geosite_cn_path {
            rule_sets.push(json!({
                "type": "local",
                "tag": GEOSITE_CN_TAG,
                "format": "binary",
                "path": path,
            }));
            rule_set_tags.push(GEOSITE_CN_TAG);
        }
        if let Some(path) = geoip_cn_path {
            rule_sets.push(json!({
                "type": "local",
                "tag": GEOIP_CN_TAG,
                "format": "binary",
                "path": path,
            }));
            rule_set_tags.push(GEOIP_CN_TAG);
        }
        if !rule_set_tags.is_empty() {
            rules.push(json!({
                "rule_set": rule_set_tags,
                "outbound": DIRECT_OUTBOUND_TAG,
            }));
        }
    }

    let mut route_map = Map::new();
    route_map.insert("auto_detect_interface".into(), Value::Bool(true));
    route_map.insert(
        "default_domain_resolver".into(),
        Value::String("local".into()),
    );
    route_map.insert("final".into(), Value::String(PROXY_SELECTOR_TAG.into()));
    route_map.insert("rules".into(), Value::Array(rules));
    if !rule_sets.is_empty() {
        route_map.insert("rule_set".into(), Value::Array(rule_sets));
    }

    Value::Object(route_map)
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        "/".into()
    } else {
        trimmed.into()
    }
}

fn insert_non_empty(map: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(v) = value.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert(key.into(), Value::String(v.into()));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use aurestream_kernel::KernelErrorKind;
    use aurestream_model::RealityConfig;
    use tempfile::tempdir;

    use super::*;

    fn default_opts(enable_tun: bool, assets_dir: Option<std::path::PathBuf>) -> RuntimeOpts {
        RuntimeOpts {
            mixed_port: 10808,
            api_port: 9090,
            api_secret: "test-secret".into(),
            enable_tun,
            assets_dir,
        }
    }

    fn all_8_nodes() -> Vec<ProxyNode> {
        let mut ws_headers = BTreeMap::new();
        ws_headers.insert("X-Custom".into(), "1".into());

        vec![
            ProxyNode::new(
                "vless-reality",
                "vless.example.com",
                443,
                NodeProtocolConfig::Vless {
                    uuid: "11111111-1111-1111-1111-111111111111".into(),
                    flow: Some("xtls-rprx-vision".into()),
                    encryption: Some("none".into()),
                    tls: TlsConfig {
                        enabled: true,
                        server_name: Some("www.microsoft.com".into()),
                        insecure: false,
                        alpn: vec!["h2".into()],
                        fingerprint: Some("chrome".into()),
                        reality: Some(RealityConfig {
                            public_key: "pub123".into(),
                            short_id: Some("abcd".into()),
                        }),
                    },
                    transport: TransportConfig::Tcp,
                },
            ),
            ProxyNode::new(
                "vmess-ws",
                "vmess.example.com",
                443,
                NodeProtocolConfig::Vmess {
                    uuid: "22222222-2222-2222-2222-222222222222".into(),
                    alter_id: 0,
                    security: "auto".into(),
                    tls: TlsConfig {
                        enabled: true,
                        server_name: Some("vmess.example.com".into()),
                        ..TlsConfig::default()
                    },
                    transport: TransportConfig::Ws {
                        path: "/ws".into(),
                        host: Some("cdn.vmess.example.com".into()),
                        headers: ws_headers,
                    },
                },
            ),
            ProxyNode::new(
                "trojan-grpc",
                "trojan.example.com",
                443,
                NodeProtocolConfig::Trojan {
                    password: "tpwd".into(),
                    tls: TlsConfig {
                        enabled: true,
                        server_name: Some("trojan.example.com".into()),
                        insecure: true,
                        ..TlsConfig::default()
                    },
                    transport: TransportConfig::Grpc {
                        service_name: "my.grpc".into(),
                    },
                },
            ),
            ProxyNode::new(
                "ss-node",
                "ss.example.com",
                8388,
                NodeProtocolConfig::Shadowsocks {
                    method: "aes-256-gcm".into(),
                    password: "spwd".into(),
                },
            ),
            ProxyNode::new(
                "hy2-node",
                "hy2.example.com",
                443,
                NodeProtocolConfig::Hysteria2 {
                    password: "hpwd".into(),
                    tls: TlsConfig {
                        enabled: true,
                        server_name: Some("hy2.example.com".into()),
                        ..TlsConfig::default()
                    },
                    obfs: Some("salamander".into()),
                    obfs_password: Some("opwd".into()),
                    up_mbps: Some(50),
                    down_mbps: Some(200),
                },
            ),
            ProxyNode::new(
                "tuic-node",
                "tuic.example.com",
                443,
                NodeProtocolConfig::Tuic {
                    uuid: "33333333-3333-3333-3333-333333333333".into(),
                    password: "tupwd".into(),
                    tls: TlsConfig {
                        enabled: true,
                        server_name: Some("tuic.example.com".into()),
                        alpn: vec!["h3".into()],
                        ..TlsConfig::default()
                    },
                    congestion_control: Some("bbr".into()),
                    udp_relay_mode: Some("native".into()),
                },
            ),
            ProxyNode::new(
                "socks-node",
                "socks.example.com",
                1080,
                NodeProtocolConfig::Socks {
                    username: Some("u".into()),
                    password: Some("p".into()),
                    version: Some("5".into()),
                },
            ),
            ProxyNode::new(
                "http-node",
                "http.example.com",
                8443,
                NodeProtocolConfig::Http {
                    username: Some("hu".into()),
                    password: Some("hp".into()),
                    tls: TlsConfig {
                        enabled: true,
                        server_name: Some("http.example.com".into()),
                        ..TlsConfig::default()
                    },
                },
            ),
        ]
    }

    #[test]
    fn compiles_all_8_protocols_and_transports() {
        let mut nodes = all_8_nodes();
        nodes.push(ProxyNode::new(
            "vless-hu",
            "hu.example.com",
            443,
            NodeProtocolConfig::Vless {
                uuid: "44444444-4444-4444-4444-444444444444".into(),
                flow: None,
                encryption: None,
                tls: TlsConfig {
                    enabled: true,
                    ..TlsConfig::default()
                },
                transport: TransportConfig::HttpUpgrade {
                    path: "/up".into(),
                    host: Some("hu.cdn".into()),
                },
            },
        ));
        nodes.push(ProxyNode::new(
            "vless-http",
            "h2.example.com",
            443,
            NodeProtocolConfig::Vless {
                uuid: "55555555-5555-5555-5555-555555555555".into(),
                flow: None,
                encryption: None,
                tls: TlsConfig {
                    enabled: true,
                    ..TlsConfig::default()
                },
                transport: TransportConfig::Http {
                    path: "/h2".into(),
                    host: Some("h2.cdn".into()),
                },
            },
        ));

        let selected = nodes[0].id.clone();
        let policy = RoutePolicy::default();
        let opts = default_opts(false, None);
        let (cfg, compat, skipped) =
            compile_singbox_config(&nodes, &selected, &policy, &opts).unwrap();

        assert_eq!(compat.len(), nodes.len());
        assert!(skipped.is_empty());
        assert_eq!(cfg["log"]["level"], "info");
        assert!(cfg["log"].get("disable_color").is_none());
        assert_eq!(
            cfg["experimental"]["clash_api"]["external_controller"],
            "127.0.0.1:9090"
        );
        assert_eq!(cfg["experimental"]["clash_api"]["secret"], "test-secret");
        assert_eq!(cfg["outbounds"][0]["type"], "selector");
        assert_eq!(cfg["outbounds"][0]["tag"], "proxy");
        assert_eq!(cfg["outbounds"][0]["default"], selected);

        let outbounds = cfg["outbounds"].as_array().unwrap();
        let by_tag = |name: &str| -> &Value {
            let id = &nodes.iter().find(|n| n.name == name).unwrap().id;
            outbounds.iter().find(|o| o["tag"] == *id).unwrap()
        };

        let vless = by_tag("vless-reality");
        assert_eq!(vless["type"], "vless");
        assert_eq!(vless["flow"], "xtls-rprx-vision");
        assert_eq!(vless["tls"]["utls"]["fingerprint"], "chrome");
        assert_eq!(vless["tls"]["reality"]["public_key"], "pub123");
        assert_eq!(vless["tls"]["reality"]["short_id"], "abcd");

        let vmess = by_tag("vmess-ws");
        assert_eq!(vmess["type"], "vmess");
        assert_eq!(vmess["transport"]["type"], "ws");
        assert_eq!(vmess["transport"]["headers"]["Host"], "cdn.vmess.example.com");
        assert_eq!(vmess["transport"]["headers"]["X-Custom"], "1");

        let trojan = by_tag("trojan-grpc");
        assert_eq!(trojan["type"], "trojan");
        assert_eq!(trojan["tls"]["insecure"], true);
        assert_eq!(trojan["transport"]["type"], "grpc");
        assert_eq!(trojan["transport"]["service_name"], "my.grpc");

        let ss = by_tag("ss-node");
        assert_eq!(ss["type"], "shadowsocks");
        assert_eq!(ss["method"], "aes-256-gcm");

        let hy2 = by_tag("hy2-node");
        assert_eq!(hy2["type"], "hysteria2");
        assert_eq!(hy2["obfs"]["type"], "salamander");
        assert_eq!(hy2["obfs"]["password"], "opwd");
        assert_eq!(hy2["up_mbps"], 50);
        assert_eq!(hy2["down_mbps"], 200);

        let tuic = by_tag("tuic-node");
        assert_eq!(tuic["type"], "tuic");
        assert_eq!(tuic["congestion_control"], "bbr");
        assert_eq!(tuic["udp_relay_mode"], "native");

        let socks = by_tag("socks-node");
        assert_eq!(socks["type"], "socks");
        assert_eq!(socks["version"], "5");
        assert_eq!(socks["username"], "u");

        let http = by_tag("http-node");
        assert_eq!(http["type"], "http");
        assert_eq!(http["tls"]["enabled"], true);

        let hu = by_tag("vless-hu");
        assert_eq!(hu["transport"]["type"], "httpupgrade");
        assert_eq!(hu["transport"]["host"], "hu.cdn");

        let h2 = by_tag("vless-http");
        assert_eq!(h2["transport"]["type"], "http");
        assert_eq!(h2["transport"]["host"], json!(["h2.cdn"]));

        assert_eq!(outbounds.last().unwrap()["type"], "direct");
        assert_eq!(outbounds.last().unwrap()["tag"], "direct");
    }

    #[test]
    fn xhttp_and_unsupported_transports_are_rejected_or_skipped() {
        let valid = ProxyNode::new(
            "ok",
            "ok.example.com",
            443,
            NodeProtocolConfig::Trojan {
                password: "pw".into(),
                tls: TlsConfig {
                    enabled: true,
                    ..TlsConfig::default()
                },
                transport: TransportConfig::Tcp,
            },
        );
        let xhttp = ProxyNode::new(
            "bad-xhttp",
            "x.example.com",
            443,
            NodeProtocolConfig::Vless {
                uuid: "uuid".into(),
                flow: None,
                encryption: None,
                tls: TlsConfig::default(),
                transport: TransportConfig::Xhttp {
                    path: "/x".into(),
                    host: None,
                    mode: None,
                },
            },
        );
        let kcp = ProxyNode::new(
            "bad-kcp",
            "k.example.com",
            443,
            NodeProtocolConfig::Vmess {
                uuid: "uuid".into(),
                alter_id: 0,
                security: "auto".into(),
                tls: TlsConfig::default(),
                transport: TransportConfig::Unsupported("kcp".into()),
            },
        );

        assert_eq!(
            check_node_support(&xhttp).unwrap_err(),
            "sing-box 不支持 xhttp 传输协议"
        );
        assert_eq!(
            check_node_support(&kcp).unwrap_err(),
            "sing-box 不支持传输协议: kcp"
        );

        let nodes = vec![valid.clone(), xhttp.clone(), kcp.clone()];
        let policy = RoutePolicy::default();
        let opts = default_opts(false, None);

        // Skipped cleanly when another valid node is selected.
        let (_cfg, compat, skipped) =
            compile_singbox_config(&nodes, &valid.id, &policy, &opts).unwrap();
        assert_eq!(compat, vec![valid.id.clone()]);
        assert_eq!(skipped.len(), 2);
        assert_eq!(skipped[0].0, xhttp.id);
        assert_eq!(skipped[1].0, kcp.id);

        // Explicitly selecting xhttp fails with UnsupportedNode.
        let err = compile_singbox_config(&nodes, &xhttp.id, &policy, &opts).unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::UnsupportedNode);

        // Selecting a nonexistent node also fails with UnsupportedNode.
        let err = compile_singbox_config(&nodes, "does-not-exist", &policy, &opts).unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::UnsupportedNode);
    }

    #[test]
    fn smart_vs_global_and_local_srs_and_tun_modes() {
        let node = all_8_nodes().into_iter().next().unwrap();
        let dir = tempdir().unwrap();

        // Smart mode with missing .srs files must NOT emit remote download_detour or rule_set.
        let policy_smart = RoutePolicy {
            mode: RoutingMode::Smart,
            enable_ipv6: false,
            control_plane_domains: vec!["api.example.com".into()],
            extra_direct_domains: vec!["direct.local".into()],
            extra_direct_cidrs: vec!["10.10.0.0/16".into()],
            extra_proxy_domains: vec!["proxy.dev".into()],
            extra_proxy_cidrs: vec!["198.51.100.0/24".into()],
        };
        let (cfg_missing, _, _) = compile_singbox_config(
            std::slice::from_ref(&node),
            &node.id,
            &policy_smart,
            &default_opts(false, Some(dir.path().to_path_buf())),
        )
        .unwrap();
        let raw_missing = serde_json::to_string(&cfg_missing).unwrap();
        assert!(!raw_missing.contains("download_detour"));
        assert!(cfg_missing["route"].get("rule_set").is_none());
        assert_eq!(cfg_missing["dns"]["strategy"], "ipv4_only");
        assert_eq!(cfg_missing["inbounds"].as_array().unwrap().len(), 1);

        // Create local .srs files and enable IPv6 + TUN.
        fs::write(dir.path().join("geosite-cn.srs"), b"fake-geosite").unwrap();
        fs::write(dir.path().join("geoip-cn.srs"), b"fake-geoip").unwrap();
        let policy_tun = RoutePolicy {
            enable_ipv6: true,
            ..policy_smart.clone()
        };
        let (cfg_smart_srs, _, _) = compile_singbox_config(
            std::slice::from_ref(&node),
            &node.id,
            &policy_tun,
            &default_opts(true, Some(dir.path().to_path_buf())),
        )
        .unwrap();
        assert_eq!(cfg_smart_srs["dns"]["strategy"], "prefer_ipv4");
        assert_eq!(cfg_smart_srs["dns"]["servers"][0]["server"], "8.8.8.8");
        assert!(cfg_smart_srs["route"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["protocol"] == "quic" && r["action"] == "reject"));
        assert_eq!(cfg_smart_srs["inbounds"].as_array().unwrap().len(), 2);
        assert_eq!(cfg_smart_srs["inbounds"][1]["type"], "tun");
        assert_eq!(
            cfg_smart_srs["inbounds"][1]["address"],
            json!(["172.19.0.1/30", "fdfe:dcba:9876::1/126"])
        );
        let rule_sets = cfg_smart_srs["route"]["rule_set"].as_array().unwrap();
        assert_eq!(rule_sets.len(), 2);
        assert_eq!(rule_sets[0]["type"], "local");
        assert_eq!(rule_sets[0]["tag"], "geosite-cn");
        assert_eq!(rule_sets[1]["tag"], "geoip-cn");
        assert!(cfg_smart_srs["dns"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["rule_set"] == "geosite-cn" && r["server"] == "local"));

        // Global mode ignores local .srs files even when present.
        let policy_global = RoutePolicy {
            mode: RoutingMode::Global,
            ..policy_smart
        };
        let (cfg_global, _, _) = compile_singbox_config(
            &[node.clone()],
            &node.id,
            &policy_global,
            &default_opts(false, Some(dir.path().to_path_buf())),
        )
        .unwrap();
        assert!(cfg_global["route"].get("rule_set").is_none());
        assert!(!cfg_global["dns"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.get("rule_set").is_some()));
    }

    #[test]
    fn deduplicates_duplicate_node_ids_in_outbounds_and_selector() {
        let node = ProxyNode::new(
            "dup-node",
            "dup.example.com",
            443,
            NodeProtocolConfig::Shadowsocks {
                method: "aes-256-gcm".into(),
                password: "pwd".into(),
            },
        );
        let (cfg, compat, skipped) = compile_singbox_config(
            &[node.clone(), node.clone()],
            &node.id,
            &RoutePolicy::default(),
            &default_opts(false, None),
        )
        .unwrap();

        assert_eq!(compat.len(), 1);
        assert!(skipped.is_empty());
        assert_eq!(
            cfg["outbounds"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|o| o["tag"] == node.id)
                .count(),
            1
        );
        assert_eq!(
            cfg["outbounds"][0]["outbounds"].as_array().unwrap().len(),
            1
        );
    }
}
