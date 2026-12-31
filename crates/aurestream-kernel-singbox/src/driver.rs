use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use aurestream_kernel::{CommandSpec, KernelDriver, KernelError, PreparedKernel, RuntimeOpts};
use aurestream_model::{KernelCapabilities, KernelId, Protocol, ProxyNode, RoutePolicy, TrafficStats};
use tokio::net::TcpStream;

use crate::clash_api::ClashApiClient;
use crate::config::{PROXY_SELECTOR_TAG, check_node_support, compile_singbox_config};
use crate::traffic::ProxyTrafficTracker;

const TCP_READY_TIMEOUT: Duration = Duration::from_secs(2);

/// [`KernelDriver`] implementation backed by the official unmodified `sing-box` binary.
pub struct SingBoxDriver {
    binary_path: PathBuf,
    api: ClashApiClient,
    tracker: Mutex<ProxyTrafficTracker>,
}

impl SingBoxDriver {
    pub fn new(binary_path: PathBuf) -> Result<Self, KernelError> {
        let api = ClashApiClient::new()?;
        Ok(Self {
            binary_path,
            api,
            tracker: Mutex::new(ProxyTrafficTracker::new()),
        })
    }
}

#[async_trait]
impl KernelDriver for SingBoxDriver {
    fn id(&self) -> KernelId {
        KernelId::SING_BOX
    }

    fn display_name(&self) -> &'static str {
        "sing-box"
    }

    fn capabilities(&self) -> KernelCapabilities {
        KernelCapabilities {
            supports_tun: true,
            supports_hot_switch: true,
            supported_protocols: vec![
                Protocol::Vless,
                Protocol::Vmess,
                Protocol::Trojan,
                Protocol::Shadowsocks,
                Protocol::Hysteria2,
                Protocol::Tuic,
                Protocol::Socks,
                Protocol::Http,
            ],
            supported_transports: vec![
                "tcp".into(),
                "ws".into(),
                "grpc".into(),
                "httpupgrade".into(),
                "http".into(),
            ],
        }
    }

    fn supports_node(&self, node: &ProxyNode) -> Result<(), String> {
        check_node_support(node)
    }

    fn compile_config(
        &self,
        nodes: &[ProxyNode],
        selected_node_id: &str,
        policy: &RoutePolicy,
        opts: &RuntimeOpts,
        out_path: &Path,
    ) -> Result<PreparedKernel, KernelError> {
        let (config, compatible_node_ids, skipped_nodes) =
            compile_singbox_config(nodes, selected_node_id, policy, opts)?;

        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|err| {
                    KernelError::io(format!(
                        "failed to create config directory `{}`: {err}",
                        parent.display()
                    ))
                })?;
            }
        }

        let json_bytes = serde_json::to_vec_pretty(&config)
            .map_err(|err| KernelError::config(format!("failed to serialize sing-box config: {err}")))?;
        fs::write(out_path, json_bytes).map_err(|err| {
            KernelError::io(format!(
                "failed to write sing-box config `{}`: {err}",
                out_path.display()
            ))
        })?;

        Ok(PreparedKernel {
            kernel_id: self.id(),
            config_path: out_path.to_path_buf(),
            mixed_port: opts.mixed_port,
            api_port: opts.api_port,
            api_secret: opts.api_secret.clone(),
            selected_node_id: selected_node_id.to_owned(),
            compatible_node_ids,
            skipped_nodes,
        })
    }

    fn check_spec(&self, config_path: &Path) -> CommandSpec {
        CommandSpec {
            program: self.binary_path.clone(),
            args: vec![
                "--disable-color".into(),
                "check".into(),
                "-c".into(),
                config_path.to_string_lossy().into_owned(),
            ],
            env: Vec::new(),
        }
    }

    fn launch_spec(&self, config_path: &Path) -> CommandSpec {
        CommandSpec {
            program: self.binary_path.clone(),
            args: vec![
                "--disable-color".into(),
                "run".into(),
                "-c".into(),
                config_path.to_string_lossy().into_owned(),
            ],
            env: Vec::new(),
        }
    }

    async fn check_ready(&self, prepared: &PreparedKernel) -> Result<String, KernelError> {
        let addr = format!("127.0.0.1:{}", prepared.mixed_port);
        match tokio::time::timeout(TCP_READY_TIMEOUT, TcpStream::connect(&addr)).await {
            Ok(Ok(_stream)) => {}
            Ok(Err(err)) => {
                return Err(KernelError::not_ready(format!(
                    "mixed inbound `{addr}` not ready: {err}"
                )));
            }
            Err(_) => {
                return Err(KernelError::not_ready(format!(
                    "timed out connecting to mixed inbound `{addr}`"
                )));
            }
        }

        self.api.check_version(prepared).await
    }

    async fn hot_switch_node(
        &self,
        prepared: &PreparedKernel,
        node_id: &str,
    ) -> Result<(), KernelError> {
        self.api
            .switch_selector(prepared, PROXY_SELECTOR_TAG, node_id)
            .await
    }

    async fn query_proxy_traffic(
        &self,
        prepared: &PreparedKernel,
    ) -> Result<TrafficStats, KernelError> {
        let resp = self.api.fetch_connections(prepared).await?;
        let mut tracker = self
            .tracker
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        Ok(tracker.record(&resp.connections))
    }

    fn reset_session_metrics(&self) {
        let mut tracker = self
            .tracker
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        tracker.reset();
    }
}
