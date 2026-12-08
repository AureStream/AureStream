//! Atomic JSON file persistence for shell state (`auth-session.json`, `prefs.json`, etc.).

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Read persisted JSON, treating a missing or unreadable file as `None`.
pub fn read_json_opt<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) => {
            log::warn!("read {}: {e} — continuing without it", path.display());
            return Ok(None);
        }
    };
    match serde_json::from_str(&raw) {
        Ok(value) => Ok(Some(value)),
        Err(e) => {
            log::warn!("parse {}: {e} — using defaults", path.display());
            Ok(None)
        }
    }
}

/// Atomic replace via sibling temp file + rename.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let raw = serde_json::to_string_pretty(value)
        .map_err(|e| format!("serialize {}: {e}", path.display()))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir: {e}"))?;
    }

    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state.json".into());
    let tmp = path.with_file_name(format!("{name}.tmp"));
    fs::write(&tmp, raw).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    set_owner_only(&tmp)?;
    fs::rename(&tmp, path).map_err(|e| format!("replace {}: {e}", path.display()))?;
    set_owner_only(path)?;

    Ok(())
}

fn set_owner_only(path: &Path) -> Result<(), String> {
    #[cfg(not(unix))]
    let _ = path;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod {}: {e}", path.display()))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Debug, Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct SampleDoc {
        name: String,
    }

    #[test]
    fn missing_file_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.json");
        let loaded: Option<SampleDoc> = read_json_opt(&path).unwrap();
        assert!(loaded.is_none());
    }

    #[test]
    fn corrupt_file_yields_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, "{ not json").unwrap();

        let loaded: Option<SampleDoc> = read_json_opt(&path).unwrap();
        assert!(loaded.is_none());
    }

    #[test]
    fn write_is_atomic_and_readable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.json");
        let mut value = HashMap::new();
        value.insert("hello", "world");
        write_json(&path, &value).unwrap();

        let loaded: HashMap<String, String> = read_json_opt(&path).unwrap().unwrap();
        assert_eq!(loaded.get("hello").map(String::as_str), Some("world"));
        assert!(!dir.path().join("out.json.tmp").exists());
    }
}
