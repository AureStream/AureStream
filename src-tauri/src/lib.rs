//! AureStream v2 Tauri shell — auth + subscriptions + engine event bus + tray.

mod alert;
mod commands;
mod logging;
mod persist;
mod settings;
mod state;
mod tray;
mod window_util;

use commands::{
    auth_login, auth_logout, auth_password_reset, auth_password_reset_verify, auth_register,
    auth_restore, auth_verify, auto_connect_on_startup, cleanup_on_exit, engine_get_state,
    engine_install_helper, engine_probe_tun, engine_select_node, engine_start, engine_stop,
    engine_uninstall_helper,
    ping_nodes, reconcile_stale_runtime, spawn_engine_health_monitor, spawn_traffic_reporter,
    spawn_traffic_sampler, subs_list, subs_sync, EngineAppState,
};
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
        .manage(TrayState::default())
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
            let has_token = auth_state.access_token().is_some();
            let subs_state = SubsState::new();
            let engine_state = EngineAppState::load(&handle)?;
            let settings_state = SettingsState::load(&handle)?;

            reconcile_stale_runtime(&engine_state);
            handle.manage(auth_state);
            handle.manage(subs_state);
            handle.manage(engine_state);
            handle.manage(settings_state);
            spawn_engine_health_monitor(&handle);
            spawn_traffic_sampler(&handle);
            spawn_traffic_reporter(&handle);

            if let Err(e) = tray::setup_tray(app) {
                log::error!("system tray setup failed: {e}");
            }

            log::info!("normal launch — showing main window");
            window_util::show_main_window(&handle);

            // Populate in-memory node list + remote policy immediately when authenticated.
            if has_token {
                let subs_handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    let Some(auth) = subs_handle.try_state::<AuthState>() else {
                        return;
                    };
                    let Some(subs) = subs_handle.try_state::<SubsState>() else {
                        return;
                    };
                    let Some(engine) = subs_handle.try_state::<EngineAppState>() else {
                        return;
                    };
                    let (subs_res, _) = tokio::join!(
                        commands::subs::fetch_and_parse_subs(&auth, &subs, Some(&subs_handle)),
                        commands::engine::refresh_remote_policy(&auth, &engine),
                    );
                    if let Err(err) = subs_res {
                        log::warn!("startup background subscription fetch failed: {err}");
                    }
                });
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
            if let WindowEvent::CloseRequested { api, .. } = event {
                log::info!("main window close requested; hiding to tray");
                api.prevent_close();
                if let Err(error) = window.hide() {
                    log::error!("hide main window on close failed: {error}");
                }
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
            engine_install_helper,
            engine_uninstall_helper,
            ping_nodes,
            settings_get,
            settings_set,
        ])
        .build(tauri::generate_context!())
        .expect("error while building AureStream")
        .run(|app_handle, event| match event {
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
                let _ = &app_handle;
            }
            _ => {}
        });
}
