mod base64_util;
mod common;
mod parsers;

use aurestream_model::ProxyNode;
use serde::{Deserialize, Serialize};

use crate::base64_util::maybe_decode_subscription_payload;
use crate::common::{extract_scheme, split_uri};

/// Warning emitted when a single subscription line cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseWarning {
    pub line: usize,
    pub scheme: Option<String>,
    pub reason: String,
}

/// Result of parsing a full subscription payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseSubscriptionResult {
    pub nodes: Vec<ProxyNode>,
    pub warnings: Vec<ParseWarning>,
}

/// Parse a raw subscription payload (Base64-encoded or newline-separated URIs).
///
/// Blank lines and `#` comment lines are skipped silently. Unsupported schemes
/// or malformed entries emit a [`ParseWarning`] without aborting remaining lines.
pub fn parse_subscription(raw: &str) -> ParseSubscriptionResult {
    let payload = maybe_decode_subscription_payload(raw);
    let mut result = ParseSubscriptionResult::default();

    for (idx, raw_line) in payload.lines().enumerate() {
        let line = raw_line.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        match parse_node_uri(line) {
            Ok(node) => result.nodes.push(node),
            Err(reason) => result.warnings.push(ParseWarning {
                line: idx + 1,
                scheme: extract_scheme(line),
                reason,
            }),
        }
    }

    result
}

/// Parse a single proxy share link URI into a kernel-neutral [`ProxyNode`].
pub fn parse_node_uri(uri: &str) -> Result<ProxyNode, String> {
    let parsed = split_uri(uri)?;
    match parsed.scheme.as_str() {
        "vless" => parsers::parse_vless(&parsed),
        "vmess" => parsers::parse_vmess(&parsed),
        "trojan" => parsers::parse_trojan(&parsed),
        "ss" => parsers::parse_shadowsocks(&parsed),
        "hysteria2" | "hy2" => parsers::parse_hysteria2(&parsed),
        "tuic" => parsers::parse_tuic(&parsed),
        "socks" | "socks5" => parsers::parse_socks(&parsed),
        "http" | "https" => parsers::parse_http(&parsed),
        other => Err(format!("unsupported scheme: '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aurestream_model::{NodeProtocolConfig, Protocol, RealityConfig, TlsConfig, TransportConfig};
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    use base64::Engine;

    #[test]
    fn parse_vless_tls_ws_and_reality() {
        let reality_uri = "vless://11111111-2222-3333-4444-555555555555@example.com:443?encryption=none&security=reality&sni=www.microsoft.com&fp=chrome&pbk=pubKey123&sid=ab12&flow=xtls-rprx-vision&alpn=h2,http/1.1&type=tcp#%E9%A6%99%E6%B8%AF%2001";
        let node = parse_node_uri(reality_uri).unwrap();
        assert_eq!(node.name, "香港 01");
        assert_eq!(node.protocol, Protocol::Vless);
        assert_eq!(node.server, "example.com");
        assert_eq!(node.port, 443);
        assert_eq!(node.transport_label, None);
        assert_eq!(
            node.config,
            NodeProtocolConfig::Vless {
                uuid: "11111111-2222-3333-4444-555555555555".into(),
                flow: Some("xtls-rprx-vision".into()),
                encryption: Some("none".into()),
                tls: TlsConfig {
                    enabled: true,
                    server_name: Some("www.microsoft.com".into()),
                    insecure: false,
                    alpn: vec!["h2".into(), "http/1.1".into()],
                    fingerprint: Some("chrome".into()),
                    reality: Some(RealityConfig {
                        public_key: "pubKey123".into(),
                        short_id: Some("ab12".into()),
                    }),
                },
                transport: TransportConfig::Tcp,
            }
        );

        let ws_uri = "vless://aa%2Dbb@ws.example.com:8443?security=tls&allowInsecure=1&sni=ws.example.com&type=ws&host=cdn.example.com&path=%2Fws%3Fed%3D2048#WS-Node";
        let ws_node = parse_node_uri(ws_uri).unwrap();
        assert_eq!(ws_node.transport_label.as_deref(), Some("ws"));
        match ws_node.config {
            NodeProtocolConfig::Vless {
                uuid,
                encryption,
                tls,
                transport,
                ..
            } => {
                assert_eq!(uuid, "aa-bb");
                assert_eq!(encryption, None);
                assert!(tls.enabled);
                assert!(tls.insecure);
                assert_eq!(
                    transport,
                    TransportConfig::Ws {
                        path: "/ws?ed=2048".into(),
                        host: Some("cdn.example.com".into()),
                        headers: Default::default(),
                    }
                );
            }
            other => panic!("unexpected config: {other:?}"),
        }
    }

    #[test]
    fn parse_vless_grpc_httpupgrade_xhttp_and_unsupported_transport() {
        let grpc = parse_node_uri(
            "vless://u@g.example.com:443?security=tls&type=grpc&serviceName=my.svc#gRPC",
        )
        .unwrap();
        assert_eq!(
            grpc.config.transport(),
            Some(&TransportConfig::Grpc {
                service_name: "my.svc".into(),
            })
        );

        let hu = parse_node_uri(
            "vless://u@h.example.com:443?security=tls&type=httpupgrade&path=%2Fup&host=h.cdn#HU",
        )
        .unwrap();
        assert_eq!(
            hu.config.transport(),
            Some(&TransportConfig::HttpUpgrade {
                path: "/up".into(),
                host: Some("h.cdn".into()),
            })
        );

        let xhttp = parse_node_uri(
            "vless://u@x.example.com:443?security=tls&type=splithttp&path=%2Fx&host=x.cdn&mode=auto#X",
        )
        .unwrap();
        assert_eq!(
            xhttp.config.transport(),
            Some(&TransportConfig::Xhttp {
                path: "/x".into(),
                host: Some("x.cdn".into()),
                mode: Some("auto".into()),
            })
        );

        let kcp = parse_node_uri("vless://u@k.example.com:443?type=kcp#KCP").unwrap();
        assert_eq!(
            kcp.config.transport(),
            Some(&TransportConfig::Unsupported("kcp".into()))
        );
    }

    #[test]
    fn parse_vless_reality_requires_pbk() {
        let err = parse_node_uri("vless://u@example.com:443?security=reality&sid=01#NoPbk")
            .unwrap_err();
        assert!(err.contains("pbk"));
    }

    #[test]
    fn parse_vmess_legacy_json_and_xtls_url() {
        let json_str = serde_json::json!({
            "v": "2",
            "ps": "日本 01",
            "add": "jp.example.com",
            "port": "443",
            "id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "aid": "2",
            "scy": "aes-128-gcm",
            "net": "ws",
            "type": "none",
            "host": "cdn.jp.example.com",
            "path": "/vmess",
            "tls": "tls",
            "sni": "sni.jp.example.com",
            "fp": "safari",
            "alpn": "h2, http/1.1"
        })
        .to_string();
        let legacy_uri = format!("vmess://{}", STANDARD.encode(json_str));
        let node = parse_node_uri(&legacy_uri).unwrap();
        assert_eq!(node.name, "日本 01");
        assert_eq!(node.protocol, Protocol::Vmess);
        assert_eq!(node.server, "jp.example.com");
        assert_eq!(node.port, 443);
        assert_eq!(
            node.config,
            NodeProtocolConfig::Vmess {
                uuid: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
                alter_id: 2,
                security: "aes-128-gcm".into(),
                tls: TlsConfig {
                    enabled: true,
                    server_name: Some("sni.jp.example.com".into()),
                    insecure: false,
                    alpn: vec!["h2".into(), "http/1.1".into()],
                    fingerprint: Some("safari".into()),
                    reality: None,
                },
                transport: TransportConfig::Ws {
                    path: "/vmess".into(),
                    host: Some("cdn.jp.example.com".into()),
                    headers: Default::default(),
                },
            }
        );

        let numeric_json = r#"{"add":"[2001:db8::2]","port":8443,"id":"uuid-1","aid":0,"net":"grpc","path":"vm.svc","tls":true}"#;
        let num_node =
            parse_node_uri(&format!("vmess://{}", URL_SAFE_NO_PAD.encode(numeric_json))).unwrap();
        assert_eq!(num_node.server, "2001:db8::2");
        assert_eq!(num_node.port, 8443);
        assert_eq!(num_node.name, "2001:db8::2:8443");
        match num_node.config {
            NodeProtocolConfig::Vmess {
                alter_id,
                security,
                tls,
                transport,
                ..
            } => {
                assert_eq!(alter_id, 0);
                assert_eq!(security, "auto");
                assert!(tls.enabled);
                assert_eq!(
                    transport,
                    TransportConfig::Grpc {
                        service_name: "vm.svc".into(),
                    }
                );
            }
            other => panic!("unexpected config: {other:?}"),
        }

        let xtls_uri = "vmess://uuid-xtls@v.example.com:443?encryption=chacha20-poly1305&aid=1&security=tls&sni=v.example.com&type=httpupgrade&path=%2Fvm#VM-XTLS";
        let xtls_node = parse_node_uri(xtls_uri).unwrap();
        assert_eq!(xtls_node.name, "VM-XTLS");
        match xtls_node.config {
            NodeProtocolConfig::Vmess {
                uuid,
                alter_id,
                security,
                tls,
                transport,
            } => {
                assert_eq!(uuid, "uuid-xtls");
                assert_eq!(alter_id, 1);
                assert_eq!(security, "chacha20-poly1305");
                assert!(tls.enabled);
                assert_eq!(tls.server_name.as_deref(), Some("v.example.com"));
                assert_eq!(
                    transport,
                    TransportConfig::HttpUpgrade {
                        path: "/vm".into(),
                        host: None,
                    }
                );
            }
            other => panic!("unexpected config: {other:?}"),
        }
    }

    #[test]
    fn parse_trojan() {
        let uri = "trojan://p%40ss%3Aw0rd@tr.example.com:443?sni=sni.tr.example.com&fp=firefox&alpn=h2,http/1.1&insecure=true&type=ws&path=%2Ftr&host=cdn.tr#Trojan%20%E8%8A%82%E7%82%B9";
        let node = parse_node_uri(uri).unwrap();
        assert_eq!(node.name, "Trojan 节点");
        assert_eq!(node.protocol, Protocol::Trojan);
        assert_eq!(
            node.config,
            NodeProtocolConfig::Trojan {
                password: "p@ss:w0rd".into(),
                tls: TlsConfig {
                    enabled: true,
                    server_name: Some("sni.tr.example.com".into()),
                    insecure: true,
                    alpn: vec!["h2".into(), "http/1.1".into()],
                    fingerprint: Some("firefox".into()),
                    reality: None,
                },
                transport: TransportConfig::Ws {
                    path: "/tr".into(),
                    host: Some("cdn.tr".into()),
                    headers: Default::default(),
                },
            }
        );

        let no_tls =
            parse_node_uri("trojan://secret@plain.example.com:8080?security=none#NoTLS").unwrap();
        match no_tls.config {
            NodeProtocolConfig::Trojan { tls, .. } => assert!(!tls.enabled),
            other => panic!("unexpected config: {other:?}"),
        }
    }

    #[test]
    fn parse_shadowsocks_sip002_plain_and_legacy() {
        let sip002_creds = STANDARD_NO_PAD.encode("aes-256-gcm:pa:ss:word");
        let sip002 = format!("ss://{sip002_creds}@ss.example.com:8388#%E7%8B%AE%E5%9F%8E");
        let n1 = parse_node_uri(&sip002).unwrap();
        assert_eq!(n1.name, "狮城");
        assert_eq!(n1.protocol, Protocol::Shadowsocks);
        assert_eq!(
            n1.config,
            NodeProtocolConfig::Shadowsocks {
                method: "aes-256-gcm".into(),
                password: "pa:ss:word".into(),
            }
        );

        let plain = "ss://chacha20-ietf-poly1305:my%3Apass:123@[::1]:8388#PlainSS";
        let n2 = parse_node_uri(plain).unwrap();
        assert_eq!(n2.server, "::1");
        assert_eq!(n2.port, 8388);
        assert_eq!(
            n2.config,
            NodeProtocolConfig::Shadowsocks {
                method: "chacha20-ietf-poly1305".into(),
                password: "my:pass:123".into(),
            }
        );

        let legacy_inner = STANDARD.encode("2022-blake3-aes-128-gcm:k1:k2@[2001:db8::1]:9000");
        let legacy = format!("ss://{legacy_inner}#LegacySS");
        let n3 = parse_node_uri(&legacy).unwrap();
        assert_eq!(n3.name, "LegacySS");
        assert_eq!(n3.server, "2001:db8::1");
        assert_eq!(n3.port, 9000);
        assert_eq!(
            n3.config,
            NodeProtocolConfig::Shadowsocks {
                method: "2022-blake3-aes-128-gcm".into(),
                password: "k1:k2".into(),
            }
        );
    }

    #[test]
    fn parse_hysteria2_and_hy2() {
        let uri = "hysteria2://my%20pass@hy.example.com:443?sni=sni.hy&insecure=1&obfs=salamander&obfs-password=obfs123&alpn=h3&upmbps=50&downmbps=200#HY2";
        let node = parse_node_uri(uri).unwrap();
        assert_eq!(node.protocol, Protocol::Hysteria2);
        assert_eq!(
            node.config,
            NodeProtocolConfig::Hysteria2 {
                password: "my pass".into(),
                tls: TlsConfig {
                    enabled: true,
                    server_name: Some("sni.hy".into()),
                    insecure: true,
                    alpn: vec!["h3".into()],
                    fingerprint: None,
                    reality: None,
                },
                obfs: Some("salamander".into()),
                obfs_password: Some("obfs123".into()),
                up_mbps: Some(50),
                down_mbps: Some(200),
            }
        );

        let hy2_short = "hy2://hy2.example.com:8443?auth=token42&up=100&down=300#ShortHY2";
        let short_node = parse_node_uri(hy2_short).unwrap();
        match short_node.config {
            NodeProtocolConfig::Hysteria2 {
                password,
                tls,
                up_mbps,
                down_mbps,
                ..
            } => {
                assert_eq!(password, "token42");
                assert!(tls.enabled);
                assert_eq!(up_mbps, Some(100));
                assert_eq!(down_mbps, Some(300));
            }
            other => panic!("unexpected config: {other:?}"),
        }
    }

    #[test]
    fn parse_tuic() {
        let uri = "tuic://uuid-1:p%40ss@tuic.example.com:443?sni=tuic.sni&alpn=h3&congestion_control=bbr&udp_relay_mode=native&allow_insecure=1#TUIC";
        let node = parse_node_uri(uri).unwrap();
        assert_eq!(node.protocol, Protocol::Tuic);
        assert_eq!(
            node.config,
            NodeProtocolConfig::Tuic {
                uuid: "uuid-1".into(),
                password: "p@ss".into(),
                tls: TlsConfig {
                    enabled: true,
                    server_name: Some("tuic.sni".into()),
                    insecure: true,
                    alpn: vec!["h3".into()],
                    fingerprint: None,
                    reality: None,
                },
                congestion_control: Some("bbr".into()),
                udp_relay_mode: Some("native".into()),
            }
        );
    }

    #[test]
    fn parse_socks5_and_http_https() {
        let socks_plain = parse_node_uri("socks5://user:pass@127.0.0.1:1080#S5").unwrap();
        assert_eq!(socks_plain.protocol, Protocol::Socks);
        assert_eq!(
            socks_plain.config,
            NodeProtocolConfig::Socks {
                username: Some("user".into()),
                password: Some("pass".into()),
                version: Some("5".into()),
            }
        );

        let socks_b64_user = STANDARD_NO_PAD.encode("alice:s3cret");
        let socks_b64 = parse_node_uri(&format!("socks://{socks_b64_user}@1.2.3.4:1080")).unwrap();
        assert_eq!(socks_b64.name, "1.2.3.4:1080");
        assert_eq!(
            socks_b64.config,
            NodeProtocolConfig::Socks {
                username: Some("alice".into()),
                password: Some("s3cret".into()),
                version: Some("5".into()),
            }
        );

        let http_node = parse_node_uri("http://u:p@proxy.example.com#HTTP").unwrap();
        assert_eq!(http_node.protocol, Protocol::Http);
        assert_eq!(http_node.port, 80);
        match http_node.config {
            NodeProtocolConfig::Http {
                username,
                password,
                tls,
            } => {
                assert_eq!(username.as_deref(), Some("u"));
                assert_eq!(password.as_deref(), Some("p"));
                assert!(!tls.enabled);
            }
            other => panic!("unexpected config: {other:?}"),
        }

        let https_node = parse_node_uri("https://secure.example.com#HTTPS").unwrap();
        assert_eq!(https_node.port, 443);
        match https_node.config {
            NodeProtocolConfig::Http {
                username,
                password,
                tls,
            } => {
                assert_eq!(username, None);
                assert_eq!(password, None);
                assert!(tls.enabled);
            }
            other => panic!("unexpected config: {other:?}"),
        }
    }

    #[test]
    fn parse_ipv6_hosts_strip_brackets() {
        let node =
            parse_node_uri("vless://u@[2001:db8::1]:443?security=tls&sni=example.com#IPv6").unwrap();
        assert_eq!(node.server, "2001:db8::1");
        assert_eq!(node.port, 443);

        let fallback = parse_node_uri("trojan://pw@[2001:db8::1]:8443").unwrap();
        assert_eq!(fallback.server, "2001:db8::1");
        assert_eq!(fallback.name, "2001:db8::1:8443");
    }

    #[test]
    fn parse_subscription_base64_variants_and_warnings() {
        let raw_list = [
            "# subscription comment",
            "",
            "vless://u@a.example.com:443?security=tls#%E4%B8%AD%E6%96%87%E8%8A%82%E7%82%B9",
            "ssr://not-supported-payload",
            "trojan://",
            "ss://YWVzLTI1Ni1nY206cGFzcw@b.example.com:8388#SS",
        ]
        .join("\n");

        // Standard padded with wrapped lines
        let std_b64 = STANDARD.encode(&raw_list);
        let wrapped = std_b64
            .as_bytes()
            .chunks(24)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect::<Vec<_>>()
            .join("\r\n");

        for payload in [
            raw_list.clone(),
            wrapped,
            URL_SAFE.encode(&raw_list),
            URL_SAFE_NO_PAD.encode(&raw_list),
            STANDARD_NO_PAD.encode(&raw_list),
        ] {
            let res = parse_subscription(&payload);
            assert_eq!(res.nodes.len(), 2);
            assert_eq!(res.nodes[0].name, "中文节点");
            assert_eq!(res.nodes[1].name, "SS");
            assert_eq!(res.warnings.len(), 2);
            assert_eq!(res.warnings[0].line, 4);
            assert_eq!(res.warnings[0].scheme.as_deref(), Some("ssr"));
            assert_eq!(res.warnings[1].line, 5);
            assert_eq!(res.warnings[1].scheme.as_deref(), Some("trojan"));
        }
    }

    #[test]
    fn reject_invalid_ports_and_empty_hosts() {
        assert!(parse_node_uri("vless://u@:443#EmptyHost").is_err());
        assert!(parse_node_uri("vless://u@example.com:0#ZeroPort").is_err());
        assert!(parse_node_uri("vless://u@example.com:99999#OverflowPort").is_err());
        assert!(parse_node_uri("vless://u@[]:443#EmptyIPv6").is_err());
        assert!(parse_node_uri("http://:80#EmptyHttpHost").is_err());
        assert!(parse_node_uri("not-a-uri").is_err());
    }
}
