use aurestream_config::decode_subscription_body;

#[test]
fn decodes_vless_ws_sample() {
    let body = "vless://095909af-8903-4305-8a7d-07fd0fb8c0e3@162.159.38.162:443?security=tls&type=ws&host=example.com&path=%2F#node1";
    let nodes = decode_subscription_body(body).unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].tag, "node1");
    assert_eq!(nodes[0].server, "162.159.38.162");
    assert_eq!(nodes[0].protocol, "vless");
}

#[test]
fn generates_unique_tags_for_duplicate_names() {
    // Three nodes with the same name "HK Node"
    let body = r#"vless://uuid1@1.1.1.1:443?security=tls#HK%20Node
vless://uuid2@2.2.2.2:443?security=tls#HK%20Node
vless://uuid3@3.3.3.3:443?security=tls#HK%20Node"#;

    let nodes = decode_subscription_body(body).unwrap();
    assert_eq!(nodes.len(), 3);

    // All nodes should have the same display name
    assert_eq!(nodes[0].name, "HK Node");
    assert_eq!(nodes[1].name, "HK Node");
    assert_eq!(nodes[2].name, "HK Node");

    // But unique tags
    assert_eq!(nodes[0].tag, "HK Node#1");
    assert_eq!(nodes[1].tag, "HK Node#2");
    assert_eq!(nodes[2].tag, "HK Node#3");

    // Different servers
    assert_eq!(nodes[0].server, "1.1.1.1");
    assert_eq!(nodes[1].server, "2.2.2.2");
    assert_eq!(nodes[2].server, "3.3.3.3");
}

#[test]
fn preserves_unique_tags() {
    // Two nodes with different names should keep their original tags
    let body = r#"vless://uuid1@1.1.1.1:443?security=tls#Node1
vless://uuid2@2.2.2.2:443?security=tls#Node2"#;

    let nodes = decode_subscription_body(body).unwrap();
    assert_eq!(nodes.len(), 2);

    // Unique names should not get suffixes
    assert_eq!(nodes[0].tag, "Node1");
    assert_eq!(nodes[1].tag, "Node2");
}

#[test]
fn decodes_xhttp_alias_mode_and_extra() {
    let uri = "vless://uuid@edge.example:443?security=tls&type=splithttp&host=front.example&path=%2Fconnect&mode=packet-up&extra=%7B%22scMaxEachPostBytes%22%3A1000000%7D#xhttp";
    let node = decode_subscription_body(uri).unwrap().remove(0);
    assert_eq!(node.network, "xhttp");
    assert_eq!(node.path.as_deref(), Some("/connect"));
    assert_eq!(node.host.as_deref(), Some("front.example"));
    assert_eq!(node.xhttp_mode.as_deref(), Some("packet-up"));
    assert_eq!(node.xhttp_extra.as_ref().unwrap()["scMaxEachPostBytes"], 1000000);
}

#[test]
fn rejects_invalid_xhttp_extra_instead_of_dropping_it() {
    let uri = "vless://uuid@edge.example:443?type=xhttp&extra=%5B1%2C2%5D#bad";
    assert!(decode_subscription_body(uri).is_err());
}

#[test]
fn decodes_vmess_xhttp_mode_and_extra() {
    use base64::Engine as _;
    let json = r#"{"v":"2","ps":"vm-xhttp","add":"edge.example","port":"443","id":"uuid","net":"xhttp","path":"/x","mode":"stream-up","extra":{"scMaxEachPostBytes":1024}}"#;
    let uri = format!("vmess://{}", base64::engine::general_purpose::STANDARD.encode(json));
    let node = decode_subscription_body(&uri).unwrap().remove(0);
    assert_eq!(node.network, "xhttp");
    assert_eq!(node.xhttp_mode.as_deref(), Some("stream-up"));
    assert_eq!(node.xhttp_extra.as_ref().unwrap()["scMaxEachPostBytes"], 1024);
}
