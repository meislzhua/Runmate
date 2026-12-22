pub mod commands;
pub mod error;
pub mod logbuf;
pub mod runner;
pub mod settings;
pub mod state;
pub mod storage;
pub mod tray;
pub mod windows;

use std::path::PathBuf;
use std::sync::Mutex;

use tauri::{AppHandle, Manager, RunEvent};
use tracing_subscriber::EnvFilter;

use state::AppState;

pub fn run() {
    tauri::Builder::default()
        // 单实例必须最先注册：二次启动聚焦已有主窗口（04 §3）
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            windows::show_main(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .setup(|app| {
            let handle = app.handle().clone();

            let data_dir = handle.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let logs_dir = data_dir.join("logs");
            std::fs::create_dir_all(&logs_dir)?;

            // 应用日志：每日滚动写 logs/app.log（08 §4）
            let (writer, guard) = tracing_appender::non_blocking(tracing_appender::rolling::daily(
                &logs_dir, "app.log",
            ));
            tracing_subscriber::fmt()
                .with_env_filter(
                    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
                )
                .with_writer(writer)
                .with_ansi(false)
                .init();

            tauri::async_runtime::block_on(init_state(&handle, data_dir, logs_dir, guard))
                .map_err(|e| -> Box<dyn std::error::Error> { e.to_string().into() })?;

            // 主托盘（04 §1；菜单含命令列表，需查库 → block_on）
            let main_tray = tauri::async_runtime::block_on(tray::create_main_tray(&handle))?;
            *handle.state::<AppState>().main_tray.lock().unwrap() = Some(main_tray);

            // 托盘菜单事件：全局分发一次（主托盘 + 命令托盘共用）
            handle.on_menu_event(|app, event| {
                tray::dispatch_menu_event(app, event.id().as_ref());
            });

            // 主窗口关闭行为（04 §3）
            let h = handle.clone();
            if let Some(win) = app.get_webview_window("main") {
                let w = win.clone();
                win.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        let action = h.state::<AppState>().close_action.lock().unwrap().clone();
                        if action == "quit" {
                            api.prevent_close();
                            let h2 = h.clone();
                            tauri::async_runtime::spawn(async move {
                                quit_flow(h2).await;
                            });
                        } else {
                            api.prevent_close();
                            let _ = w.hide();
                        }
                    }
                });
            }

            // macOS：可选隐藏 Dock 图标（05 §1；需重启）
            #[cfg(target_os = "macos")]
            {
                let hide_dock = tauri::async_runtime::block_on(async {
                    let state = handle.state::<AppState>();
                    settings::view(&state.db, false)
                        .await
                        .map(|v| v.hide_dock_icon)
                        .unwrap_or(false)
                });
                if hide_dock {
                    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                }
            }

            // 启动时清理过期运行日志（03 §8）
            let h = handle.clone();
            tauri::async_runtime::spawn(async move {
                runner::cleanup_old_logs(&h).await;
            });

            // 随应用启动：auto_start 的命令逐个拉起（02 §4）
            let h = handle.clone();
            tauri::async_runtime::spawn(async move {
                let list = {
                    let state = h.state::<AppState>();
                    storage::list_commands(&state.db).await
                };
                match list {
                    Ok(commands) => {
                        for cmd in commands.into_iter().filter(|c| c.auto_start) {
                            tracing::info!(command_id = cmd.id, "随应用启动命令: {}", cmd.name);
                            if let Err(e) = runner::start(&h, cmd).await {
                                tracing::warn!("随应用启动失败: {e}");
                            }
                        }
                    }
                    Err(e) => tracing::error!("随应用启动读取命令失败: {e}"),
                }
            });

            tracing::info!("Runmate 启动完成");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::command_list,
            commands::command_create,
            commands::command_update,
            commands::command_delete,
            commands::command_reorder,
            commands::run_start,
            commands::run_stop,
            commands::run_restart,
            commands::run_list,
            commands::runs_delete,
            commands::run_log_snapshot,
            commands::run_log_open,
            commands::settings_get,
            commands::settings_set,
            commands::autostart_set,
        ])
        .build(tauri::generate_context!())
        .expect("构建 tauri 应用失败")
        .run(|_app, event| {
            // 全部窗口关闭后驻留后台（04 §3）；显式退出（app.exit）带 code，放行
            if let RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                api.prevent_exit();
            }
        });
}

async fn init_state(
    handle: &AppHandle,
    data_dir: PathBuf,
    logs_dir: PathBuf,
    guard: tracing_appender::non_blocking::WorkerGuard,
) -> Result<(), Box<dyn std::error::Error>> {
    let db_path = data_dir.join("runmate.db");
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
    let db = sqlx::sqlite::SqlitePoolOptions::new()
        .connect_with(opts)
        .await?;
    sqlx::migrate!().run(&db).await?;

    let orphans = storage::fix_orphan_runs(&db).await?;
    if orphans > 0 {
        tracing::warn!("{orphans} 个运行记录在应用退出时仍为 running，已修正为 stopped");
    }

    let view = settings::view(&db, false).await?;
    handle.manage(AppState {
        db,
        registry: Default::default(),
        data_dir,
        logs_dir,
        main_tray: Mutex::new(None),
        close_action: Mutex::new(view.close_action),
        _log_guard: guard,
    });
    Ok(())
}

/// 退出流程：停止全部命令后退出（03 §7）
pub async fn quit_flow(app: AppHandle) {
    runner::stop_all(&app).await;
    app.exit(0);
}
