//! AureStream v2 Tauri shell — auth + subscriptions + engine event bus + tray.

mod commands;
mod logging;
mod node_key;
mod persist;
mod settings;
mod state;
mod tray;
mod window_util;

use commands::{
    auth_login, auth_logout, auth_password_reset, auth_password_reset_verify, auth_register,
    auth_restore, auth_verify, auto_connect_on_startup,
    cleanup_on_exit, engine_get_state, engine_probe_tun, engine_select_node, engine_start,
    engine_stop, engine_uninstall_helper, ping_tcp, reconcile_persisted_state,
    reconcile_stale_runtime, spawn_engine_health_monitor, spawn_traffic_reporter,
    spawn_traffic_sampler, subs_list, subs_sync, EngineAppState,
};
use commands::policy::{refresh_soon as refresh_policy_soon, spawn_refresher, PolicyState};
use settings::{settings_get, settings_set, SettingsState};
use state::{AuthState, SubsState};
use tauri::{Manager, RunEvent, WindowEvent};
use tray::TrayState;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Register first so a second process exits before engine/proxy setup.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            log::info!("second instance launched — focusing existing window");
            window_util::show_main_window(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(logging::plugin())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .manage(TrayState::new())
        .setup(|app| {
            let handle = app.handle().clone();
            logging::spawn_log_maintenance(&handle);
            if let Ok(dir) = logging::app_log_dir(&handle) {
                log::info!(
                    "logging ready dir={} app={}.log core={}*.log",
                    dir.display(),
                    logging::APP_LOG_FILE_STEM,
                    logging::CORE_LOG_PREFIX
                );
            }
            let auth_state = AuthState::load(&handle)?;
            let subs_state = SubsState::load(&handle)?;
            let engine_state = EngineAppState::load(&handle)?;
            let settings_state = SettingsState::load(&handle)?;
            let policy_state = PolicyState::load(&handle)?;

            #[cfg(desktop)]
            {
                use tauri_plugin_autostart::ManagerExt;
                if let Ok(is_enabled) = handle.autolaunch().is_enabled() {
                    let _ = settings_state.sync_os_autostart(is_enabled);
                }
            }

            reconcile_stale_runtime(&engine_state);
            reconcile_persisted_state(&subs_state, &engine_state);
            handle.manage(auth_state);
            handle.manage(subs_state);
            handle.manage(engine_state);
            handle.manage(settings_state);
            handle.manage(policy_state);
            spawn_refresher(&handle);
            spawn_engine_health_monitor(&handle);
            spawn_traffic_sampler(&handle);
            spawn_traffic_reporter(&handle);

            if let Err(e) = tray::setup_tray(app) {
                log::error!("system tray setup failed: {e}");
            }

            // Window visibility: if started with --minimized / --silent or if user configured
            // silent_start, keep window hidden in tray. Otherwise show it cleanly.
            let args: Vec<String> = std::env::args().collect();
            let is_autostart_arg = args.iter().any(|arg| arg == "--minimized" || arg == "--silent");
            let is_silent_pref = handle
                .try_state::<SettingsState>()
                .map(|s| s.get().silent_start)
                .unwrap_or(false);

            if is_autostart_arg || is_silent_pref {
                log::info!(
                    "silent launch requested (autostart={is_autostart_arg}, pref={is_silent_pref}) — staying in tray"
                );
            } else {
                log::info!("normal launch — showing main window");
                window_util::show_main_window(&handle);
            }

            // Startup auto-connect task
            let auto_conn_handle = handle.clone();
            tauri::async_runtime::spawn(async move {
                auto_connect_on_startup(&auto_conn_handle).await;
            });

            log::info!("app setup complete");
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            match event {
                WindowEvent::Focused(true) => refresh_policy_soon(window.app_handle()),
                WindowEvent::CloseRequested { api, .. } => {
                    // Keep the window alive so the tray can reopen it. Hide the
                    // window from this event directly on Linux/Wayland too.
                    log::info!("main window close requested; hiding to tray");
                    api.prevent_close();
                    if let Err(error) = window.hide() {
                        log::error!("hide main window on close failed: {error}");
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            auth_login,
            auth_register,
            auth_verify,
            auth_password_reset,
            auth_password_reset_verify,
            auth_logout,
            auth_restore,
            subs_sync,
            subs_list,
            engine_start,
            engine_stop,
            engine_select_node,
            engine_get_state,
            engine_probe_tun,
            engine_uninstall_helper,
            ping_tcp,
            settings_get,
            settings_set,
        ])
        .build(tauri::generate_context!())
        .expect("error while building AureStream")
        .run(|app_handle, event| {
            match event {
                // Stay alive when the last window is hidden (no exit code).
                // Tray "退出应用" calls app.exit(0) which supplies a code.
                RunEvent::ExitRequested { api, code, .. } => {
                    if code.is_none() {
                        api.prevent_exit();
                        log::debug!("exit prevented — staying in tray");
                    }
                }
                #[cfg(target_os = "macos")]
                RunEvent::Reopen {
                    has_visible_windows,
                    ..
                } => {
                    if !has_visible_windows {
                        window_util::show_main_window(app_handle);
                    }
                }
                RunEvent::Exit => {
                    log::info!("app exiting — cleaning engine runtime");
                    cleanup_on_exit(app_handle);
                    // Keep handle referenced on non-macOS (Reopen is mac-only).
                    let _ = &app_handle;
                }
                _ => {}
            }
        });
}
