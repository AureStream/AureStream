use std::path::{Path, PathBuf};

use async_trait::async_trait;
use aurestream_model::{KernelCapabilities, KernelId, ProxyNode, RoutePolicy, TrafficStats};
use serde::{Deserialize, Serialize};

use crate::error::KernelError;

/// Process launch specification returned by a [`KernelDriver`].
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Runtime options passed to [`KernelDriver::compile_config`].
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuntimeOpts {
    pub mixed_port: u16,
    pub api_port: u16,
    pub api_secret: String,
    pub enable_tun: bool,
    pub assets_dir: Option<PathBuf>,
}

/// Compiled configuration metadata ready to be started by [`crate::ProcessSupervisor`].
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct PreparedKernel {
    pub kernel_id: KernelId,
    pub config_path: PathBuf,
    pub mixed_port: u16,
    pub api_port: u16,
    pub api_secret: String,
    pub selected_node_id: String,
    pub compatible_node_ids: Vec<String>,
    pub skipped_nodes: Vec<(String, String)>,
}

/// Notification broadcast when a supervised kernel process exits unexpectedly.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct KernelExitEvent {
    pub generation: u64,
    pub code: Option<i32>,
    pub reason: String,
}

/// Diagnostic metrics produced after a successful [`crate::ProcessSupervisor::start`].
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct StartReport {
    pub generation: u64,
    pub pid: u32,
    pub core_version: String,
    pub check_ms: u128,
    pub ready_ms: u128,
    pub mixed_port: u16,
    pub api_port: u16,
}

/// Diagnostic metrics produced after [`crate::ProcessSupervisor::stop`].
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct StopReport {
    pub exit_code: Option<i32>,
    pub forced_kill: bool,
    pub elapsed_ms: u128,
    pub ports_released: bool,
}

/// Pluggable proxy kernel driver contract.
#[async_trait]
pub trait KernelDriver: Send + Sync {
    fn id(&self) -> KernelId;

    fn display_name(&self) -> &'static str;

    fn capabilities(&self) -> KernelCapabilities;

    fn supports_node(&self, node: &ProxyNode) -> Result<(), String>;

    fn compile_config(
        &self,
        nodes: &[ProxyNode],
        selected_node_id: &str,
        policy: &RoutePolicy,
        opts: &RuntimeOpts,
        out_path: &Path,
    ) -> Result<PreparedKernel, KernelError>;

    fn check_spec(&self, config_path: &Path) -> CommandSpec;

    fn launch_spec(&self, config_path: &Path) -> CommandSpec;

    async fn check_ready(&self, prepared: &PreparedKernel) -> Result<String, KernelError>;

    async fn hot_switch_node(
        &self,
        prepared: &PreparedKernel,
        node_id: &str,
    ) -> Result<(), KernelError>;

    async fn query_proxy_traffic(
        &self,
        prepared: &PreparedKernel,
    ) -> Result<TrafficStats, KernelError>;

    fn reset_session_metrics(&self);
}
