use aurestream_model::{NodeProtocolConfig, ProxyNode, TlsConfig};
use serde_json::Value;

use crate::base64_util::decode_base64_utf8;
use crate::common::{
    build_transport, decode_percent, parse_alpn, parse_authority, parse_bool_flag, parse_host_port,
    parse_mbps, parse_node_name, parse_port_str, parse_tls, parse_transport, validate_host,
    QueryMap, RawUri,
};

pub(crate) fn parse_vless(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    let (userinfo, server, port) = parse_authority(uri.main, None)?;
    let uuid = userinfo
        .map(|u| decode_percent(&u))
        .filter(|u| !u.is_empty())
        .ok_or_else(|| "vless URI missing uuid".to_owned())?;

    let params = QueryMap::parse(uri.query);
    let flow = params.get_non_empty("flow");
    let encryption = params.get_non_empty("encryption");
    let tls = parse_tls(&params, false, true)?;
    let transport = parse_transport(&params);
    let name = parse_node_name(uri.fragment, &server, port);

    Ok(ProxyNode::new(
        name,
        server,
        port,
        NodeProtocolConfig::Vless {
            uuid,
            flow,
            encryption,
            tls,
            transport,
        },
    ))
}

pub(crate) fn parse_vmess(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    if uri.main.contains('@') {
        parse_vmess_url(uri)
    } else {
        parse_vmess_legacy_json(uri)
    }
}

fn parse_vmess_url(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    let (userinfo, server, port) = parse_authority(uri.main, None)?;
    let uuid = userinfo
        .map(|u| decode_percent(&u))
        .filter(|u| !u.is_empty())
        .ok_or_else(|| "vmess URI missing uuid".to_owned())?;

    let params = QueryMap::parse(uri.query);
    let alter_id = params
        .get_any(&["aid", "alterid"])
        .map(|v| {
            v.parse::<u16>()
                .map_err(|_| format!("invalid vmess alter_id: '{v}'"))
        })
        .transpose()?
        .unwrap_or(0);
    let security = params
        .get_any(&["encryption", "scy"])
        .unwrap_or_else(|| "auto".to_owned());
    let tls = parse_tls(&params, false, false)?;
    let transport = parse_transport(&params);
    let name = parse_node_name(uri.fragment, &server, port);

    Ok(ProxyNode::new(
        name,
        server,
        port,
        NodeProtocolConfig::Vmess {
            uuid,
            alter_id,
            security,
            tls,
            transport,
        },
    ))
}

fn parse_vmess_legacy_json(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    let decoded = decode_base64_utf8(uri.main)
        .map_err(|err| format!("invalid legacy vmess Base64 payload: {err}"))?;
    let obj: Value = serde_json::from_str(&decoded)
        .map_err(|err| format!("invalid legacy vmess JSON: {err}"))?;

    let add = json_string(&obj, "add")
        .ok_or_else(|| "vmess JSON missing 'add' server".to_owned())?;
    let server = validate_host(&add)?;
    let port = json_port(&obj, "port")?;
    let uuid = json_string(&obj, "id")
        .ok_or_else(|| "vmess JSON missing 'id' uuid".to_owned())?;
    let alter_id = json_u16(&obj, "aid").unwrap_or(0);
    let security = json_string(&obj, "scy").unwrap_or_else(|| "auto".to_owned());

    let net = json_string(&obj, "net").unwrap_or_else(|| "tcp".to_owned());
    let header_type = json_string(&obj, "type");
    let effective_type = if matches!(net.to_ascii_lowercase().as_str(), "" | "tcp")
        && header_type
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("http"))
    {
        "http"
    } else {
        net.as_str()
    };

    let host = json_string(&obj, "host");
    let path = json_string(&obj, "path");
    let service_name = if effective_type.eq_ignore_ascii_case("grpc") {
        path.clone()
    } else {
        None
    };
    let transport = build_transport(effective_type, path, host, service_name, None);

    let tls_enabled = match obj.get("tls") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => {
            let lower = s.trim().to_ascii_lowercase();
            lower == "tls" || parse_bool_flag(&lower)
        }
        _ => false,
    };
    let alpn = match obj.get("alpn") {
        Some(Value::String(s)) => parse_alpn(Some(s)),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    let insecure = obj
        .get("allowInsecure")
        .or_else(|| obj.get("insecure"))
        .map(|v| match v {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_u64().is_some_and(|x| x != 0),
            Value::String(s) => parse_bool_flag(s),
            _ => false,
        })
        .unwrap_or(false);

    let tls = TlsConfig {
        enabled: tls_enabled,
        server_name: json_string(&obj, "sni"),
        insecure,
        alpn,
        fingerprint: json_string(&obj, "fp"),
        reality: None,
    };

    let name = json_string(&obj, "ps")
        .or_else(|| uri.fragment.map(|f| decode_percent(f).trim().to_owned()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{server}:{port}"));

    Ok(ProxyNode::new(
        name,
        server,
        port,
        NodeProtocolConfig::Vmess {
            uuid,
            alter_id,
            security,
            tls,
            transport,
        },
    ))
}

fn json_string(obj: &Value, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn json_u16(obj: &Value, key: &str) -> Option<u16> {
    match obj.get(key) {
        Some(Value::Number(n)) => n.as_u64().and_then(|v| u16::try_from(v).ok()),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed.parse::<u16>().ok()
            }
        }
        _ => None,
    }
}

fn json_port(obj: &Value, key: &str) -> Result<u16, String> {
    match obj.get(key) {
        Some(Value::Number(n)) => {
            let val = n
                .as_u64()
                .and_then(|v| u16::try_from(v).ok())
                .ok_or_else(|| format!("invalid vmess port: '{n}'"))?;
            if val == 0 {
                return Err("port must be greater than 0".to_owned());
            }
            Ok(val)
        }
        Some(Value::String(s)) => parse_port_str(s),
        _ => Err("vmess JSON missing 'port'".to_owned()),
    }
}

pub(crate) fn parse_trojan(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    let (userinfo, server, port) = parse_authority(uri.main, None)?;
    let password = userinfo
        .map(|u| decode_percent(&u))
        .filter(|u| !u.is_empty())
        .ok_or_else(|| "trojan URI missing password".to_owned())?;

    let params = QueryMap::parse(uri.query);
    let tls = parse_tls(&params, true, false)?;
    let transport = parse_transport(&params);
    let name = parse_node_name(uri.fragment, &server, port);

    Ok(ProxyNode::new(
        name,
        server,
        port,
        NodeProtocolConfig::Trojan {
            password,
            tls,
            transport,
        },
    ))
}

pub(crate) fn parse_shadowsocks(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    let (method, password, server, port) = if uri.main.contains('@') {
        let (userinfo, server, port) = parse_authority(uri.main, None)?;
        let raw_user = userinfo.ok_or_else(|| "ss URI missing userinfo".to_owned())?;
        let decoded_user = decode_percent(&raw_user);
        let creds = if decoded_user.contains(':') {
            decoded_user
        } else {
            decode_base64_utf8(&decoded_user)
                .map_err(|err| format!("invalid SIP002 ss userinfo: {err}"))?
        };
        let (method, password) = split_ss_creds(&creds)?;
        (method, password, server, port)
    } else {
        let decoded = decode_base64_utf8(uri.main)
            .map_err(|err| format!("invalid legacy ss Base64 payload: {err}"))?;
        let (creds, host_port) = decoded
            .rsplit_once('@')
            .ok_or_else(|| "legacy ss payload missing '@' separator".to_owned())?;
        let (method, password) = split_ss_creds(creds)?;
        let (server, port) = parse_host_port(host_port, None)?;
        (method, password, server, port)
    };

    let name = parse_node_name(uri.fragment, &server, port);

    Ok(ProxyNode::new(
        name,
        server,
        port,
        NodeProtocolConfig::Shadowsocks { method, password },
    ))
}

fn split_ss_creds(creds: &str) -> Result<(String, String), String> {
    let (method, password) = creds
        .split_once(':')
        .ok_or_else(|| "ss credentials missing ':' between method and password".to_owned())?;
    let method = method.trim();
    if method.is_empty() {
        return Err("ss method must not be empty".to_owned());
    }
    if password.is_empty() {
        return Err("ss password must not be empty".to_owned());
    }
    Ok((method.to_owned(), password.to_owned()))
}

pub(crate) fn parse_hysteria2(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    let (userinfo, server, port) = parse_authority(uri.main, None)?;
    let params = QueryMap::parse(uri.query);

    let password = userinfo
        .map(|u| decode_percent(&u))
        .filter(|u| !u.is_empty())
        .or_else(|| params.get_non_empty("auth"))
        .ok_or_else(|| "hysteria2 URI missing password/auth".to_owned())?;

    let mut tls = parse_tls(&params, true, false)?;
    tls.enabled = true;

    let obfs = params
        .get_non_empty("obfs")
        .filter(|s| !s.eq_ignore_ascii_case("none"));
    let obfs_password = params.get_any(&["obfs-password", "obfs_password"]);
    let up_mbps = parse_mbps(params.get_any(&["upmbps", "up"]));
    let down_mbps = parse_mbps(params.get_any(&["downmbps", "down"]));
    let name = parse_node_name(uri.fragment, &server, port);

    Ok(ProxyNode::new(
        name,
        server,
        port,
        NodeProtocolConfig::Hysteria2 {
            password,
            tls,
            obfs,
            obfs_password,
            up_mbps,
            down_mbps,
        },
    ))
}

pub(crate) fn parse_tuic(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    let (userinfo, server, port) = parse_authority(uri.main, None)?;
    let raw_user = userinfo
        .map(|u| decode_percent(&u))
        .filter(|u| !u.is_empty())
        .ok_or_else(|| "tuic URI missing uuid:password".to_owned())?;
    let (uuid, password) = raw_user
        .split_once(':')
        .ok_or_else(|| "tuic userinfo missing ':' between uuid and password".to_owned())?;
    if uuid.trim().is_empty() {
        return Err("tuic uuid must not be empty".to_owned());
    }

    let params = QueryMap::parse(uri.query);
    let mut tls = parse_tls(&params, true, false)?;
    tls.enabled = true;

    let congestion_control = params.get_any(&["congestion_control", "congestion-control"]);
    let udp_relay_mode = params.get_any(&["udp_relay_mode", "udp-relay-mode"]);
    let name = parse_node_name(uri.fragment, &server, port);

    Ok(ProxyNode::new(
        name,
        server,
        port,
        NodeProtocolConfig::Tuic {
            uuid: uuid.trim().to_owned(),
            password: password.to_owned(),
            tls,
            congestion_control,
            udp_relay_mode,
        },
    ))
}

pub(crate) fn parse_socks(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    let (userinfo, server, port) = parse_authority(uri.main, None)?;
    let (username, password) = match userinfo {
        Some(raw) if !raw.is_empty() => {
            let decoded = decode_percent(&raw);
            if let Some((u, p)) = decoded.split_once(':') {
                (non_empty_opt(u), non_empty_opt(p))
            } else if let Ok(b64) = decode_base64_utf8(&decoded) {
                if let Some((u, p)) = b64.split_once(':') {
                    (non_empty_opt(u), non_empty_opt(p))
                } else {
                    (non_empty_opt(&decoded), None)
                }
            } else {
                (non_empty_opt(&decoded), None)
            }
        }
        _ => (None, None),
    };

    let name = parse_node_name(uri.fragment, &server, port);

    Ok(ProxyNode::new(
        name,
        server,
        port,
        NodeProtocolConfig::Socks {
            username,
            password,
            version: Some("5".to_owned()),
        },
    ))
}

pub(crate) fn parse_http(uri: &RawUri<'_>) -> Result<ProxyNode, String> {
    let is_https = uri.scheme == "https";
    let default_port = if is_https { 443 } else { 80 };
    let (userinfo, server, port) = parse_authority(uri.main, Some(default_port))?;

    let (username, password) = match userinfo {
        Some(raw) if !raw.is_empty() => {
            let decoded = decode_percent(&raw);
            match decoded.split_once(':') {
                Some((u, p)) => (non_empty_opt(u), non_empty_opt(p)),
                None => (non_empty_opt(&decoded), None),
            }
        }
        _ => (None, None),
    };

    let params = QueryMap::parse(uri.query);
    let tls = if is_https {
        let mut t = parse_tls(&params, true, false)?;
        t.enabled = true;
        t
    } else {
        TlsConfig::default()
    };

    let name = parse_node_name(uri.fragment, &server, port);

    Ok(ProxyNode::new(
        name,
        server,
        port,
        NodeProtocolConfig::Http {
            username,
            password,
            tls,
        },
    ))
}

fn non_empty_opt(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_owned())
    }
}
