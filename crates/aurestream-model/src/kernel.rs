use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::node::Protocol;

/// Identifier for a proxy kernel driver.
///
/// Built-in IDs use borrowed static strings; dynamically loaded or deserialized
/// IDs use owned strings. Both serialize/deserialize as a plain JSON string and
/// compare/hash identically by string value.
#[derive(Debug, Clone, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct KernelId(Cow<'static, str>);

impl KernelId {
    pub const SING_BOX: Self = Self::new("sing-box");

    pub const fn new(id: &'static str) -> Self {
        Self(Cow::Borrowed(id))
    }

    pub fn from_owned(id: impl Into<String>) -> Self {
        Self(Cow::Owned(id.into()))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_ref()
    }
}

impl fmt::Display for KernelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for KernelId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<String> for KernelId {
    fn from(value: String) -> Self {
        Self::from_owned(value)
    }
}

impl From<&str> for KernelId {
    fn from(value: &str) -> Self {
        Self::from_owned(value)
    }
}

impl Serialize for KernelId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for KernelId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_owned(value))
    }
}

/// Capabilities advertised by a kernel driver.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelCapabilities {
    pub supports_tun: bool,
    pub supports_hot_switch: bool,
    pub supported_protocols: Vec<Protocol>,
    pub supported_transports: Vec<String>,
}

/// Runtime status and metadata reported for an installed or known kernel.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KernelStatusInfo {
    pub id: KernelId,
    pub display_name: String,
    pub version: Option<String>,
    pub installed: bool,
    pub binary_path: Option<String>,
    pub active: bool,
    pub capabilities: KernelCapabilities,
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn kernel_id_serde_roundtrip_static_and_dynamic() {
        let json = serde_json::to_string(&KernelId::SING_BOX).unwrap();
        assert_eq!(json, "\"sing-box\"");

        let decoded: KernelId = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, KernelId::SING_BOX);
        assert_eq!(decoded.as_str(), "sing-box");
        assert_eq!(decoded.to_string(), "sing-box");

        let custom = KernelId::from_owned("mihomo-smart");
        let custom_json = serde_json::to_string(&custom).unwrap();
        assert_eq!(custom_json, "\"mihomo-smart\"");

        let decoded_custom: KernelId = serde_json::from_str("\"mihomo-smart\"").unwrap();
        assert_eq!(decoded_custom, custom);
        assert_eq!(decoded_custom, KernelId::from("mihomo-smart"));
    }

    #[test]
    fn kernel_id_hash_and_eq_match_across_borrowed_and_owned() {
        let mut map = HashMap::new();
        map.insert(KernelId::SING_BOX, "active");

        let owned: KernelId = serde_json::from_str("\"sing-box\"").unwrap();
        assert_eq!(map.get(&owned), Some(&"active"));
    }

    #[test]
    fn kernel_status_info_serializes_camel_case() {
        let info = KernelStatusInfo {
            id: KernelId::SING_BOX,
            display_name: "sing-box".into(),
            version: Some("1.14.12".into()),
            installed: true,
            binary_path: Some("/usr/bin/sing-box".into()),
            active: true,
            capabilities: KernelCapabilities {
                supports_tun: true,
                supports_hot_switch: true,
                supported_protocols: vec![Protocol::Vless, Protocol::Shadowsocks],
                supported_transports: vec!["tcp".into(), "ws".into()],
            },
        };

        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(value["id"], "sing-box");
        assert_eq!(value["displayName"], "sing-box");
        assert_eq!(value["binaryPath"], "/usr/bin/sing-box");
        assert_eq!(value["capabilities"]["supportsTun"], true);
        assert_eq!(value["capabilities"]["supportsHotSwitch"], true);
        assert_eq!(
            value["capabilities"]["supportedProtocols"],
            serde_json::json!(["vless", "shadowsocks"])
        );

        let roundtrip: KernelStatusInfo = serde_json::from_value(value).unwrap();
        assert_eq!(roundtrip, info);
    }
}
