//! Engine IPC orchestration + `engine-state` events.
//!
//! Connect pipeline: stop if running -> concurrently fetch subscription + remote policy ->
//! match node -> build_xray_config -> start (`LibXray` for SystemProxy, elevated helper for TUN).

use std::collections::HashMap;
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aurestream_api_client::{ApiClient, ApiError, UsageResponse, XrayPolicyFetch};
use aurestream_engine::{
    query_metrics_stats, BuildOptions, EngineState, KernelId, ParsedNode, SharedEngine,
    TrafficStats, XrayEngine,
};
use aurestream_platform_proxy::{clear_system_proxy, set_system_proxy};
use aurestream_platform_tun::{self as platform_tun, TunServiceState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::Mutex as AsyncMutex;

use crate::commands::subs::{
    api_client, emit_subs_updated, is_expired_token,
};
use crate::persist::{read_json_opt, write_json};
use crate::state::{AuthState, Prefs, SubsState, PREFS_FILE};

pub const ENGINE_STATE_EVENT: &str = "engine-state";
pub const TRAFFIC_LOCAL_UPDATED_EVENT: &str = "traffic-local-updated";

const RUNTIME_SESSION_FILE: &str = "engine-runtime.json";
const DEFAULT_SOCKS_PORT: u16 = 10808;
const DEFAULT_METRICS_PORT: u16 = 10809;
const PROXY_HOST: &str = "127.0.0.1";
const TRAFFIC_SAMPLE_INTERVAL: Duration = Duration::from_secs(60);
const TRAFFIC_REPORT_INTERVAL: Duration = Duration::from_secs(30 * 60);
const TRAFFIC_REPORT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeSession {
    #[serde(default)]
    session_id: String,
    capture_mode: CaptureMode,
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

/// App-owned engine handle + persisted user preferences (`prefs.json`).
pub struct EngineAppState {
    engine: SharedEngine,
    prefs: Mutex<Prefs>,
    selected_node_name: Mutex<Option<String>>,
    /// Active OS capture path (Off / SystemProxy / Tun).
    capture_mode: Mutex<CaptureMode>,
    session_id: Mutex<Option<String>>,
    traffic: Mutex<TrafficAccounting>,
    /// Last payload emitted on `engine-state` (source of truth for `engine_get_state`).
    last_emitted: Mutex<EngineStatePayload>,
    /// Last remote Xray JSON template fetched in this session (reused on hot mode/node switches).
    last_remote_template: Mutex<Option<Value>>,
    /// Single-flight gate for start/stop/select-restart orchestration.
    gate: AsyncMutex<()>,
    prefs_path: PathBuf,
    runtime_session_path: PathBuf,
    config_path: PathBuf,
    socks_port: u16,
    metrics_port: std::sync::atomic::AtomicU16,
}

/// Directory holding bundled `geoip.dat` / `geosite.dat` for this install.
fn bundled_asset_dir(app: &AppHandle) -> Option<PathBuf> {
    let root = app.path().resource_dir().ok()?;
    let nested = root.join("resources");
    if nested.join("geoip.dat").is_file() {
        return Some(nested);
    }
    if root.join("geoip.dat").is_file() {
        return Some(root);
    }
    None
}

fn create_engine(app: &AppHandle) -> SharedEngine {
    let mut engine = XrayEngine::new();
    if let Ok(log_dir) = crate::logging::app_log_dir(app) {
        engine = engine.with_log_dir(log_dir);
    }
    if let Some(assets) = bundled_asset_dir(app) {
        engine = engine.with_asset_dir(assets);
    }
    std::sync::Arc::new(engine)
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
        let initial = EngineStatePayload {
            state: "idle".into(),
            reason: None,
            selected_node: None,
            selected_node_id: prefs.selected_node_id.clone(),
            capture_mode: CaptureMode::Off.as_str().into(),
        };
        let engine = create_engine(app);
        let config_path = dir.join(engine.config_filename());

        Ok(Self {
            engine,
            prefs: Mutex::new(prefs),
            selected_node_name: Mutex::new(None),
            capture_mode: Mutex::new(CaptureMode::Off),
            session_id: Mutex::new(None),
            traffic: Mutex::new(TrafficAccounting::default()),
            last_emitted: Mutex::new(initial),
            last_remote_template: Mutex::new(None),
            gate: AsyncMutex::new(()),
            prefs_path,
            runtime_session_path,
            config_path,
            socks_port: DEFAULT_SOCKS_PORT,
            metrics_port: std::sync::atomic::AtomicU16::new(DEFAULT_METRICS_PORT),
        })
    }

    pub fn metrics_port(&self) -> u16 {
        self.metrics_port.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn allocate_metrics_port(&self) -> u16 {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .map(|addr| addr.port())
            .unwrap_or(DEFAULT_METRICS_PORT);
        self.metrics_port
            .store(port, std::sync::atomic::Ordering::Relaxed);
        port
    }

    pub fn prefs(&self) -> Prefs {
        self.prefs
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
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

    fn save_selection(
        &self,
        node: &ParsedNode,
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

    pub fn capture_mode(&self) -> CaptureMode {
        self.capture_mode
            .lock()
            .map(|g| *g)
            .unwrap_or(CaptureMode::Off)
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
            if let Err(e) = fs::remove_file(&self.runtime_session_path) {
                log::warn!(
                    "remove runtime session {}: {e}",
                    self.runtime_session_path.display()
                );
            }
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

/// OS traffic capture path presented to UI / tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptureMode {
    #[default]
    Off,
    SystemProxy,
    Tun,
}

impl CaptureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureMode::Off => "off",
            CaptureMode::SystemProxy => "system",
            CaptureMode::Tun => "tun",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "system" | "systemproxy" | "system_proxy" => CaptureMode::SystemProxy,
            "tun" | "virtual" | "nic" => CaptureMode::Tun,
            _ => CaptureMode::Off,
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
    /// `off` | `system` | `tun`
    pub capture_mode: String,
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

/// Match a node by requested id, remembered id, or fallback to the first node.
fn match_node(
    nodes: &[ParsedNode],
    requested_id: Option<&str>,
    remembered_id: Option<&str>,
) -> Result<ParsedNode, String> {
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
            return Ok(node.clone());
        }
    }
    Ok(nodes[0].clone())
}

/// Fetch and store the remote Xray JSON template from the Worker in memory (best-effort).
pub(crate) async fn refresh_remote_policy(auth: &AuthState, engine_state: &EngineAppState) {
    let client = api_client();
    match fetch_remote_policy(&client, auth).await {
        Ok(tpl) => {
            if let Ok(mut g) = engine_state.last_remote_template.lock() {
                *g = tpl;
            }
            log::info!("remote xray policy refreshed in memory");
        }
        Err(err) => {
            log::warn!("remote xray policy fetch failed (keeping previous/fallback): {err}");
        }
    }
}

/// Fetch the remote Xray JSON template from the Worker (best-effort; caller falls back to `None`).
async fn fetch_remote_policy(
    client: &ApiClient,
    auth: &AuthState,
) -> Result<Option<Value>, ApiError> {
    let token = auth
        .access_token()
        .ok_or_else(|| ApiError::from_code("not_authenticated", 401, None))?;

    let fetched = match client.fetch_xray_policy(&token, None).await {
        Ok(res) => res,
        Err(err) if is_expired_token(&err) => {
            let fresh = auth.refresh_access_token(client, &token).await?;
            client.fetch_xray_policy(&fresh, None).await?
        }
        Err(err) => return Err(err),
    };

    match fetched {
        XrayPolicyFetch::Updated { policy, .. } => Ok(Some(policy)),
        XrayPolicyFetch::NotModified => Ok(None),
    }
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

    let current = query_metrics_stats(engine_state.metrics_port())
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
        Ok(response) => Ok(response),
        Err(error) if is_expired_token(&error) => {
            log::info!("traffic report: access token expired, refreshing");
            let fresh = tokio::time::timeout(
                TRAFFIC_REPORT_TIMEOUT,
                auth.refresh_access_token(client, &token),
            )
            .await
            .map_err(|_| ApiError::from_code("request_timeout", 0, None))??;
            report_usage_once(client, &fresh, subscription_id, usage).await
        }
        Err(error) => Err(error),
    }
}

async fn flush_traffic_usage(
    app: &AppHandle,
    engine_state: &EngineAppState,
    collect_current: bool,
) -> Result<(), String> {
    let mut errors = Vec::new();
    if collect_current {
        if let Err(error) = collect_current_traffic(engine_state).await {
            errors.push(format!("collect traffic: {error}"));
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
                log::info!(
                    "traffic report ok subscription={} upload={} download={} total_used={}",
                    subscription_id,
                    usage.upload,
                    usage.download,
                    response.traffic_used
                );
                match subs.update_traffic(
                    &subscription_id,
                    response.traffic_used,
                    response.traffic_total,
                ) {
                    Ok(snapshot) => emit_subs_updated(app, &snapshot),
                    Err(error) => log::warn!(
                        "traffic report in-memory update failed subscription={subscription_id}: {error}"
                    ),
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

/// Sample Xray `/debug/vars` counters once per minute.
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
            if !matches!(engine.engine.state(), EngineState::Running) {
                continue;
            }
            if let Err(error) = collect_current_traffic(&engine).await {
                log::warn!("periodic local traffic sample failed: {error}");
                continue;
            }
            emit_local_traffic(&app, &engine);
        }
    });
}

/// Report traffic to Worker on a fixed 30-minute cadence.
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
            let collect_current = matches!(engine.engine.state(), EngineState::Running);
            if let Err(error) = flush_traffic_usage(&app, &engine, collect_current).await {
                log::warn!("periodic traffic report failed: {error}");
            }
        }
    });
}

/// Wait until the TUN helper's listener is gone before another core binds the same port.
async fn wait_for_local_port_release(port: u16, timeout: Duration) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match TcpListener::bind((PROXY_HOST, port)) {
            Ok(listener) => {
                drop(listener);
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(format!(
                        "本地代理端口 {port} 未释放，请检查虚拟网卡 Helper 是否仍在运行"
                    ));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(format!("检查本地代理端口 {port} 失败: {e}")),
        }
    }
}

/// Idempotent teardown shared by IPC, tray, mode switches, failure handling and
/// the health monitor.
async fn cleanup_runtime(app: &AppHandle, engine_state: &EngineAppState) -> Result<(), String> {
    let mode = engine_state.cleanup_mode();
    if let Some(session) = read_runtime_session(&engine_state.runtime_session_path) {
        log::info!(
            "engine session cleanup id={} mode={}",
            session.session_id,
            mode.as_str()
        );
    }
    let mut errors = Vec::new();

    if matches!(engine_state.engine.state(), EngineState::Running) {
        if let Err(error) = collect_current_traffic(engine_state).await {
            log::warn!("final traffic collect failed: {error}");
        }
        emit_local_traffic(app, engine_state);
    }
    engine_state.finish_traffic_session();
    // Flush pending usage to Worker in the background so mode switch / disconnect
    // never blocks 1-2s on an HTTP round-trip.
    let report_app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(engine) = report_app.try_state::<EngineAppState>() {
            if let Err(error) = flush_traffic_usage(&report_app, &engine, false).await {
                log::warn!("background traffic report failed: {error}");
            }
        }
    });

    if let Err(e) = clear_system_proxy() {
        errors.push(format!("clear_system_proxy: {e}"));
    }

    if mode == CaptureMode::Tun {
        match platform_tun::stop_tun() {
            Ok(()) => {
                if let Err(e) =
                    wait_for_local_port_release(engine_state.socks_port, Duration::from_secs(5))
                        .await
                {
                    errors.push(e);
                }
            }
            Err(e) => errors.push(e.to_string()),
        }
        if let Err(e) = engine_state.engine.finish_external_stop() {
            errors.push(e.to_string());
        }
    } else if let Err(e) = engine_state.engine.stop().await {
        errors.push(e.to_string());
    }

    let succeeded = errors.is_empty();
    engine_state.finish_capture_cleanup(succeeded);
    if succeeded {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

async fn fail_cleanup(app: &AppHandle, engine_state: &EngineAppState, reason: String) {
    log::error!("engine failure: {reason}");
    if let Err(cleanup_error) = cleanup_runtime(app, engine_state).await {
        log::warn!("engine failure cleanup incomplete: {cleanup_error}");
    }
    emit_failed(app, engine_state, reason);
}

/// Clear capture state left by a previous process before accepting new starts.
pub fn reconcile_stale_runtime(engine_state: &EngineAppState) {
    let marker_present = engine_state.runtime_session_path.exists();
    let persisted_session = read_runtime_session(&engine_state.runtime_session_path);
    let marker_unreadable = marker_present && persisted_session.is_none();
    if marker_unreadable {
        log::warn!("startup runtime marker unreadable — treating as stale");
    }
    let persisted = persisted_session.map(|session| {
        log::info!(
            "startup found stale engine session id={} mode={}",
            session.session_id,
            session.capture_mode.as_str()
        );
        session.capture_mode
    });
    let tun_running = matches!(platform_tun::probe(), TunServiceState::Running);
    if !marker_present && !tun_running {
        return;
    }
    let mut failed = false;

    if let Err(e) = clear_system_proxy() {
        failed = true;
        log::warn!("startup stale system proxy cleanup failed: {e}");
    }

    if persisted == Some(CaptureMode::Tun) || tun_running || marker_unreadable {
        log::info!("startup reconciling stale TUN runtime");
        if let Err(e) = platform_tun::stop_tun() {
            failed = true;
            log::warn!("startup stale TUN cleanup failed: {e}");
        }
    }

    engine_state.finish_capture_cleanup(!failed);
}

/// Async engine cleanup used on quit from both tray and Tauri exit event.
pub async fn cleanup_on_exit_async(app: &AppHandle) {
    let Some(engine_state) = app.try_state::<EngineAppState>() else {
        let _ = clear_system_proxy();
        return;
    };
    let _guard = engine_state.gate.lock().await;
    if let Err(e) = cleanup_runtime(app, &engine_state).await {
        log::warn!("engine cleanup on exit incomplete: {e}");
    }
}

/// Synchronous shell hook for the final Tauri exit event.
pub fn cleanup_on_exit(app: &AppHandle) {
    tauri::async_runtime::block_on(cleanup_on_exit_async(app));
}

pub async fn handle_runtime_failure(app: &AppHandle, reason: String) {
    let Some(engine_state) = app.try_state::<EngineAppState>() else {
        return;
    };
    let _guard = engine_state.gate.lock().await;
    let still_failed = matches!(
        engine_state.engine.state(),
        EngineState::Failed { reason: ref current } if current == &reason
    );
    if !still_failed || engine_state.last_payload().state == "failed" {
        return;
    }

    fail_cleanup(app, &engine_state, reason.clone()).await;
    crate::alert::emit_error_alert(app, "连接已中断", reason);
}

pub fn spawn_engine_health_monitor(app: &AppHandle) {
    let Some(engine_state) = app.try_state::<EngineAppState>() else {
        log::warn!("engine health monitor not started: EngineAppState missing");
        return;
    };
    let mut exit_events = engine_state.engine.subscribe_exit_events();

    let event_app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match exit_events.recv().await {
                Ok(event) => {
                    log::error!(
                        "engine exited generation={} code={:?}: {}",
                        event.generation,
                        event.code,
                        event.reason
                    );
                    handle_runtime_failure(&event_app, event.reason).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    log::warn!("engine exit monitor lagged; skipped {skipped} events");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut tun_miss_streak: u8 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(engine_state) = app.try_state::<EngineAppState>() else {
                tun_miss_streak = 0;
                continue;
            };
            let payload = engine_state.last_payload();
            if payload.state == "running" && engine_state.capture_mode() == CaptureMode::Tun {
                let metrics_port = engine_state.metrics_port();
                if tun_runtime_is_missing(metrics_port).await {
                    tun_miss_streak = tun_miss_streak.saturating_add(1);
                    if tun_miss_streak >= TUN_HEALTH_MISS_THRESHOLD {
                        // Re-verify state after async probe so a concurrent stop/switch never false-alarms.
                        if engine_state.last_payload().state == "running"
                            && engine_state.capture_mode() == CaptureMode::Tun
                        {
                            tun_miss_streak = 0;
                            let reason = "TUN 服务意外停止".to_string();
                            let _ = engine_state.engine.fail_external_start(reason.clone());
                            handle_runtime_failure(&app, reason).await;
                        }
                    }
                    continue;
                }
                tun_miss_streak = 0;
            } else {
                tun_miss_streak = 0;
            }
            let EngineState::Failed { reason } = engine_state.engine.state() else {
                continue;
            };
            if engine_state.last_payload().state != "failed" {
                handle_runtime_failure(&app, reason).await;
            }
        }
    });
}

const TUN_HEALTH_MISS_THRESHOLD: u8 = 2;

fn tun_probe_indicates_alive(state: TunServiceState, require_running_state: bool) -> bool {
    if require_running_state {
        matches!(state, TunServiceState::Running)
    } else {
        matches!(state, TunServiceState::Ready | TunServiceState::Running)
    }
}

async fn tun_runtime_is_missing(metrics_port: u16) -> bool {
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    {
        let require_running_state = cfg!(any(target_os = "linux", target_os = "windows"));
        let service_state = tokio::task::spawn_blocking(platform_tun::probe)
            .await
            .unwrap_or(TunServiceState::NotInstalled);
        if !tun_probe_indicates_alive(service_state, require_running_state) {
            return true;
        }
        // Verify the Xray core inside the elevated helper is still serving its local metrics endpoint.
        query_metrics_stats(metrics_port).await.is_err()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        let _ = metrics_port;
        false
    }
}

fn build_options_for(
    mode: CaptureMode,
    engine_state: &EngineAppState,
    metrics_port: u16,
    smart_routing: bool,
) -> BuildOptions {
    let mut opts = match mode {
        CaptureMode::Tun => BuildOptions::tun(engine_state.socks_port, metrics_port),
        _ => BuildOptions::system_proxy(engine_state.socks_port, metrics_port),
    };
    opts.smart_routing = smart_routing;
    opts
}

async fn start_steps(
    engine_state: &EngineAppState,
    node: &ParsedNode,
    mode: CaptureMode,
    smart_routing: bool,
    remote_template: Option<&Value>,
) -> Result<(), String> {
    let metrics_port = engine_state.allocate_metrics_port();
    let opts = build_options_for(mode, engine_state, metrics_port, smart_routing);
    engine_state
        .engine
        .build_config_with_template(&engine_state.config_path, node, opts, remote_template)
        .map_err(|e| e.to_string())?;

    match mode {
        CaptureMode::SystemProxy => {
            engine_state.arm_runtime_cleanup()?;
            engine_state
                .engine
                .start(&engine_state.config_path)
                .await
                .map_err(|e| e.to_string())?;
            set_system_proxy(PROXY_HOST, engine_state.socks_port)
                .map_err(|e| format!("set_system_proxy: {e}"))?;
        }
        CaptureMode::Tun => {
            let _ = clear_system_proxy();

            let launch = engine_state
                .engine
                .launch_spec()
                .map_err(|e| e.to_string())?;
            if launch.id != KernelId::XRAY {
                return Err(format!("tun_kernel_unsupported:{}", launch.id));
            }
            log::info!(
                "external kernel launch id={} libxray={} assets={}",
                launch.id,
                launch.libxray_path.display(),
                launch
                    .asset_dir
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "<none>".into())
            );

            engine_state.arm_runtime_cleanup()?;
            engine_state
                .engine
                .begin_external_start(engine_state.socks_port, metrics_port)
                .map_err(|e| e.to_string())?;

            let dns_hijack = Some("1.1.1.1");

            if let Err(e) = platform_tun::start_tun(
                &engine_state.config_path,
                &launch.libxray_path,
                dns_hijack,
                launch.asset_dir.as_deref(),
            ) {
                let _ = engine_state.engine.fail_external_start(e.message.clone());
                return Err(e.message);
            }

            engine_state
                .engine
                .finish_external_start()
                .map_err(|e| e.to_string())?;
        }
        CaptureMode::Off => {
            return Err("invalid_capture_mode".into());
        }
    }

    Ok(())
}

/// Connect pipeline (must be called while holding `engine_state.gate`):
/// stop if running -> use in-memory nodes & remote template (fetched on startup
/// or manual sync, never blocks on network here) -> match node -> build config -> start.
async fn connect_pipeline(
    app: &AppHandle,
    _auth: &AuthState,
    subs: &SubsState,
    engine_state: &EngineAppState,
    requested_node_id: Option<&str>,
    mode: CaptureMode,
    smart_routing: bool,
) -> Result<(), String> {
    let has_previous_runtime = engine_state.cleanup_mode() != CaptureMode::Off
        || !matches!(engine_state.engine.state(), EngineState::Idle);
    // Emit Starting immediately so desktop UI & tray react before teardown begins.
    emit_engine_state(
        app,
        engine_state,
        &EngineStatePayload {
            state: "starting".into(),
            reason: None,
            selected_node: engine_state.selected_node(),
            selected_node_id: engine_state.selected_node_id(),
            capture_mode: mode.as_str().into(),
        },
    );
    if has_previous_runtime {
        if let Err(reason) = cleanup_runtime(app, engine_state).await {
            emit_failed(app, engine_state, reason.clone());
            return Err(reason);
        }
    }

    if let Err(reason) = engine_state.begin_capture(mode) {
        emit_failed(app, engine_state, reason.clone());
        return Err(reason);
    }

    let snapshot = match subs.snapshot() {
        Ok(snap) => snap,
        Err(reason) => {
            fail_cleanup(app, engine_state, reason.clone()).await;
            return Err(reason);
        }
    };
    let remote_template = engine_state
        .last_remote_template
        .lock()
        .ok()
        .and_then(|g| g.clone());

    let remembered_id = engine_state.selected_node_id();
    let node = match match_node(&snapshot.nodes, requested_node_id, remembered_id.as_deref()) {
        Ok(node) => node,
        Err(reason) => {
            fail_cleanup(app, engine_state, reason.clone()).await;
            return Err(reason);
        }
    };

    if let Err(reason) = engine_state.save_selection(&node, Some(mode), Some(smart_routing)) {
        fail_cleanup(app, engine_state, reason.clone()).await;
        return Err(reason);
    }

    log::info!(
        "engine_start node={} id={} mode={} smart_routing={smart_routing}",
        node.name,
        node.id,
        mode.as_str()
    );

    match start_steps(
        engine_state,
        &node,
        mode,
        smart_routing,
        remote_template.as_ref(),
    )
    .await
    {
        Ok(()) => {
            if let Some(sub_id) = snapshot.active_id {
                engine_state.begin_traffic_session(sub_id);
            }
            emit_from(app, engine_state, EngineState::Running);
            if let Some(settings) = app.try_state::<crate::settings::SettingsState>() {
                let _ = settings.record_last_capture_mode(mode.as_str());
            }
            Ok(())
        }
        Err(reason) => {
            fail_cleanup(app, engine_state, reason.clone()).await;
            Err(reason)
        }
    }
}

/// Current engine UI payload — last emitted `engine-state`.
#[tauri::command]
pub fn engine_get_state(engine: State<'_, EngineAppState>) -> EngineStatePayload {
    engine.last_payload()
}

/// Match a node explicitly picked by the user: exact `id` first, then `name == tag`.
fn find_explicit_node(nodes: &[ParsedNode], id: &str, tag: &str) -> Result<ParsedNode, String> {
    if !id.is_empty() {
        if let Some(node) = nodes.iter().find(|n| n.id == id) {
            return Ok(node.clone());
        }
    }
    if !tag.is_empty() {
        if let Some(node) = nodes.iter().find(|n| n.name == tag) {
            return Ok(node.clone());
        }
    }
    Err(format!(
        "node_not_found:{}",
        if !id.is_empty() { id } else { tag }
    ))
}

/// Persist selected node; if Running, reconnect through the full pipeline.
#[tauri::command]
pub async fn engine_select_node(
    app: AppHandle,
    auth: State<'_, AuthState>,
    subs: State<'_, SubsState>,
    engine: State<'_, EngineAppState>,
    node_tag: String,
    node_id: Option<String>,
) -> Result<EngineStatePayload, String> {
    require_auth(&auth)?;
    let tag = node_tag.trim().to_string();
    let id = node_id.unwrap_or_default().trim().to_string();
    if tag.is_empty() && id.is_empty() {
        return Err("node_tag_required".into());
    }

    let snap = subs.snapshot()?;
    let node = find_explicit_node(&snap.nodes, &id, &tag)?;

    let _guard = engine.gate.lock().await;
    engine.save_selection(&node, None, None)?;
    log::info!("select_node name={} id={}", node.name, node.id);

    let was_running = matches!(engine.engine.state(), EngineState::Running)
        || engine.last_payload().state == "running";
    if was_running {
        let mode = match engine.capture_mode() {
            CaptureMode::Off => CaptureMode::SystemProxy,
            m => m,
        };
        let smart = engine.prefs().smart_routing;
        connect_pipeline(&app, &auth, &subs, &engine, Some(&node.id), mode, smart).await?;
    } else {
        let mut payload = engine.last_payload();
        payload.selected_node = engine.selected_node();
        payload.selected_node_id = engine.selected_node_id();
        emit_engine_state(&app, &engine, &payload);
    }

    Ok(engine.last_payload())
}

/// Start: stop if running -> fetch subscription + policy -> match node -> build -> start.
#[tauri::command]
pub async fn engine_start(
    app: AppHandle,
    auth: State<'_, AuthState>,
    subs: State<'_, SubsState>,
    engine: State<'_, EngineAppState>,
    node_tag: Option<String>,
    node_id: Option<String>,
    mode: Option<String>,
    smart_routing: Option<bool>,
) -> Result<EngineStatePayload, String> {
    require_auth(&auth)?;
    let _ = node_tag;

    let prefs = engine.prefs();
    let capture = match mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(m) => CaptureMode::parse(m),
        None => {
            let saved = CaptureMode::parse(&prefs.capture_mode);
            if saved == CaptureMode::Off {
                CaptureMode::SystemProxy
            } else {
                saved
            }
        }
    };
    if matches!(capture, CaptureMode::Off) {
        return Err("mode_required".into());
    }
    let smart = smart_routing.unwrap_or(prefs.smart_routing);
    let requested_id = node_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let _guard = engine.gate.lock().await;
    connect_pipeline(
        &app,
        &auth,
        &subs,
        &engine,
        requested_id.as_deref(),
        capture,
        smart,
    )
    .await?;
    Ok(engine.last_payload())
}

fn tun_state_str(state: TunServiceState) -> &'static str {
    match state {
        TunServiceState::NotInstalled => "notInstalled",
        TunServiceState::Ready => "ready",
        TunServiceState::Running => "running",
    }
}

/// Probe elevated TUN helper (for UI enablement / error copy).
#[tauri::command]
pub fn engine_probe_tun() -> String {
    tun_state_str(platform_tun::probe()).into()
}

/// Install or repair elevated TUN helper/service (may prompt admin once).
#[tauri::command]
pub async fn engine_install_helper(engine: State<'_, EngineAppState>) -> Result<String, String> {
    let _guard = engine.gate.lock().await;
    log::info!("engine_install_helper");

    let state = tokio::task::spawn_blocking(platform_tun::ensure_installed)
        .await
        .map_err(|e| format!("安装虚拟网卡组件任务异常: {e}"))?
        .map_err(|e| e.message)?;

    log::info!("engine_install_helper ok state={state:?}");
    Ok(tun_state_str(state).into())
}

/// Uninstall elevated TUN helper/service (macOS SMJobBless / Windows SCM).
#[tauri::command]
pub async fn engine_uninstall_helper(
    app: AppHandle,
    engine: State<'_, EngineAppState>,
) -> Result<(), String> {
    let _guard = engine.gate.lock().await;
    log::info!("engine_uninstall_helper");

    let had_runtime = engine.cleanup_mode() != CaptureMode::Off
        || !matches!(engine.engine.state(), EngineState::Idle);
    if had_runtime {
        emit_from(&app, &engine, EngineState::Stopping);
        if let Err(reason) = cleanup_runtime(&app, &engine).await {
            emit_failed(&app, &engine, reason.clone());
            return Err(reason);
        }
    }

    if let Err(e) = platform_tun::uninstall_elevated() {
        let reason = e.to_string();
        if had_runtime {
            emit_failed(&app, &engine, reason.clone());
        }
        return Err(reason);
    }

    if had_runtime {
        emit_from(&app, &engine, EngineState::Idle);
    }

    log::info!("engine_uninstall_helper ok");
    Ok(())
}

/// Stop: clear system proxy / stop TUN / stop in-process core -> emit Idle.
#[tauri::command]
pub async fn engine_stop(
    app: AppHandle,
    engine: State<'_, EngineAppState>,
) -> Result<EngineStatePayload, String> {
    let _guard = engine.gate.lock().await;
    log::info!("engine_stop");

    emit_from(&app, &engine, EngineState::Stopping);

    if let Err(reason) = cleanup_runtime(&app, &engine).await {
        emit_failed(&app, &engine, reason.clone());
        return Err(reason);
    }

    emit_from(&app, &engine, EngineState::Idle);
    Ok(engine.last_payload())
}

/// Background task executed on application startup to auto-connect if configured.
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
    tokio::time::sleep(Duration::from_millis(600)).await;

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

    let mode = match settings.auto_connect_mode {
        crate::settings::AutoConnectMode::Tun => CaptureMode::Tun,
        crate::settings::AutoConnectMode::System => CaptureMode::SystemProxy,
        crate::settings::AutoConnectMode::Last => match settings.last_capture_mode.as_deref() {
            Some("tun") => CaptureMode::Tun,
            _ => CaptureMode::SystemProxy,
        },
    };
    let smart = engine.prefs().smart_routing;

    let _guard = engine.gate.lock().await;
    match connect_pipeline(app, &auth, &subs, &engine, None, mode, smart).await {
        Ok(()) => {
            crate::tray::refresh_tray(app);
            log::info!("startup auto-connect successful");
        }
        Err(e) => {
            crate::tray::refresh_tray(app);
            log::error!("startup auto-connect failed: {e}");
            if engine.last_payload().state != "failed" {
                crate::alert::emit_error_alert(app, "自动连接失败", e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn engine_state_at(dir: &std::path::Path) -> EngineAppState {
        EngineAppState {
            engine: std::sync::Arc::new(XrayEngine::new()),
            prefs: Mutex::new(Prefs::default()),
            selected_node_name: Mutex::new(None),
            capture_mode: Mutex::new(CaptureMode::Off),
            session_id: Mutex::new(None),
            traffic: Mutex::new(TrafficAccounting::default()),
            last_emitted: Mutex::new(EngineStatePayload {
                state: "idle".into(),
                reason: None,
                selected_node: None,
                selected_node_id: None,
                capture_mode: "off".into(),
            }),
            last_remote_template: Mutex::new(None),
            gate: AsyncMutex::new(()),
            prefs_path: dir.join(PREFS_FILE),
            runtime_session_path: dir.join(RUNTIME_SESSION_FILE),
            config_path: dir.join("xray-config.json"),
            socks_port: DEFAULT_SOCKS_PORT,
            metrics_port: std::sync::atomic::AtomicU16::new(DEFAULT_METRICS_PORT),
        }
    }

    fn sample_node(name: &str, server: &str) -> ParsedNode {
        ParsedNode::from_outbound(json!({
            "tag": name,
            "protocol": "vless",
            "settings": { "vnext": [{ "address": server, "port": 443 }] }
        }))
        .unwrap()
    }

    #[test]
    fn match_node_prefers_requested_then_remembered_then_first() {
        let a = sample_node("HK-1", "hk.example.com");
        let b = sample_node("JP-1", "jp.example.com");
        let nodes = vec![a.clone(), b.clone()];

        assert_eq!(match_node(&nodes, Some(&b.id), Some(&a.id)).unwrap().id, b.id);
        assert_eq!(match_node(&nodes, None, Some(&b.id)).unwrap().id, b.id);
        assert_eq!(match_node(&nodes, Some("missing"), None).unwrap().id, a.id);
        assert_eq!(match_node(&[], None, None), Err("no_nodes".into()));
    }

    #[test]
    fn find_explicit_node_prefers_exact_id_over_duplicate_display_name() {
        let first = sample_node("HK-Shared", "hk1.example.com");
        let second = sample_node("HK-Shared", "hk2.example.com");
        assert_ne!(first.id, second.id);
        let nodes = vec![first.clone(), second.clone()];

        let picked = find_explicit_node(&nodes, &second.id, "HK-Shared").unwrap();
        assert_eq!(picked.id, second.id);
        assert_eq!(picked.server, "hk2.example.com");

        let by_name = find_explicit_node(&nodes, "", "HK-Shared").unwrap();
        assert_eq!(by_name.id, first.id);

        assert_eq!(
            find_explicit_node(&nodes, "missing", "missing"),
            Err("node_not_found:missing".into())
        );
    }

    #[test]
    fn runtime_marker_preserves_cleanup_mode_after_memory_reset() {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine_state_at(dir.path());

        engine.begin_capture(CaptureMode::Tun).unwrap();
        assert_eq!(engine.capture_mode(), CaptureMode::Tun);
        assert!(!engine.runtime_session_path.exists());

        engine.arm_runtime_cleanup().unwrap();
        assert_eq!(engine.persisted_capture_mode(), Some(CaptureMode::Tun));

        engine.finish_capture_cleanup(false);
        assert_eq!(engine.capture_mode(), CaptureMode::Off);
        assert_eq!(engine.cleanup_mode(), CaptureMode::Tun);

        engine.finish_capture_cleanup(true);
        assert_eq!(engine.cleanup_mode(), CaptureMode::Off);
        assert!(!engine.runtime_session_path.exists());
    }

    #[test]
    fn tun_probe_alive_rules_cover_all_platforms() {
        // Linux & Windows require TunServiceState::Running
        assert!(tun_probe_indicates_alive(TunServiceState::Running, true));
        assert!(!tun_probe_indicates_alive(TunServiceState::Ready, true));
        assert!(!tun_probe_indicates_alive(TunServiceState::NotInstalled, true));

        // macOS helper probe reports Ready while installed; core liveness is checked via metrics port
        assert!(tun_probe_indicates_alive(TunServiceState::Running, false));
        assert!(tun_probe_indicates_alive(TunServiceState::Ready, false));
        assert!(!tun_probe_indicates_alive(TunServiceState::NotInstalled, false));
    }

    #[test]
    fn begin_capture_rejects_off_without_writing_marker() {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine_state_at(dir.path());

        assert_eq!(
            engine.begin_capture(CaptureMode::Off),
            Err("invalid_capture_mode".into())
        );
        assert_eq!(engine.capture_mode(), CaptureMode::Off);
        assert!(!engine.runtime_session_path.exists());
    }

    #[tokio::test]
    async fn waits_for_tun_listener_to_release_before_switching() {
        let listener = TcpListener::bind((PROXY_HOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let releasing = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(listener);
        });

        wait_for_local_port_release(port, Duration::from_secs(1))
            .await
            .unwrap();
        releasing.await.unwrap();
    }

    #[tokio::test]
    async fn refuses_to_switch_when_tun_listener_stays_bound() {
        let listener = TcpListener::bind((PROXY_HOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();

        let error = wait_for_local_port_release(port, Duration::from_millis(100))
            .await
            .unwrap_err();
        assert!(error.contains("未释放"));
    }

    #[test]
    fn traffic_accounting_reports_only_new_bytes() {
        let mut accounting = TrafficAccounting {
            current: Some(TrafficSession {
                subscription_id: "sub-1".into(),
                observed: TrafficStats::default(),
            }),
            pending: HashMap::new(),
        };

        accounting.record_observation(TrafficStats {
            upload: 100,
            download: 1_000,
        });
        accounting.acknowledge(
            "sub-1",
            TrafficStats {
                upload: 100,
                download: 1_000,
            },
        );
        accounting.record_observation(TrafficStats {
            upload: 150,
            download: 1_300,
        });

        assert_eq!(
            accounting.pending.get("sub-1"),
            Some(&TrafficStats {
                upload: 50,
                download: 300,
            })
        );
    }

    #[test]
    fn pending_traffic_payload_is_stable_and_excludes_empty_entries() {
        let dir = tempfile::tempdir().unwrap();
        let engine = engine_state_at(dir.path());
        {
            let mut accounting = engine.traffic.lock().unwrap();
            accounting.pending.insert(
                "sub-b".into(),
                TrafficStats {
                    upload: 20,
                    download: 200,
                },
            );
            accounting
                .pending
                .insert("sub-empty".into(), TrafficStats::default());
            accounting.pending.insert(
                "sub-a".into(),
                TrafficStats {
                    upload: 10,
                    download: 100,
                },
            );
        }

        assert_eq!(
            engine.pending_traffic_payload(),
            TrafficLocalUpdatedPayload {
                pending: vec![
                    PendingTrafficPayload {
                        subscription_id: "sub-a".into(),
                        upload: 10,
                        download: 100,
                    },
                    PendingTrafficPayload {
                        subscription_id: "sub-b".into(),
                        upload: 20,
                        download: 200,
                    },
                ],
            }
        );
    }
}
