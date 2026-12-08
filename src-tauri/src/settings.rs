//! Application settings persistence and IPC (without OS autostart/silent start).

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::persist::{read_json_opt, write_json};

pub const APP_SETTINGS_FILE: &str = "app-settings.json";
pub const APP_SETTINGS_CHANGED_EVENT: &str = "app-settings-changed";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AutoConnectMode {
    #[default]
    Last,
    System,
    Tun,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub auto_connect: bool,
    #[serde(default)]
    pub auto_connect_mode: AutoConnectMode,
    #[serde(default)]
    pub last_capture_mode: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettingsUpdate {
    pub auto_connect: Option<bool>,
    pub auto_connect_mode: Option<AutoConnectMode>,
}

pub struct SettingsState {
    pub inner: Mutex<AppSettings>,
    path: PathBuf,
}

impl SettingsState {
    pub fn load(handle: &AppHandle) -> Result<Self, String> {
        let dir = handle
            .path()
            .app_data_dir()
            .map_err(|e| format!("app data dir: {e}"))?;
        fs::create_dir_all(&dir).map_err(|e| format!("create app data dir: {e}"))?;
        let path = dir.join(APP_SETTINGS_FILE);
        let initial: AppSettings = read_json_opt(&path)?.unwrap_or_default();

        Ok(Self {
            inner: Mutex::new(initial),
            path,
        })
    }

    pub fn get(&self) -> AppSettings {
        self.inner
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn save(&self, settings: &AppSettings) -> Result<(), String> {
        write_json(&self.path, settings)?;
        if let Ok(mut g) = self.inner.lock() {
            *g = settings.clone();
        }
        Ok(())
    }

    pub fn record_last_capture_mode(&self, mode: &str) -> Result<(), String> {
        let mut current = self.get();
        if current.last_capture_mode.as_deref() != Some(mode) {
            current.last_capture_mode = Some(mode.to_string());
            self.save(&current)?;
        }
        Ok(())
    }
}

/// Query current application settings.
#[tauri::command]
pub fn settings_get(state: State<'_, SettingsState>) -> Result<AppSettings, String> {
    Ok(state.get())
}

/// Update application settings and notify listeners.
#[tauri::command]
pub async fn settings_set(
    app: AppHandle,
    state: State<'_, SettingsState>,
    update: AppSettingsUpdate,
) -> Result<AppSettings, String> {
    let mut current = state.get();

    if let Some(auto_conn) = update.auto_connect {
        current.auto_connect = auto_conn;
    }
    if let Some(mode) = update.auto_connect_mode {
        current.auto_connect_mode = mode;
    }

    state.save(&current)?;
    crate::tray::refresh_menu(&app);
    let _ = app.emit(APP_SETTINGS_CHANGED_EVENT, &current);

    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_values() {
        let s = AppSettings::default();
        assert!(!s.auto_connect);
        assert_eq!(s.auto_connect_mode, AutoConnectMode::Last);
        assert!(s.last_capture_mode.is_none());
    }

    #[test]
    fn ignores_removed_autostart_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app-settings.json");
        fs::write(
            &path,
            r#"{"schemaVersion":1,"autostart":true,"silentStart":true,"autoConnect":true,"autoConnectMode":"tun"}"#,
        )
        .unwrap();

        let loaded: AppSettings = read_json_opt(&path).unwrap().unwrap();
        assert!(loaded.auto_connect);
        assert_eq!(loaded.auto_connect_mode, AutoConnectMode::Tun);
    }
}
