//! In-process `libXray` engine with guarded state machine and TUN external lifecycle.

mod config;

pub use config::{build_xray_config, write_xray_config, BuildOptions};

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::libxray::{resolve_asset_dir, resolve_libxray_path, shared_libxray, LibXray};
use crate::metrics::query_metrics_stats_for_tag;
use crate::state::{EngineState, StateMachine};
use crate::{
    Engine, EngineError, EngineExitEvent, KernelId, KernelLaunchSpec, ParsedNode, TrafficStats,
};

const CONFIG_FILENAME: &str = "xray-config.json";
const CORE_LOG_PREFIX: &str = "aurestream-core";

struct Runtime {
    sm: StateMachine,
    socks_port: Option<u16>,
    metrics_port: Option<u16>,
    generation: u64,
    lib: Option<Arc<LibXray>>,
}

/// Xray engine backed by in-process `libXray` FFI (system proxy) and external
/// lifecycle hooks (elevated TUN helpers).
pub struct XrayEngine {
    inner: Arc<Mutex<Runtime>>,
    exit_tx: broadcast::Sender<EngineExitEvent>,
    lib_path_override: Option<PathBuf>,
    asset_override: Option<PathBuf>,
    log_dir: Option<PathBuf>,
}

impl XrayEngine {
    pub fn new() -> Self {
        let (exit_tx, _) = broadcast::channel(16);
        Self {
            inner: Arc::new(Mutex::new(Runtime {
                sm: StateMachine::new(),
                socks_port: None,
                metrics_port: None,
                generation: 0,
                lib: None,
            })),
            exit_tx,
            lib_path_override: None,
            asset_override: None,
            log_dir: None,
        }
    }

    /// Prefer an explicit `libXray` shared library path (tests / custom installs).
    pub fn with_libxray_path(path: impl Into<PathBuf>) -> Self {
        let mut eng = Self::new();
        eng.lib_path_override = Some(path.into());
        eng
    }

    /// Prefer an explicit asset directory containing `geoip.dat` / `geosite.dat`.
    pub fn with_asset_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.asset_override = Some(path.into());
        self
    }

    /// Directory for `aurestream-core-YYYY-MM-DD.log`.
    pub fn with_log_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.log_dir = Some(path.into());
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Runtime> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn resolve_lib_path(&self) -> Result<PathBuf, EngineError> {
        if let Some(p) = &self.lib_path_override {
            if p.is_file() {
                return Ok(p.clone());
            }
            return Err(EngineError::not_ready(format!(
                "libXray override not found: {}",
                p.display()
            )));
        }
        resolve_libxray_path()
    }

    fn resolve_assets(&self) -> Option<PathBuf> {
        if let Some(p) = &self.asset_override {
            if p.join("geoip.dat").is_file() || p.join("geosite.dat").is_file() {
                return Some(p.clone());
            }
        }
        resolve_asset_dir()
    }

    /// Return the process-wide `LibXray` handle, loading it lazily if needed.
    pub fn libxray(&self) -> Result<Arc<LibXray>, EngineError> {
        if let Some(lib) = self.lock().lib.as_ref() {
            return Ok(Arc::clone(lib));
        }
        let path = self.resolve_lib_path()?;
        let lib = shared_libxray(&path)?;
        self.lock().lib = Some(Arc::clone(&lib));
        Ok(lib)
    }

    fn default_log_path(&self, enable_tun: bool) -> Option<PathBuf> {
        self.log_dir.as_ref().map(|dir| {
            if enable_tun {
                // Separate TUN helper log so root-owned writes never lock out user daily logs and macOS tails the exact file.
                dir.join(format!("{CORE_LOG_PREFIX}-helper.log"))
            } else {
                let today = chrono::Local::now().format("%Y-%m-%d");
                dir.join(format!("{CORE_LOG_PREFIX}-{today}.log"))
            }
        })
    }
}

impl Default for XrayEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Engine for XrayEngine {
    fn config_filename(&self) -> &'static str {
        CONFIG_FILENAME
    }

    fn launch_spec(&self) -> Result<KernelLaunchSpec, EngineError> {
        Ok(KernelLaunchSpec {
            id: KernelId::XRAY,
            config_filename: CONFIG_FILENAME,
            libxray_path: self.resolve_lib_path()?,
            asset_dir: self.resolve_assets(),
        })
    }

    fn build_config_with_options(
        &self,
        path: &Path,
        node: &ParsedNode,
        opts: BuildOptions,
    ) -> Result<(), EngineError> {
        self.build_config_with_template(path, node, opts, None)
    }

    fn build_config_with_template(
        &self,
        path: &Path,
        node: &ParsedNode,
        mut opts: BuildOptions,
        remote_template: Option<&Value>,
    ) -> Result<(), EngineError> {
        if opts.log_path.is_none() {
            opts.log_path = self.default_log_path(opts.enable_tun);
        }
        write_xray_config(path, node, opts, remote_template)
    }

    async fn start(&self, config: &Path) -> Result<(), EngineError> {
        let json_text = std::fs::read_to_string(config)
            .map_err(|e| EngineError::io(format!("read {}: {e}", config.display())))?;
        let (socks_port, metrics_port) = parse_ports_from_json(&json_text);

        {
            let mut guard = self.lock();
            guard.sm.transition(EngineState::Starting)?;
            guard.generation = guard.generation.wrapping_add(1);
            guard.socks_port = socks_port;
            guard.metrics_port = metrics_port;
        }

        let lib = match self.libxray() {
            Ok(lib) => lib,
            Err(err) => {
                let mut guard = self.lock();
                let _ = guard.sm.transition(EngineState::Failed {
                    reason: err.message().to_string(),
                });
                return Err(err);
            }
        };
        let asset_dir = self.resolve_assets();

        let run_result = tokio::task::spawn_blocking(move || {
            lib.run_xray(&json_text, asset_dir.as_deref())
        })
        .await
        .map_err(|e| EngineError::io(format!("run_xray task panicked: {e}")))
        .and_then(|r| r);

        match run_result {
            Ok(()) => {
                let mut guard = self.lock();
                guard.sm.transition(EngineState::Running)?;
                Ok(())
            }
            Err(err) => {
                let mut guard = self.lock();
                let _ = guard.sm.transition(EngineState::Failed {
                    reason: err.message().to_string(),
                });
                Err(err)
            }
        }
    }

    async fn stop(&self) -> Result<(), EngineError> {
        let lib = {
            let mut guard = self.lock();
            match guard.sm.state() {
                EngineState::Idle => return Ok(()),
                EngineState::Failed { .. } => {
                    guard.sm.transition(EngineState::Idle)?;
                    guard.socks_port = None;
                    guard.metrics_port = None;
                    return Ok(());
                }
                EngineState::Running => {
                    guard.sm.transition(EngineState::Stopping)?;
                    guard.lib.clone()
                }
                other => {
                    return Err(EngineError::illegal_transition(other.kind(), "stopping"));
                }
            }
        };

        let stop_res = if let Some(lib) = lib {
            tokio::task::spawn_blocking(move || lib.stop_xray())
                .await
                .map_err(|e| EngineError::io(format!("stop_xray task panicked: {e}")))
                .and_then(|r| r)
        } else {
            Ok(())
        };

        let mut guard = self.lock();
        guard.socks_port = None;
        guard.metrics_port = None;
        match stop_res {
            Ok(()) => {
                guard.sm.transition(EngineState::Idle)?;
                Ok(())
            }
            Err(err) => {
                let _ = guard.sm.transition(EngineState::Failed {
                    reason: err.message().to_string(),
                });
                Err(err)
            }
        }
    }

    async fn query_outbound_traffic(
        &self,
        outbound_tag: &str,
    ) -> Result<TrafficStats, EngineError> {
        let metrics_port = {
            let guard = self.lock();
            if guard.sm.state() != EngineState::Running {
                return Err(EngineError::not_ready("engine is not running"));
            }
            guard
                .metrics_port
                .ok_or_else(|| EngineError::not_ready("metrics port not configured"))?
        };
        query_metrics_stats_for_tag(metrics_port, outbound_tag).await
    }

    fn state(&self) -> EngineState {
        self.lock().sm.state()
    }

    fn subscribe_exit_events(&self) -> broadcast::Receiver<EngineExitEvent> {
        self.exit_tx.subscribe()
    }

    fn begin_external_start(
        &self,
        socks_port: u16,
        metrics_port: u16,
    ) -> Result<(), EngineError> {
        let mut guard = self.lock();
        guard.sm.transition(EngineState::Starting)?;
        guard.generation = guard.generation.wrapping_add(1);
        guard.socks_port = Some(socks_port);
        guard.metrics_port = Some(metrics_port);
        Ok(())
    }

    fn finish_external_start(&self) -> Result<(), EngineError> {
        self.lock().sm.transition(EngineState::Running)
    }

    fn fail_external_start(&self, reason: String) -> Result<(), EngineError> {
        let mut guard = self.lock();
        guard.socks_port = None;
        guard.metrics_port = None;
        guard.sm.transition(EngineState::Failed { reason })
    }

    fn finish_external_stop(&self) -> Result<(), EngineError> {
        let mut guard = self.lock();
        guard.socks_port = None;
        guard.metrics_port = None;
        match guard.sm.state() {
            EngineState::Idle => Ok(()),
            EngineState::Running => {
                guard.sm.transition(EngineState::Stopping)?;
                guard.sm.transition(EngineState::Idle)
            }
            EngineState::Stopping | EngineState::Failed { .. } => {
                guard.sm.transition(EngineState::Idle)
            }
            EngineState::Starting => {
                guard.sm.transition(EngineState::Failed {
                    reason: "stopped while starting".into(),
                })?;
                guard.sm.transition(EngineState::Idle)
            }
        }
    }
}

fn parse_ports_from_json(text: &str) -> (Option<u16>, Option<u16>) {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return (None, None);
    };
    let socks = v
        .get("inbounds")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find_map(|ib| {
                let proto = ib.get("protocol").and_then(Value::as_str).unwrap_or("");
                if matches!(proto, "mixed" | "socks") {
                    ib.get("port")
                        .and_then(Value::as_u64)
                        .and_then(|p| u16::try_from(p).ok())
                } else {
                    None
                }
            })
        });
    let metrics = v
        .get("metrics")
        .and_then(|m| m.get("listen"))
        .and_then(Value::as_str)
        .and_then(|listen| listen.rsplit_once(':'))
        .and_then(|(_, port)| port.parse::<u16>().ok());
    (socks, metrics)
}

/// Shared handle type for AppState.
pub type SharedXrayEngine = Arc<XrayEngine>;
