//! Crash-recovery DNS snapshot storage inspired by Throne's `sysdns_darwin.go`.
//!
//! Helpers persist the original DNS configuration before mutating OS resolvers
//! so a subsequent launch can restore stale DNS state if the helper crashed.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsSnapshot {
    pub interface: String,
    pub servers: Vec<String>,
}

impl DnsSnapshot {
    pub fn new(interface: impl Into<String>, servers: Vec<String>) -> Self {
        Self {
            interface: interface.into(),
            servers,
        }
    }

    /// Persist snapshot atomically (write temp file then rename).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("create dns state dir {}: {e}", parent.display()))?;
            }
        }
        let body = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("serialize dns snapshot: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("rename {} -> {}: {e}", tmp.display(), path.display())
        })?;
        Ok(())
    }

    /// Load snapshot if present; returns `Ok(None)` when file does not exist.
    pub fn load(path: &Path) -> Result<Option<Self>, String> {
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("read dns snapshot {}: {e}", path.display()))?;
        let snap: Self = serde_json::from_str(&raw)
            .map_err(|e| format!("parse dns snapshot {}: {e}", path.display()))?;
        Ok(Some(snap))
    }

    /// Remove snapshot file if present (best-effort).
    pub fn clear(path: &Path) {
        if path.exists() {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_snapshot_round_trips_and_clears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dns-state.json");
        assert_eq!(DnsSnapshot::load(&path).unwrap(), None);

        let snap = DnsSnapshot::new("eth0", vec!["223.5.5.5".into(), "119.29.29.29".into()]);
        snap.save(&path).unwrap();
        assert_eq!(DnsSnapshot::load(&path).unwrap(), Some(snap));

        DnsSnapshot::clear(&path);
        assert_eq!(DnsSnapshot::load(&path).unwrap(), None);
        assert!(!path.exists());
    }
}
