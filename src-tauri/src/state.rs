//! Auth session (`auth-session.json`), user prefs (`prefs.json`), and in-memory subscription state.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use aurestream_api_client::{AuthTokens, RefreshedTokens, User};
use aurestream_engine::ParsedNode;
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
}

impl From<&ParsedNode> for NodeInfo {
    fn from(node: &ParsedNode) -> Self {
        Self {
            id: node.id.clone(),
            tag: node.name.clone(),
            name: node.name.clone(),
            protocol: node.protocol.clone(),
            transport: node.transport.clone(),
            server: node.server.clone(),
            port: node.port,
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
}

fn default_capture_mode() -> String {
    "system".to_string()
}

fn default_smart_routing() -> bool {
    true
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            selected_node_id: None,
            capture_mode: default_capture_mode(),
            smart_routing: default_smart_routing(),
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
    /// Serializes token refresh so concurrent callers never race on rotated refresh tokens.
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

    /// Persist a rotated token pair, returning `false` if the session was cleared concurrently.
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

    /// Load session from disk into memory (idempotent).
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

    /// Refresh the access token, collapsing concurrent callers into one call.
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

/// Pure in-memory subscription & parsed node snapshot (no disk cache).
#[derive(Debug, Clone, Default)]
pub struct SubsSnapshot {
    pub subscriptions: Vec<SubSummary>,
    pub active_id: Option<String>,
    pub nodes: Vec<ParsedNode>,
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

    /// Serialize remote sync and usage reporting so an older list response
    /// cannot overwrite a just-reported traffic total.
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session_at(path: &PathBuf, access: &str, refresh: &str) -> AuthState {
        let session = StoredSession {
            access_token: access.to_string(),
            refresh_token: refresh.to_string(),
            expires_in: 7200,
            user: User {
                id: "u1".into(),
                email: "a@b.c".into(),
                created_at: 0,
            },
        };
        write_json(path, &session).unwrap();
        AuthState::with_path(path.clone()).unwrap()
    }

    #[test]
    fn subs_state_default_is_empty_and_updates_in_memory_without_subs_json() {
        let dir = tempfile::tempdir().unwrap();
        let subs = SubsState::default();
        let initial = subs.snapshot().unwrap();
        assert!(initial.subscriptions.is_empty());
        assert!(initial.active_id.is_none());
        assert!(initial.nodes.is_empty());

        let node = ParsedNode::from_outbound(json!({
            "tag": "HK-1",
            "protocol": "vless",
            "settings": { "vnext": [{ "address": "hk.example.com", "port": 443 }] }
        }))
        .unwrap();

        subs.replace(SubsSnapshot {
            subscriptions: vec![SubSummary {
                id: "sub-1".into(),
                name: "Main".into(),
                traffic_used: 10,
                traffic_total: 100,
                expire_time: 0,
            }],
            active_id: Some("sub-1".into()),
            nodes: vec![node.clone()],
        })
        .unwrap();

        let updated = subs.snapshot().unwrap();
        assert_eq!(updated.active_id.as_deref(), Some("sub-1"));
        assert_eq!(updated.nodes.len(), 1);
        assert_eq!(updated.nodes[0].id, node.id);
        assert!(!dir.path().join("subs.json").exists());
    }

    #[test]
    fn prefs_load_and_save_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PREFS_FILE);

        let default_prefs = Prefs::load(&path);
        assert_eq!(default_prefs.selected_node_id, None);
        assert_eq!(default_prefs.capture_mode, "system");
        assert!(default_prefs.smart_routing);

        let custom = Prefs {
            selected_node_id: Some("0123456789abcdef".into()),
            capture_mode: "tun".into(),
            smart_routing: false,
        };
        custom.save(&path).unwrap();

        let reloaded = Prefs::load(&path);
        assert_eq!(reloaded, custom);
    }

    #[test]
    fn update_tokens_persists_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        let auth = session_at(&path, "old-access", "old-refresh");

        let stored = auth
            .update_tokens(&RefreshedTokens {
                access_token: "new-access".into(),
                refresh_token: "new-refresh".into(),
                expires_in: 7200,
            })
            .unwrap();

        assert!(stored);
        assert_eq!(auth.access_token().unwrap(), "new-access");
        let reloaded = AuthState::with_path(path).unwrap();
        assert_eq!(reloaded.refresh_token().unwrap(), "new-refresh");
    }

    #[test]
    fn incomplete_tokens_never_create_or_restore_authenticated_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        let auth = AuthState::with_path(path.clone()).unwrap();

        let result = auth.save(AuthTokens {
            access_token: "".into(),
            refresh_token: "refresh".into(),
            expires_in: 7200,
            user: User {
                id: "u1".into(),
                email: "a@b.c".into(),
                created_at: 0,
            },
        });
        assert_eq!(result.unwrap_err(), "missing_auth_tokens");
        assert!(!path.exists());
        assert!(auth.access_token().is_none());

        let invalid = StoredSession {
            access_token: "access".into(),
            refresh_token: "  ".into(),
            expires_in: 7200,
            user: User {
                id: "u1".into(),
                email: "a@b.c".into(),
                created_at: 0,
            },
        };
        write_json(&path, &invalid).unwrap();
        assert!(auth.restore_from_disk().is_none());
        assert!(auth.access_token().is_none());
    }

    #[test]
    fn clear_removes_file_and_memory_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        let auth = std::sync::Arc::new(session_at(&path, "old-access", "old-refresh"));

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let auth = auth.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = auth.update_tokens(&RefreshedTokens {
                        access_token: "new-access".into(),
                        refresh_token: "new-refresh".into(),
                        expires_in: 7200,
                    });
                }
            })
        };

        for _ in 0..500 {
            auth.save(AuthTokens {
                access_token: "old-access".into(),
                refresh_token: "old-refresh".into(),
                expires_in: 7200,
                user: User {
                    id: "u1".into(),
                    email: "a@b.c".into(),
                    created_at: 0,
                },
            })
            .unwrap();
            auth.clear().unwrap();
            assert!(!path.exists(), "session file resurrected by concurrent refresh");
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        writer.join().unwrap();

        assert!(auth.access_token().is_none());
        assert!(!path.exists());
    }

    #[test]
    fn update_tokens_does_not_resurrect_cleared_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        let auth = session_at(&path, "old-access", "old-refresh");

        auth.clear().unwrap();
        let stored = auth
            .update_tokens(&RefreshedTokens {
                access_token: "new-access".into(),
                refresh_token: "new-refresh".into(),
                expires_in: 7200,
            })
            .unwrap();

        assert!(!stored);
        assert!(auth.access_token().is_none());
        assert!(!path.exists());
    }
}
