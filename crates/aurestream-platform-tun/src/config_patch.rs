//! Pure config.json rewrites used by TUN start paths (Windows / macOS / Linux).
//! Kept free of OS `cfg` so unit tests run on every host CI.
//!
//! Without binding proxy/direct dials to the physical NIC, Xray's own connection
//! to the node server is captured by TUN → loops back →
//! `websocket: failed to dial … io: read/write on closed pipe`, and Google/YouTube die.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use ipnet::IpNet;

/// Rewrite `config.json` so TUN outbounds leave via the physical interface `iface`.
///
/// - TUN inbound: `autoOutboundsInterface` = iface (not `"auto"`)
/// - Every dialing outbound (proxy / freedom / …): `streamSettings.sockopt.interface`
/// - TUN routes: exclude every resolved proxy-server IP so the kernel can use
///   the original physical-interface default route for the proxy connection
///
/// Returns `Ok(true)` when the file was modified.
pub fn patch_tun_config_outbounds_interface(
    config_path: &str,
    iface: &str,
) -> Result<bool, String> {
    let iface = iface.trim();
    if iface.is_empty() {
        return Err("empty interface name".into());
    }

    let raw = std::fs::read_to_string(config_path)
        .map_err(|e| format!("read config {}: {}", config_path, e))?;
    let mut v: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse config {}: {}", config_path, e))?;

    let mut changed = false;

    let (server, port) = first_proxy_server_endpoint(&v)
        .ok_or_else(|| "proxy server endpoint is missing from config".to_string())?;
    let server_ips = resolve_server_ips(&server, port)?;
    log::info!(
        "[tun] proxy endpoint bypass server={server}:{port} resolved={}",
        server_ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );

    if let Some(inbounds) = v.get_mut("inbounds").and_then(|x| x.as_array_mut()) {
        for inb in inbounds.iter_mut() {
            if inb.get("protocol").and_then(|p| p.as_str()) != Some("tun") {
                continue;
            }
            let settings = inb
                .as_object_mut()
                .ok_or_else(|| "tun inbound is not an object".to_string())?
                .entry("settings")
                .or_insert_with(|| serde_json::json!({}));
            let obj = settings
                .as_object_mut()
                .ok_or_else(|| "tun settings is not an object".to_string())?;
            let prev = obj
                .get("autoOutboundsInterface")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if prev != iface {
                obj.insert(
                    "autoOutboundsInterface".into(),
                    serde_json::Value::String(iface.to_string()),
                );
                changed = true;
            }
            if exclude_ips_from_tun_routes(obj, &server_ips)? {
                changed = true;
            }
        }
    }

    // Bind every dialing outbound to the physical NIC. The DNS outbound's
    // `direct` action dials non-address queries (such as SRV) itself, so it must
    // bypass TUN too; otherwise those packets loop back into DNS capture.
    if let Some(outbounds) = v.get_mut("outbounds").and_then(|x| x.as_array_mut()) {
        for ob in outbounds.iter_mut() {
            let proto = ob.get("protocol").and_then(|p| p.as_str()).unwrap_or("");
            if matches!(proto, "blackhole" | "dokodemo-door") {
                continue;
            }
            let obj = match ob.as_object_mut() {
                Some(o) => o,
                None => continue,
            };
            let stream = obj
                .entry("streamSettings")
                .or_insert_with(|| serde_json::json!({}));
            let stream_obj = match stream.as_object_mut() {
                Some(o) => o,
                None => continue,
            };
            let sockopt = stream_obj
                .entry("sockopt")
                .or_insert_with(|| serde_json::json!({}));
            let sockopt_obj = match sockopt.as_object_mut() {
                Some(o) => o,
                None => continue,
            };
            let prev = sockopt_obj
                .get("interface")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if prev != iface {
                sockopt_obj.insert(
                    "interface".into(),
                    serde_json::Value::String(iface.to_string()),
                );
                changed = true;
            }
        }
    }

    // Also force the proxy server endpoint itself to `direct` so any packet that
    // still enters TUN toward the node IP is not sent back into the proxy chain.
    if let Some(rules) = v
        .pointer_mut("/routing/rules")
        .and_then(|r| r.as_array_mut())
    {
        if ensure_server_direct_rule(rules, &server) {
            changed = true;
        }
        for ip in &server_ips {
            if ensure_server_direct_rule(rules, &ip.to_string()) {
                changed = true;
            }
        }
    }

    if changed {
        let out = serde_json::to_vec_pretty(&v).map_err(|e| format!("serialize config: {}", e))?;
        std::fs::write(config_path, out)
            .map_err(|e| format!("write config {}: {}", config_path, e))?;
    }
    Ok(changed)
}

/// Parse the local Xray readiness port from a config JSON string.
///
/// Prefers `metrics.listen` (`"127.0.0.1:PORT"`), falling back to a legacy
/// `inbounds[tag=="api"].port`.
pub(crate) fn parse_metrics_or_api_port(raw: &str) -> Option<u16> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    if let Some(listen) = v
        .get("metrics")
        .and_then(|m| m.get("listen"))
        .and_then(|l| l.as_str())
    {
        if let Some((_, port_str)) = listen.rsplit_once(':') {
            if let Ok(port) = port_str.parse::<u16>() {
                if port > 0 {
                    return Some(port);
                }
            }
        }
    }
    if let Some(arr) = v.get("inbounds").and_then(|x| x.as_array()) {
        for ib in arr {
            if ib.get("tag").and_then(|t| t.as_str()) == Some("api") {
                if let Some(port) = ib
                    .get("port")
                    .and_then(|p| p.as_u64())
                    .and_then(|p| u16::try_from(p).ok())
                {
                    if port > 0 {
                        return Some(port);
                    }
                }
            }
        }
    }
    None
}

fn read_addr_port(obj: &serde_json::Value) -> Option<(String, u16)> {
    let addr = obj
        .get("address")
        .or_else(|| obj.get("addr"))
        .and_then(|a| a.as_str())?
        .trim();
    if addr.is_empty() {
        return None;
    }
    let port = obj
        .get("port")
        .and_then(|p| p.as_u64())
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(443);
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

fn first_proxy_server_endpoint(cfg: &serde_json::Value) -> Option<(String, u16)> {
    let outs = cfg.get("outbounds")?.as_array()?;
    for ob in outs {
        let proto = ob.get("protocol").and_then(|p| p.as_str()).unwrap_or("");
        if !matches!(
            proto,
            "vless"
                | "vmess"
                | "trojan"
                | "shadowsocks"
                | "socks"
                | "hysteria"
                | "hysteria2"
                | "wireguard"
        ) {
            continue;
        }
        let settings = ob.get("settings")?;
        // 1. Flat address/port (libXray convertShareLinksToXrayJson format)
        if let Some(ep) = read_addr_port(settings) {
            return Some(ep);
        }
        // 2. vnext[0] (VLESS/VMess)
        if let Some(first) = settings.get("vnext").and_then(|x| x.get(0)) {
            if let Some(ep) = read_addr_port(first) {
                return Some(ep);
            }
        }
        // 3. servers[0] (Trojan/Shadowsocks/SOCKS)
        if let Some(first) = settings.get("servers").and_then(|x| x.get(0)) {
            if let Some(ep) = read_addr_port(first) {
                return Some(ep);
            }
        }
        // 4. peers[0].endpoint (WireGuard: "host:port" or "[ipv6]:port")
        if let Some(endpoint) = settings
            .get("peers")
            .and_then(|x| x.get(0))
            .and_then(|p| p.get("endpoint"))
            .and_then(|e| e.as_str())
        {
            if let Some(ep) = split_host_port(endpoint) {
                return Some(ep);
            }
        }
    }
    None
}

const FALLBACK_DNS_SERVERS: &[&str] = &[
    "223.5.5.5:53",
    "119.29.29.29:53",
    "114.114.114.114:53",
    "8.8.8.8:53",
    "1.1.1.1:53",
];

fn is_fake_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 198 && (b == 18 || b == 19)
        }
        IpAddr::V6(_) => false,
    }
}

fn resolve_server_ips(server: &str, port: u16) -> Result<Vec<IpAddr>, String> {
    if let Ok(ip) = server.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }

    let mut last_err = None;
    for _ in 0..2 {
        match (server, port).to_socket_addrs() {
            Ok(addrs) => {
                let mut ips: Vec<IpAddr> = addrs
                    .map(|addr| addr.ip())
                    .filter(|ip| !is_fake_ip(*ip))
                    .collect();
                ips.sort_unstable();
                ips.dedup();
                if !ips.is_empty() {
                    return Ok(ips);
                }
                last_err = Some("no usable IP addresses".to_string());
            }
            Err(e) => {
                last_err = Some(e.to_string());
            }
        }
    }

    let sys_err = last_err.unwrap_or_else(|| "no IP addresses".to_string());
    log::warn!(
        "[tun] system DNS lookup failed for {server}:{port} ({sys_err}); falling back to direct UDP DNS"
    );

    if let Some(ips) = resolve_via_fallback_dns(server, FALLBACK_DNS_SERVERS) {
        return Ok(ips);
    }

    Err(format!("resolve proxy server {server}:{port}: {sys_err}"))
}

fn resolve_via_fallback_dns(domain: &str, servers: &[&str]) -> Option<Vec<IpAddr>> {
    let mut buf = [0u8; 512];
    for (idx, server) in servers.iter().enumerate() {
        for (q_idx, qtype) in [1u16, 28u16].into_iter().enumerate() {
            // Bind a fresh connected UDP socket per query so a late reply from
            // a previously timed-out server/query cannot pollute this lookup.
            let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
                return None;
            };
            let _ = socket.set_read_timeout(Some(Duration::from_millis(1500)));
            let _ = socket.set_write_timeout(Some(Duration::from_millis(1500)));
            if socket.connect(server).is_err() {
                break;
            }
            let query_id = 0x5A3Cu16
                .wrapping_add((idx as u16) * 2)
                .wrapping_add(q_idx as u16);
            let query = build_dns_query(domain, qtype, query_id)?;
            if socket.send(&query).is_err() {
                break;
            }
            let Ok(len) = socket.recv(&mut buf) else {
                break;
            };
            let mut ips: Vec<IpAddr> = parse_dns_response(&buf[..len], query_id)
                .into_iter()
                .filter(|ip| !is_fake_ip(*ip))
                .collect();
            ips.sort_unstable();
            ips.dedup();
            if !ips.is_empty() {
                log::info!(
                    "[tun] fallback DNS {server} resolved {domain} -> {}",
                    ips.iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                );
                return Some(ips);
            }
        }
    }
    None
}

/// Build a standard RFC 1035 UDP DNS query without EDNS0 extensions.
fn build_dns_query(domain: &str, qtype: u16, id: u16) -> Option<Vec<u8>> {
    let trimmed = domain.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }

    let mut packet = Vec::with_capacity(trimmed.len() + 18);
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&0x0100u16.to_be_bytes()); // standard query, RD=1
    packet.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    packet.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
    packet.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    packet.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT=0

    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.push(0); // root label
    packet.extend_from_slice(&qtype.to_be_bytes());
    packet.extend_from_slice(&1u16.to_be_bytes()); // QCLASS=IN
    Some(packet)
}

fn skip_dns_name(packet: &[u8], mut offset: usize) -> Option<usize> {
    let mut jumped = false;
    let mut jumps = 0;
    let mut next_offset = offset;
    while offset < packet.len() {
        let len = packet[offset];
        if len == 0 {
            if !jumped {
                next_offset = offset + 1;
            }
            return Some(next_offset);
        }
        if (len & 0xC0) == 0xC0 {
            if offset + 1 >= packet.len() {
                return None;
            }
            if !jumped {
                next_offset = offset + 2;
                jumped = true;
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (packet[offset + 1] as usize);
            if ptr >= packet.len() {
                return None;
            }
            offset = ptr;
            jumps += 1;
            if jumps > 32 {
                return None;
            }
            continue;
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        let step = 1 + (len as usize);
        if offset + step > packet.len() {
            return None;
        }
        offset += step;
        if !jumped {
            next_offset = offset;
        }
    }
    None
}

fn parse_dns_response(packet: &[u8], expected_id: u16) -> Vec<IpAddr> {
    if packet.len() < 12 {
        return Vec::new();
    }
    let id = u16::from_be_bytes([packet[0], packet[1]]);
    if id != expected_id {
        return Vec::new();
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    let is_response = (flags & 0x8000) != 0;
    let rcode = flags & 0x000F;
    if !is_response || rcode != 0 {
        return Vec::new();
    }

    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let ancount = u16::from_be_bytes([packet[6], packet[7]]) as usize;

    let mut offset = 12;
    for _ in 0..qdcount {
        let Some(next) = skip_dns_name(packet, offset) else {
            return Vec::new();
        };
        offset = next + 4; // QTYPE + QCLASS
        if offset > packet.len() {
            return Vec::new();
        }
    }

    let mut ips = Vec::new();
    for _ in 0..ancount {
        let Some(next) = skip_dns_name(packet, offset) else {
            break;
        };
        offset = next;
        if offset + 10 > packet.len() {
            break;
        }
        let rtype = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let rclass = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]);
        let rdlength = u16::from_be_bytes([packet[offset + 8], packet[offset + 9]]) as usize;
        offset += 10;
        if offset + rdlength > packet.len() {
            break;
        }
        if rclass == 1 && rtype == 1 && rdlength == 4 {
            ips.push(IpAddr::V4(Ipv4Addr::new(
                packet[offset],
                packet[offset + 1],
                packet[offset + 2],
                packet[offset + 3],
            )));
        } else if rclass == 1 && rtype == 28 && rdlength == 16 {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&packet[offset..offset + 16]);
            ips.push(IpAddr::V6(Ipv6Addr::from(octets)));
        }
        offset += rdlength;
    }
    ips
}

fn exclude_ips_from_tun_routes(
    tun_settings: &mut serde_json::Map<String, serde_json::Value>,
    excluded_ips: &[IpAddr],
) -> Result<bool, String> {
    let Some(routes) = tun_settings
        .get_mut("autoSystemRoutingTable")
        .and_then(|value| value.as_array_mut())
    else {
        return Err("tun autoSystemRoutingTable is missing".into());
    };

    let original = routes.clone();
    let mut networks = Vec::with_capacity(routes.len());
    for route in routes.iter() {
        let route = route
            .as_str()
            .ok_or_else(|| "tun autoSystemRoutingTable contains a non-string route".to_string())?;
        networks.push(
            route
                .parse::<IpNet>()
                .map_err(|e| format!("invalid TUN route CIDR {route}: {e}"))?,
        );
    }

    for excluded in excluded_ips {
        networks = networks
            .into_iter()
            .flat_map(|network| exclude_ip_from_network(network, *excluded))
            .collect();
    }

    *routes = networks
        .into_iter()
        .map(|network| serde_json::Value::String(network.to_string()))
        .collect();
    Ok(*routes != original)
}

fn exclude_ip_from_network(network: IpNet, address: IpAddr) -> Vec<IpNet> {
    if !network.contains(&address) {
        return vec![network];
    }
    if network.prefix_len() == network.max_prefix_len() {
        return Vec::new();
    }

    let mut children = network
        .subnets(network.prefix_len() + 1)
        .expect("one-bit CIDR split is always valid");
    let first = children.next().expect("CIDR split returns two children");
    let second = children.next().expect("CIDR split returns two children");
    let (containing, sibling) = if first.contains(&address) {
        (first, second)
    } else {
        (second, first)
    };
    let mut result = exclude_ip_from_network(containing, address);
    result.push(sibling);
    result
}

fn ensure_server_direct_rule(rules: &mut Vec<serde_json::Value>, server: &str) -> bool {
    let server = server.trim();
    if server.is_empty() {
        return false;
    }
    let is_ip = server.parse::<std::net::IpAddr>().is_ok();
    // Already present?
    for r in rules.iter() {
        if r.get("outboundTag").and_then(|t| t.as_str()) != Some("direct") {
            continue;
        }
        if is_ip {
            if let Some(ips) = r.get("ip").and_then(|x| x.as_array()) {
                if ips.iter().any(|x| x.as_str() == Some(server)) {
                    return false;
                }
            }
        } else if let Some(domains) = r.get("domain").and_then(|x| x.as_array()) {
            let full = format!("full:{server}");
            if domains
                .iter()
                .any(|x| x.as_str() == Some(server) || x.as_str() == Some(full.as_str()))
            {
                return false;
            }
        }
    }

    let rule = if is_ip {
        serde_json::json!({
            "type": "field",
            "ip": [server],
            "outboundTag": "direct"
        })
    } else {
        serde_json::json!({
            "type": "field",
            "domain": [format!("full:{server}")],
            "outboundTag": "direct"
        })
    };
    // Insert near the front (after api/dns tags if any) so it wins before catch-all proxy.
    let insert_at = rules
        .iter()
        .position(|r| {
            r.get("network").is_some()
                || r.get("domain")
                    .and_then(|d| d.as_array())
                    .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("geosite:cn")))
                || r.get("ip")
                    .and_then(|d| d.as_array())
                    .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("geoip:cn")))
        })
        .unwrap_or(rules.len());
    rules.insert(insert_at.min(rules.len()), rule);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn patch_sets_auto_outbounds_and_all_dial_sockopt_plus_server_direct() {
        let dir = std::env::temp_dir().join(format!(
            "aurestream-outbound-if-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.json");
        let cfg = serde_json::json!({
            "inbounds": [{
                "protocol": "tun",
                "settings": {
                    "autoOutboundsInterface": "auto",
                    "autoSystemRoutingTable": ["0.0.0.0/0"],
                    "gateway": ["198.18.0.1/30"]
                }
            }],
            "outbounds": [
                {
                    "tag": "proxy",
                    "protocol": "vless",
                    "settings": { "vnext": [{ "address": "1.2.3.4", "port": 443 }] }
                },
                { "tag": "direct", "protocol": "freedom", "settings": {} },
                { "tag": "dns-out", "protocol": "dns", "settings": {"rules": [{"action": "direct"}]} },
                { "tag": "block", "protocol": "blackhole" }
            ],
            "routing": {
                "rules": [
                    { "type": "field", "network": "tcp,udp", "outboundTag": "proxy" }
                ]
            }
        });
        {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(cfg.to_string().as_bytes()).unwrap();
        }

        let changed = patch_tun_config_outbounds_interface(path.to_str().unwrap(), "en0").unwrap();
        assert!(changed);

        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            parsed["inbounds"][0]["settings"]["autoOutboundsInterface"],
            "en0"
        );
        assert_eq!(
            parsed["outbounds"][0]["streamSettings"]["sockopt"]["interface"],
            "en0"
        );
        assert_eq!(
            parsed["outbounds"][1]["streamSettings"]["sockopt"]["interface"],
            "en0"
        );
        assert_eq!(
            parsed["outbounds"][2]["streamSettings"]["sockopt"]["interface"],
            "en0",
            "DNS direct action must bypass the TUN interface"
        );
        assert!(parsed["outbounds"][3].get("streamSettings").is_none());

        let tun_routes = parsed["inbounds"][0]["settings"]["autoSystemRoutingTable"]
            .as_array()
            .unwrap();
        assert!(
            !routes_contain(tun_routes, "1.2.3.4".parse().unwrap()),
            "proxy server must bypass every TUN route: {tun_routes:?}"
        );
        assert!(
            routes_contain(tun_routes, "1.2.3.5".parse().unwrap()),
            "neighboring Internet addresses must remain captured: {tun_routes:?}"
        );
        assert!(
            routes_contain(tun_routes, "8.8.8.8".parse().unwrap()),
            "unrelated Internet addresses must remain captured: {tun_routes:?}"
        );

        let rules = parsed["routing"]["rules"].as_array().unwrap();
        assert!(
            rules.iter().any(|r| {
                r.get("outboundTag").and_then(|t| t.as_str()) == Some("direct")
                    && r.get("ip")
                        .and_then(|a| a.as_array())
                        .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("1.2.3.4")))
            }),
            "server IP must be forced direct: {rules:?}"
        );

        let changed2 = patch_tun_config_outbounds_interface(path.to_str().unwrap(), "en0").unwrap();
        assert!(!changed2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cidr_exclusion_is_exact_for_ipv4_and_ipv6() {
        let ipv4 = "0.0.0.0/0".parse::<IpNet>().unwrap();
        let ipv4_routes = exclude_ip_from_network(ipv4, "173.245.58.61".parse().unwrap());
        assert!(!ipv4_routes
            .iter()
            .any(|route| route.contains(&"173.245.58.61".parse::<IpAddr>().unwrap())));
        assert!(ipv4_routes
            .iter()
            .any(|route| route.contains(&"173.245.58.60".parse::<IpAddr>().unwrap())));
        assert!(ipv4_routes
            .iter()
            .any(|route| route.contains(&"173.245.58.62".parse::<IpAddr>().unwrap())));

        let ipv6 = "::/0".parse::<IpNet>().unwrap();
        let ipv6_routes = exclude_ip_from_network(ipv6, "2606:4700:4700::1111".parse().unwrap());
        assert!(!ipv6_routes
            .iter()
            .any(|route| route.contains(&"2606:4700:4700::1111".parse::<IpAddr>().unwrap())));
        assert!(ipv6_routes
            .iter()
            .any(|route| route.contains(&"2606:4700:4700::1112".parse::<IpAddr>().unwrap())));
    }

    #[test]
    fn domain_endpoint_resolves_before_tun_routes_are_patched() {
        let resolved = resolve_server_ips("localhost", 443).unwrap();
        assert!(!resolved.is_empty());

        let mut settings = serde_json::json!({
            "autoSystemRoutingTable": ["0.0.0.0/0", "::/0"]
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(exclude_ips_from_tun_routes(&mut settings, &resolved).unwrap());
        let routes = settings["autoSystemRoutingTable"].as_array().unwrap();
        for address in resolved {
            assert!(
                !routes_contain(routes, address),
                "resolved proxy address {address} must bypass TUN: {routes:?}"
            );
        }
    }

    #[test]
    fn patch_supports_libxray_flat_vless_xhttp_outbound() {
        let dir = std::env::temp_dir().join(format!(
            "aurestream-outbound-flat-vless-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("config.json");
        let cfg = serde_json::json!({
            "inbounds": [{
                "protocol": "tun",
                "settings": {
                    "autoOutboundsInterface": "auto",
                    "autoSystemRoutingTable": ["0.0.0.0/0"],
                    "gateway": ["198.18.0.1/30"]
                }
            }],
            "outbounds": [
                {
                    "tag": "proxy",
                    "protocol": "vless",
                    "settings": {
                        "address": "203.0.113.10",
                        "port": 443,
                        "id": "11111111-1111-1111-1111-111111111111",
                        "encryption": "none"
                    },
                    "streamSettings": {
                        "network": "xhttp",
                        "security": "reality",
                        "xhttpSettings": { "path": "/xhttp", "mode": "auto" }
                    }
                },
                { "tag": "direct", "protocol": "freedom", "settings": {} }
            ],
            "routing": {
                "rules": [
                    { "type": "field", "network": "tcp,udp", "outboundTag": "proxy" }
                ]
            }
        });
        std::fs::write(&path, cfg.to_string()).unwrap();

        let changed = patch_tun_config_outbounds_interface(path.to_str().unwrap(), "en0").unwrap();
        assert!(changed);

        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            parsed["outbounds"][0]["streamSettings"]["sockopt"]["interface"],
            "en0"
        );
        let tun_routes = parsed["inbounds"][0]["settings"]["autoSystemRoutingTable"]
            .as_array()
            .unwrap();
        assert!(
            !routes_contain(tun_routes, "203.0.113.10".parse().unwrap()),
            "flat vless proxy server IP must bypass TUN: {tun_routes:?}"
        );
        assert!(routes_contain(tun_routes, "203.0.113.11".parse().unwrap()));

        let rules = parsed["routing"]["rules"].as_array().unwrap();
        assert!(rules.iter().any(|r| {
            r.get("outboundTag").and_then(|t| t.as_str()) == Some("direct")
                && r.get("ip")
                    .and_then(|a| a.as_array())
                    .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("203.0.113.10")))
        }));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_proxy_server_endpoint_supports_wireguard_and_socks() {
        let wg = serde_json::json!({
            "outbounds": [{
                "tag": "proxy",
                "protocol": "wireguard",
                "settings": { "peers": [{ "endpoint": "[2001:db8::1]:51820" }] }
            }]
        });
        assert_eq!(
            first_proxy_server_endpoint(&wg),
            Some(("2001:db8::1".to_string(), 51820))
        );

        let socks = serde_json::json!({
            "outbounds": [{
                "tag": "proxy",
                "protocol": "socks",
                "settings": { "address": "198.51.100.2", "port": 1080 }
            }]
        });
        assert_eq!(
            first_proxy_server_endpoint(&socks),
            Some(("198.51.100.2".to_string(), 1080))
        );
    }

    #[test]
    fn parse_metrics_or_api_port_prefers_metrics_listen_with_api_fallback() {
        let metrics_cfg = r#"{"metrics":{"tag":"metrics_out","listen":"127.0.0.1:18990"},"inbounds":[{"tag":"api","port":10809}]}"#;
        assert_eq!(parse_metrics_or_api_port(metrics_cfg), Some(18990));

        let legacy_api = r#"{"inbounds":[{"tag":"api","port":10810}]}"#;
        assert_eq!(parse_metrics_or_api_port(legacy_api), Some(10810));

        assert_eq!(parse_metrics_or_api_port("{}"), None);
    }

    #[test]
    fn dns_query_and_cname_a_response_roundtrip() {
        let query = build_dns_query("us02.entry.example.com", 1, 0x1234).unwrap();
        assert_eq!(&query[0..2], &[0x12, 0x34]);
        assert_eq!(&query[2..4], &[0x01, 0x00]); // RD=1
        assert_eq!(&query[4..6], &[0x00, 0x01]); // QDCOUNT=1
        assert_eq!(&query[10..12], &[0x00, 0x00]); // ARCOUNT=0 (no EDNS)

        // Build a synthetic response with 1 CNAME + 1 A record using name compression.
        let mut resp = Vec::new();
        resp.extend_from_slice(&[0x12, 0x34]); // ID
        resp.extend_from_slice(&[0x81, 0x80]); // QR=1, RD=1, RA=1, NOERROR
        resp.extend_from_slice(&[0x00, 0x01]); // QDCOUNT=1
        resp.extend_from_slice(&[0x00, 0x02]); // ANCOUNT=2
        resp.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // NSCOUNT=0, ARCOUNT=0
        resp.extend_from_slice(&query[12..]); // Question section

        // Answer 1: CNAME -> target.example.com
        resp.extend_from_slice(&[0xC0, 0x0C]); // pointer to question name
        resp.extend_from_slice(&[0x00, 0x05]); // TYPE=CNAME
        resp.extend_from_slice(&[0x00, 0x01]); // CLASS=IN
        resp.extend_from_slice(&[0x00, 0x00, 0x01, 0x2C]); // TTL=300
        let cname_rdata: &[u8] = &[6, b't', b'a', b'r', b'g', b'e', b't', 0xC0, 0x17];
        resp.extend_from_slice(&(cname_rdata.len() as u16).to_be_bytes());
        let cname_offset = resp.len();
        resp.extend_from_slice(cname_rdata);

        // Answer 2: A -> 14.23.28.111
        resp.extend_from_slice(&[0xC0, cname_offset as u8]); // pointer to CNAME target
        resp.extend_from_slice(&[0x00, 0x01]); // TYPE=A
        resp.extend_from_slice(&[0x00, 0x01]); // CLASS=IN
        resp.extend_from_slice(&[0x00, 0x00, 0x01, 0x2C]); // TTL=300
        resp.extend_from_slice(&[0x00, 0x04]); // RDLENGTH=4
        resp.extend_from_slice(&[14, 23, 28, 111]);

        let ips = parse_dns_response(&resp, 0x1234);
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(14, 23, 28, 111))]);
        assert!(parse_dns_response(&resp, 0x9999).is_empty());
    }

    #[test]
    fn fallback_dns_resolves_via_local_udp_server() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let addr = server.local_addr().unwrap().to_string();

        let handle = std::thread::spawn(move || {
            let mut req = [0u8; 512];
            let (len, peer) = server.recv_from(&mut req).unwrap();
            let mut resp = Vec::new();
            resp.extend_from_slice(&req[0..2]); // echo query ID
            resp.extend_from_slice(&[0x81, 0x80]); // response, NOERROR
            resp.extend_from_slice(&[0x00, 0x01]); // QDCOUNT=1
            resp.extend_from_slice(&[0x00, 0x01]); // ANCOUNT=1
            resp.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
            resp.extend_from_slice(&req[12..len]); // question
            resp.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
            resp.extend_from_slice(&[0x00, 0x00, 0x00, 0x3C, 0x00, 0x04]);
            resp.extend_from_slice(&[203, 0, 113, 42]);
            server.send_to(&resp, peer).unwrap();
        });

        let ips = resolve_via_fallback_dns("proxy.example.com", &[addr.as_str()]).unwrap();
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42))]);
        handle.join().unwrap();
    }

    #[test]
    fn fallback_dns_isolates_sockets_after_timeout() {
        let slow = UdpSocket::bind("127.0.0.1:0").unwrap();
        slow.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let slow_addr = slow.local_addr().unwrap().to_string();

        let fast = UdpSocket::bind("127.0.0.1:0").unwrap();
        fast.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let fast_addr = fast.local_addr().unwrap().to_string();

        let slow_handle = std::thread::spawn(move || {
            let mut req = [0u8; 512];
            let (len, peer) = slow.recv_from(&mut req).unwrap();
            std::thread::sleep(Duration::from_millis(1650));
            let mut resp = Vec::new();
            resp.extend_from_slice(&req[0..2]);
            resp.extend_from_slice(&[0x81, 0x80, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00]);
            resp.extend_from_slice(&req[12..len]);
            resp.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
            resp.extend_from_slice(&[0x00, 0x00, 0x00, 0x3C, 0x00, 0x04]);
            resp.extend_from_slice(&[198, 51, 100, 9]);
            let _ = slow.send_to(&resp, peer);
        });

        let fast_handle = std::thread::spawn(move || {
            let mut req = [0u8; 512];
            let (len, peer) = fast.recv_from(&mut req).unwrap();
            let mut resp = Vec::new();
            resp.extend_from_slice(&req[0..2]);
            resp.extend_from_slice(&[0x81, 0x80, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00]);
            resp.extend_from_slice(&req[12..len]);
            resp.extend_from_slice(&[0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01]);
            resp.extend_from_slice(&[0x00, 0x00, 0x00, 0x3C, 0x00, 0x04]);
            resp.extend_from_slice(&[203, 0, 113, 77]);
            fast.send_to(&resp, peer).unwrap();
        });

        let ips = resolve_via_fallback_dns(
            "proxy.example.com",
            &[slow_addr.as_str(), fast_addr.as_str()],
        )
        .unwrap();
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(203, 0, 113, 77))]);
        slow_handle.join().unwrap();
        fast_handle.join().unwrap();
    }

    fn routes_contain(routes: &[serde_json::Value], address: IpAddr) -> bool {
        routes.iter().any(|route| {
            route
                .as_str()
                .and_then(|route| route.parse::<IpNet>().ok())
                .is_some_and(|route| route.contains(&address))
        })
    }
}
