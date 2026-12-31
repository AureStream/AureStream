use std::collections::BTreeMap;

use aurestream_model::{RealityConfig, TlsConfig, TransportConfig};

/// Parsed raw URI parts before protocol-specific decoding.
pub(crate) struct RawUri<'a> {
    pub scheme: String,
    pub main: &'a str,
    pub query: Option<&'a str>,
    pub fragment: Option<&'a str>,
}

/// Split a share link URI into `(scheme, main, query, fragment)`.
///
/// Intentionally does not strip `/` from `main` so legacy `ss://` Base64
/// payloads containing `/` remain intact.
pub(crate) fn split_uri(input: &str) -> Result<RawUri<'_>, String> {
    let trimmed = input.trim_start_matches('\u{feff}').trim();
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err("missing '://' scheme separator".to_owned());
    };
    if scheme_raw.is_empty()
        || !scheme_raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Err(format!("invalid URI scheme: '{scheme_raw}'"));
    }

    let (before_frag, fragment) = match rest.split_once('#') {
        Some((head, frag)) => (head, Some(frag)),
        None => (rest, None),
    };
    let (main, query) = match before_frag.split_once('?') {
        Some((head, q)) => (head, Some(q)),
        None => (before_frag, None),
    };

    Ok(RawUri {
        scheme: scheme_raw.to_ascii_lowercase(),
        main,
        query,
        fragment,
    })
}

/// Extract the lowercase scheme prefix before `://`, if present.
pub(crate) fn extract_scheme(line: &str) -> Option<String> {
    let trimmed = line.trim_start_matches('\u{feff}').trim();
    let (scheme, _) = trimmed.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

/// Decode `%XX` percent-encoded sequences into UTF-8 without converting `+` to spaces.
pub(crate) fn decode_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Lowercase-keyed query parameter map preserving `+` literally while decoding `%XX`.
#[derive(Debug, Default)]
pub(crate) struct QueryMap {
    inner: BTreeMap<String, String>,
}

impl QueryMap {
    pub(crate) fn parse(query: Option<&str>) -> Self {
        let mut inner = BTreeMap::new();
        let Some(query) = query else {
            return Self { inner };
        };

        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (raw_key, raw_val) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            let key = decode_percent(raw_key).trim().to_ascii_lowercase();
            let val = decode_percent(raw_val);
            if !key.is_empty() {
                inner.insert(key, val);
            }
        }

        Self { inner }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.inner.get(&key.to_ascii_lowercase()).map(String::as_str)
    }

    pub(crate) fn get_non_empty(&self, key: &str) -> Option<String> {
        self.get(key)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    pub(crate) fn get_any(&self, keys: &[&str]) -> Option<String> {
        for key in keys {
            if let Some(val) = self.get_non_empty(key) {
                return Some(val);
            }
        }
        None
    }
}

/// Parse an authority string `[(userinfo)@]host[:port][/path]`.
/// Uses `rsplit_once('@')` so passwords containing raw `@` are preserved.
pub(crate) fn parse_authority(
    authority: &str,
    default_port: Option<u16>,
) -> Result<(Option<String>, String, u16), String> {
    let (userinfo, host_and_path) = match authority.rsplit_once('@') {
        Some((user, rest)) => (Some(user), rest),
        None => (None, authority),
    };

    let host_port = host_and_path
        .split_once('/')
        .map(|(hp, _)| hp)
        .unwrap_or(host_and_path);

    let (server, port) = parse_host_port(host_port, default_port)?;
    Ok((userinfo.map(str::to_owned), server, port))
}

/// Parse `host:port`, `[ipv6]:port`, or `host`/`[ipv6]` with an optional default port.
/// Strips enclosing `[` and `]` from IPv6 hosts and rejects empty hosts or port `0`.
pub(crate) fn parse_host_port(
    host_port: &str,
    default_port: Option<u16>,
) -> Result<(String, u16), String> {
    let trimmed = host_port.trim();
    if trimmed.is_empty() {
        return Err("empty host".to_owned());
    }

    if let Some(after_open) = trimmed.strip_prefix('[') {
        let Some((ipv6, rest)) = after_open.split_once(']') else {
            return Err("unclosed IPv6 bracket in host".to_owned());
        };
        let server = validate_host(ipv6)?;
        let port = if rest.is_empty() {
            default_port.ok_or_else(|| "missing port".to_owned())?
        } else if let Some(port_str) = rest.strip_prefix(':') {
            parse_port_str(port_str)?
        } else {
            return Err(format!("invalid characters after IPv6 host: '{rest}'"));
        };
        return Ok((server, port));
    }

    if trimmed.matches(':').count() > 1 {
        return Err("IPv6 host must be enclosed in brackets".to_owned());
    }

    if let Some((host, port_str)) = trimmed.split_once(':') {
        let server = validate_host(host)?;
        let port = parse_port_str(port_str)?;
        Ok((server, port))
    } else {
        let server = validate_host(trimmed)?;
        let port = default_port.ok_or_else(|| "missing port".to_owned())?;
        Ok((server, port))
    }
}

/// Strip enclosing IPv6 brackets if present and reject empty hosts.
pub(crate) fn validate_host(host: &str) -> Result<String, String> {
    let stripped = host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host.trim());
    if stripped.is_empty() {
        return Err("empty host".to_owned());
    }
    Ok(stripped.to_owned())
}

/// Parse a non-zero TCP/UDP port number.
pub(crate) fn parse_port_str(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty port".to_owned());
    }
    let port = trimmed
        .parse::<u16>()
        .map_err(|_| format!("invalid port: '{trimmed}'"))?;
    if port == 0 {
        return Err("port must be greater than 0".to_owned());
    }
    Ok(port)
}

/// Parse boolean flags commonly found in proxy share links (`1`, `true`, `yes`, `on`).
pub(crate) fn parse_bool_flag(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Parse a comma-separated ALPN list.
pub(crate) fn parse_alpn(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parse an optional Mbps bandwidth string, tolerating an optional `mbps` suffix.
pub(crate) fn parse_mbps(raw: Option<String>) -> Option<u32> {
    let value = raw?;
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    let digits = lower
        .strip_suffix("mbps")
        .map(str::trim)
        .unwrap_or(lower.as_str());
    digits.parse::<u32>().ok().filter(|&n| n > 0)
}

/// Decode a URI fragment remark as UTF-8, falling back to `"{server}:{port}"`.
pub(crate) fn parse_node_name(fragment: Option<&str>, server: &str, port: u16) -> String {
    if let Some(frag) = fragment {
        let decoded = decode_percent(frag).trim().to_owned();
        if !decoded.is_empty() {
            return decoded;
        }
    }
    format!("{server}:{port}")
}

/// Parse TLS/REALITY parameters from a query map.
pub(crate) fn parse_tls(
    params: &QueryMap,
    default_enabled: bool,
    allow_reality: bool,
) -> Result<TlsConfig, String> {
    let security = params
        .get_non_empty("security")
        .map(|s| s.to_ascii_lowercase());

    let (enabled, is_reality) = match security.as_deref() {
        Some("none") => (false, false),
        Some("tls") => (true, false),
        Some("reality") if allow_reality => (true, true),
        Some("reality") => return Err("REALITY security is not supported for this protocol".to_owned()),
        Some(other) => return Err(format!("unsupported security mode: '{other}'")),
        None => (default_enabled, false),
    };

    let server_name = params.get_any(&["sni", "peer"]);
    let fingerprint = params.get_non_empty("fp");
    let alpn = parse_alpn(params.get("alpn"));
    let insecure = params
        .get_any(&["allowinsecure", "insecure", "allow_insecure"])
        .is_some_and(|v| parse_bool_flag(&v));

    let reality = if is_reality {
        let public_key = params
            .get_non_empty("pbk")
            .ok_or_else(|| "missing required 'pbk' parameter for REALITY".to_owned())?;
        let short_id = params.get_non_empty("sid");
        Some(RealityConfig {
            public_key,
            short_id,
        })
    } else {
        None
    };

    Ok(TlsConfig {
        enabled,
        server_name,
        insecure,
        alpn,
        fingerprint,
        reality,
    })
}

/// Parse transport configuration from URI query parameters.
pub(crate) fn parse_transport(params: &QueryMap) -> TransportConfig {
    let transport_type = params
        .get_non_empty("type")
        .unwrap_or_else(|| "tcp".to_owned());
    let path = params.get_non_empty("path");
    let host = params.get_non_empty("host");
    let service_name = params.get_any(&["servicename", "service_name"]);
    let mode = params.get_non_empty("mode");

    build_transport(&transport_type, path, host, service_name, mode)
}

/// Build a `TransportConfig` from normalized transport fields.
pub(crate) fn build_transport(
    raw_type: &str,
    path: Option<String>,
    host: Option<String>,
    service_name: Option<String>,
    mode: Option<String>,
) -> TransportConfig {
    let normalized = raw_type.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "tcp" | "raw" => TransportConfig::Tcp,
        "ws" | "websocket" => TransportConfig::Ws {
            path: path.unwrap_or_else(|| "/".to_owned()),
            host,
            headers: BTreeMap::new(),
        },
        "grpc" => TransportConfig::Grpc {
            service_name: service_name.or(path).unwrap_or_default(),
        },
        "httpupgrade" => TransportConfig::HttpUpgrade {
            path: path.unwrap_or_else(|| "/".to_owned()),
            host,
        },
        "http" | "h2" => TransportConfig::Http {
            path: path.unwrap_or_else(|| "/".to_owned()),
            host,
        },
        "xhttp" | "splithttp" => TransportConfig::Xhttp {
            path: path.unwrap_or_else(|| "/".to_owned()),
            host,
            mode,
        },
        other => TransportConfig::Unsupported(other.to_owned()),
    }
}
