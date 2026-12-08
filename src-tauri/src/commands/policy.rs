//! Owner-bound last-good Xray policy and its independent background refresh.
//! The running engine is never rebuilt here; starts take a snapshot of this cache.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use aurestream_api_client::{ApiClient, ApiError, XrayPolicyFetch};
use aurestream_engine::XrayPolicy;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use tokio::sync::Mutex as AsyncMutex;

use crate::commands::subs::{api_client, is_expired_token};
use crate::persist::{read_json_opt, write_json};
use crate::state::AuthState;

const POLICY_FILE: &str = "xray-policy.json";
const MAX_CACHE_BYTES: u64 = 32 * 1024;
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedPolicy {
    owner_id: String,
    version: u64,
    etag: String,
    policy: XrayPolicy,
}

impl CachedPolicy {
    fn valid(&self) -> bool {
        !self.owner_id.is_empty()
            && self.etag == format!("\"xray-policy-{}\"", self.version)
            && self.policy.validate().is_ok()
    }
}

pub struct PolicyState {
    current: Mutex<Option<CachedPolicy>>,
    path: PathBuf,
    gate: AsyncMutex<()>,
}

impl PolicyState {
    fn with_path(path: PathBuf) -> Self {
        let cached = fs::metadata(&path)
            .ok()
            .filter(|meta| meta.len() <= MAX_CACHE_BYTES)
            .and_then(|_| read_json_opt::<CachedPolicy>(&path).ok().flatten())
            .filter(CachedPolicy::valid);
        Self {
            current: Mutex::new(cached),
            path,
            gate: AsyncMutex::new(()),
        }
    }

    pub fn load(app: &AppHandle) -> Result<Self, String> {
        let dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("app data dir: {e}"))?;
        Ok(Self::with_path(dir.join(POLICY_FILE)))
    }

    pub fn for_owner(&self, owner: Option<&str>) -> Option<XrayPolicy> {
        let owner = owner?;
        self.current.lock().ok().and_then(|slot| {
            slot.as_ref()
                .filter(|cached| cached.owner_id == owner)
                .map(|cached| cached.policy.clone())
        })
    }

    fn etag_for(&self, owner: &str) -> Option<String> {
        self.current.lock().ok().and_then(|slot| {
            slot.as_ref()
                .filter(|cached| cached.owner_id == owner)
                .map(|cached| cached.etag.clone())
        })
    }

    fn replace(&self, next: CachedPolicy) -> Result<(), String> {
        if !next.valid() {
            return Err("invalid_xray_policy".into());
        }
        let mut slot = self
            .current
            .lock()
            .map_err(|_| "policy lock poisoned".to_string())?;
        // A failed write must leave the previous in-memory and on-disk policy intact.
        write_json(&self.path, &next)?;
        *slot = Some(next);
        Ok(())
    }
}

async fn fetch_once(
    client: &ApiClient,
    auth: &AuthState,
    token: &str,
    etag: Option<&str>,
) -> Result<XrayPolicyFetch, ApiError> {
    match client.fetch_xray_policy(token, etag).await {
        Ok(response) => Ok(response),
        Err(err) if is_expired_token(&err) => {
            let fresh = auth.refresh_access_token(client, token).await?;
            client.fetch_xray_policy(&fresh, etag).await
        }
        Err(err) => Err(err),
    }
}

/// Best effort: failed network calls and invalid documents preserve the last good policy.
pub async fn refresh(app: &AppHandle) {
    let Some(auth) = app.try_state::<AuthState>() else {
        return;
    };
    let Some(store) = app.try_state::<PolicyState>() else {
        return;
    };
    let _guard = store.gate.lock().await;
    let (Some(owner), Some(token)) = (auth.user_id(), auth.access_token()) else {
        return;
    };
    let etag = store.etag_for(&owner);
    let client = api_client();
    match fetch_once(&client, &auth, &token, etag.as_deref()).await {
        Ok(XrayPolicyFetch::NotModified) => {}
        Ok(XrayPolicyFetch::Updated {
            version,
            policy,
            etag,
        }) => {
            let policy = match XrayPolicy::from_value(policy) {
                Ok(policy) => policy,
                Err(error) => {
                    log::warn!("xray policy rejected: {error}");
                    return;
                }
            };
            if version > 0 {
                if let Err(error) =
                    crate::commands::engine::validate_remote_policy(app, &policy).await
                {
                    log::warn!("xray policy rejected by bundled core: {error}");
                    return;
                }
            }
            let next = CachedPolicy {
                owner_id: owner.clone(),
                version,
                etag,
                policy,
            };
            // Logout or account switch while the request was in flight must not
            // publish the old account's policy as the new account's policy.
            if auth.user_id().as_deref() != Some(owner.as_str()) {
                return;
            }
            if let Err(error) = store.replace(next) {
                log::warn!("xray policy rejected or not persisted: {error}");
            }
        }
        Err(error) => log::warn!("xray policy refresh failed: {error}"),
    }
}

pub fn refresh_soon(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move { refresh(&app).await });
}

pub fn spawn_refresher(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut ticker = tokio::time::interval(REFRESH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            refresh(&app).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_is_owner_bound_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(POLICY_FILE);
        let store = PolicyState::with_path(path.clone());
        store
            .replace(CachedPolicy {
                owner_id: "user-a".into(),
                version: 4,
                etag: "\"xray-policy-4\"".into(),
                policy: XrayPolicy::default(),
            })
            .unwrap();
        assert!(store.for_owner(Some("user-b")).is_none());
        assert!(PolicyState::with_path(path)
            .for_owner(Some("user-a"))
            .is_some());
    }

    #[test]
    fn malformed_replacement_preserves_last_good() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(POLICY_FILE);
        let store = PolicyState::with_path(path.clone());
        store
            .replace(CachedPolicy {
                owner_id: "user-a".into(),
                version: 4,
                etag: "\"xray-policy-4\"".into(),
                policy: XrayPolicy::default(),
            })
            .unwrap();
        assert!(store
            .replace(CachedPolicy {
                owner_id: "user-a".into(),
                version: 5,
                etag: "bad".into(),
                policy: XrayPolicy::default(),
            })
            .is_err());
        assert_eq!(
            PolicyState::with_path(path).etag_for("user-a").as_deref(),
            Some("\"xray-policy-4\"")
        );
    }
}
