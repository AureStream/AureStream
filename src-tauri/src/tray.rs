//! System tray (Tauri v2): 显示主界面 | 系统代理 / 虚拟网卡 | 退出应用.

use std::sync::Mutex;

use tauri::async_runtime::spawn;
use tauri::menu::{CheckMenuItemBuilder, Menu, MenuBuilder};
#[cfg(not(target_os = "macos"))]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{App, AppHandle, Manager, Wry};

use crate::alert::emit_error_alert;
use crate::commands::engine::{self, CaptureMode, EngineAppState};
use crate::state::{AuthState, SubsState};
use crate::window_util::{hide_main_window, show_main_window};

/// Shared tray handle and single-flight re-entrancy guard for mode toggles.
#[derive(Default)]
pub struct TrayState {
    tray: Mutex<Option<TrayIcon>>,
    toggle_guard: tokio::sync::Mutex<()>,
}

fn current_mode(app: &AppHandle) -> CaptureMode {
    app.try_state::<EngineAppState>()
        .map(|s| s.capture_mode())
        .unwrap_or_default()
}

fn build_menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let mode = current_mode(app);
    let sys = CheckMenuItemBuilder::with_id("system", "系统代理")
        .checked(mode == CaptureMode::SystemProxy)
        .build(app)?;
    let tun = CheckMenuItemBuilder::with_id("tun", "虚拟网卡")
        .checked(mode == CaptureMode::Tun)
        .build(app)?;
    MenuBuilder::new(app)
        .text("show", "显示主界面")
        .separator()
        .items(&[&sys, &tun])
        .separator()
        .text("quit", "退出应用")
        .build()
}

/// Create the system tray icon and menu during app setup.
pub fn setup_tray(app: &App) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    let icon = tauri::image::Image::from_bytes(include_bytes!("../../public/tray.png"))?;
    #[cfg(not(target_os = "macos"))]
    let icon = app
        .default_window_icon()
        .cloned()
        .or_else(|| tauri::image::Image::from_bytes(include_bytes!("../../public/logo.png")).ok())
        .ok_or("no tray icon available")?;

    let builder = TrayIconBuilder::with_id("main-tray")
        .icon(icon)
        .icon_as_template(cfg!(target_os = "macos"))
        .menu(&build_menu(app.handle())?)
        .tooltip("AureStream")
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| on_menu_event(app, event.id.as_ref()));

    #[cfg(not(target_os = "macos"))]
    let builder = builder.on_tray_icon_event(|tray, event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            show_main_window(tray.app_handle());
        }
    });

    let tray = builder.build(app)?;
    if let Some(s) = app.try_state::<TrayState>() {
        *s.tray.lock().unwrap_or_else(|e| e.into_inner()) = Some(tray);
    }
    Ok(())
}

fn on_menu_event(app: &AppHandle, id: &str) {
    let h = app.clone();
    match id {
        "show" => show_main_window(app),
        "system" => _ = spawn(toggle_mode(h, CaptureMode::SystemProxy)),
        "tun" => _ = spawn(toggle_mode(h, CaptureMode::Tun)),
        "quit" => {
            _ = spawn(async move {
                engine::cleanup_on_exit_async(&h).await;
                hide_main_window(&h);
                h.exit(0);
            })
        }
        _ => {}
    }
}

async fn run_toggle(app: &AppHandle, target: CaptureMode, stopping: bool) -> Result<(), String> {
    let eng = app.try_state::<EngineAppState>().ok_or("engine missing")?;
    if stopping {
        return engine::engine_stop(app.clone(), eng).await.map(|_| ());
    }
    let auth = app.try_state::<AuthState>().ok_or("auth missing")?;
    let subs = app.try_state::<SubsState>().ok_or("subs missing")?;
    let mode = Some(target.as_str().into());
    engine::engine_start(app.clone(), auth, subs, eng, None, None, mode, None)
        .await
        .map(|_| ())
}

async fn toggle_mode(app: AppHandle, target: CaptureMode) {
    if let Some(ts) = app.try_state::<TrayState>() {
        if let Ok(_g) = ts.toggle_guard.try_lock() {
            let stopping = current_mode(&app) == target;
            let title = if stopping {
                "断开失败"
            } else {
                "连接失败"
            };
            if let Err(err) = run_toggle(&app, target, stopping).await {
                let already_failed = app
                    .try_state::<EngineAppState>()
                    .is_some_and(|e| e.last_payload().state == "failed");
                if !already_failed {
                    emit_error_alert(&app, title, err);
                }
            }
        }
    }
    refresh_tray(&app);
}

/// Sync tray menu checkmarks and tooltip with [`EngineAppState::capture_mode`].
pub fn refresh_tray(app: &AppHandle) {
    let tip = match current_mode(app) {
        CaptureMode::Off => "AureStream",
        CaptureMode::SystemProxy => "AureStream · 系统代理",
        CaptureMode::Tun => "AureStream · 虚拟网卡",
    };
    if let Some(ts) = app.try_state::<TrayState>() {
        if let Ok(Some(tray)) = ts.tray.lock().map(|g| g.as_ref().cloned()) {
            let _ = build_menu(app).and_then(|m| tray.set_menu(Some(m)));
            let _ = tray.set_tooltip(Some(tip));
        }
    }
}
