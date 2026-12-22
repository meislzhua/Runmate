use serde_json::Value;
use tauri::{AppHandle, Manager};
use tauri_plugin_autostart::ManagerExt;

use crate::error::AppResult;
use crate::settings::SettingsView;
use crate::state::AppState;

fn autostart_enabled(app: &AppHandle) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[tauri::command]
pub async fn settings_get(app: AppHandle) -> AppResult<SettingsView> {
    let enabled = autostart_enabled(&app);
    let state = app.state::<AppState>();
    crate::settings::view(&state.db, enabled).await
}

/// 保存入库设置；返回归一化后的值（doc/05-设置与开机启动.md §3）
#[tauri::command]
pub async fn settings_set(app: AppHandle, key: String, value: Value) -> AppResult<Value> {
    let (db_key, normalized) = crate::settings::validate(&key, &value)?;
    {
        let state = app.state::<AppState>();
        crate::storage::upsert_setting(&state.db, &db_key, &normalized).await?;
        if db_key == crate::settings::KEY_CLOSE_ACTION {
            let action = normalized.as_str().unwrap_or("hide").to_string();
            *state.close_action.lock().unwrap() = action;
        }
    }
    tracing::info!(key = %db_key, "设置已更新");
    Ok(normalized)
}

/// 开机启动开关（不落库，系统状态即唯一事实）
#[tauri::command]
pub async fn autostart_set(app: AppHandle, enabled: bool) -> AppResult<bool> {
    let manager = app.autolaunch();
    if enabled {
        manager
            .enable()
            .map_err(|e| crate::error::AppError::internal(format!("设置开机启动失败: {e}")))?;
    } else {
        manager
            .disable()
            .map_err(|e| crate::error::AppError::internal(format!("取消开机启动失败: {e}")))?;
    }
    let actual = autostart_enabled(&app);
    tracing::info!("开机启动 -> {actual}");
    Ok(actual)
}
