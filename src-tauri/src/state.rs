//! Auth session (`auth-session.json`), user prefs (`prefs.json`), and in-memory subscription state.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use aurestream_api_client::{AuthTokens, RefreshedTokens, User};
use aurestream_kernel::KernelDriver;
use aurestream_model::{KernelId, ProxyNode};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::persist::{read_json_opt, write_json};

const SESSION_FILE: &str = "auth-session.json";
pub const PREFS_FILE: &str = "prefs.json";

/// Node metadata sent to the webview (omits raw outbound credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct NodeInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default = "default_compatible")]
    pub compatible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incompatible_reason: Option<String>,
}

fn default_compatible() -> bool {
    true
}

impl NodeInfo {
    pub fn from_node(node: &ProxyNode, driver: &dyn KernelDriver) -> Self {
        let (compatible, incompatible_reason) = match driver.supports_node(node) {
            Ok(()) => (true, None),
            Err(reason) => (false, Some(reason)),
        };
        Self {
            id: node.id.clone(),
            tag: node.name.clone(),
            name: node.name.clone(),
            protocol: node.protocol.as_str().to_string(),
            transport: node.transport_label.clone(),
            server: node.server.clone(),
            port: node.port,
            compatible,
            incompatible_reason,
        }
    }
}

/// Persisted user connection preferences (`prefs.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prefs {
    #[serde(default)]
    pub selected_node_id: Option<String>,
    #[serde(default = "default_capture_mode")]
    pub capture_mode: String,
    #[serde(default = "default_smart_routing")]
    pub smart_routing: bool,
    #[serde(default = "default_active_kernel_id")]
    pub active_kernel_id: String,
}

fn default_capture_mode() -> String {
    "system".to_string()
}

fn default_smart_routing() -> bool {
    true
}

fn default_active_kernel_id() -> String {
    KernelId::SING_BOX.as_str().to_string()
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            selected_node_id: None,
            capture_mode: default_capture_mode(),
            smart_routing: default_smart_routing(),
            active_kernel_id: default_active_kernel_id(),
        }
    }
}

impl Prefs {
    pub fn load(path: &Path) -> Self {
        read_json_opt::<Self>(path)
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        write_json(path, self)
    }
}

fn default_user() -> User {
    User {
        id: String::new(),
        email: String::new(),
        created_at: 0,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredSession {
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires_in: u64,
    #[serde(default = "default_user")]
    pub user: User,
}

impl From<AuthTokens> for StoredSession {
    fn from(tokens: AuthTokens) -> Self {
        Self {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_in: tokens.expires_in,
            user: tokens.user,
        }
    }
}

impl StoredSession {
    fn has_complete_token_pair(&self) -> bool {
        !self.access_token.trim().is_empty() && !self.refresh_token.trim().is_empty()
    }
}

pub struct AuthState {
    inner: Mutex<Option<StoredSession>>,
    path: PathBuf,
    refresh_gate: tokio::sync::Mutex<()>,
}

impl AuthState {
    fn with_path(path: PathBuf) -> Result<Self, String> {
        let session =
            read_json_opt::<StoredSession>(&path)?.filter(StoredSession::has_complete_token_pair);
        Ok(Self {
            inner: Mutex::new(session),
            path,
            refresh_gate: tokio::sync::Mutex::new(()),
        })
    }

    pub fn load(app: &AppHandle) -> Result<Self, String> {
        let dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("app data dir: {e}"))?;
        fs::create_dir_all(&dir).map_err(|e| format!("create app data dir: {e}"))?;
        Self::with_path(dir.join(SESSION_FILE))
    }

    pub fn save(&self, tokens: AuthTokens) -> Result<User, String> {
        let session = StoredSession::from(tokens);
        if !session.has_complete_token_pair() {
            return Err("missing_auth_tokens".to_string());
        }
        let user = session.user.clone();
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "auth state lock poisoned".to_string())?;
        write_json(&self.path, &session)?;
        *guard = Some(session);
        Ok(user)
    }

    pub fn clear(&self) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "auth state lock poisoned".to_string())?;
        *guard = None;
        if self.path.exists() {
            fs::remove_file(&self.path).map_err(|e| format!("remove session: {e}"))?;
        }
        Ok(())
    }

    pub fn access_token(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|s| s.access_token.clone()))
    }

    pub fn refresh_token(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|s| s.refresh_token.clone()))
    }

    pub fn update_tokens(&self, tokens: &RefreshedTokens) -> Result<bool, String> {
        if tokens.access_token.trim().is_empty() || tokens.refresh_token.trim().is_empty() {
            return Err("missing_auth_tokens".to_string());
        }
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "auth state lock poisoned".to_string())?;
        let Some(session) = guard.as_mut() else {
            return Ok(false);
        };
        session.access_token = tokens.access_token.clone();
        session.refresh_token = tokens.refresh_token.clone();
        session.expires_in = tokens.expires_in;
        write_json(&self.path, session)?;
        Ok(true)
    }

    pub fn restore_from_disk(&self) -> Option<User> {
        match read_json_opt::<StoredSession>(&self.path) {
            Ok(Some(session)) if session.has_complete_token_pair() => {
                let user = session.user.clone();
                if let Ok(mut guard) = self.inner.lock() {
                    *guard = Some(session);
                }
                Some(user)
            }
            _ => {
                if let Ok(mut guard) = self.inner.lock() {
                    *guard = None;
                }
                None
            }
        }
    }

    pub async fn refresh_access_token(
        &self,
        client: &aurestream_api_client::ApiClient,
        stale: &str,
    ) -> Result<String, aurestream_api_client::ApiError> {
        let _guard = self.refresh_gate.lock().await;

        match self.access_token() {
            Some(current) if current != stale => return Ok(current),
            None => {
                return Err(aurestream_api_client::ApiError::from_code(
                    "not_authenticated",
                    401,
                    None,
                ))
            }
            _ => {}
        }

        let refresh_token = self.refresh_token().ok_or_else(|| {
            aurestream_api_client::ApiError::from_code("not_authenticated", 401, None)
        })?;

        let tokens = client.refresh(&refresh_token).await?;
        let access = tokens.access_token.clone();
        let stored = self.update_tokens(&tokens).map_err(|e| {
            log::error!("persist refreshed tokens: {e}");
            aurestream_api_client::ApiError::from_code("request_failed", 0, None)
        })?;
        if !stored {
            log::info!("refresh discarded: session cleared during refresh");
            return Err(aurestream_api_client::ApiError::from_code(
                "not_authenticated",
                401,
                None,
            ));
        }
        log::info!("access token refreshed");
        Ok(access)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SubSummary {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub traffic_used: u64,
    #[serde(default)]
    pub traffic_total: u64,
    #[serde(default)]
    pub expire_time: u64,
}

/// Pure in-memory subscription & parsed kernel-neutral node snapshot.
#[derive(Debug, Clone, Default)]
pub struct SubsSnapshot {
    pub subscriptions: Vec<SubSummary>,
    pub active_id: Option<String>,
    pub nodes: Vec<ProxyNode>,
}

pub struct SubsState {
    inner: Mutex<SubsSnapshot>,
    operation_gate: tokio::sync::Mutex<()>,
}

impl Default for SubsState {
    fn default() -> Self {
        Self {
            inner: Mutex::new(SubsSnapshot::default()),
            operation_gate: tokio::sync::Mutex::new(()),
        }
    }
}

impl SubsState {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn lock_operations(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.operation_gate.lock().await
    }

    pub fn snapshot(&self) -> Result<SubsSnapshot, String> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| "subs state lock poisoned".to_string())?;
        Ok(guard.clone())
    }

    pub fn replace(&self, snapshot: SubsSnapshot) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "subs state lock poisoned".to_string())?;
        *guard = snapshot;
        Ok(())
    }

    pub fn update_traffic(
        &self,
        subscription_id: &str,
        traffic_used: u64,
        traffic_total: u64,
    ) -> Result<SubsSnapshot, String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "subs state lock poisoned".to_string())?;
        let subscription = guard
            .subscriptions
            .iter_mut()
            .find(|sub| sub.id == subscription_id)
            .ok_or_else(|| "subscription_not_found".to_string())?;
        subscription.traffic_used = traffic_used;
        subscription.traffic_total = traffic_total;
        Ok(guard.clone())
    }
}
