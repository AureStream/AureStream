//! In-app error alert emitter (`app-alert` event + bring window forward).

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::window_util::show_main_window;

const APP_ALERT_EVENT: &str = "app-alert";

#[derive(Clone, Serialize)]
struct AppAlertPayload {
    kind: &'static str,
    title: &'static str,
    message: String,
}

/// Normalize known backend/engine error codes into user-facing Chinese copy.
fn humanize_error(err: &str) -> String {
    let s = err.trim();
    match s {
        "not_authenticated" => "请先登录后再连接".into(),
        "no_nodes" => "暂无可用节点".into(),
        _ if s.starts_with("node_not_found:") => {
            "节点不存在或已失效，请在应用内重新选择节点".into()
        }
        _ if s.contains("bind:")
            || s.contains("address already in use")
            || s.contains("Only one usage of each socket address")
            || s.contains("failed to listen TCP on")
            || s.contains("本地端口") =>
        {
            "本地端口被占用（10808/10809）。请检查是否有其他代理软件正在运行。".into()
        }
        _ if s.contains("tun_not_installed")
            || s.contains("虚拟网卡服务尚未安装")
            || s.contains("polkit Helper")
            || s.contains("aurestream-tun-helper") =>
        {
            "虚拟网卡组件尚未安装。Linux：deb/rpm 或 install-linux-tun-helper.sh；Windows：带 tun-service 的安装包；macOS：需签名安装包并安装特权 Helper；也可暂时使用系统代理。".into()
        }
        _ => s
            .split_once(": ")
            .map(|(_, msg)| msg)
            .filter(|msg| !msg.is_empty())
            .unwrap_or(s)
            .to_string(),
    }
}

/// Emit an error alert dialog event to the frontend and focus the main window.
pub fn emit_error_alert(app: &AppHandle, title: &'static str, message: impl Into<String>) {
    let message = humanize_error(&message.into());
    log::error!("alert: {title}: {message}");
    let _ = app.emit(
        APP_ALERT_EVENT,
        AppAlertPayload {
            kind: "error",
            title,
            message,
        },
    );
    show_main_window(app);
}

#[cfg(test)]
mod tests {
    use super::humanize_error;

    #[test]
    fn humanizes_known_error_codes() {
        assert_eq!(humanize_error("not_authenticated"), "请先登录后再连接");
        assert_eq!(humanize_error("no_nodes"), "暂无可用节点");
        assert!(humanize_error("node_not_found:hk1").contains("节点不存在"));
        assert!(humanize_error("tun_not_installed: missing").contains("虚拟网卡组件尚未安装"));
        assert!(
            humanize_error("listen tcp 127.0.0.1:10808: bind: address already in use")
                .contains("10808/10809")
        );
        assert_eq!(humanize_error("tun_kernel_unsupported: foo"), "foo");
        assert_eq!(humanize_error("自定义错误信息"), "自定义错误信息");
    }
}
