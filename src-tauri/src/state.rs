use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::tray::TrayIcon;

/// 运行状态（doc/03-进程与日志.md §1）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    Running,
    Exited,
    Failed,
    Stopped,
}

impl RunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Exited => "exited",
            RunStatus::Failed => "failed",
            RunStatus::Stopped => "stopped",
        }
    }
}

/// 一个运行实例的内存态（doc/06-数据库设计.md §3）
pub struct RunState {
    pub run_id: String,
    pub command_id: i64,
    pub command_name: String,
    pub status: Mutex<RunStatus>,
    pub stop_requested: AtomicBool,
    /// 重启前置标记：等待终态时保留托盘供换绑（03 §6）
    pub keep_tray: AtomicBool,
    /// 触发停止的通知（wait task 据此走停止流程）
    pub stop_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    /// 环形缓冲（最近日志，供日志窗口回放）
    pub buffer: Arc<Mutex<VecDeque<String>>>,
    /// 命令托盘句柄；重启换绑时从此处转移
    pub tray: Mutex<Option<TrayIcon>>,
    pub auto_restart: bool,
    pub consecutive_failures: u32,
}

impl RunState {
    pub fn is_running(&self) -> bool {
        *self.status.lock().unwrap() == RunStatus::Running
    }
}

/// 运行注册表：run_id → RunState（终态条目保留，供日志窗口回放）
#[derive(Default)]
pub struct Registry {
    pub by_run: Mutex<HashMap<String, Arc<RunState>>>,
}

impl Registry {
    pub fn get(&self, run_id: &str) -> Option<Arc<RunState>> {
        self.by_run.lock().unwrap().get(run_id).cloned()
    }

    pub fn insert(&self, state: Arc<RunState>) {
        self.by_run
            .lock()
            .unwrap()
            .insert(state.run_id.clone(), state);
    }

    pub fn running_for_command(&self, command_id: i64) -> Option<Arc<RunState>> {
        self.by_run
            .lock()
            .unwrap()
            .values()
            .find(|s| s.command_id == command_id && s.is_running())
            .cloned()
    }

    pub fn running_list(&self) -> Vec<Arc<RunState>> {
        let mut list: Vec<Arc<RunState>> = self
            .by_run
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.is_running())
            .cloned()
            .collect();
        list.sort_by(|a, b| a.command_name.cmp(&b.command_name));
        list
    }
}

/// 全局共享状态（doc/01-总体设计.md §6）
pub struct AppState {
    pub db: sqlx::SqlitePool,
    pub registry: Registry,
    pub data_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub main_tray: Mutex<Option<TrayIcon>>,
    /// 主窗口关闭行为缓存（05 §1；settings_set 时更新）
    pub close_action: Mutex<String>,
    /// 应用日志的非阻塞 writer 守卫（保持存活）
    pub _log_guard: tracing_appender::non_blocking::WorkerGuard,
}
