use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tauri::{AppHandle, Manager};

use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::storage::{self, CommandInput, CommandRow};

/// 命令列表项（附运行中实例）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandDto {
    pub id: i64,
    pub name: String,
    pub command: String,
    pub workdir: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub inherit_env: bool,
    pub auto_restart: bool,
    pub auto_start: bool,
    pub remark: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub running_run_id: Option<String>,
}

impl CommandDto {
    pub fn from_row(app: &AppHandle, row: CommandRow) -> Self {
        let running_run_id = app
            .state::<AppState>()
            .registry
            .running_for_command(row.id)
            .map(|s| s.run_id.clone());
        Self {
            id: row.id,
            name: row.name,
            command: row.command,
            workdir: row.workdir,
            env: row.env,
            inherit_env: row.inherit_env,
            auto_restart: row.auto_restart,
            auto_start: row.auto_start,
            remark: row.remark,
            created_at: row.created_at,
            updated_at: row.updated_at,
            running_run_id,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandInputDto {
    pub name: String,
    pub command: String,
    pub workdir: Option<String>,
    pub env: Option<HashMap<String, String>>,
    /// 加入本机环境变量：缺省 true（登录 shell 的 PATH，uv / brew 等需要）
    #[serde(default = "default_true")]
    pub inherit_env: bool,
    #[serde(default)]
    pub auto_restart: bool,
    #[serde(default)]
    pub auto_start: bool,
    pub remark: Option<String>,
}

fn default_true() -> bool {
    true
}

/// 字段校验（doc/02-命令管理.md §1）
pub fn validate_input(dto: &CommandInputDto) -> AppResult<CommandInput> {
    let name = dto.name.trim().to_string();
    let name_len = name.len();
    if !(1..=64).contains(&name_len) {
        return Err(AppError::validation(
            "名称需为 1 ~ 64 字节且非空（去首尾空白后）",
        ));
    }
    let command = dto.command.trim().to_string();
    if command.is_empty() {
        return Err(AppError::validation("启动命令不能为空"));
    }
    if command.len() > 8 * 1024 {
        return Err(AppError::validation("启动命令过长（上限 8 KiB）"));
    }
    let workdir = match dto
        .workdir
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty())
    {
        Some(w) => {
            let path = std::path::Path::new(w);
            if !path.is_dir() {
                return Err(AppError::validation(format!(
                    "工作目录不存在或不是目录: {w}"
                )));
            }
            Some(w.to_string())
        }
        None => None,
    };
    let env = match &dto.env {
        Some(map) => {
            let mut normalized = HashMap::new();
            for (k, v) in map {
                let key = k.trim();
                if key.is_empty() {
                    return Err(AppError::validation("环境变量名不能为空"));
                }
                normalized.insert(key.to_string(), v.clone());
            }
            if normalized.is_empty() {
                None
            } else {
                Some(normalized)
            }
        }
        None => None,
    };
    let remark = match &dto.remark {
        Some(r) if !r.trim().is_empty() => {
            let r = r.trim().to_string();
            if r.len() > 512 {
                return Err(AppError::validation("备注过长（上限 512 字节）"));
            }
            Some(r)
        }
        _ => None,
    };
    Ok(CommandInput {
        name,
        command,
        workdir,
        env,
        inherit_env: dto.inherit_env,
        auto_restart: dto.auto_restart,
        auto_start: dto.auto_start,
        remark,
    })
}

async fn name_taken(
    pool: &sqlx::SqlitePool,
    name: &str,
    exclude_id: Option<i64>,
) -> AppResult<bool> {
    let taken = match exclude_id {
        Some(id) => sqlx::query("SELECT id FROM commands WHERE name = ? AND id != ?")
            .bind(name)
            .bind(id),
        None => sqlx::query("SELECT id FROM commands WHERE name = ?").bind(name),
    }
    .fetch_optional(pool)
    .await?;
    Ok(taken.is_some())
}

#[tauri::command]
pub async fn command_list(app: AppHandle) -> AppResult<Vec<CommandDto>> {
    let rows = {
        let state = app.state::<AppState>();
        storage::list_commands(&state.db).await?
    };
    Ok(rows
        .into_iter()
        .map(|r| CommandDto::from_row(&app, r))
        .collect())
}

#[tauri::command]
pub async fn command_create(app: AppHandle, input: CommandInputDto) -> AppResult<CommandDto> {
    let input = validate_input(&input)?;
    let row = {
        let state = app.state::<AppState>();
        if name_taken(&state.db, &input.name, None).await? {
            return Err(AppError::validation(format!("名称已存在: {}", input.name)));
        }
        storage::insert_command(&state.db, &input).await?
    };
    Ok(CommandDto::from_row(&app, row))
}

#[tauri::command]
pub async fn command_update(
    app: AppHandle,
    id: i64,
    input: CommandInputDto,
) -> AppResult<CommandDto> {
    let input = validate_input(&input)?;
    {
        let state = app.state::<AppState>();
        storage::get_command(&state.db, id)
            .await?
            .ok_or_else(|| AppError::not_found("命令不存在"))?;
        if state.registry.running_for_command(id).is_some() {
            return Err(AppError::conflict("命令运行中，请先停止"));
        }
        if name_taken(&state.db, &input.name, Some(id)).await? {
            return Err(AppError::validation(format!("名称已存在: {}", input.name)));
        }
        storage::update_command(&state.db, id, &input).await?;
    }
    let row = {
        let state = app.state::<AppState>();
        storage::get_command(&state.db, id)
            .await?
            .ok_or_else(|| AppError::internal("命令更新后读取失败"))?
    };
    Ok(CommandDto::from_row(&app, row))
}

#[tauri::command]
pub async fn command_delete(app: AppHandle, id: i64) -> AppResult<()> {
    let state = app.state::<AppState>();
    storage::get_command(&state.db, id)
        .await?
        .ok_or_else(|| AppError::not_found("命令不存在"))?;
    if state.registry.running_for_command(id).is_some() {
        return Err(AppError::conflict("命令运行中，请先停止"));
    }
    storage::delete_command(&state.db, id).await?;
    Ok(())
}

/// 重排命令（ids 为调整后的完整顺序）；同步刷新主托盘命令列表
#[tauri::command]
pub async fn command_reorder(app: AppHandle, ids: Vec<i64>) -> AppResult<()> {
    {
        let state = app.state::<AppState>();
        for &id in &ids {
            storage::get_command(&state.db, id)
                .await?
                .ok_or_else(|| AppError::not_found(format!("命令不存在: {id}")))?;
        }
        storage::reorder_commands(&state.db, &ids).await?;
    }
    crate::tray::refresh_main_menu(&app);
    tracing::info!(count = ids.len(), "命令顺序已更新");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dto(name: &str, command: &str) -> CommandInputDto {
        CommandInputDto {
            name: name.into(),
            command: command.into(),
            workdir: None,
            env: None,
            inherit_env: true,
            auto_restart: false,
            auto_start: false,
            remark: None,
        }
    }

    // U-commands-06 inherit_env 缺省 true、auto_start / auto_restart 缺省 false（serde default）
    #[test]
    fn input_defaults() {
        let d: CommandInputDto =
            serde_json::from_str(r#"{"name":"n","command":"echo"}"#).unwrap();
        assert!(d.inherit_env);
        assert!(!d.auto_restart);
        assert!(!d.auto_start);
        let d2: CommandInputDto = serde_json::from_str(
            r#"{"name":"n","command":"echo","inheritEnv":false,"autoStart":true}"#,
        )
        .unwrap();
        assert!(!d2.inherit_env);
        assert!(d2.auto_start);
    }

    // U-commands-01 名称去首尾空白后 1~64 字节
    #[test]
    fn name_length_checked() {
        let mut long = dto("n", "echo");
        long.name = "x".repeat(65);
        assert!(validate_input(&long).is_err());
        let mut blank = dto("   ", "echo");
        assert!(validate_input(&blank).is_err());
        blank.name = " ok ".into();
        assert_eq!(validate_input(&blank).unwrap().name, "ok");
    }

    // U-commands-02 命令行非空且 ≤ 8 KiB
    #[test]
    fn command_length_checked() {
        let mut d = dto("n", "   ");
        assert!(validate_input(&d).is_err());
        d.command = "echo ".repeat(1700);
        assert!(validate_input(&d).is_err());
    }

    // U-commands-03 workdir 非空时必须是存在的目录
    #[test]
    fn workdir_must_exist() {
        let mut d = dto("n", "echo");
        d.workdir = Some("/definitely/not/a/real/dir".into());
        assert!(validate_input(&d).is_err());
        d.workdir = Some(std::env::temp_dir().to_string_lossy().to_string());
        assert!(validate_input(&d).is_ok());
    }

    // U-commands-04 环境变量键去空白后不能为空；空表视为无
    // 边界：空白键、空 map
    #[test]
    fn env_keys_validated() {
        let mut d = dto("n", "echo");
        d.env = Some(HashMap::from([("  ".to_string(), "v".to_string())]));
        assert!(validate_input(&d).is_err());
        d.env = Some(HashMap::new());
        assert!(validate_input(&d).unwrap().env.is_none());
        d.env = Some(HashMap::from([(" A ".to_string(), "v".to_string())]));
        let out = validate_input(&d).unwrap().env.unwrap();
        assert!(out.contains_key("A"));
    }

    // U-commands-05 备注去空白后 ≤ 512 字节
    #[test]
    fn remark_length_checked() {
        let mut d = dto("n", "echo");
        d.remark = Some("x".repeat(513));
        assert!(validate_input(&d).is_err());
        d.remark = Some("  ".to_string());
        assert!(validate_input(&d).unwrap().remark.is_none());
    }
}
