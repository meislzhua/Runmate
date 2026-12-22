use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::error::{AppError, AppResult};
use crate::state::{AppState, Registry};
use crate::storage::{self, RunRow};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogSnapshot {
    pub run_id: String,
    pub lines: Vec<String>,
    pub status: String,
    pub exit_code: Option<i64>,
    pub error: Option<String>,
}

#[tauri::command]
pub async fn run_start(app: AppHandle, command_id: i64) -> AppResult<RunRow> {
    let command = {
        let state = app.state::<AppState>();
        storage::get_command(&state.db, command_id)
            .await?
            .ok_or_else(|| AppError::not_found("命令不存在"))?
    };
    crate::runner::start(&app, command).await
}

#[tauri::command]
pub async fn run_stop(app: AppHandle, run_id: String) -> AppResult<()> {
    crate::runner::stop(&app, &run_id)
}

#[tauri::command]
pub async fn run_restart(app: AppHandle, run_id: String) -> AppResult<RunRow> {
    crate::runner::restart(&app, &run_id).await
}

#[tauri::command]
pub async fn run_list(
    app: AppHandle,
    active_only: Option<bool>,
    limit: Option<i64>,
) -> AppResult<Vec<RunRow>> {
    let state = app.state::<AppState>();
    storage::list_runs(
        &state.db,
        active_only.unwrap_or(false),
        limit.unwrap_or(100),
    )
    .await
}

/// 批量删除运行记录结果
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunsDeleteResult {
    pub deleted: u64,
    pub skipped: u64,
}

/// 拆分待删除集合：注册表中仍处于 running 的 id 跳过，其余（含不在注册表中的）可删
pub(crate) fn partition_runs(ids: Vec<String>, registry: &Registry) -> (Vec<String>, u64) {
    let mut deletable = Vec::new();
    let mut skipped = 0u64;
    for id in ids {
        if registry
            .get(&id)
            .map(|s| s.is_running())
            .unwrap_or(false)
        {
            skipped += 1;
        } else {
            deletable.push(id);
        }
    }
    (deletable, skipped)
}

/// 删除运行记录（批量）：`run_ids` 为空 = 清空全部历史。
/// 运行中的记录不可删（跳过）；对应日志文件与内存缓冲一并清理（03 §9）
#[tauri::command]
pub async fn runs_delete(
    app: AppHandle,
    run_ids: Option<Vec<String>>,
) -> AppResult<RunsDeleteResult> {
    let state = app.state::<AppState>();

    // 目标集合：None/空 = 全部历史；否则逐个检查，运行中的跳过
    let is_batch = run_ids.as_ref().is_some_and(|ids| !ids.is_empty());
    let (deletable, skipped) = match run_ids {
        Some(ids) if !ids.is_empty() => partition_runs(ids, &state.registry),
        _ => (storage::finished_run_ids(&state.db).await?, 0),
    };

    let deleted = if is_batch {
        storage::delete_runs(&state.db, &deletable).await?
    } else {
        storage::clear_runs(&state.db).await?
    };

    // 同步清理：日志文件 + 注册表中的终态缓冲条目
    for id in &deletable {
        let _ = std::fs::remove_file(state.logs_dir.join(format!("{id}.log")));
        state.registry.by_run.lock().unwrap().remove(id);
    }
    if deleted > 0 {
        tracing::info!("已删除 {deleted} 条运行记录（跳过运行中 {skipped} 条）");
    }
    Ok(RunsDeleteResult { deleted, skipped })
}

#[tauri::command]
pub async fn run_log_snapshot(app: AppHandle, run_id: String) -> AppResult<LogSnapshot> {
    let (lines, status, exit_code, error) = {
        let state = app.state::<AppState>();
        let run = storage::get_run(&state.db, &run_id)
            .await?
            .ok_or_else(|| AppError::not_found("运行不存在"))?;
        let (lines, _) = crate::runner::snapshot_lines(&state, &run_id);
        // 注册表里有更实时的状态
        let live_status = state
            .registry
            .get(&run_id)
            .map(|s| s.status.lock().unwrap().as_str().to_string())
            .unwrap_or(run.status);
        (lines, live_status, run.exit_code, run.error)
    };
    Ok(LogSnapshot {
        run_id,
        lines,
        status,
        exit_code,
        error,
    })
}

/// 打开 / 聚焦日志窗口（主界面「运行记录」入口）
#[tauri::command]
pub async fn run_log_open(app: AppHandle, run_id: String) -> AppResult<()> {
    crate::windows::open_log_window(&app, &run_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Registry, RunState, RunStatus};
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    fn run_state(id: &str, status: RunStatus) -> Arc<RunState> {
        Arc::new(RunState {
            run_id: id.into(),
            command_id: 1,
            command_name: "cmd".into(),
            status: Mutex::new(status),
            stop_requested: AtomicBool::new(false),
            keep_tray: AtomicBool::new(false),
            stop_tx: Mutex::new(None),
            buffer: Arc::new(Mutex::new(VecDeque::new())),
            tray: Mutex::new(None),
            auto_restart: false,
            consecutive_failures: 0,
        })
    }

    // U-runctl-01 批量删除目标拆分：运行中跳过；终态与不在注册表中的 id 可删
    #[test]
    fn partition_runs_skips_running() {
        let registry = Registry::default();
        registry.insert(run_state("r-run", RunStatus::Running));
        registry.insert(run_state("r-done", RunStatus::Exited));
        let (deletable, skipped) = partition_runs(
            vec!["r-run".into(), "r-done".into(), "r-gone".into()],
            &registry,
        );
        assert_eq!(deletable, vec!["r-done".to_string(), "r-gone".to_string()]);
        assert_eq!(skipped, 1);
    }

    // U-runctl-02 全部选中都是运行中：无可删目标（对应「删除选中」全 running 场景）
    #[test]
    fn partition_runs_all_running_deletes_nothing() {
        let registry = Registry::default();
        registry.insert(run_state("r-run", RunStatus::Running));
        let (deletable, skipped) = partition_runs(vec!["r-run".into()], &registry);
        assert!(deletable.is_empty());
        assert_eq!(skipped, 1);
    }
}
