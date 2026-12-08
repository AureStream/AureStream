//! Validate the TUN DNS outbound with an isolated local SRV server.
//! This starts a temporary Xray process without creating a TUN interface.

use std::net::UdpSocket;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use aurestream_config::ProxyNode;
use aurestream_engine::{BuildOptions, Engine, XrayEngine};
use serde_json::{json, Value};

struct StoppedOnDrop(Child);

impl Drop for StoppedOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn tun_dns_forwards_srv_queries_instead_of_returning_empty_answers() {
    if !cfg!(target_os = "linux") || !cfg!(target_arch = "x86_64") {
        return;
    }
    let binary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/binaries/aurestream-core-x86_64-unknown-linux-gnu");
    if !binary.is_file() {
        return;
    }

    let mut node = ProxyNode::new("proxy", "vless", "127.0.0.1", 443);
    node.uuid = Some("00000000-0000-0000-0000-000000000001".into());
    let dir = tempfile::tempdir().unwrap();
    let generated = dir.path().join("generated.json");
    XrayEngine::new()
        .build_config_with_options(&generated, &node, BuildOptions::tun(28690, 28691))
        .unwrap();
    let config: Value = serde_json::from_slice(&std::fs::read(&generated).unwrap()).unwrap();
    let mut dns_out = config["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outbound| outbound["tag"] == "dns-out")
        .expect("TUN DNS outbound")
        .clone();
    assert_eq!(dns_out["streamSettings"]["sockopt"]["dialerProxy"], "proxy");
    // The production detour is covered by the generated-config assertion and
    // the live proxy check; use a loopback DNS server to isolate SRV forwarding.
    dns_out.as_object_mut().unwrap().remove("streamSettings");

    let upstream = UdpSocket::bind("127.0.0.1:0").unwrap();
    upstream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let upstream_port = upstream.local_addr().unwrap().port();
    let listen_port = UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let isolated = json!({
        "log": {"loglevel": "warning"},
        "inbounds": [{"tag": "dns-in", "listen": "127.0.0.1", "port": listen_port,
            "protocol": "dokodemo-door", "settings": {"address": "127.0.0.1", "port": upstream_port, "network": "udp"}}],
        "outbounds": [dns_out],
        "routing": {"rules": [{"type": "field", "inboundTag": ["dns-in"], "outboundTag": "dns-out"}]}
    });
    let path = dir.path().join("isolated-dns.json");
    std::fs::write(&path, serde_json::to_vec(&isolated).unwrap()).unwrap();
    let check = Command::new(&binary)
        .args(["run", "-test", "-c"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "Xray rejected DNS config (exit {:?}):\nstdout: {}\nstderr: {}",
        check.status.code(),
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
    let _core = StoppedOnDrop(
        Command::new(&binary)
            .args(["run", "-c"])
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let mut query = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for part in ["_v2-origintunneld", "_tcp", "argotunnel", "com"] {
        query.push(part.len() as u8);
        query.extend(part.as_bytes());
    }
    query.extend([0, 0, 33, 0, 1]); // SRV, IN
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    std::thread::sleep(Duration::from_millis(400));
    client.send_to(&query, ("127.0.0.1", listen_port)).unwrap();

    let mut buf = [0u8; 4096];
    let (size, peer) = upstream
        .recv_from(&mut buf)
        .expect("SRV query should reach the upstream DNS server");
    assert_eq!(
        &buf[size - 4..size - 2],
        &[0, 33],
        "upstream must receive an SRV question"
    );
    let mut reply = query[..12].to_vec();
    reply[2..4].copy_from_slice(&[0x81, 0x80]);
    reply[6..8].copy_from_slice(&[0, 1]);
    reply.extend_from_slice(&query[12..]);
    let target = b"\x04edge\x04test\x00";
    reply.extend_from_slice(&[0xc0, 0x0c, 0, 33, 0, 1, 0, 0, 0, 30]);
    reply.extend_from_slice(&((6 + target.len()) as u16).to_be_bytes());
    reply.extend_from_slice(&[0, 1, 0, 0, 1, 187]);
    reply.extend_from_slice(target);
    upstream.send_to(&reply, peer).unwrap();
    let (size, _) = client
        .recv_from(&mut buf)
        .expect("SRV answer should return to the client");
    assert!(size >= query.len() + 12);
    assert_eq!(&buf[6..8], &[0, 1], "SRV response must include an answer");
}
