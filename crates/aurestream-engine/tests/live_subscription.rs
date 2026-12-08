//! Opt-in smoke test against a real provider subscription and the local Xray sidecar.
//! Set AURESTREAM_TEST_SUBSCRIPTION_URL; the URL and node credentials are never printed.

use std::path::PathBuf;
use std::process::Command;

use aurestream_config::decode_subscription_body;
use aurestream_engine::{BuildOptions, Engine, XrayEngine};

#[tokio::test]
async fn live_xhttp_subscription_builds_and_proxies() {
    let Ok(url) = std::env::var("AURESTREAM_TEST_SUBSCRIPTION_URL") else {
        eprintln!("SKIP: set AURESTREAM_TEST_SUBSCRIPTION_URL for live provider check");
        return;
    };
    let binary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/binaries/aurestream-core-x86_64-unknown-linux-gnu");
    if !binary.is_file() {
        eprintln!("SKIP: Linux Xray sidecar is not installed");
        return;
    }

    let response = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "20",
            "--max-filesize",
            "8388608",
            &url,
        ])
        .output()
        .expect("curl is needed for the optional live check");
    assert!(
        response.status.success(),
        "subscription download failed (status {})",
        response.status
    );
    assert!(
        response.stdout.len() <= 8 * 1024 * 1024,
        "subscription exceeds client size cap"
    );
    let body = std::str::from_utf8(&response.stdout).expect("subscription is UTF-8");
    let nodes = decode_subscription_body(body).expect("client decoded all subscription nodes");
    let xhttp: Vec<_> = nodes
        .iter()
        .filter(|node| node.network == "xhttp")
        .collect();
    eprintln!("decoded {} nodes, {} xhttp", nodes.len(), xhttp.len());
    let node = xhttp.first().expect("provider contains an xhttp node");

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("live-xhttp.json");
    let socks_port = 28790;
    let engine = XrayEngine::with_sidecar_path(&binary);
    engine
        .build_config_with_options(&config, node, BuildOptions::system_proxy(socks_port, 28791))
        .expect("client generated Xray config");
    let check = Command::new(&binary)
        .args(["run", "-test", "-c"])
        .arg(&config)
        .output()
        .expect("run Xray config test");
    assert!(
        check.status.success(),
        "bundled Xray rejected provider node config: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    eprintln!("bundled Xray accepts the provider's xhttp node");

    engine
        .start(&config)
        .await
        .expect("start local Xray SOCKS listener");
    let mut results = Vec::new();
    for (label, url) in [
        ("Cloudflare", "https://www.cloudflare.com/cdn-cgi/trace"),
        ("Google", "https://www.google.com/"),
    ] {
        let probe = Command::new("curl")
            .args([
                "-fsSL",
                "--max-time",
                "25",
                "--proxy",
                &format!("socks5h://127.0.0.1:{socks_port}"),
                "--noproxy",
                "",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                url,
            ])
            .output()
            .expect("run SOCKS probe");
        eprintln!(
            "{label} via xhttp: curl status {}, HTTP {}",
            probe.status,
            String::from_utf8_lossy(&probe.stdout)
        );
        results.push((label, probe));
    }
    engine.stop().await.expect("stop local Xray sidecar");
    for (label, probe) in results {
        assert!(
            probe.status.success(),
            "{label} via xhttp failed: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
    }
}
