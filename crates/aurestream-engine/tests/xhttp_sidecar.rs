//! Check the generated XHTTP config with the bundled Xray binary when available.

use std::path::PathBuf;
use std::process::Command;

use aurestream_config::decode_subscription_body;
use aurestream_engine::{BuildOptions, Engine, XrayEngine, XrayPolicy};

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
    let output = Command::new(binary)
        .args(["run", "-test", "-c"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Xray rejected XHTTP config: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
