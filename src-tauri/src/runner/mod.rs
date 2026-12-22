use std::collections::HashMap;
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

use crate::error::{AppError, AppResult};
use crate::logbuf;
use crate::state::{AppState, RunState, RunStatus};
use crate::storage::{self, CommandRow, RunRow};

const TERM_WAIT_SECS: u64 = 5;
const RESTART_DELAY_SECS: u64 = 5;
const MAX_CONSECUTIVE_FAILURES: u32 = 3;

// ---------- 平台 shell 与进程树（doc/02-命令管理.md §2） ----------

fn shell_parts() -> (String, Vec<String>) {
    #[cfg(target_os = "windows")]
    {
        (
            std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string()),
            vec!["/C".to_string()],
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        ("sh".to_string(), vec!["-c".to_string()])
    }
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

const PATH_SEP: &str = if cfg!(target_os = "windows") { ";" } else { ":" };

/// 登录 shell 的 PATH（如 ~/.local/bin、Homebrew 等）：GUI 从 Finder / 登录项启动时，
/// 父进程 PATH 只有系统默认值，uv / brew 等用户安装的工具会 command not found（02 §2）。
/// 结果缓存整个进程生命周期；失败回落 None（保持原有父进程 PATH）。
async fn login_shell_path() -> Option<String> {
    static CACHE: tokio::sync::OnceCell<Option<String>> = tokio::sync::OnceCell::const_new();
    CACHE
        .get_or_init(|| async {
            #[cfg(unix)]
            {
                let shell = std::env::var("SHELL").unwrap_or_else(|_| {
                    if cfg!(target_os = "macos") {
                        "/bin/zsh".to_string()
                    } else {
                        "/bin/bash".to_string()
                    }
                });
                let fut = tokio::process::Command::new(&shell)
                    .args(["-l", "-i", "-c", "echo $PATH"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .output();
                match tokio::time::timeout(Duration::from_secs(5), fut).await {
                    Ok(Ok(out)) => {
                        // 取 stdout 中最后一个含 '/' 的行：忽略 rc 文件可能向 stdout 的杂散输出
                        String::from_utf8_lossy(&out.stdout)
                            .lines()
                            .rev()
                            .find(|l| l.contains('/') && !l.contains(' '))
                            .map(|s| s.trim().to_string())
                    }
                    _ => None,
                }
            }
            #[cfg(not(unix))]
            {
                None::<String> // Windows GUI 进程本身带用户完整 PATH，无需处理
            }
        })
        .await
        .clone()
}

/// 合并登录 PATH 与父进程 PATH（去重、保持顺序：登录 PATH 优先）
fn merge_path(login_path: &str) -> String {
    let mut parts: Vec<String> =
        login_path.split(PATH_SEP).filter(|s| !s.is_empty()).map(String::from).collect();
    if let Ok(cur) = std::env::var("PATH") {
        for p in cur.split(PATH_SEP) {
            if !p.is_empty() && !parts.iter().any(|e| e == p) {
                parts.push(p.to_string());
            }
        }
    }
    parts.join(PATH_SEP)
}

fn build_shell_command(
    command_line: &str,
    workdir: Option<&str>,
    env: &Option<HashMap<String, String>>,
    login_path: Option<&str>,
) -> Command {
    let (sh, args) = shell_parts();
    let mut cmd = Command::new(sh);
    for a in args {
        cmd.arg(a);
    }
    cmd.arg(command_line);
    let dir = match workdir {
        Some(w) if !w.is_empty() => PathBuf::from(w),
        _ => home_dir(),
    };
    cmd.current_dir(dir);
    if let Some(p) = login_path {
        cmd.env("PATH", merge_path(p));
    }
    if let Some(map) = env {
        for (k, v) in map {
            cmd.env(k, v);
        }
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

/// 温和终止 → 超时强杀（Unix 进程组；Windows taskkill 整树）
async fn terminate(pid: u32, child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGTERM);
    }
    #[cfg(windows)]
    {
        let _ = tokio::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output()
            .await;
    }
    if tokio::time::timeout(Duration::from_secs(TERM_WAIT_SECS), child.wait())
        .await
        .is_err()
    {
        tracing::warn!(pid, "温和终止超时，强制结束");
        #[cfg(unix)]
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            let _ = tokio::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .output()
                .await;
        }
        let _ = child.wait().await;
    }
}

// ---------- 日志管道 ----------

fn spawn_reader<S>(stream: Option<S>, tx: mpsc::UnboundedSender<String>)
where
    S: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    if let Some(stream) = stream {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
}

/// 合并 stdout/stderr：行前缀 → 环形缓冲 + 落盘 + 发往日志窗口（03 §3）
async fn log_writer(
    app: AppHandle,
    run_id: String,
    mut rx: mpsc::UnboundedReceiver<String>,
    buffer: Arc<Mutex<VecDeque<String>>>,
    mut file: std::fs::File,
) {
    while let Some(line) = rx.recv().await {
        let prefixed = logbuf::prefixed_now(&line);
        logbuf::push(&buffer, prefixed.clone());
        let _ = writeln!(file, "{prefixed}");
        emit_log_line(&app, &run_id, &prefixed);
    }
}

fn emit_log_line(app: &AppHandle, run_id: &str, line: &str) {
    let label = format!("log-{run_id}");
    if app.get_webview_window(&label).is_some() {
        let _ = app.emit_to(
            label,
            "run:log",
            serde_json::json!({ "runId": run_id, "line": line }),
        );
    }
}

/// 运行结束的收尾行写入缓冲 / 文件 / 日志窗口
fn final_line(app: &AppHandle, state: &RunState, text: &str) {
    let prefixed = logbuf::prefixed_now(text);
    logbuf::push(&state.buffer, prefixed.clone());
    let path = app
        .state::<AppState>()
        .logs_dir
        .join(format!("{}.log", state.run_id));
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&path) {
        let _ = writeln!(f, "{prefixed}");
    }
    emit_log_line(app, &state.run_id, &prefixed);
}

// ---------- 状态广播 ----------

pub fn emit_status(
    app: &AppHandle,
    run_id: &str,
    command_id: i64,
    status: RunStatus,
    exit_code: Option<i64>,
) {
    let _ = app.emit(
        "run:status",
        serde_json::json!({ "runId": run_id, "commandId": command_id, "status": status.as_str(), "exitCode": exit_code }),
    );
}

// ---------- 编排 ----------

/// 启动一个命令（同命令单实例校验在调用方 / 此处兜底）
pub async fn start(app: &AppHandle, command: CommandRow) -> AppResult<RunRow> {
    {
        let state = app.state::<AppState>();
        if state.registry.running_for_command(command.id).is_some() {
            return Err(AppError::conflict("命令已在运行"));
        }
    }
    let run_id = spawn_run(app, command, None, 0).await?;
    storage::get_run(&app.state::<AppState>().db, &run_id)
        .await?
        .ok_or_else(|| AppError::internal("运行记录读取失败"))
}

/// 具名装箱：自动重启会再次调用本函数，避免 async fn 递归导致的 opaque 类型循环
fn spawn_run<'a>(
    app: &'a AppHandle,
    command: CommandRow,
    existing_tray: Option<tauri::tray::TrayIcon>,
    consecutive_failures: u32,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<String>> + Send + 'a>> {
    Box::pin(spawn_run_impl(
        app,
        command,
        existing_tray,
        consecutive_failures,
    ))
}

/// spawn → 注册 → 托盘（新建或换绑）→ 广播 → wait task
async fn spawn_run_impl(
    app: &AppHandle,
    command: CommandRow,
    existing_tray: Option<tauri::tray::TrayIcon>,
    consecutive_failures: u32,
) -> AppResult<String> {
    let state = app.state::<AppState>();
    let run_id = uuid::Uuid::new_v4().simple().to_string();
    storage::insert_run(&state.db, &run_id, command.id, &command.name).await?;

    let log_path = state.logs_dir.join(format!("{run_id}.log"));
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| AppError::internal(format!("打开日志文件失败: {e}")))?;

    let login_path = if command.inherit_env {
        login_shell_path().await
    } else {
        None
    };
    let mut cmd = build_shell_command(
        &command.command,
        command.workdir.as_deref(),
        &command.env,
        login_path.as_deref(),
    );
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("启动失败: {e}");
            storage::finish_run(&state.db, &run_id, "failed", None, Some(msg.clone())).await?;
            tracing::error!(run_id = %run_id, command_id = command.id, "{msg}");
            emit_status(app, &run_id, command.id, RunStatus::Failed, None);
            crate::tray::refresh_main_menu(app);
            return Err(AppError::internal(msg));
        }
    };
    let pid = child.id().unwrap_or(0);

    let (line_tx, line_rx) = mpsc::unbounded_channel::<String>();
    spawn_reader(child.stdout.take(), line_tx.clone());
    spawn_reader(child.stderr.take(), line_tx.clone());
    drop(line_tx); // 写任务在两个 reader 都结束后自然收尾

    let buffer: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    tokio::spawn(log_writer(
        app.clone(),
        run_id.clone(),
        line_rx,
        buffer.clone(),
        log_file,
    ));

    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    // 托盘：换绑（复用句柄并更新菜单）或新建——必须先于 wait task 完成并随 RunState 入库，
    // 否则极快退出的命令会先走终态清理（届时托盘还不存在），随后托盘才被存入，导致图标残留
    let tray = match existing_tray {
        Some(t) => {
            if let Err(e) = crate::tray::rebind_command_tray(app, &t, &command.name, &run_id) {
                tracing::error!(run_id = %run_id, "换绑命令托盘失败: {e}");
            }
            Some(t)
        }
        None => match crate::tray::build_command_tray(app, &command, &run_id) {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::error!(run_id = %run_id, "创建命令托盘失败: {e}");
                None
            }
        },
    };
    let run_state = Arc::new(RunState {
        run_id: run_id.clone(),
        command_id: command.id,
        command_name: command.name.clone(),
        status: Mutex::new(RunStatus::Running),
        stop_requested: AtomicBool::new(false),
        keep_tray: AtomicBool::new(false),
        stop_tx: Mutex::new(Some(stop_tx)),
        buffer,
        tray: Mutex::new(tray),
        auto_restart: command.auto_restart,
        consecutive_failures,
    });
    state.registry.insert(run_state.clone());

    emit_status(app, &run_id, command.id, RunStatus::Running, None);
    crate::tray::refresh_main_menu(app);
    tracing::info!(run_id = %run_id, command_id = command.id, pid, "run started");

    let app2 = app.clone();
    tokio::spawn(wait_task(app2, run_state, child, pid, stop_rx));
    Ok(run_id)
}

/// 等待进程退出：自然退出 / 收到停止通知走终止流程（03 §5）
async fn wait_task(
    app: AppHandle,
    state: Arc<RunState>,
    mut child: Child,
    pid: u32,
    stop_rx: oneshot::Receiver<()>,
) {
    // select 分支不持有 child 的借用：用 try_wait 轮询
    let mut stop_enabled = true;
    let mut stop_rx = Some(stop_rx);
    let mut interval = tokio::time::interval(Duration::from_millis(100));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let exit_status: std::io::Result<std::process::ExitStatus> = loop {
        tokio::select! {
            _ = interval.tick() => {
                match child.try_wait() {
                    Ok(Some(st)) => break Ok(st),
                    Ok(None) => {}
                    Err(e) => break Err(e),
                }
            }
            res = async { stop_rx.as_mut().unwrap().await }, if stop_enabled => {
                match res {
                    Ok(()) => {
                        state.stop_requested.store(true, Ordering::SeqCst);
                        terminate(pid, &mut child).await;
                        break child.wait().await;
                    }
                    Err(_) => { stop_enabled = false; stop_rx = None; } // 通知方已消失：只等自然退出
                }
            }
        }
    };

    // 终态判定（03 §1）
    let stop_requested = state.stop_requested.load(Ordering::SeqCst);
    let (status, exit_code, error) = match &exit_status {
        Err(e) => (
            RunStatus::Failed,
            None,
            Some(format!("读取进程状态失败: {e}")),
        ),
        Ok(st) => {
            let code = st.code().map(i64::from);
            if stop_requested {
                (RunStatus::Stopped, code, None)
            } else if code == Some(0) {
                (RunStatus::Exited, code, None)
            } else {
                let msg = match code {
                    None => "进程被信号终止".to_string(),
                    Some(c) => format!("进程异常退出（code: {c}）"),
                };
                (RunStatus::Failed, code, Some(msg))
            }
        }
    };

    {
        let app_state = app.state::<AppState>();
        let _ = storage::finish_run(
            &app_state.db,
            &state.run_id,
            status.as_str(),
            exit_code,
            error.clone(),
        )
        .await;
    }
    {
        let mut st = state.status.lock().unwrap();
        *st = status;
    }
    state.stop_tx.lock().unwrap().take(); // 丢弃停止通知通道
    match status {
        RunStatus::Exited => final_line(&app, &state, "-- 进程已正常退出 --"),
        RunStatus::Failed => final_line(
            &app,
            &state,
            &format!("-- 进程失败：{} --", error.clone().unwrap_or_default()),
        ),
        RunStatus::Stopped => final_line(&app, &state, "-- 进程已停止 --"),
        RunStatus::Running => {}
    }
    emit_status(&app, &state.run_id, state.command_id, status, exit_code);
    tracing::info!(run_id = %state.run_id, status = status.as_str(), "run finished");

    // 托盘处置（04 §2；决策逻辑提取在 tray::tray_disposition，U-tray 用例覆盖）
    let keep_tray = state.keep_tray.load(Ordering::SeqCst);
    match crate::tray::tray_disposition(
        status,
        stop_requested,
        state.auto_restart,
        state.consecutive_failures,
        MAX_CONSECUTIVE_FAILURES,
        keep_tray,
    ) {
        crate::tray::TrayDisposition::Restart => {
            // auto_restart：5s 退避后以新 Run 换绑同一图标（03 §6）
            let failures = state.consecutive_failures + 1;
            let tray = state.tray.lock().unwrap().take();
            let app2 = app.clone();
            let command_id = state.command_id;
            let run_id = state.run_id.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(RESTART_DELAY_SECS)).await;
                let command = {
                    let app_state = app2.state::<AppState>();
                    storage::get_command(&app_state.db, command_id).await
                };
                match command {
                    Ok(Some(cmd)) => {
                        tracing::info!(run_id = %run_id, "自动重启（连续失败 {failures} 次）");
                        if let Err(e) = Box::pin(spawn_run(&app2, cmd, tray, failures)).await {
                            tracing::error!("自动重启失败: {e}");
                            crate::tray::remove_command_tray(&app2, command_id);
                        }
                    }
                    Ok(None) => crate::tray::remove_command_tray(&app2, command_id), // 命令已被删除
                    Err(e) => {
                        crate::tray::remove_command_tray(&app2, command_id);
                        tracing::error!("自动重启读取命令失败: {e}");
                    }
                }
            });
            return;
        }
        crate::tray::TrayDisposition::Keep => {
            // 手动 restart 在等待终态：图标留在 state.tray，由 restart 取走换绑
        }
        crate::tray::TrayDisposition::Remove => {
            if status == RunStatus::Failed && !stop_requested && state.auto_restart {
                tracing::warn!(
                    run_id = %state.run_id,
                    "连续失败 {} 次，不再自动重启",
                    state.consecutive_failures + 1
                );
                final_line(&app, &state, "-- 达到连续失败上限，不再自动重启 --");
            }
            // 移除托盘。注意：仅 drop 句柄无效——Tauri 会把 TrayIcon 登记进
            // icons/resources 表，必须经 remove_tray_by_id 注销，图标才会消失
            drop(state.tray.lock().unwrap().take());
            crate::tray::remove_command_tray(&app, state.command_id);
        }
    }
    crate::tray::refresh_main_menu(&app);
}

/// 发送停止通知（幂等）
pub fn request_stop(state: &Arc<RunState>) {
    state.stop_requested.store(true, Ordering::SeqCst);
    if let Some(tx) = state.stop_tx.lock().unwrap().take() {
        let _ = tx.send(());
    }
}

/// run_stop IPC（03 §5）：幂等；未知 run_id 不报错（应用重启前的历史记录）
pub fn stop(app: &AppHandle, run_id: &str) -> AppResult<()> {
    let state = app.state::<AppState>();
    match state.registry.get(run_id) {
        Some(s) if s.is_running() => {
            request_stop(&s);
            Ok(())
        }
        Some(_) => Ok(()),
        None => Ok(()),
    }
}

/// run_restart IPC（03 §9）：停止旧实例 → 复用托盘 → 启动新实例
pub async fn restart(app: &AppHandle, run_id: &str) -> AppResult<RunRow> {
    let old = {
        let state = app.state::<AppState>();
        state
            .registry
            .get(run_id)
            .ok_or_else(|| AppError::not_found("运行不存在"))?
    };
    if !old.is_running() {
        return Err(AppError::conflict("该运行已结束"));
    }
    old.keep_tray.store(true, Ordering::SeqCst);
    request_stop(&old);
    let deadline = Instant::now() + Duration::from_secs(TERM_WAIT_SECS + 2);
    while old.is_running() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if old.is_running() {
        // 放弃重启：注销托盘登记，避免图标残留
        crate::tray::remove_command_tray(app, old.command_id);
        return Err(AppError::internal("停止超时，请稍后重试"));
    }
    let tray = old.tray.lock().unwrap().take();
    let command_id = old.command_id;
    let command = {
        let state = app.state::<AppState>();
        storage::get_command(&state.db, command_id).await?
    };
    let command = match command {
        Some(c) => c,
        None => {
            drop(tray);
            crate::tray::remove_command_tray(app, command_id);
            return Err(AppError::not_found("命令不存在（可能已被删除）"));
        }
    };
    let new_id = spawn_run(app, command, tray, 0).await?;
    storage::get_run(&app.state::<AppState>().db, &new_id)
        .await?
        .ok_or_else(|| AppError::internal("运行记录读取失败"))
}

/// 应用退出：停止全部运行中命令（03 §7）
pub async fn stop_all(app: &AppHandle) {
    let running = app.state::<AppState>().registry.running_list();
    if running.is_empty() {
        return;
    }
    tracing::info!("退出前停止 {} 个运行中的命令", running.len());
    for s in &running {
        request_stop(s);
    }
    let deadline = Instant::now() + Duration::from_secs(TERM_WAIT_SECS + 2);
    while Instant::now() < deadline {
        if app.state::<AppState>().registry.running_list().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tracing::warn!("仍有命令未在期限内退出，继续应用退出");
}

/// 启动时清理过期运行日志（03 §8；app.log 除外）
pub async fn cleanup_old_logs(app: &AppHandle) {
    let (logs_dir, keep_days) = {
        let state = app.state::<AppState>();
        match crate::settings::view(&state.db, false).await {
            Ok(v) => (state.logs_dir.clone(), v.keep_days),
            Err(e) => {
                tracing::error!("读取日志保留设置失败: {e}");
                return;
            }
        }
    };
    let cutoff = chrono::Utc::now() - chrono::Duration::days(keep_days);
    let mut removed = 0u32;
    let Ok(entries) = std::fs::read_dir(&logs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "app.log" || name.starts_with("app.log.") {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
        {
            let modified: chrono::DateTime<chrono::Utc> = modified.into();
            if modified < cutoff && std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    if removed > 0 {
        tracing::info!("清理过期运行日志 {removed} 个（保留 {keep_days} 天）");
    }
}

/// 日志快照：优先内存缓冲，应用重启后的历史记录回落到文件尾部（03 §4）
pub fn snapshot_lines(state: &AppState, run_id: &str) -> (Vec<String>, bool) {
    if let Some(s) = state.registry.get(run_id) {
        return (logbuf::snapshot(&s.buffer), true);
    }
    let path = state.logs_dir.join(format!("{run_id}.log"));
    (read_tail(&path, logbuf::BUFFER_LINES), false)
}

fn read_tail(path: &Path, n: usize) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let start = text.lines().count().saturating_sub(n);
    text.lines().skip(start).map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // U-runner-01 平台 shell：命令行原样作为 shell 参数下发
    #[test]
    fn shell_parts_shape() {
        let (sh, args) = shell_parts();
        assert!(!sh.is_empty());
        #[cfg(target_os = "windows")]
        assert_eq!(args, vec!["/C".to_string()]);
        #[cfg(not(target_os = "windows"))]
        assert_eq!(args, vec!["-c".to_string()]);
    }

    // U-runner-02 build_shell_command：空 workdir 回落用户主目录；env 合并
    #[tokio::test]
    async fn spawn_collects_merged_logs_and_exit_code() {
        let (sh, args) = shell_parts();
        let mut cmd = Command::new(&sh);
        for a in &args {
            cmd.arg(a);
        }
        #[cfg(target_os = "windows")]
        cmd.arg("echo a & echo b");
        #[cfg(not(target_os = "windows"))]
        cmd.arg("printf 'a\\nb\\n'");
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        spawn_reader(child.stdout.take(), tx.clone());
        spawn_reader(child.stderr.take(), tx.clone());
        drop(tx);
        let mut lines = Vec::new();
        while let Some(l) = rx.recv().await {
            lines.push(l);
        }
        let status = child.wait().await.unwrap();
        assert!(lines.contains(&"a".to_string()) && lines.contains(&"b".to_string()));
        assert_eq!(status.code(), Some(0));
    }
}
