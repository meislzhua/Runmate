use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::error::{AppError, AppResult};
use crate::state::AppState;

/// 显示并聚焦主窗口（托盘「打开主界面」、单实例回调）
pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// 打开 / 聚焦某个 Run 的日志窗口（03 §4）
pub async fn open_log_window(app: &AppHandle, run_id: &str) -> AppResult<()> {
    let title = {
        let state = app.state::<AppState>();
        match crate::storage::get_run(&state.db, run_id).await? {
            Some(run) => format!("{} · {}", run.command_name, short_id(run_id)),
            None => format!("运行 {short}", short = short_id(run_id)),
        }
    };
    let label = format!("log-{run_id}");
    if let Some(w) = app.get_webview_window(&label) {
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    WebviewWindowBuilder::new(app, &label, WebviewUrl::App("log.html".into()))
        .title(format!("日志 - {title}"))
        .inner_size(760.0, 500.0)
        .build()
        .map_err(|e| AppError::internal(format!("打开日志窗口失败: {e}")))?;
    Ok(())
}

fn short_id(run_id: &str) -> String {
    run_id.chars().take(8).collect()
}
