//! Subscription sync IPC + `subs-updated` events (in-memory only, parsed via `libXray`).

use std::sync::Arc;

use aurestream_api_client::{ApiClient, ApiError, Subscription};
use aurestream_engine::{resolve_libxray_path, shared_libxray, LibXray, ParsedNode};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::state::{AuthState, NodeInfo, SubSummary, SubsSnapshot, SubsState};

pub const SUBS_UPDATED_EVENT: &str = "subs-updated";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubsUpdatedPayload {
    pub subscriptions: Vec<SubSummary>,
    pub active_id: Option<String>,
    pub nodes: Vec<NodeInfo>,
}

impl From<&SubsSnapshot> for SubsUpdatedPayload {
    fn from(snap: &SubsSnapshot) -> Self {
        Self {
            subscriptions: snap.subscriptions.clone(),
            active_id: snap.active_id.clone(),
            nodes: snap.nodes.iter().map(NodeInfo::from).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SubsIpcError {
    pub code: String,
    pub status: u16,
    pub retry_after: Option<u32>,
}

impl From<ApiError> for SubsIpcError {
    fn from(err: ApiError) -> Self {
        Self {
            code: err.code,
            status: err.status,
            retry_after: err.retry_after,
        }
    }
}

impl std::fmt::Display for SubsIpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code)
    }
}

pub(crate) fn api_client() -> ApiClient {
    match std::env::var("AURESTREAM_API_BASE") {
        Ok(base) if !base.trim().is_empty() => ApiClient::with_base(base),
        _ => ApiClient::new(),
    }
}

pub(crate) fn load_shared_libxray() -> Result<Arc<LibXray>, String> {
    let path = resolve_libxray_path().map_err(|e| e.to_string())?;
    shared_libxray(&path).map_err(|e| e.to_string())
}

pub(crate) fn emit_subs_updated(app: &AppHandle, snap: &SubsSnapshot) {
    let _ = app.emit(SUBS_UPDATED_EVENT, SubsUpdatedPayload::from(snap));
}

fn to_summary(sub: &Subscription) -> SubSummary {
    SubSummary {
        id: sub.id.clone(),
        name: sub.name.clone(),
        traffic_used: sub.traffic_used,
        traffic_total: sub.traffic_total,
        expire_time: sub.expire_time,
    }
}

fn pick_active_id(previous: Option<&str>, subscriptions: &[SubSummary]) -> Option<String> {
    if let Some(prev) = previous {
        if subscriptions.iter().any(|s| s.id == prev) {
            return Some(prev.to_string());
        }
    }
    subscriptions.first().map(|s| s.id.clone())
}

/// True for API errors that a token refresh could plausibly fix.
pub(crate) fn is_expired_token(err: &ApiError) -> bool {
    err.status == 401 && err.code == "invalid_token"
}

/// Pull Worker subscription list, download provider bodies, parse via `libXray`,
/// update in-memory `SubsState`, and optionally emit `subs-updated`.
pub(crate) async fn fetch_and_parse_subs(
    auth: &AuthState,
    subs: &SubsState,
    app: Option<&AppHandle>,
) -> Result<SubsSnapshot, SubsIpcError> {
    let _operation_guard = subs.lock_operations().await;
    let token = auth.access_token().ok_or(SubsIpcError {
        code: "not_authenticated".to_string(),
        status: 401,
        retry_after: None,
    })?;

    log::info!("subs_sync begin");
    let client = api_client();

    let remote = match client.list_subscriptions(&token).await {
        Ok(remote) => remote,
        Err(err) if is_expired_token(&err) => {
            log::info!("subs_sync: access token expired, refreshing");
            let fresh = auth
                .refresh_access_token(&client, &token)
                .await
                .map_err(SubsIpcError::from)?;
            client
                .list_subscriptions(&fresh)
                .await
                .map_err(SubsIpcError::from)?
        }
        Err(err) => return Err(SubsIpcError::from(err)),
    };

    let previous = subs.snapshot().unwrap_or_default();
    let summaries: Vec<SubSummary> = remote.iter().map(to_summary).collect();
    let active_id = pick_active_id(previous.active_id.as_deref(), &summaries);

    let mut bodies: Vec<String> = Vec::new();
    let mut last_body_err: Option<ApiError> = None;
    for sub in &remote {
        if active_id.as_deref().is_some() && active_id.as_deref() != Some(sub.id.as_str()) {
            continue;
        }
        match client.fetch_subscription_body(&sub.url).await {
            Ok(body) if !body.trim().is_empty() => bodies.push(body),
            Ok(_) => log::warn!("subs_sync empty body id={}", sub.id),
            Err(err) => {
                log::warn!("subs_sync body fetch failed id={}: {err}", sub.id);
                last_body_err = Some(err);
            }
        }
    }

    if bodies.is_empty() {
        if let Some(err) = last_body_err {
            return Err(SubsIpcError::from(err));
        }
    }

    let nodes: Vec<ParsedNode> = if bodies.is_empty() {
        Vec::new()
    } else {
        let libxray = load_shared_libxray().map_err(|code| SubsIpcError {
            code,
            status: 0,
            retry_after: None,
        })?;
        tokio::task::spawn_blocking(move || {
            let mut parsed = Vec::new();
            for body in bodies {
                let mut batch = libxray
                    .convert_share_links(&body)
                    .map_err(|e| e.to_string())?;
                parsed.append(&mut batch);
            }
            Ok::<Vec<ParsedNode>, String>(parsed)
        })
        .await
        .map_err(|e| SubsIpcError {
            code: format!("subs_parse_panicked: {e}"),
            status: 0,
            retry_after: None,
        })?
        .map_err(|code| SubsIpcError {
            code,
            status: 0,
            retry_after: None,
        })?
    };

    let snapshot = SubsSnapshot {
        subscriptions: summaries,
        active_id,
        nodes,
    };

    log::info!(
        "subs_sync ok subs={} nodes={} active={:?}",
        snapshot.subscriptions.len(),
        snapshot.nodes.len(),
        snapshot.active_id
    );

    subs.replace(snapshot.clone()).map_err(|e| SubsIpcError {
        code: e,
        status: 0,
        retry_after: None,
    })?;

    if let Some(app) = app {
        emit_subs_updated(app, &snapshot);
    }
    Ok(snapshot)
}

/// Return current in-memory subscriptions and parsed nodes (no network).
#[tauri::command]
pub fn subs_list(subs: State<'_, SubsState>) -> Result<SubsUpdatedPayload, String> {
    let snap = subs.snapshot()?;
    Ok(SubsUpdatedPayload::from(&snap))
}

/// Pull Worker subscription list, download provider body, parse via `libXray`,
/// refresh remote policy in parallel, and emit `subs-updated`.
#[tauri::command]
pub async fn subs_sync(
    app: AppHandle,
    auth: State<'_, AuthState>,
    subs: State<'_, SubsState>,
    engine: State<'_, crate::commands::EngineAppState>,
) -> Result<SubsUpdatedPayload, SubsIpcError> {
    let (subs_res, _) = tokio::join!(
        fetch_and_parse_subs(&auth, &subs, Some(&app)),
        crate::commands::engine::refresh_remote_policy(&auth, &engine),
    );
    let snapshot = subs_res?;
    Ok(SubsUpdatedPayload::from(&snapshot))
}
