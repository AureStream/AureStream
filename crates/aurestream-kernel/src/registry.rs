use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use aurestream_model::KernelId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::KernelError;

const HASH_BUF_SIZE: usize = 64 * 1024;

/// Trusted kernel binary metadata registered with [`KernelRegistry`].
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct KernelEntry {
    pub id: KernelId,
    pub version: Option<String>,
    pub binary_path: PathBuf,
    pub expected_sha256: Option<String>,
}

/// Computes the lowercase hexadecimal SHA-256 digest of a file using streaming reads.
pub fn compute_file_sha256(path: &Path) -> Result<String, KernelError> {
    let mut file = File::open(path).map_err(|err| {
        KernelError::io(format!("failed to open {}: {err}", path.display()))
    })?;

    let mut hasher = Sha256::new();
    let mut buf = [0u8; HASH_BUF_SIZE];

    loop {
        let read = file.read(&mut buf).map_err(|err| {
            KernelError::io(format!("failed to read {}: {err}", path.display()))
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Verifies that a file's SHA-256 digest matches `expected_hex` (case-insensitive).
pub fn verify_binary_sha256(path: &Path, expected_hex: &str) -> Result<(), KernelError> {
    let expected = expected_hex.trim();
    let actual = compute_file_sha256(path)?;
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(KernelError::integrity(format!(
            "SHA-256 mismatch for {}: expected {expected}, got {actual}",
            path.display()
        )));
    }
    Ok(())
}

/// Allowlist registry mapping [`KernelId`]s to verified binary paths.
#[derive(Debug, Default, Clone)]
pub struct KernelRegistry {
    entries: HashMap<KernelId, KernelEntry>,
}

impl KernelRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, entry: KernelEntry) {
        self.entries.insert(entry.id.clone(), entry);
    }

    pub fn get(&self, id: &KernelId) -> Option<&KernelEntry> {
        self.entries.get(id)
    }

    pub fn list(&self) -> Vec<&KernelEntry> {
        let mut items: Vec<&KernelEntry> = self.entries.values().collect();
        items.sort_by(|a, b| a.id.cmp(&b.id));
        items
    }

    /// Resolves a registered kernel's binary path after confirming it exists,
    /// is a regular file (rejecting dangling symlinks or directories), and
    /// passes SHA-256 verification if `expected_sha256` is configured.
    pub fn resolve_verified_binary(&self, id: &KernelId) -> Result<PathBuf, KernelError> {
        let entry = self.entries.get(id).ok_or_else(|| {
            KernelError::config(format!("kernel `{id}` is not registered"))
        })?;

        let meta = fs::metadata(&entry.binary_path).map_err(|err| {
            KernelError::io(format!(
                "kernel `{id}` binary not accessible at {}: {err}",
                entry.binary_path.display()
            ))
        })?;

        if !meta.is_file() {
            return Err(KernelError::integrity(format!(
                "kernel `{id}` binary path is not a regular file: {}",
                entry.binary_path.display()
            )));
        }

        if let Some(expected) = entry.expected_sha256.as_deref() {
            verify_binary_sha256(&entry.binary_path, expected)?;
        }

        Ok(entry.binary_path.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tempfile::tempdir;

    use super::*;
    use crate::error::KernelErrorKind;

    // Known SHA-256 of b"aurestream-kernel-test"
    const SAMPLE_BYTES: &[u8] = b"aurestream-kernel-test";

    #[test]
    fn sha256_compute_and_verify_match_case_insensitive_and_mismatch() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("bin");
        let mut file = File::create(&path).unwrap();
        file.write_all(SAMPLE_BYTES).unwrap();
        file.flush().unwrap();

        let digest = compute_file_sha256(&path).unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        // Independent check via sha2 directly.
        let expected = format!("{:x}", Sha256::digest(SAMPLE_BYTES));
        assert_eq!(digest, expected);

        assert!(verify_binary_sha256(&path, &expected).is_ok());
        assert!(verify_binary_sha256(&path, &expected.to_uppercase()).is_ok());

        let err = verify_binary_sha256(&path, &"0".repeat(64)).unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::Integrity);
    }

    #[test]
    fn registry_register_get_list_and_resolve() {
        let dir = tempdir().unwrap();
        let bin_path = dir.path().join("sing-box");
        fs::write(&bin_path, SAMPLE_BYTES).unwrap();
        let expected = compute_file_sha256(&bin_path).unwrap();

        let mut registry = KernelRegistry::new();
        registry.register(KernelEntry {
            id: KernelId::from("xray"),
            version: Some("1.8.0".into()),
            binary_path: dir.path().join("missing-xray"),
            expected_sha256: None,
        });
        registry.register(KernelEntry {
            id: KernelId::SING_BOX,
            version: Some("1.14.12".into()),
            binary_path: bin_path.clone(),
            expected_sha256: Some(expected.to_uppercase()),
        });

        assert!(registry.get(&KernelId::SING_BOX).is_some());
        assert_eq!(registry.list().len(), 2);
        // Sorted by id: "sing-box" before "xray".
        assert_eq!(registry.list()[0].id, KernelId::SING_BOX);
        assert_eq!(registry.list()[1].id, KernelId::from("xray"));

        let resolved = registry.resolve_verified_binary(&KernelId::SING_BOX).unwrap();
        assert_eq!(resolved, bin_path);

        let missing_err = registry
            .resolve_verified_binary(&KernelId::from("xray"))
            .unwrap_err();
        assert_eq!(missing_err.kind(), KernelErrorKind::Io);

        let unregistered_err = registry
            .resolve_verified_binary(&KernelId::from("mihomo"))
            .unwrap_err();
        assert_eq!(unregistered_err.kind(), KernelErrorKind::Config);
    }

    #[test]
    fn registry_rejects_directory_and_tampered_binary() {
        let dir = tempdir().unwrap();
        let mut registry = KernelRegistry::new();

        registry.register(KernelEntry {
            id: KernelId::from("dir-kernel"),
            version: None,
            binary_path: dir.path().to_path_buf(),
            expected_sha256: None,
        });
        let err = registry
            .resolve_verified_binary(&KernelId::from("dir-kernel"))
            .unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::Integrity);

        let bin_path = dir.path().join("tampered");
        fs::write(&bin_path, b"modified").unwrap();
        registry.register(KernelEntry {
            id: KernelId::from("tampered"),
            version: None,
            binary_path: bin_path,
            expected_sha256: Some("a".repeat(64)),
        });
        let err = registry
            .resolve_verified_binary(&KernelId::from("tampered"))
            .unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::Integrity);
    }

    #[cfg(unix)]
    #[test]
    fn registry_rejects_dangling_symlink() {
        let dir = tempdir().unwrap();
        let link = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("nonexistent"), &link).unwrap();

        let mut registry = KernelRegistry::new();
        registry.register(KernelEntry {
            id: KernelId::from("dangling"),
            version: None,
            binary_path: link,
            expected_sha256: None,
        });
        let err = registry
            .resolve_verified_binary(&KernelId::from("dangling"))
            .unwrap_err();
        assert_eq!(err.kind(), KernelErrorKind::Io);
    }
}
