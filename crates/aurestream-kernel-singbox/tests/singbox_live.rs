use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use aurestream_kernel::{KernelDriver, ProcessSupervisor, RuntimeOpts};
use aurestream_kernel_singbox::SingBoxDriver;
use aurestream_model::{RoutePolicy, RoutingMode};
use aurestream_sub_parser::parse_subscription;
use tempfile::tempdir;

const FALLBACK_SINGBOX_BIN: &str = "/home/wangruiyu/.gemini/antigravity/brain/5db3bf83-b05b-43e7-b899-43e31312434d/scratch/sing-box-bin/sing-box";

fn resolve_singbox_bin() -> Option<PathBuf> {
    if let Ok(val) = std::env::var("SINGBOX_BIN") {
        let p = PathBuf::from(val);
        if p.is_file() {
            return Some(p);
        }
    }
    let fallback = PathBuf::from(FALLBACK_SINGBOX_BIN);
    if fallback.is_file() {
        return Some(fallback);
    }
    None
}

fn free_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port()
}

fn distinct_free_ports() -> (u16, u16) {
    let l1 = TcpListener::bind(("127.0.0.1", 0)).expect("bind port 1");
    let l2 = TcpListener::bind(("127.0.0.1", 0)).expect("bind port 2");
    (
        l1.local_addr().expect("addr 1").port(),
        l2.local_addr().expect("addr 2").port(),
    )
}

#[tokio::test]
#[ignore = "spawns sing-box; run explicitly with --ignored"]
async fn singbox_live_check_start_hot_switch_traffic_and_stop() -> Result<(), Box<dyn std::error::Error>> {
    let Some(binary_path) = resolve_singbox_bin() else {
        eprintln!(
            "skipping singbox_live test: set SINGBOX_BIN or place binary at {FALLBACK_SINGBOX_BIN}"
        );
        return Ok(());
    };

    let sub = [
        "vless://11111111-2222-3333-4444-555555555555@vless.example.com:443?security=tls&sni=vless.example.com&fp=chrome&type=ws&path=%2Fws&host=cdn.vless.example.com#VLESS-WS",
        "trojan://secret-pass@trojan.example.com:443?security=tls&sni=trojan.example.com#Trojan-TLS",
        "hysteria2://hy2-pass@hy2.example.com:443?sni=hy2.example.com&obfs=salamander&obfs-password=obfs-pw#HY2",
        "vless://aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee@xhttp.example.com:443?security=tls&type=xhttp&path=%2Fxhttp#VLESS-XHTTP",
    ]
    .join("\n");

    let parsed = parse_subscription(&sub);
    assert!(
        parsed.warnings.is_empty(),
        "unexpected parse warnings: {:?}",
        parsed.warnings
    );
    assert_eq!(parsed.nodes.len(), 4);

    let first_compatible_id = parsed.nodes[0].id.clone();
    let second_compatible_id = parsed.nodes[1].id.clone();
    let xhttp_id = parsed.nodes[3].id.clone();

    let driver = Arc::new(SingBoxDriver::new(binary_path.clone())?);
    let tmp = tempdir()?;

    let policy = RoutePolicy {
        mode: RoutingMode::Smart,
        enable_ipv6: false,
        ..RoutePolicy::default()
    };

    // 1. Compile and `sing-box check` TUN configuration.
    let tun_cfg_path = tmp.path().join("tun.json");
    let tun_opts = RuntimeOpts {
        mixed_port: free_port(),
        api_port: free_port(),
        api_secret: "live-test-secret".into(),
        enable_tun: true,
        assets_dir: None,
    };
    let tun_prepared = driver.compile_config(
        &parsed.nodes,
        &first_compatible_id,
        &policy,
        &tun_opts,
        &tun_cfg_path,
    )?;
    assert_eq!(tun_prepared.compatible_node_ids.len(), 3);
    assert_eq!(tun_prepared.skipped_nodes.len(), 1);
    assert_eq!(tun_prepared.skipped_nodes[0].0, xhttp_id);

    let tun_spec = driver.check_spec(&tun_cfg_path);
    let tun_check_output = Command::new(&tun_spec.program)
        .args(&tun_spec.args)
        .output()?;
    assert!(
        tun_check_output.status.success(),
        "sing-box check failed for TUN config:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&tun_check_output.stderr),
        String::from_utf8_lossy(&tun_check_output.stdout),
    );

    // 2. Compile Smart SystemProxy config and run via ProcessSupervisor.
    let (mixed_port, api_port) = distinct_free_ports();
    let sys_cfg_path = tmp.path().join("system-proxy.json");
    let sys_opts = RuntimeOpts {
        mixed_port,
        api_port,
        api_secret: "live-test-secret".into(),
        enable_tun: false,
        assets_dir: None,
    };
    let prepared = driver.compile_config(
        &parsed.nodes,
        &first_compatible_id,
        &policy,
        &sys_opts,
        &sys_cfg_path,
    )?;
    assert_eq!(prepared.compatible_node_ids.len(), 3);
    assert_eq!(prepared.skipped_nodes.len(), 1);
    assert_eq!(prepared.skipped_nodes[0].0, xhttp_id);

    let supervisor = ProcessSupervisor::new(driver);
    let start_report = supervisor.start(prepared).await?;
    assert!(
        start_report.core_version.contains("sing-box"),
        "expected core_version to contain 'sing-box', got: {}",
        start_report.core_version
    );
    let pid = start_report.pid;
    assert!(pid > 0);

    // 3. Hot-switch between compatible nodes while keeping the exact same PID alive.
    supervisor.hot_switch_node(&second_compatible_id).await?;
    #[cfg(unix)]
    {
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) };
        assert_eq!(alive, 0, "sing-box process should still be alive after hot switch");
    }

    // 4. Query proxy-only traffic (no active proxied connections expected).
    let traffic = supervisor.query_proxy_traffic().await?;
    assert_eq!(traffic.upload, 0);
    assert_eq!(traffic.download, 0);

    // 5. Stop gracefully and verify clean termination and port release.
    let stop_report = supervisor.stop(Duration::from_secs(3)).await?;
    assert!(!stop_report.forced_kill, "expected graceful shutdown without SIGKILL");
    assert!(stop_report.ports_released, "expected mixed and api ports to be released");

    #[cfg(unix)]
    {
        let after = unsafe { libc::kill(pid as libc::pid_t, 0) };
        assert_ne!(after, 0, "sing-box process should have exited after stop");
    }

    Ok(())
}
