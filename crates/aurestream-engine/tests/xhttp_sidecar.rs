//! Check the generated XHTTP config with the bundled Xray binary when available.

use std::path::{Path, PathBuf};
use std::process::Command;

use aurestream_config::decode_subscription_body;
use aurestream_engine::{BuildOptions, Engine, XrayEngine, XrayPolicy};

/// Xray loads geoip.dat/geosite.dat from the directory of the running binary.
/// They are gitignored build artifacts staged by `pnpm download-binaries`, so
/// stage them next to a copied binary in a temp dir to keep this test
/// self-contained on machines that only have the core binary checked out.
fn stage_xray(temp: &Path, binary: &Path) -> Option<PathBuf> {
    let staged_binary = temp.join("aurestream-core");
    std::fs::copy(binary, &staged_binary).ok()?;

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let resources = manifest.join("../../src-tauri/resources");
    for name in ["geoip.dat", "geosite.dat"] {
        let source = resources.join(name);
        if !source.is_file() {
            eprintln!(
                "skipping bundled Xray test: {} is missing (run `pnpm download-binaries`)",
                source.display()
            );
            return None;
        }
        std::fs::copy(source, temp.join(name)).ok()?;
    }
    Some(staged_binary)
}

#[test]
fn bundled_xray_accepts_xhttp_and_remote_policy() {
    if !cfg!(target_os = "linux") || !cfg!(target_arch = "x86_64") {
        return;
    }
    let binary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/binaries/aurestream-core-x86_64-unknown-linux-gnu");
    if !binary.is_file() {
        return;
    }
    let uri = "vless://095909af-8903-4305-8a7d-07fd0fb8c0e3@edge.example:443?security=tls&sni=front.example&type=xhttp&host=front.example&path=%2Fconnect&mode=packet-up&extra=%7B%22scMaxEachPostBytes%22%3A1000000%7D#xh";
    let node = decode_subscription_body(uri).unwrap().remove(0);
    let policy = XrayPolicy::from_value(serde_json::json!({
        "schemaVersion": 1,
        "modes": {
            "smart": {
                "dns": {"servers": [{"address":"https://dns.example/dns-query","tag":"dns-proxy"}]},
                "rules": [{"type":"field","domain":["domain:example.net"],"outboundTag":"proxy"}]
            }
        }
    }))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("xray.json");
    XrayEngine::new()
        .build_config_with_policy(
            &config,
            &node,
            BuildOptions::tun(17890, 19291),
            Some(&policy),
        )
        .unwrap();

    let Some(staged_binary) = stage_xray(dir.path(), &binary) else {
        return;
    };
    let output = Command::new(staged_binary)
        .args(["run", "-test", "-c"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Xray rejected XHTTP config (exit {:?}):\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
