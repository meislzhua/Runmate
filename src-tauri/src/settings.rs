use serde::Serialize;
use sqlx::SqlitePool;

use crate::error::{AppError, AppResult};

/// 入库设置键（doc/05-设置与开机启动.md §1）
pub const KEY_CLOSE_ACTION: &str = "window.close_action";
pub const KEY_KEEP_DAYS: &str = "log.keep_days";
pub const KEY_HIDE_DOCK: &str = "macos.hide_dock_icon";
pub const KEY_TRAY_MAX_COMMANDS: &str = "tray.max_commands";

pub const DEFAULT_CLOSE_ACTION: &str = "hide";
pub const DEFAULT_KEEP_DAYS: i64 = 30;
pub const DEFAULT_TRAY_MAX_COMMANDS: i64 = 10;

/// 设置视图（含默认值合并与 autostart 系统态）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    pub close_action: String,
    pub keep_days: i64,
    pub hide_dock_icon: bool,
    /// 主托盘菜单直接显示的命令数量，其余收入「其他」子菜单
    pub tray_max_commands: i64,
    pub autostart: bool,
}

pub async fn view(pool: &SqlitePool, autostart_enabled: bool) -> AppResult<SettingsView> {
    let mut close_action = DEFAULT_CLOSE_ACTION.to_string();
    let mut keep_days = DEFAULT_KEEP_DAYS;
    let mut hide_dock_icon = false;
    let mut tray_max_commands = DEFAULT_TRAY_MAX_COMMANDS;
    for (key, value) in crate::storage::list_settings(pool).await? {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&value) else {
            continue;
        };
        match key.as_str() {
            KEY_CLOSE_ACTION => {
                if let Some(s) = v.as_str() {
                    close_action = s.to_string();
                }
            }
            KEY_KEEP_DAYS => {
                if let Some(n) = v.as_i64() {
                    keep_days = n;
                }
            }
            KEY_HIDE_DOCK => {
                if let Some(b) = v.as_bool() {
                    hide_dock_icon = b;
                }
            }
            KEY_TRAY_MAX_COMMANDS => {
                if let Some(n) = v.as_i64() {
                    tray_max_commands = n;
                }
            }
            _ => {}
        }
    }
    Ok(SettingsView {
        close_action,
        keep_days,
        hide_dock_icon,
        tray_max_commands,
        autostart: autostart_enabled,
    })
}

/// 主托盘菜单直接显示的命令数量（托盘菜单构建用）
pub async fn tray_max_commands(pool: &SqlitePool) -> AppResult<i64> {
    Ok(view(pool, false).await?.tray_max_commands)
}

/// 前端键 → 数据库键 + 归一化校验（doc/05-设置与开机启动.md §3）
pub fn validate(
    frontend_key: &str,
    value: &serde_json::Value,
) -> AppResult<(String, serde_json::Value)> {
    match frontend_key {
        "close_action" => match value.as_str() {
            Some(s @ ("hide" | "quit")) => Ok((KEY_CLOSE_ACTION.into(), serde_json::json!(s))),
            _ => Err(AppError::validation("close_action 必须是 hide 或 quit")),
        },
        "keep_days" => match value.as_i64() {
            Some(n) if (1..=365).contains(&n) => Ok((KEY_KEEP_DAYS.into(), serde_json::json!(n))),
            _ => Err(AppError::validation("keep_days 必须是 1 ~ 365 的整数")),
        },
        "hide_dock_icon" => match value.as_bool() {
            Some(b) => Ok((KEY_HIDE_DOCK.into(), serde_json::json!(b))),
            None => Err(AppError::validation("hide_dock_icon 必须是布尔值")),
        },
        "tray_max_commands" => match value.as_i64() {
            Some(n) if (1..=50).contains(&n) => {
                Ok((KEY_TRAY_MAX_COMMANDS.into(), serde_json::json!(n)))
            }
            _ => Err(AppError::validation("tray_max_commands 必须是 1 ~ 50 的整数")),
        },
        "autostart" => Err(AppError::validation("开机启动请使用 autostart_set 接口")),
        other => Err(AppError::validation(format!("未知设置项: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // U-settings-01 close_action 只接受 hide / quit
    #[test]
    fn close_action_accepts_only_known_values() {
        assert!(validate("close_action", &serde_json::json!("hide")).is_ok());
        assert!(validate("close_action", &serde_json::json!("quit")).is_ok());
        assert!(validate("close_action", &serde_json::json!("min")).is_err());
    }

    // U-settings-02 keep_days 范围 1~365，非法类型拒绝
    // 边界：0 与 366 越界
    #[test]
    fn keep_days_range_checked() {
        assert!(validate("keep_days", &serde_json::json!(1)).is_ok());
        assert!(validate("keep_days", &serde_json::json!(365)).is_ok());
        assert!(validate("keep_days", &serde_json::json!(0)).is_err());
        assert!(validate("keep_days", &serde_json::json!(366)).is_err());
        assert!(validate("keep_days", &serde_json::json!("30")).is_err());
    }

    // U-settings-03 autostart 不能经 settings_set 修改；未知键拒绝
    #[test]
    fn autostart_and_unknown_keys_rejected() {
        assert!(validate("autostart", &serde_json::json!(true)).is_err());
        assert!(validate("nope", &serde_json::json!(1)).is_err());
        assert_eq!(
            validate("hide_dock_icon", &serde_json::json!(true))
                .unwrap()
                .0,
            "macos.hide_dock_icon"
        );
    }

    // U-settings-04 tray_max_commands 范围 1~50，非法类型拒绝
    #[test]
    fn tray_max_commands_range_checked() {
        assert!(validate("tray_max_commands", &serde_json::json!(1)).is_ok());
        assert!(validate("tray_max_commands", &serde_json::json!(50)).is_ok());
        assert!(validate("tray_max_commands", &serde_json::json!(0)).is_err());
        assert!(validate("tray_max_commands", &serde_json::json!(51)).is_err());
        assert!(validate("tray_max_commands", &serde_json::json!("10")).is_err());
    }
}
