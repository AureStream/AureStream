//! Kernel-agnostic engine IPC orchestration, zero-restart hot switch,
//! proxy-only traffic reporting, and `engine-state` / `kernel-status-changed` events.

use std::collections::HashMap;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aurestream_api_client::{ApiClient, ApiError, UsageResponse};
use aurestream_kernel::{
    KernelDriver, KernelEntry, KernelRegistry, ProcessSupervisor, RuntimeOpts,
};
use aurestream_kernel_singbox::SingBoxDriver;
use aurestream_model::{
    CaptureMode, EngineState, KernelId, KernelStatusInfo, ProxyNode, RoutePolicy, RoutingMode,
    TrafficStats,
};
use aurestream_platform_proxy::{clear_system_proxy, set_system_proxy};
use aurestream_platform_tun::{self as platform_tun, TunServiceState, TunStartSpec};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::Mutex as AsyncMutex;

use crate::commands::subs::{api_client, emit_subs_updated, is_expired_token};
use crate::persist::{read_json_opt, write_json};
use crate::state::{AuthState, Prefs, SubsState, PREFS_FILE};

pub const ENGINE_STATE_EVENT: &str = "engine-state";
pub const TRAFFIC_LOCAL_UPDATED_EVENT: &str = "traffic-local-updated";
pub const KERNEL_STATUS_CHANGED_EVENT: &str = "kernel-status-changed";

const RUNTIME_SESSION_FILE: &str = "engine-runtime.json";
const SINGBOX_CONFIG_FILE: &str = "sing-box-config.json";
const DEFAULT_MIXED_PORT: u16 = 10808;
const DEFAULT_API_PORT: u16 = 10809;
const PROXY_HOST: &str = "127.0.0.1";
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(3);
const TRAFFIC_SAMPLE_INTERVAL: Duration = Duration::from_secs(60);
const TRAFFIC_REPORT_INTERVAL: Duration = Duration::from_secs(30 * 60);
const TRAFFIC_REPORT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeSession {
    #[serde(default)]
    session_id: String,
    capture_mode: CaptureMode,
    #[serde(default)]
    kernel_id: String,
}

#[derive(Debug, Clone)]
struct TrafficSession {
    subscription_id: String,
    observed: TrafficStats,
}

#[derive(Debug, Default)]
struct TrafficAccounting {
    current: Option<TrafficSession>,
    pending: HashMap<String, TrafficStats>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct PendingTrafficPayload {
    subscription_id: String,
    upload: u64,
    download: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct TrafficLocalUpdatedPayload {
    pending: Vec<PendingTrafficPayload>,
}

impl TrafficAccounting {
    fn record_observation(&mut self, current: TrafficStats) {
        let Some(session) = self.current.as_mut() else {
            return;
        };
        let delta = TrafficStats {
            upload: current.upload.saturating_sub(session.observed.upload),
            download: current.download.saturating_sub(session.observed.download),
        };
        session.observed = current;
        if delta.upload == 0 && delta.download == 0 {
            return;
        }
        let pending = self
            .pending
            .entry(session.subscription_id.clone())
            .or_default();
        pending.upload = pending.upload.saturating_add(delta.upload);
        pending.download = pending.download.saturating_add(delta.download);
    }

    fn acknowledge(&mut self, subscription_id: &str, sent: TrafficStats) {
        if let Some(pending) = self.pending.get_mut(subscription_id) {
            pending.upload = pending.upload.saturating_sub(sent.upload);
            pending.download = pending.download.saturating_sub(sent.download);
            if pending.upload == 0 && pending.download == 0 {
                self.pending.remove(subscription_id);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatePayload {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_node: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_node_id: Option<String>,
    pub capture_mode: String,
}

/// App-owned kernel registry, process supervisor, and persisted preferences.
pub struct EngineAppState {
    registry: KernelRegistry,
    supervisor: Arc<ProcessSupervisor>,
    driver: Arc<dyn KernelDriver>,
    prefs: Mutex<Prefs>,
    selected_node_name: Mutex<Option<String>>,
    capture_mode: Mutex<CaptureMode>,
    session_id: Mutex<Option<String>>,
    traffic: Mutex<TrafficAccounting>,
    last_emitted: Mutex<EngineStatePayload>,
    gate: AsyncMutex<()>,
    prefs_path: PathBuf,
    runtime_session_path: PathBuf,
    config_path: PathBuf,
    assets_dir: Option<PathBuf>,
    mixed_port: u16,
}

fn singbox_binary_filename() -> &'static str {
    if cfg!(target_os = "windows") {
        "sing-box.exe"
    } else {
        "sing-box"
    }
}

fn resolve_singbox_binary(app: &AppHandle) -> PathBuf {
    if let Ok(env_path) = std::env::var("AURESTREAM_SINGBOX_PATH") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return p;
        }
    }

    let name = singbox_binary_filename();
    if let Ok(res_dir) = app.path().resource_dir() {
        for candidate in [
            res_dir.join("resources").join("kernels").join(name),
            res_dir.join("kernels").join(name),
            res_dir.join(name),
        ] {
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    for candidate in [
        PathBuf::from("src-tauri/resources/kernels").join(name),
        PathBuf::from("resources/kernels").join(name),
        PathBuf::from("/usr/lib/AureStream/kernels").join(name),
    ] {
        if candidate.is_file() {
            return candidate;
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    // Fallback path reported clearly in kernel status when not yet downloaded.
    app.path()
        .resource_dir()
        .map(|d| d.join("kernels").join(name))
        .unwrap_or_else(|_| PathBuf::from(name))
}

fn resolve_assets_dir(app: &AppHandle) -> Option<PathBuf> {
    if let Ok(res_dir) = app.path().resource_dir() {
        for candidate in [res_dir.join("resources"), res_dir] {
            if candidate.join("geosite-cn.srs").is_file()
                || candidate.join("geoip-cn.srs").is_file()
            {
                return Some(candidate);
            }
        }
    }
    for candidate in [
        PathBuf::from("src-tauri/resources"),
        PathBuf::from("resources"),
    ] {
        if candidate.join("geosite-cn.srs").is_file() || candidate.join("geoip-cn.srs").is_file() {
            return Some(candidate);
        }
    }
    None
}

fn read_expected_sha256(binary_path: &Path) -> Option<String> {
    let marker = binary_path.with_extension("sha256");
    let raw = fs::read_to_string(marker).ok()?;
    let hex = raw.split_whitespace().next()?.trim();
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| hex.to_string())
}

fn probe_singbox_version(binary_path: &Path) -> Option<String> {
    if !binary_path.is_file() {
        return None;
    }
    let mut cmd = std::process::Command::new(binary_path);
    cmd.arg("version").stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first = stdout.lines().map(str::trim).find(|l| !l.is_empty())?;
    let version = first
        .split_once("version ")
        .map(|(_, rest)| rest.trim())
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or(first);
    (!version.is_empty()).then(|| version.to_string())
}

impl EngineAppState {
    pub fn load(app: &AppHandle) -> Result<Self, String> {
        let dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("app data dir: {e}"))?;
        fs::create_dir_all(&dir).map_err(|e| format!("create app data dir: {e}"))?;
        let prefs_path = dir.join(PREFS_FILE);
        let runtime_session_path = dir.join(RUNTIME_SESSION_FILE);
        let prefs = Prefs::load(&prefs_path);

        let singbox_bin = resolve_singbox_binary(app);
        let version = probe_singbox_version(&singbox_bin);
        let expected_sha256 = read_expected_sha256(&singbox_bin);
        let mut registry = KernelRegistry::new();
        registry.register(KernelEntry {
            id: KernelId::SING_BOX,
            version,
            binary_path: singbox_bin.clone(),
            expected_sha256,
        });

        let driver: Arc<dyn KernelDriver> = Arc::new(
            SingBoxDriver::new(singbox_bin)
                .map_err(|e| format!("init SingBoxDriver: {e}"))?,
        );
        let supervisor = Arc::new(ProcessSupervisor::new(Arc::clone(&driver)));

        let initial = EngineStatePayload {
            state: "idle".into(),
            reason: None,
            selected_node: None,
            selected_node_id: prefs.selected_node_id.clone(),
            capture_mode: CaptureMode::Off.as_str().into(),
        };

        Ok(Self {
            registry,
            supervisor,
            driver,
            prefs: Mutex::new(prefs),
            selected_node_name: Mutex::new(None),
            capture_mode: Mutex::new(CaptureMode::Off),
            session_id: Mutex::new(None),
            traffic: Mutex::new(TrafficAccounting::default()),
            last_emitted: Mutex::new(initial),
            gate: AsyncMutex::new(()),
            prefs_path,
            runtime_session_path,
            config_path: dir.join(SINGBOX_CONFIG_FILE),
            assets_dir: resolve_assets_dir(app),
            mixed_port: DEFAULT_MIXED_PORT,
        })
    }

    pub fn active_driver(&self) -> &dyn KernelDriver {
        self.driver.as_ref()
    }

    pub fn prefs(&self) -> Prefs {
        self.prefs.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn selected_node(&self) -> Option<String> {
        self.selected_node_name
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn selected_node_id(&self) -> Option<String> {
        self.prefs
            .lock()
            .ok()
            .and_then(|g| g.selected_node_id.clone())
    }

    pub fn capture_mode(&self) -> CaptureMode {
        self.capture_mode
            .lock()
            .map(|g| *g)
            .unwrap_or(CaptureMode::Off)
    }

    pub fn last_payload(&self) -> EngineStatePayload {
        self.last_emitted
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| EngineStatePayload {
                state: "idle".into(),
                reason: None,
                selected_node: self.selected_node(),
                selected_node_id: self.selected_node_id(),
                capture_mode: self.capture_mode().as_str().into(),
            })
    }

    pub fn kernel_statuses(&self) -> Vec<KernelStatusInfo> {
        self.registry
            .list()
            .into_iter()
            .map(|entry| {
                let installed = entry.binary_path.is_file();
                let is_active = entry.id == self.driver.id();
                KernelStatusInfo {
                    id: entry.id.clone(),
                    display_name: if is_active {
                        self.driver.display_name().to_string()
                    } else {
                        entry.id.as_str().to_string()
                    },
                    version: entry.version.clone(),
                    installed,
                    binary_path: Some(entry.binary_path.to_string_lossy().into_owned()),
                    active: is_active,
                    capabilities: self.driver.capabilities(),
                }
            })
            .collect()
    }

    fn save_selection(
        &self,
        node: &ProxyNode,
        capture_mode: Option<CaptureMode>,
        smart_routing: Option<bool>,
    ) -> Result<(), String> {
        let mut next = self.prefs();
        next.selected_node_id = Some(node.id.clone());
        if let Some(mode) = capture_mode {
            if mode != CaptureMode::Off {
                next.capture_mode = mode.as_str().to_string();
            }
        }
        if let Some(smart) = smart_routing {
            next.smart_routing = smart;
        }
        next.save(&self.prefs_path)?;

        if let Ok(mut g) = self.prefs.lock() {
            *g = next;
        }
        if let Ok(mut g) = self.selected_node_name.lock() {
            *g = Some(node.name.clone());
        }
        if let Ok(mut g) = self.last_emitted.lock() {
            g.selected_node = Some(node.name.clone());
            g.selected_node_id = Some(node.id.clone());
        }
        Ok(())
    }

    fn record_emitted(&self, payload: &EngineStatePayload) {
        if let Ok(mut guard) = self.last_emitted.lock() {
            *guard = payload.clone();
        }
    }

    fn payload_for(&self, state: EngineState) -> EngineStatePayload {
        let (state_str, reason) = match state {
            EngineState::Idle => ("idle".into(), None),
            EngineState::Starting => ("starting".into(), None),
            EngineState::Running => ("running".into(), None),
            EngineState::Stopping => ("stopping".into(), None),
            EngineState::Failed { reason } => ("failed".into(), Some(reason)),
        };
        EngineStatePayload {
            state: state_str,
            reason,
            selected_node: self.selected_node(),
            selected_node_id: self.selected_node_id(),
            capture_mode: self.capture_mode().as_str().into(),
        }
    }

    fn set_capture_mode_in_memory(&self, mode: CaptureMode) {
        if let Ok(mut g) = self.capture_mode.lock() {
            *g = mode;
        }
    }

    fn begin_capture(&self, mode: CaptureMode) -> Result<(), String> {
        if mode == CaptureMode::Off {
            return Err("invalid_capture_mode".into());
        }
        let session_id = new_session_id();
        *self
            .session_id
            .lock()
            .map_err(|_| "engine session lock poisoned".to_string())? = Some(session_id.clone());
        self.set_capture_mode_in_memory(mode);
        log::info!(
            "engine session begin id={} mode={}",
            session_id,
            mode.as_str()
        );
        Ok(())
    }

    fn arm_runtime_cleanup(&self) -> Result<(), String> {
        let capture_mode = self.capture_mode();
        let session_id = self
            .session_id
            .lock()
            .map_err(|_| "engine session lock poisoned".to_string())?
            .clone()
            .ok_or_else(|| "engine_session_missing".to_string())?;
        write_json(
            &self.runtime_session_path,
            &RuntimeSession {
                session_id,
                capture_mode,
                kernel_id: self.driver.id().as_str().to_string(),
            },
        )
    }

    fn persisted_capture_mode(&self) -> Option<CaptureMode> {
        read_runtime_session(&self.runtime_session_path).map(|session| session.capture_mode)
    }

    fn cleanup_mode(&self) -> CaptureMode {
        match self.capture_mode() {
            CaptureMode::Off => self.persisted_capture_mode().unwrap_or(CaptureMode::Off),
            mode => mode,
        }
    }

    fn finish_capture_cleanup(&self, remove_marker: bool) {
        self.set_capture_mode_in_memory(CaptureMode::Off);
        if let Ok(mut session_id) = self.session_id.lock() {
            *session_id = None;
        }
        if remove_marker && self.runtime_session_path.exists() {
            let _ = fs::remove_file(&self.runtime_session_path);
        }
    }

    fn begin_traffic_session(&self, subscription_id: String) {
        if subscription_id.is_empty() {
            return;
        }
        if let Ok(mut traffic) = self.traffic.lock() {
            traffic.current = Some(TrafficSession {
                subscription_id,
                observed: TrafficStats::default(),
            });
        }
    }

    fn finish_traffic_session(&self) {
        if let Ok(mut traffic) = self.traffic.lock() {
            traffic.current = None;
        }
    }

    fn pending_traffic(&self) -> Vec<(String, TrafficStats)> {
        self.traffic
            .lock()
            .map(|traffic| {
                traffic
                    .pending
                    .iter()
                    .filter(|(_, stats)| stats.upload > 0 || stats.download > 0)
                    .map(|(id, stats)| (id.clone(), *stats))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn pending_traffic_payload(&self) -> TrafficLocalUpdatedPayload {
        let mut pending = self
            .pending_traffic()
            .into_iter()
            .map(|(subscription_id, stats)| PendingTrafficPayload {
                subscription_id,
                upload: stats.upload,
                download: stats.download,
            })
            .collect::<Vec<_>>();
        pending.sort_by(|a, b| a.subscription_id.cmp(&b.subscription_id));
        TrafficLocalUpdatedPayload { pending }
    }

    fn acknowledge_traffic(&self, subscription_id: &str, sent: TrafficStats) {
        if let Ok(mut traffic) = self.traffic.lock() {
            traffic.acknowledge(subscription_id, sent);
        }
    }
}

fn read_runtime_session(path: &PathBuf) -> Option<RuntimeSession> {
    read_json_opt(path).ok().flatten()
}

fn new_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{}-{nanos}", std::process::id())
}

fn allocate_api_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(DEFAULT_API_PORT)
}

fn make_api_secret() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("as-{}-{nanos:x}", std::process::id())
}

fn emit_engine_state(app: &AppHandle, engine_state: &EngineAppState, payload: &EngineStatePayload) {
    engine_state.record_emitted(payload);
    let _ = app.emit(ENGINE_STATE_EVENT, payload.clone());
    crate::tray::refresh_tray(app);
}

fn emit_local_traffic(app: &AppHandle, engine_state: &EngineAppState) {
    let _ = app.emit(
        TRAFFIC_LOCAL_UPDATED_EVENT,
        engine_state.pending_traffic_payload(),
    );
}

fn emit_from(app: &AppHandle, engine_state: &EngineAppState, state: EngineState) {
    emit_engine_state(app, engine_state, &engine_state.payload_for(state));
}

fn emit_failed(app: &AppHandle, engine_state: &EngineAppState, reason: impl Into<String>) {
    emit_engine_state(
        app,
        engine_state,
        &EngineStatePayload {
            state: "failed".into(),
            reason: Some(reason.into()),
            selected_node: engine_state.selected_node(),
            selected_node_id: engine_state.selected_node_id(),
            capture_mode: engine_state.capture_mode().as_str().into(),
        },
    );
}

fn require_auth(auth: &AuthState) -> Result<(), String> {
    auth.access_token()
        .ok_or_else(|| "not_authenticated".to_string())?;
    Ok(())
}

fn match_node(
    nodes: &[ProxyNode],
    requested_id: Option<&str>,
    remembered_id: Option<&str>,
    driver: &dyn KernelDriver,
) -> Result<ProxyNode, String> {
    if nodes.is_empty() {
        return Err("no_nodes".into());
    }
    for candidate in [requested_id, remembered_id]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(node) = nodes.iter().find(|n| n.id == candidate) {
            if let Err(reason) = driver.supports_node(node) {
                return Err(format!("节点 `{}` 不兼容当前内核: {reason}", node.name));
            }
            return Ok(node.clone());
        }
    }
    nodes
        .iter()
        .find(|n| driver.supports_node(n).is_ok())
        .cloned()
        .ok_or_else(|| "没有兼容当前内核的可用节点".into())
}

async fn collect_current_traffic(engine_state: &EngineAppState) -> Result<(), String> {
    let session_sub_id = engine_state
        .traffic
        .lock()
        .map_err(|_| "traffic state lock poisoned".to_string())?
        .current
        .as_ref()
        .map(|s| s.subscription_id.clone());
    let Some(subscription_id) = session_sub_id else {
        return Ok(());
    };

    let current = engine_state
        .supervisor
        .query_proxy_traffic()
        .await
        .map_err(|e| e.to_string())?;
    let mut traffic = engine_state
        .traffic
        .lock()
        .map_err(|_| "traffic state lock poisoned".to_string())?;
    let Some(active) = traffic.current.as_ref() else {
        return Ok(());
    };
    if active.subscription_id != subscription_id {
        return Ok(());
    }
    traffic.record_observation(current);
    Ok(())
}

async fn report_usage_once(
    client: &ApiClient,
    token: &str,
    subscription_id: &str,
    usage: TrafficStats,
) -> Result<UsageResponse, ApiError> {
    tokio::time::timeout(
        TRAFFIC_REPORT_TIMEOUT,
        client.report_subscription_usage(token, subscription_id, usage.upload, usage.download),
    )
    .await
    .map_err(|_| ApiError::from_code("request_timeout", 0, None))?
}

async fn report_usage_with_refresh(
    client: &ApiClient,
    auth: &AuthState,
    subscription_id: &str,
    usage: TrafficStats,
) -> Result<UsageResponse, ApiError> {
    let token = auth
        .access_token()
        .ok_or_else(|| ApiError::from_code("not_authenticated", 401, None))?;
    match report_usage_once(client, &token, subscription_id, usage).await {
        Ok(resp) => Ok(resp),
        Err(err) if is_expired_token(&err) => {
            let fresh = tokio::time::timeout(
                TRAFFIC_REPORT_TIMEOUT,
                auth.refresh_access_token(client, &token),
            )
            .await
            .map_err(|_| ApiError::from_code("request_timeout", 0, None))??;
            report_usage_once(client, &fresh, subscription_id, usage).await
        }
        Err(err) => Err(err),
    }
}

async fn flush_traffic_usage(
    app: &AppHandle,
    engine_state: &EngineAppState,
    collect_current: bool,
) -> Result<(), String> {
    let mut errors = Vec::new();
    if collect_current {
        if let Err(err) = collect_current_traffic(engine_state).await {
            errors.push(format!("collect traffic: {err}"));
        }
        emit_local_traffic(app, engine_state);
    }

    let pending = engine_state.pending_traffic();
    if pending.is_empty() {
        return if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        };
    }

    let auth = app
        .try_state::<AuthState>()
        .ok_or_else(|| "auth_state_missing".to_string())?;
    let subs = app
        .try_state::<SubsState>()
        .ok_or_else(|| "subs_state_missing".to_string())?;
    let _operation_guard = subs.lock_operations().await;
    let client = api_client();

    for (subscription_id, usage) in pending {
        match report_usage_with_refresh(&client, &auth, &subscription_id, usage).await {
            Ok(response) => {
                engine_state.acknowledge_traffic(&subscription_id, usage);
                if let Ok(snapshot) = subs.update_traffic(
                    &subscription_id,
                    response.traffic_used,
                    response.traffic_total,
                ) {
                    emit_subs_updated(app, &snapshot, engine_state.active_driver());
                }
                emit_local_traffic(app, engine_state);
            }
            Err(error) => {
                errors.push(format!(
                    "report traffic subscription={subscription_id}: {error}"
                ));
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

async fn cleanup_runtime(app: &AppHandle, engine_state: &EngineAppState) -> Result<(), String> {
    let mode = engine_state.cleanup_mode();
    let mut errors = Vec::new();

    if matches!(engine_state.supervisor.state(), EngineState::Running) {
        if let Err(err) = collect_current_traffic(engine_state).await {
            log::warn!("final proxy traffic collect failed: {err}");
        }
        emit_local_traffic(app, engine_state);
    }
    engine_state.finish_traffic_session();

    match mode {
        CaptureMode::SystemProxy => {
            if let Err(err) = clear_system_proxy() {
                errors.push(format!("clear system proxy: {err}"));
            }
            if let Err(err) = engine_state.supervisor.stop(GRACEFUL_STOP_TIMEOUT).await {
                errors.push(format!("stop kernel: {err}"));
            }
        }
        CaptureMode::Tun => {
            if let Err(err) = platform_tun::stop_tun() {
                errors.push(format!("stop tun: {err}"));
            }
            let _ = engine_state.supervisor.finish_external_stop();
        }
        CaptureMode::Off => {
            let _ = clear_system_proxy();
            let _ = engine_state.supervisor.stop(GRACEFUL_STOP_TIMEOUT).await;
        }
    }

    engine_state.finish_capture_cleanup(errors.is_empty());

    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(eng) = app_clone.try_state::<EngineAppState>() {
            if let Err(err) = flush_traffic_usage(&app_clone, &eng, false).await {
                log::warn!("background traffic flush failed: {err}");
            }
        }
    });

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

pub fn reconcile_stale_runtime(engine_state: &EngineAppState) {
    if let Some(session) = read_runtime_session(&engine_state.runtime_session_path) {
        log::info!(
            "reconciling stale runtime session id={} mode={}",
            session.session_id,
            session.capture_mode.as_str()
        );
        match session.capture_mode {
            CaptureMode::SystemProxy => {
                let _ = clear_system_proxy();
            }
            CaptureMode::Tun => {
                let _ = platform_tun::stop_tun();
            }
            CaptureMode::Off => {}
        }
        let _ = fs::remove_file(&engine_state.runtime_session_path);
    }
}

pub fn spawn_engine_health_monitor(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(engine_state) = app.try_state::<EngineAppState>() else {
            return;
        };
        let mut rx = engine_state.supervisor.subscribe_exit_events();
        while let Ok(ev) = rx.recv().await {
            if ev.generation != engine_state.supervisor.generation() {
                continue;
            }
            log::error!(
                "kernel exited unexpectedly gen={} code={:?}: {}",
                ev.generation,
                ev.code,
                ev.reason
            );
            let _guard = engine_state.gate.lock().await;
            let _ = clear_system_proxy();
            engine_state.finish_capture_cleanup(true);
            emit_failed(&app, &engine_state, ev.reason);
        }
    });
}

pub fn spawn_traffic_sampler(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(TRAFFIC_SAMPLE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            interval.tick().await;
            let Some(engine) = app.try_state::<EngineAppState>() else {
                continue;
            };
            let _guard = engine.gate.lock().await;
            if !matches!(engine.supervisor.state(), EngineState::Running) {
                continue;
            }
            if let Err(err) = collect_current_traffic(&engine).await {
                log::warn!("periodic proxy traffic sample failed: {err}");
                continue;
            }
            emit_local_traffic(&app, &engine);
        }
    });
}

pub fn spawn_traffic_reporter(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(TRAFFIC_REPORT_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            interval.tick().await;
            let Some(engine) = app.try_state::<EngineAppState>() else {
                continue;
            };
            let _guard = engine.gate.lock().await;
            let collect_current = matches!(engine.supervisor.state(), EngineState::Running);
            if let Err(err) = flush_traffic_usage(&app, &engine, collect_current).await {
                log::warn!("periodic traffic report failed: {err}");
            }
        }
    });
}

pub async fn auto_connect_on_startup(app: &AppHandle) {
    let Some(settings_state) = app.try_state::<crate::settings::SettingsState>() else {
        return;
    };
    let settings = settings_state.get();
    if !settings.auto_connect {
        log::info!("auto-connect on startup is disabled");
        return;
    }

    log::info!(
        "startup auto-connect enabled, mode={:?}",
        settings.auto_connect_mode
    );

    let Some(auth) = app.try_state::<AuthState>() else {
        return;
    };
    if require_auth(&auth).is_err() {
        log::info!("auto-connect skipped: user is not authenticated");
        return;
    }
    let Some(subs) = app.try_state::<SubsState>() else {
        return;
    };
    let Some(engine) = app.try_state::<EngineAppState>() else {
        return;
    };

    if !matches!(engine.supervisor.state(), EngineState::Idle)
        || engine.capture_mode() != CaptureMode::Off
    {
        log::info!("auto-connect skipped: engine is already active");
        return;
    }

    match subs.snapshot() {
        Ok(snap) if snap.nodes.is_empty() => {
            log::warn!("auto-connect skipped: no subscription nodes available");
            return;
        }
        Err(err) => {
            log::warn!("auto-connect skipped: failed to read subscriptions: {err}");
            return;
        }
        Ok(_) => {}
    }

    let prefs = engine.prefs();
    let mode = match settings.auto_connect_mode {
        crate::settings::AutoConnectMode::Tun => CaptureMode::Tun,
        crate::settings::AutoConnectMode::System => CaptureMode::SystemProxy,
        crate::settings::AutoConnectMode::Last => {
            let last = settings
                .last_capture_mode
                .as_deref()
                .or(Some(prefs.capture_mode.as_str()));
            match last.and_then(CaptureMode::parse) {
                Some(CaptureMode::Tun) => CaptureMode::Tun,
                _ => CaptureMode::SystemProxy,
            }
        }
    };

    match start_engine_inner(
        app,
        &auth,
        &subs,
        &engine,
        None,
        Some(mode.as_str().into()),
        Some(prefs.smart_routing),
    )
    .await
    {
        Ok(_) => {
            crate::tray::refresh_tray(app);
            log::info!("startup auto-connect successful mode={}", mode.as_str());
        }
        Err(err) => {
            crate::tray::refresh_tray(app);
            log::error!("startup auto-connect failed: {err}");
            if engine.last_payload().state != "failed" {
                crate::alert::emit_error_alert(app, "自动连接失败", err);
            }
        }
    }
}

pub async fn cleanup_on_exit_async(app: &AppHandle) {
    if let Some(engine_state) = app.try_state::<EngineAppState>() {
        let _guard = engine_state.gate.lock().await;
        if let Err(err) = cleanup_runtime(app, &engine_state).await {
            log::warn!("cleanup_on_exit_async warnings: {err}");
        }
    }
}

pub fn cleanup_on_exit(app: &AppHandle) {
    if let Some(engine_state) = app.try_state::<EngineAppState>() {
        let mode = engine_state.cleanup_mode();
        match mode {
            CaptureMode::SystemProxy => {
                let _ = clear_system_proxy();
            }
            CaptureMode::Tun => {
                let _ = platform_tun::stop_tun();
            }
            CaptureMode::Off => {}
        }
    }
}

#[tauri::command]
pub fn engine_get_state(engine: State<'_, EngineAppState>) -> EngineStatePayload {
    engine.last_payload()
}

#[tauri::command]
pub fn engine_probe_tun() -> TunServiceState {
    platform_tun::probe()
}

#[tauri::command]
pub fn engine_uninstall_helper() -> Result<(), String> {
    platform_tun::uninstall_elevated().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn kernel_list(engine: State<'_, EngineAppState>) -> Vec<KernelStatusInfo> {
    engine.kernel_statuses()
}

#[tauri::command]
pub fn kernel_get_status(engine: State<'_, EngineAppState>) -> Option<KernelStatusInfo> {
    engine.kernel_statuses().into_iter().find(|k| k.active)
}

async fn start_engine_inner(
    app: &AppHandle,
    auth: &AuthState,
    subs: &SubsState,
    engine: &EngineAppState,
    node_id: Option<String>,
    mode: Option<String>,
    smart_routing: Option<bool>,
) -> Result<EngineStatePayload, String> {
    require_auth(auth)?;
    let _guard = engine.gate.lock().await;

    let prefs = engine.prefs();
    let mode = mode
        .as_deref()
        .and_then(CaptureMode::parse)
        .filter(|m| *m != CaptureMode::Off)
        .unwrap_or_else(|| {
            let saved = CaptureMode::parse(&prefs.capture_mode).unwrap_or(CaptureMode::Off);
            if saved == CaptureMode::Off {
                CaptureMode::SystemProxy
            } else {
                saved
            }
        });
    let smart = smart_routing.unwrap_or(prefs.smart_routing);

    // Stop any previous active session cleanly before starting a new one.
    if !matches!(engine.supervisor.state(), EngineState::Idle)
        || engine.capture_mode() != CaptureMode::Off
    {
        if let Err(err) = cleanup_runtime(app, engine).await {
            log::warn!("pre-start cleanup warning: {err}");
        }
    }

    let snap = subs.snapshot()?;
    let selected = match_node(
        &snap.nodes,
        node_id.as_deref(),
        prefs.selected_node_id.as_deref(),
        engine.active_driver(),
    )?;

    engine.save_selection(&selected, Some(mode), Some(smart))?;

    let kernel_bin = engine
        .registry
        .resolve_verified_binary(&engine.driver.id())
        .map_err(|e| {
            let msg = format!("内核校验失败: {e}");
            emit_failed(app, engine, msg.clone());
            msg
        })?;

    let api_port = allocate_api_port();
    let api_secret = make_api_secret();
    let opts = RuntimeOpts {
        mixed_port: engine.mixed_port,
        api_port,
        api_secret,
        enable_tun: mode == CaptureMode::Tun,
        assets_dir: engine.assets_dir.clone(),
    };
    let policy = RoutePolicy {
        mode: if smart {
            RoutingMode::Smart
        } else {
            RoutingMode::Global
        },
        ..RoutePolicy::default()
    };

    let prepared = engine
        .driver
        .compile_config(&snap.nodes, &selected.id, &policy, &opts, &engine.config_path)
        .map_err(|e| {
            let msg = e.to_string();
            emit_failed(app, engine, msg.clone());
            msg
        })?;

    engine.begin_capture(mode)?;
    let _ = engine.arm_runtime_cleanup();
    emit_from(app, engine, EngineState::Starting);

    let active_sub_id = snap.active_id.clone().unwrap_or_default();
    match mode {
        CaptureMode::SystemProxy => {
            if let Err(err) = engine.supervisor.start(prepared).await {
                engine.finish_capture_cleanup(true);
                emit_failed(app, engine, err.to_string());
                return Err(err.to_string());
            }
            if let Err(err) = set_system_proxy(PROXY_HOST, engine.mixed_port) {
                let _ = engine.supervisor.stop(GRACEFUL_STOP_TIMEOUT).await;
                engine.finish_capture_cleanup(true);
                let msg = format!("设置系统代理失败: {err}");
                emit_failed(app, engine, msg.clone());
                return Err(msg);
            }
            engine.begin_traffic_session(active_sub_id);
        }
        CaptureMode::Tun => {
            let gen = engine
                .supervisor
                .begin_external_start(prepared.clone())
                .map_err(|e| e.to_string())?;
            let kernel_id = engine.driver.id();
            let spec = TunStartSpec {
                kernel_id: kernel_id.as_str(),
                config_path: &prepared.config_path,
                binary_path: &kernel_bin,
                ready_port: prepared.api_port,
                dns_hijack: Some("8.8.8.8"),
                asset_dir: engine.assets_dir.as_deref(),
            };
            if let Err(err) = platform_tun::start_tun(&spec) {
                let msg = err.to_string();
                let _ = engine.supervisor.fail_external_start(gen, msg.clone());
                engine.finish_capture_cleanup(true);
                emit_failed(app, engine, msg.clone());
                return Err(msg);
            }
            let _ = engine.supervisor.finish_external_start(gen);
            engine.begin_traffic_session(active_sub_id);
        }
        CaptureMode::Off => unreachable!(),
    }

    let payload = engine.payload_for(EngineState::Running);
    if let Some(settings) = app.try_state::<crate::settings::SettingsState>() {
        let _ = settings.record_last_capture_mode(mode.as_str());
    }
    emit_engine_state(app, engine, &payload);
    let _ = app.emit(KERNEL_STATUS_CHANGED_EVENT, engine.kernel_statuses());
    crate::tray::refresh_tray(app);
    Ok(payload)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn engine_start(
    app: AppHandle,
    auth: State<'_, AuthState>,
    subs: State<'_, SubsState>,
    engine: State<'_, EngineAppState>,
    node_id: Option<String>,
    _node_tag: Option<String>,
    mode: Option<String>,
    smart_routing: Option<bool>,
) -> Result<EngineStatePayload, String> {
    start_engine_inner(&app, &auth, &subs, &engine, node_id, mode, smart_routing).await
}

#[tauri::command]
pub async fn engine_stop(
    app: AppHandle,
    engine: State<'_, EngineAppState>,
) -> Result<EngineStatePayload, String> {
    let _guard = engine.gate.lock().await;
    emit_from(&app, &engine, EngineState::Stopping);
    let cleanup_res = cleanup_runtime(&app, &engine).await;
    let payload = engine.payload_for(EngineState::Idle);
    emit_engine_state(&app, &engine, &payload);
    crate::tray::refresh_tray(&app);
    cleanup_res?;
    Ok(payload)
}

/// Select a node:
/// - While **Running** and present in the active selector config: perform
///   **zero-restart hot switch** via `clash_api` (`PUT /proxies/proxy`).
/// - While **Idle**: only persist the pre-selected node (never starts the core).
#[tauri::command]
pub async fn engine_select_node(
    app: AppHandle,
    auth: State<'_, AuthState>,
    subs: State<'_, SubsState>,
    engine: State<'_, EngineAppState>,
    node_id: String,
    _node_tag: Option<String>,
) -> Result<EngineStatePayload, String> {
    require_auth(&auth)?;
    let _guard = engine.gate.lock().await;

    let snap = subs.snapshot()?;
    let node = snap
        .nodes
        .iter()
        .find(|n| n.id == node_id)
        .cloned()
        .ok_or_else(|| "node_not_found".to_string())?;

    if let Err(reason) = engine.active_driver().supports_node(&node) {
        return Err(format!("节点 `{}` 不兼容当前内核: {reason}", node.name));
    }

    let is_running = matches!(engine.supervisor.state(), EngineState::Running);
    if is_running {
        let in_active_config = engine
            .supervisor
            .prepared()
            .is_some_and(|p| p.compatible_node_ids.iter().any(|id| id == &node.id));
        if in_active_config {
            engine
                .supervisor
                .hot_switch_node(&node.id)
                .await
                .map_err(|e| format!("热切节点失败: {e}"))?;
            engine.save_selection(&node, None, None)?;
            let payload = engine.payload_for(EngineState::Running);
            emit_engine_state(&app, &engine, &payload);
            return Ok(payload);
        }
    }

    // Idle (or not yet in compiled config): update pre-selection without auto-starting.
    engine.save_selection(&node, None, None)?;
    let payload = engine.payload_for(engine.supervisor.state());
    emit_engine_state(&app, &engine, &payload);
    Ok(payload)
}
