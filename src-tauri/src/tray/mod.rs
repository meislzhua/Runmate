use tauri::menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Manager, Wry};

use crate::error::AppResult;
use crate::state::{AppState, RunStatus};
use crate::storage;

pub const MAIN_TRAY_ID: &str = "main-tray";
const APP_ICON: tauri::image::Image<'static> = tauri::include_image!("icons/32x32.png");

// ---------- 托盘生命周期（doc/04-托盘与窗口.md §2） ----------

/// 命令托盘 id：只由 command_id 决定（同命令至多一个运行实例），
/// 重启换绑后 id 不变，移除才能按 id 找到
pub fn command_tray_id(command_id: i64) -> String {
    format!("cmd-{command_id}")
}

/// Run 终态后对命令托盘的处置（wait_task 的可测提取，U-tray 用例覆盖）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayDisposition {
    /// auto_restart 生效：保留图标，稍后以新 Run 换绑
    Restart,
    /// 手动 restart 在等待终态：图标保留在 RunState.tray，由 restart 取走换绑
    Keep,
    /// 立即移除
    Remove,
}

pub fn tray_disposition(
    status: RunStatus,
    stop_requested: bool,
    auto_restart: bool,
    consecutive_failures: u32,
    max_failures: u32,
    keep_tray: bool,
) -> TrayDisposition {
    if status == RunStatus::Failed && !stop_requested && auto_restart {
        // 连续失败上限内 → 计划自动重启；达上限 → 放弃并移除
        if consecutive_failures + 1 < max_failures {
            return TrayDisposition::Restart;
        }
        return TrayDisposition::Remove;
    }
    if keep_tray {
        TrayDisposition::Keep
    } else {
        TrayDisposition::Remove
    }
}

/// 移除命令托盘。注意：**仅 drop 句柄无效**——Tauri 在构建托盘时会把
/// TrayIcon 登记进 icons/resources 表，必须经 remove_tray_by_id 注销，
/// 图标才会真正从系统托盘消失
pub fn remove_command_tray(app: &AppHandle, command_id: i64) {
    let id = command_tray_id(command_id);
    if let Some(tray) = app.remove_tray_by_id(&id) {
        drop(tray);
        tracing::info!(command_id, "命令托盘已移除");
    }
}

// ---------- 命令图标（doc/04-托盘与窗口.md §2） ----------

/// HSL → RGB（h: 0~360, s/l: 0~1），返回 0~255
fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let h = (h % 360.0) / 360.0;
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue_to_rgb = |mut t: f64| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    let r = if s == 0.0 {
        l
    } else {
        hue_to_rgb(h + 1.0 / 3.0)
    };
    let g = if s == 0.0 { l } else { hue_to_rgb(h) };
    let b = if s == 0.0 {
        l
    } else {
        hue_to_rgb(h - 1.0 / 3.0)
    };
    ((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

/// 按命令 id 生成彩色圆点图标（色相由 id 决定，与主程序图标区分）
fn command_icon(command_id: i64) -> tauri::image::Image<'static> {
    let (r, g, b) = hsl_to_rgb((command_id as f64 * 137.508) % 360.0, 0.62, 0.52);
    let size = 32usize;
    let c = (size as f64 - 1.0) / 2.0;
    let mut rgba = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f64 - c;
            let dy = y as f64 - c;
            let d = (dx * dx + dy * dy).sqrt();
            let px: [u8; 4] = if d <= 13.0 {
                [r, g, b, 255]
            } else if d <= 15.0 {
                [255, 255, 255, 255] // 白色描边，在深色菜单栏上可见
            } else {
                [0, 0, 0, 0]
            };
            rgba.extend_from_slice(&px);
        }
    }
    tauri::image::Image::new_owned(rgba, size as u32, size as u32)
}

// ---------- 菜单事件：全局分发（主托盘与命令托盘共用一套 id） ----------

/// 在 lib.rs setup 中注册一次：所有托盘菜单点击都到这里
pub fn dispatch_menu_event(app: &AppHandle, id: &str) {
    match id {
        "main:open" => crate::windows::show_main(app),
        "main:quit" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                crate::runner::stop_all(&app).await;
                tracing::info!("退出应用");
                app.exit(0);
            });
        }
        _ => {
            if let Some(run_id) = id
                .strip_prefix("run:log:")
                .or_else(|| id.strip_prefix("cmd:log:"))
            {
                let app = app.clone();
                let run_id = run_id.to_string();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = crate::windows::open_log_window(&app, &run_id).await {
                        tracing::error!("打开日志窗口失败: {e}");
                    }
                });
            } else if let Some(run_id) = id
                .strip_prefix("run:stop:")
                .or_else(|| id.strip_prefix("cmd:stop:"))
            {
                let _ = crate::runner::stop(app, run_id);
            } else if let Some(run_id) = id.strip_prefix("cmd:restart:") {
                let app = app.clone();
                let run_id = run_id.to_string();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = crate::runner::restart(&app, &run_id).await {
                        tracing::error!("重启失败: {e}");
                    }
                });
            } else if let Some(command_id) = id.strip_prefix("tray:start:").and_then(|s| s.parse::<i64>().ok()) {
                // 主托盘命令列表点击：未运行则启动，已运行则打开日志窗口
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let running_run_id = {
                        let state = app.state::<AppState>();
                        state
                            .registry
                            .running_for_command(command_id)
                            .map(|s| s.run_id.clone())
                    };
                    if let Some(run_id) = running_run_id {
                        if let Err(e) = crate::windows::open_log_window(&app, &run_id).await {
                            tracing::error!("打开日志窗口失败: {e}");
                        }
                        return;
                    }
                    let command = {
                        let state = app.state::<AppState>();
                        storage::get_command(&state.db, command_id).await
                    };
                    match command {
                        Ok(Some(command)) => {
                            tracing::info!(command_id, "从托盘启动命令: {}", command.name);
                            if let Err(e) = crate::runner::start(&app, command).await {
                                tracing::error!("托盘启动命令失败: {e}");
                            }
                        }
                        Ok(None) => tracing::warn!("托盘启动：命令不存在 id={command_id}"),
                        Err(e) => tracing::error!("托盘启动读取命令失败: {e}"),
                    }
                });
            }
        }
    }
}

// ---------- 主托盘（doc/04-托盘与窗口.md §1） ----------

pub async fn create_main_tray(app: &AppHandle) -> AppResult<TrayIcon> {
    let menu = build_main_menu(app).await?;
    let tray = TrayIconBuilder::with_id(MAIN_TRAY_ID)
        .icon(APP_ICON)
        .tooltip("Runmate")
        .menu(&menu)
        // 左右键均可弹出菜单，跨平台行为一致（01 §7 设计决策）
        .show_menu_on_left_click(true)
        .show_menu_on_right_click(true)
        .build(app)
        .map_err(|e| crate::error::AppError::internal(format!("创建主托盘失败: {e}")))?;
    Ok(tray)
}

/// 主托盘菜单：打开主界面 / 前 N 个命令（一级直显，其余收进「其他」）/ 运行中命令 / 退出
pub async fn build_main_menu(app: &AppHandle) -> AppResult<Menu<Wry>> {
    // 命令列表（按 sort_order 排序；前 tray_max_commands 个直显在一级菜单，其余进「其他」）
    let commands = {
        let state = app.state::<AppState>();
        storage::list_commands(&state.db).await?
    };
    let max = {
        let state = app.state::<AppState>();
        crate::settings::tray_max_commands(&state.db).await?
    };
    let running = app.state::<AppState>().registry.running_list();

    let mut items: Vec<Box<dyn IsMenuItem<Wry>>> = Vec::new();
    items.push(Box::new(MenuItem::with_id(
        app,
        "main:open",
        "打开主界面",
        true,
        None::<&str>,
    )?));
    items.push(Box::new(PredefinedMenuItem::separator(app)?));

    if commands.is_empty() {
        items.push(Box::new(MenuItem::with_id(
            app,
            "main:nocmd",
            "（无命令，请在主界面添加）",
            false,
            None::<&str>,
        )?));
    } else {
        let running_ids: std::collections::HashSet<i64> =
            running.iter().map(|s| s.command_id).collect();
        let make_item = |command: &storage::CommandRow| -> AppResult<MenuItem<Wry>> {
            let label = if running_ids.contains(&command.id) {
                format!("{}（运行中）", command.name)
            } else {
                command.name.clone()
            };
            MenuItem::with_id(
                app,
                format!("tray:start:{}", command.id),
                label,
                true,
                None::<&str>,
            )
            .map_err(|e| crate::error::AppError::internal(format!("构建命令菜单项失败: {e}")))
        };
        // 前 N 个：直接放在一级菜单
        for command in commands.iter().take(max.max(0) as usize) {
            items.push(Box::new(make_item(command)?));
        }
        // 超出部分：收进「其他」二级菜单
        let rest: Vec<MenuItem<Wry>> = commands
            .iter()
            .skip(max.max(0) as usize)
            .map(|c| make_item(c))
            .collect::<AppResult<Vec<_>>>()?;
        if !rest.is_empty() {
            let refs: Vec<&dyn IsMenuItem<Wry>> =
                rest.iter().map(|i| i as &dyn IsMenuItem<Wry>).collect();
            let sub = Submenu::with_items(app, &format!("其他（{} 个）", refs.len()), true, &refs)
                .map_err(|e| crate::error::AppError::internal(format!("构建其他子菜单失败: {e}")))?;
            items.push(Box::new(sub));
        }
    }
    items.push(Box::new(PredefinedMenuItem::separator(app)?));

    // 运行中命令子菜单（每个实例：查看日志 / 退出）
    let mut run_entries: Vec<Box<dyn IsMenuItem<Wry>>> = Vec::new();
    if running.is_empty() {
        run_entries.push(Box::new(MenuItem::with_id(
            app,
            "main:none",
            "（无运行中命令）",
            false,
            None::<&str>,
        )?));
    } else {
        for s in &running {
            let log_item = MenuItem::with_id(
                app,
                format!("run:log:{}", s.run_id),
                "查看日志",
                true,
                None::<&str>,
            )?;
            let stop_item = MenuItem::with_id(
                app,
                format!("run:stop:{}", s.run_id),
                "退出",
                true,
                None::<&str>,
            )?;
            let sub = Submenu::with_items(app, &s.command_name, true, &[&log_item, &stop_item])?;
            run_entries.push(Box::new(sub));
        }
    }
    let run_refs: Vec<&dyn IsMenuItem<Wry>> = run_entries.iter().map(|b| b.as_ref()).collect();
    let run_submenu = Submenu::with_items(app, "运行中命令", true, &run_refs)?;
    items.push(Box::new(run_submenu));

    items.push(Box::new(PredefinedMenuItem::separator(app)?));
    items.push(Box::new(MenuItem::with_id(
        app,
        "main:quit",
        "退出",
        true,
        None::<&str>,
    )?));

    let refs: Vec<&dyn IsMenuItem<Wry>> = items.iter().map(|b| b.as_ref()).collect();
    Menu::with_items(app, &refs)
        .map_err(|e| crate::error::AppError::internal(format!("构建主托盘菜单失败: {e}")))
}

/// 运行状态变化后重建主托盘菜单（运行中命令子菜单）
pub fn refresh_main_menu(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let tray = { app.state::<AppState>().main_tray.lock().unwrap().clone() };
        if let Some(tray) = tray {
            match build_main_menu(&app).await {
                Ok(menu) => {
                    let _ = tray.set_menu(Some(menu));
                }
                Err(e) => tracing::error!("重建主托盘菜单失败: {e}"),
            }
        }
    });
}

// ---------- 命令托盘（doc/04-托盘与窗口.md §2） ----------

/// 构建命令托盘（不入注册表；由 spawn_run 存入 RunState，须先于 wait task）
pub fn build_command_tray(
    app: &AppHandle,
    command: &crate::storage::CommandRow,
    run_id: &str,
) -> AppResult<TrayIcon> {
    let menu = build_command_menu(app, &command.name, run_id)?;
    TrayIconBuilder::with_id(command_tray_id(command.id))
        .icon(command_icon(command.id))
        .tooltip(&command.name)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .show_menu_on_right_click(true)
        .build(app)
        .map_err(|e| crate::error::AppError::internal(format!("创建命令托盘失败: {e}")))
}

fn build_command_menu(app: &AppHandle, command_name: &str, run_id: &str) -> AppResult<Menu<Wry>> {
    let title = MenuItem::with_id(
        app,
        format!("cmd:title:{run_id}"),
        command_name,
        false,
        None::<&str>,
    )?;
    let log_item = MenuItem::with_id(
        app,
        format!("cmd:log:{run_id}"),
        "查看日志",
        true,
        None::<&str>,
    )?;
    let restart_item = MenuItem::with_id(
        app,
        format!("cmd:restart:{run_id}"),
        "重启",
        true,
        None::<&str>,
    )?;
    let stop_item = MenuItem::with_id(
        app,
        format!("cmd:stop:{run_id}"),
        "退出",
        true,
        None::<&str>,
    )?;
    let sep = PredefinedMenuItem::separator(app)?;
    Menu::with_items(app, &[&title, &sep, &log_item, &restart_item, &stop_item])
        .map_err(|e| crate::error::AppError::internal(format!("构建命令托盘菜单失败: {e}")))
}

/// 重启换绑：不摘除图标，更新 tooltip 与菜单绑定（03 §6）
pub fn rebind_command_tray(
    app: &AppHandle,
    tray: &TrayIcon,
    command_name: &str,
    run_id: &str,
) -> AppResult<()> {
    let menu = build_command_menu(app, command_name, run_id)?;
    let _ = tray.set_menu(Some(menu));
    let _ = tray.set_tooltip(Some(command_name));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::RunStatus;

    const MAX: u32 = 3; // 与 runner::MAX_CONSECUTIVE_FAILURES 一致

    // U-tray-01 命令托盘 id 只由 command_id 决定，与 run_id 无关
    // （重启换绑产生新 run_id 后，仍能按同一 id 移除图标）
    #[test]
    fn command_tray_id_stable_across_runs() {
        assert_eq!(command_tray_id(7), "cmd-7");
        assert_eq!(command_tray_id(7), command_tray_id(7));
        assert_ne!(command_tray_id(7), command_tray_id(8));
    }

    // U-tray-02 终态处置：正常退出 / 手动停止 / 无自动重启的失败 → 移除
    #[test]
    fn disposition_removes_on_terminal() {
        assert_eq!(
            tray_disposition(RunStatus::Exited, false, false, 0, MAX, false),
            TrayDisposition::Remove
        );
        assert_eq!(
            tray_disposition(RunStatus::Failed, false, false, 0, MAX, false),
            TrayDisposition::Remove
        );
        assert_eq!(
            tray_disposition(RunStatus::Stopped, true, true, 2, MAX, false),
            TrayDisposition::Remove
        );
    }

    // U-tray-03 异常退出且 auto_restart 未达上限 → Restart（保留图标换绑）
    // 边界：连续失败达到上限（第 3 次）后放弃，改为 Remove
    #[test]
    fn disposition_restarts_then_gives_up() {
        assert_eq!(
            tray_disposition(RunStatus::Failed, false, true, 0, MAX, false),
            TrayDisposition::Restart
        );
        assert_eq!(
            tray_disposition(RunStatus::Failed, false, true, 1, MAX, false),
            TrayDisposition::Restart
        );
        assert_eq!(
            tray_disposition(RunStatus::Failed, false, true, 2, MAX, false),
            TrayDisposition::Remove
        );
    }

    // U-tray-04 手动 restart 等待期（keep_tray）→ Keep，图标不摘除
    #[test]
    fn disposition_keeps_for_manual_restart() {
        assert_eq!(
            tray_disposition(RunStatus::Stopped, true, false, 0, MAX, true),
            TrayDisposition::Keep
        );
        assert_eq!(
            tray_disposition(RunStatus::Exited, false, false, 0, MAX, true),
            TrayDisposition::Keep
        );
    }

    // U-tray-05 用户主动退出优先于 auto_restart：不重启、移除图标
    #[test]
    fn user_stop_overrides_auto_restart() {
        assert_eq!(
            tray_disposition(RunStatus::Failed, true, true, 0, MAX, false),
            TrayDisposition::Remove
        );
    }
}
