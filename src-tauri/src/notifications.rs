use crate::{
    dto::NotificationSnapshot,
    state::{MAX_VISIBLE_POPUPS, NotificationPrefs, PopupPosition, format_os_notification_batch},
};
use gitbot::gitlab::Todo;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use tauri_plugin_notification::NotificationExt;

pub const POPUP_WINDOW_LABEL: &str = "notification-popup";
const POPUP_WIDTH: f64 = 416.0;
const POPUP_MARGIN: f64 = 18.0;

pub fn compute_popup_height(active_count: usize) -> f64 {
    if active_count == 0 {
        return 120.0;
    }
    let visible = active_count.min(MAX_VISIBLE_POPUPS) as f64;
    let overflow = if active_count > MAX_VISIBLE_POPUPS {
        44.0
    } else {
        0.0
    };
    48.0 + visible * 122.0 + overflow + 18.0
}

pub fn sync_popup_window(app: &AppHandle, snapshot: &NotificationSnapshot) {
    let _ = app.emit("notifications://updated", snapshot);

    if snapshot.active_popups.is_empty() || !snapshot.prefs.mode.shows_popup() {
        if let Some(win) = app.get_webview_window(POPUP_WINDOW_LABEL) {
            let _ = win.hide();
        }
        return;
    }

    let win = match ensure_popup_window(app) {
        Some(win) => win,
        None => return,
    };

    let height = compute_popup_height(snapshot.active_popups.len());
    let _ = win.set_size(LogicalSize::new(POPUP_WIDTH, height));
    position_popup_window(app, &win, snapshot.prefs.position, POPUP_WIDTH, height);
    let _ = win.show();
}

fn ensure_popup_window(app: &AppHandle) -> Option<WebviewWindow> {
    if let Some(win) = app.get_webview_window(POPUP_WINDOW_LABEL) {
        return Some(win);
    }

    WebviewWindowBuilder::new(
        app,
        POPUP_WINDOW_LABEL,
        WebviewUrl::App("index.html?window=popup".into()),
    )
    .title("GitLab Alerts")
    .inner_size(POPUP_WIDTH, 200.0)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(false)
    .focused(false)
    .visible(false)
    .build()
    .ok()
}

fn position_popup_window(
    app: &AppHandle,
    win: &WebviewWindow,
    position: PopupPosition,
    width: f64,
    height: f64,
) {
    let monitor = app
        .get_webview_window("main")
        .and_then(|main| main.current_monitor().ok().flatten())
        .or_else(|| win.primary_monitor().ok().flatten());

    let Some(monitor) = monitor else {
        return;
    };

    let scale = monitor.scale_factor();
    let mon_pos = monitor.position();
    let mon_size = monitor.size();

    let origin_x = f64::from(mon_pos.x) / scale;
    let origin_y = f64::from(mon_pos.y) / scale;
    let screen_w = f64::from(mon_size.width) / scale;
    let screen_h = f64::from(mon_size.height) / scale;

    let x = (origin_x + screen_w - width - POPUP_MARGIN).max(origin_x + 8.0);
    let y = match position {
        PopupPosition::BottomRight => (origin_y + screen_h - height - 48.0).max(origin_y + 12.0),
        PopupPosition::TopRight => origin_y + 38.0,
    };

    let _ = win.set_position(LogicalPosition::new(x, y));
}

pub fn send_os_notifications(
    app: &AppHandle,
    prefs: &NotificationPrefs,
    workspace_name: &str,
    todos: &[Todo],
    muted: bool,
) {
    if muted || !prefs.mode.shows_os() || todos.is_empty() {
        return;
    }
    for (title, body) in format_os_notification_batch(workspace_name, todos) {
        let _ = app.notification().builder().title(title).body(body).show();
    }
}

pub fn send_test_os_notification(
    app: &AppHandle,
    prefs: &NotificationPrefs,
    title: &str,
    body: &str,
) {
    if !prefs.mode.shows_os() {
        return;
    }
    let _ = app.notification().builder().title(title).body(body).show();
}
