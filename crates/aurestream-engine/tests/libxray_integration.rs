use std::path::PathBuf;

use aurestream_engine::{
    build_xray_config, query_metrics_stats, BuildOptions, Engine, EngineState, LibXray,
    PingBatchItem, XrayEngine,
};
use serde_json::json;

/// `libXray` has a single process-global `coreServer` instance, and `pingBatch`
/// refuses to run while `coreServer != nil`. Serialize tests that start Xray or
/// invoke `pingBatch`.
static XRAY_RUNTIME_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn dev_libxray_path() -> PathBuf {
    let name = if cfg!(target_os = "macos") {
        "libXray.dylib"
    } else if cfg!(target_os = "windows") {
        "libXray.dll"
    } else {
        "libXray.so"
    };
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/resources")
        .join(name)
}

#[test]
fn libxray_version_and_convert_share_links() {
    let lib = LibXray::load(&dev_libxray_path()).expect("load libXray");
    let ver = lib.xray_version().expect("xray version");
    assert!(!ver.is_empty());

    let links = concat!(
        "vless://11111111-1111-1111-1111-111111111111@example.com:443?encryption=none&security=reality&sni=www.example.com&fp=chrome&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=0102&type=xhttp&path=%2Fxhttp&mode=auto#VLESS-Node\n",
        "trojan://secret@trojan.example.com:443?security=tls#Trojan-Node"
    );
    let nodes = lib.convert_share_links(links).expect("convert links");
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].name, "VLESS-Node");
    assert_eq!(nodes[0].protocol, "vless");
    assert_eq!(nodes[0].server, "example.com");
    assert_eq!(nodes[0].port, 443);
    assert!(!nodes[0].id.is_empty());

    assert_eq!(nodes[1].name, "Trojan-Node");
    assert_eq!(nodes[1].protocol, "trojan");
    assert_eq!(nodes[1].server, "trojan.example.com");
    assert_eq!(nodes[1].port, 443);

    // Deterministic IDs across repeated conversions.
    let nodes_again = lib.convert_share_links(links).expect("convert links again");
    assert_eq!(nodes[0].id, nodes_again[0].id);
    assert_eq!(nodes[1].id, nodes_again[1].id);
}

#[test]
fn build_config_merges_hard_protection_remote_template_and_metrics() {
    let lib = LibXray::load(&dev_libxray_path()).expect("load libXray");
    let nodes = lib
        .convert_share_links("trojan://secret@trojan.example.com:443?security=tls#Test")
        .unwrap();

    let remote_template = json!({
        "modes": {
            "smart": {
                "dns": { "servers": ["1.1.1.1"] },
                "routing": {
                    "domainStrategy": "IPIfNonMatch",
                    "rules": [
                        { "type": "field", "domain": ["domain:custom.test"], "outboundTag": "proxy" }
                    ]
                },
                "inbounds": [
                    { "tag": "mixed-in", "listen": "127.0.0.1", "port": 1080, "protocol": "mixed" },
                    { "tag": "api", "listen": "127.0.0.1", "port": 10809, "protocol": "dokodemo-door" }
                ],
                "api": { "tag": "api", "services": ["StatsService"] }
            }
        }
    });

    let opts = BuildOptions::system_proxy(10808, 18992).with_log_path("/tmp/aurestream-core.log");
    let cfg = build_xray_config(&nodes[0], opts, Some(&remote_template)).expect("build config");

    assert_eq!(cfg["metrics"]["listen"], "127.0.0.1:18992");
    assert_eq!(cfg["metrics"]["tag"], "metrics_out");
    assert_eq!(cfg["stats"], json!({}));
    assert_eq!(cfg["policy"]["system"]["statsOutboundUplink"], true);
    assert_eq!(cfg["policy"]["system"]["statsOutboundDownlink"], true);
    assert_eq!(cfg["log"]["error"], "/tmp/aurestream-core.log");
    assert!(cfg.get("api").is_none());

    let inbounds = cfg["inbounds"].as_array().unwrap();
    assert!(!inbounds.iter().any(|ib| ib["tag"] == "api"));
    let mixed = inbounds.iter().find(|ib| ib["protocol"] == "mixed").unwrap();
    assert_eq!(mixed["port"], 10808);

    let outbounds = cfg["outbounds"].as_array().unwrap();
    assert_eq!(outbounds[0]["tag"], "proxy");
    assert_eq!(outbounds[0]["protocol"], "trojan");
    assert!(outbounds.iter().any(|ob| ob["tag"] == "direct"));
    assert!(outbounds.iter().any(|ob| ob["tag"] == "block"));

    let rules = cfg["routing"]["rules"].as_array().unwrap();
    assert_eq!(rules[0]["domain"], json!(["domain:chilix.ccwu.cc"]));
    assert_eq!(rules[0]["outboundTag"], "direct");
    assert!(rules.iter().any(|r| r["domain"] == json!(["domain:custom.test"])));
    assert_eq!(cfg["dns"]["servers"], json!(["1.1.1.1"]));
}

#[test]
fn build_config_tun_adds_tun_inbound_and_dns_out() {
    let lib = LibXray::load(&dev_libxray_path()).expect("load libXray");
    let nodes = lib
        .convert_share_links("trojan://secret@trojan.example.com:443?security=tls#TunTest")
        .unwrap();

    let opts = BuildOptions::tun(10808, 18992);
    let cfg = build_xray_config(&nodes[0], opts, None).expect("build tun config");

    let inbounds = cfg["inbounds"].as_array().unwrap();
    let tun = inbounds
        .iter()
        .find(|ib| ib["tag"] == "tun-in")
        .expect("tun-in present");
    assert_eq!(tun["protocol"], "tun");
    assert_eq!(tun["settings"]["name"], "utun233");
    let routes = tun["settings"]["autoSystemRoutingTable"]
        .as_array()
        .expect("autoSystemRoutingTable");
    assert!(!routes.is_empty());
    assert!(!routes.contains(&json!("0.0.0.0/0")));

    let outbounds = cfg["outbounds"].as_array().unwrap();
    assert!(outbounds.iter().any(|ob| ob["tag"] == "dns-out"));
}

#[tokio::test]
async fn libxray_run_metrics_stop_lifecycle() {
    let _guard = XRAY_RUNTIME_LOCK.lock().await;
    let lib = LibXray::load(&dev_libxray_path()).expect("load libXray");
    let cfg = json!({
        "log": {"loglevel": "warning"},
        "stats": {},
        "metrics": {"tag": "metrics_out", "listen": "127.0.0.1:18993"},
        "policy": {"system": {"statsOutboundUplink": true, "statsOutboundDownlink": true}},
        "inbounds": [{"tag": "mixed-in", "listen": "127.0.0.1", "port": 18994, "protocol": "mixed"}],
        "outbounds": [{"tag": "proxy", "protocol": "freedom"}]
    });
    lib.run_xray(&cfg.to_string(), None).expect("runXray");
    assert!(lib.get_xray_state().expect("state"));
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let stats = query_metrics_stats(18993).await.expect("query metrics");
    assert_eq!(stats.upload, 0);
    assert_eq!(stats.download, 0);
    lib.stop_xray().expect("stopXray");
    assert!(!lib.get_xray_state().expect("stopped"));
}

#[tokio::test]
async fn xray_engine_start_query_stop_lifecycle() {
    let _guard = XRAY_RUNTIME_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("xray-config.json");
    let cfg = json!({
        "log": {"loglevel": "warning"},
        "stats": {},
        "metrics": {"tag": "metrics_out", "listen": "127.0.0.1:18995"},
        "policy": {"system": {"statsOutboundUplink": true, "statsOutboundDownlink": true}},
        "inbounds": [{"tag": "mixed-in", "listen": "127.0.0.1", "port": 18996, "protocol": "mixed"}],
        "outbounds": [{"tag": "proxy", "protocol": "freedom"}]
    });
    std::fs::write(&cfg_path, cfg.to_string()).unwrap();

    let engine = XrayEngine::with_libxray_path(dev_libxray_path());
    assert_eq!(engine.state(), EngineState::Idle);
    engine.start(&cfg_path).await.expect("engine start");
    assert_eq!(engine.state(), EngineState::Running);

    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    let stats = engine
        .query_outbound_traffic("proxy")
        .await
        .expect("query_outbound_traffic");
    assert_eq!(stats.upload, 0);
    assert_eq!(stats.download, 0);

    engine.stop().await.expect("engine stop");
    assert_eq!(engine.state(), EngineState::Idle);
}

#[tokio::test]
async fn libxray_ping_batch_chunks_more_than_five_items() {
    let _guard = XRAY_RUNTIME_LOCK.lock().await;
    let lib = LibXray::load(&dev_libxray_path()).expect("load libXray");
    // Construct 6 unreachable localhost proxy items to verify chunking (>5)
    // without depending on external internet access.
    let items: Vec<PingBatchItem> = (0..6)
        .map(|i| {
            let cfg = json!({
                "outbounds": [{
                    "tag": format!("p{i}"),
                    "protocol": "socks",
                    "settings": { "servers": [{ "address": "127.0.0.1", "port": 1 }] }
                }]
            });
            PingBatchItem {
                xray_json: cfg.to_string(),
                outbound_tag: format!("p{i}"),
            }
        })
        .collect();

    let results = lib
        .ping_batch(&items, 1, "http://127.0.0.1:1/generate_204")
        .expect("ping_batch chunks 6 items");
    assert_eq!(results.len(), 6);
    assert!(results.iter().all(|r| !r.success));
}
