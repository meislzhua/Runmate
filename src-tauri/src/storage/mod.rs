use serde::Serialize;
use sqlx::{Row, SqlitePool};

use crate::error::AppResult;

/// 命令模板行（doc/06-数据库设计.md §2）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRow {
    pub id: i64,
    pub name: String,
    pub command: String,
    pub workdir: Option<String>,
    pub env: Option<std::collections::HashMap<String, String>>,
    pub inherit_env: bool,
    pub auto_restart: bool,
    pub auto_start: bool,
    pub remark: Option<String>,
    /// 托盘/列表显示顺序（0003 迁移；越小越靠前，手动排序维护）
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 新建 / 更新命令的入参（校验后传入）
#[derive(Debug, Clone)]
pub struct CommandInput {
    pub name: String,
    pub command: String,
    pub workdir: Option<String>,
    pub env: Option<std::collections::HashMap<String, String>>,
    pub inherit_env: bool,
    pub auto_restart: bool,
    pub auto_start: bool,
    pub remark: Option<String>,
}

/// 运行实例行
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRow {
    pub id: String,
    pub command_id: i64,
    pub command_name: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub error: Option<String>,
    pub started_at: i64,
    pub stopped_at: Option<i64>,
}

fn env_from_text(text: Option<String>) -> Option<std::collections::HashMap<String, String>> {
    text.and_then(|t| serde_json::from_str(&t).ok())
}

fn command_from_row(row: &sqlx::sqlite::SqliteRow) -> CommandRow {
    CommandRow {
        id: row.get("id"),
        name: row.get("name"),
        command: row.get("command"),
        workdir: row.get("workdir"),
        env: env_from_text(row.get::<Option<String>, _>("env")),
        inherit_env: row.get::<i64, _>("inherit_env") != 0,
        auto_restart: row.get::<i64, _>("auto_restart") != 0,
        auto_start: row.get::<i64, _>("auto_start") != 0,
        remark: row.get("remark"),
        sort_order: row.get("sort_order"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

pub async fn list_commands(pool: &SqlitePool) -> AppResult<Vec<CommandRow>> {
    let rows = sqlx::query("SELECT * FROM commands ORDER BY sort_order, id")
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(command_from_row).collect())
}

pub async fn get_command(pool: &SqlitePool, id: i64) -> AppResult<Option<CommandRow>> {
    let row = sqlx::query("SELECT * FROM commands WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(command_from_row))
}

pub async fn insert_command(pool: &SqlitePool, input: &CommandInput) -> AppResult<CommandRow> {
    let now = chrono::Utc::now().timestamp();
    let env_text = input
        .env
        .as_ref()
        .map(|m| serde_json::to_string(m).unwrap());
    let result = sqlx::query(
        "INSERT INTO commands (name, command, workdir, env, inherit_env, auto_restart, auto_start, remark, sort_order, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, (SELECT COALESCE(MAX(sort_order), 0) + 1 FROM commands), ?, ?)",
    )
    .bind(&input.name)
    .bind(&input.command)
    .bind(&input.workdir)
    .bind(&env_text)
    .bind(input.inherit_env as i64)
    .bind(input.auto_restart as i64)
    .bind(input.auto_start as i64)
    .bind(&input.remark)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    get_command(pool, result.last_insert_rowid())
        .await?
        .ok_or_else(|| crate::error::AppError::internal("命令创建后读取失败"))
}

pub async fn update_command(pool: &SqlitePool, id: i64, input: &CommandInput) -> AppResult<()> {
    let now = chrono::Utc::now().timestamp();
    let env_text = input
        .env
        .as_ref()
        .map(|m| serde_json::to_string(m).unwrap());
    sqlx::query(
        "UPDATE commands SET name = ?, command = ?, workdir = ?, env = ?, inherit_env = ?, auto_restart = ?, auto_start = ?, remark = ?, updated_at = ? WHERE id = ?",
    )
    .bind(&input.name)
    .bind(&input.command)
    .bind(&input.workdir)
    .bind(&env_text)
    .bind(input.inherit_env as i64)
    .bind(input.auto_restart as i64)
    .bind(input.auto_start as i64)
    .bind(&input.remark)
    .bind(now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_command(pool: &SqlitePool, id: i64) -> AppResult<()> {
    sqlx::query("DELETE FROM commands WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// 按传入 ids 的顺序重排命令（sort_order = 下标）。未包含的命令顺序保持不变
pub async fn reorder_commands(pool: &SqlitePool, ids: &[i64]) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    for (i, id) in ids.iter().enumerate() {
        sqlx::query("UPDATE commands SET sort_order = ? WHERE id = ?")
            .bind(i as i64)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn insert_run(
    pool: &SqlitePool,
    run_id: &str,
    command_id: i64,
    command_name: &str,
) -> AppResult<()> {
    sqlx::query("INSERT INTO runs (id, command_id, command_name, status, started_at) VALUES (?, ?, ?, 'running', ?)")
        .bind(run_id)
        .bind(command_id)
        .bind(command_name)
        .bind(chrono::Utc::now().timestamp())
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn finish_run(
    pool: &SqlitePool,
    run_id: &str,
    status: &str,
    exit_code: Option<i64>,
    error: Option<String>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE runs SET status = ?, exit_code = ?, error = ?, stopped_at = ? WHERE id = ?",
    )
    .bind(status)
    .bind(exit_code)
    .bind(&error)
    .bind(chrono::Utc::now().timestamp())
    .bind(run_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_run(pool: &SqlitePool, run_id: &str) -> AppResult<Option<RunRow>> {
    let row = sqlx::query("SELECT * FROM runs WHERE id = ?")
        .bind(run_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|r| RunRow {
        id: r.get("id"),
        command_id: r.get("command_id"),
        command_name: r.get("command_name"),
        status: r.get("status"),
        exit_code: r.get("exit_code"),
        error: r.get("error"),
        started_at: r.get("started_at"),
        stopped_at: r.get("stopped_at"),
    }))
}

pub async fn list_runs(pool: &SqlitePool, active_only: bool, limit: i64) -> AppResult<Vec<RunRow>> {
    let sql = if active_only {
        "SELECT * FROM runs WHERE status = 'running' ORDER BY started_at DESC LIMIT ?"
    } else {
        "SELECT * FROM runs ORDER BY started_at DESC, id LIMIT ?"
    };
    let rows = sqlx::query(sql).bind(limit).fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|r| RunRow {
            id: r.get("id"),
            command_id: r.get("command_id"),
            command_name: r.get("command_name"),
            status: r.get("status"),
            exit_code: r.get("exit_code"),
            error: r.get("error"),
            started_at: r.get("started_at"),
            stopped_at: r.get("stopped_at"),
        })
        .collect())
}

/// 应用重启后把遗留的 running 修正为 stopped（doc/06-数据库设计.md §3）
pub async fn fix_orphan_runs(pool: &SqlitePool) -> AppResult<u64> {
    let result = sqlx::query(
        "UPDATE runs SET status = 'stopped', stopped_at = ?, error = '应用退出时仍在运行' WHERE status = 'running'",
    )
    .bind(chrono::Utc::now().timestamp())
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// 删除指定运行记录（运行中的不删），返回删除条数（doc/03-进程与日志.md §9）
pub async fn delete_runs(pool: &SqlitePool, ids: &[String]) -> AppResult<u64> {
    let mut deleted = 0u64;
    for id in ids {
        let r = sqlx::query("DELETE FROM runs WHERE id = ? AND status != 'running'")
            .bind(id)
            .execute(pool)
            .await?;
        deleted += r.rows_affected();
    }
    Ok(deleted)
}

/// 清空全部历史运行记录（保留运行中），返回删除条数
pub async fn clear_runs(pool: &SqlitePool) -> AppResult<u64> {
    let r = sqlx::query("DELETE FROM runs WHERE status != 'running'")
        .execute(pool)
        .await?;
    Ok(r.rows_affected())
}

/// 全部非运行中记录的 id（清空历史时用于同步清理日志文件）
pub async fn finished_run_ids(pool: &SqlitePool) -> AppResult<Vec<String>> {
    let rows = sqlx::query("SELECT id FROM runs WHERE status != 'running'")
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().map(|r| r.get::<String, _>("id")).collect())
}

// ---- settings ----

pub async fn list_settings(pool: &SqlitePool) -> AppResult<Vec<(String, String)>> {
    let rows = sqlx::query("SELECT key, value FROM settings")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.get::<String, _>("key"), r.get::<String, _>("value")))
        .collect())
}

pub async fn upsert_setting(
    pool: &SqlitePool,
    key: &str,
    value: &serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(value.to_string())
    .bind(chrono::Utc::now().timestamp())
    .execute(pool)
    .await?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn mem_pool() -> SqlitePool {
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(":memory:")
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::migrate!().run(&pool).await.unwrap();
        pool
    }

    async fn seed(pool: &SqlitePool) -> Vec<String> {
        // 2 条已结束 + 1 条运行中
        let ids: Vec<String> = vec!["r-done-1".into(), "r-failed-1".into(), "r-running-1".into()];
        for (i, id) in ids.iter().enumerate() {
            insert_run(pool, id, 1, "cmd").await.unwrap();
            if i < 2 {
                let status = if i == 0 { "exited" } else { "failed" };
                finish_run(pool, id, status, Some(0), None).await.unwrap();
            }
        }
        ids.to_vec()
    }

    // U-storage-01 delete_runs 只删非运行中：批量传入含 running 的 id，running 保留
    #[tokio::test]
    async fn delete_runs_skips_running() {
        let pool = mem_pool().await;
        let ids = seed(&pool).await;
        let deleted = delete_runs(&pool, &ids).await.unwrap();
        assert_eq!(deleted, 2);
        let left = list_runs(&pool, false, 100).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, "r-running-1");
        assert_eq!(left[0].status, "running");
    }

    // U-storage-02 clear_runs 清空全部历史但保留运行中
    #[tokio::test]
    async fn clear_runs_keeps_running() {
        let pool = mem_pool().await;
        seed(&pool).await;
        let cleared = clear_runs(&pool).await.unwrap();
        assert_eq!(cleared, 2);
        let left = list_runs(&pool, false, 100).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].status, "running");
    }

    // U-storage-03 finished_run_ids 只返回非运行中记录
    #[tokio::test]
    async fn finished_run_ids_excludes_running() {
        let pool = mem_pool().await;
        seed(&pool).await;
        let ids = finished_run_ids(&pool).await.unwrap();
        assert_eq!(ids.len(), 2);
        assert!(!ids.contains(&"r-running-1".to_string()));
    }

    // U-storage-04 删除不存在的 id：幂等，计数为 0
    #[tokio::test]
    async fn delete_missing_run_is_noop() {
        let pool = mem_pool().await;
        assert_eq!(delete_runs(&pool, &["nope".to_string()]).await.unwrap(), 0);
    }

    // U-storage-05 新命令排在末尾；reorder_commands 按传入顺序写入，list_commands 按该顺序返回
    #[tokio::test]
    async fn reorder_commands_orders_list() {
        let pool = mem_pool().await;
        let mk = |name: &str| CommandInput {
            name: name.into(),
            command: "echo".into(),
            workdir: None,
            env: None,
            inherit_env: true,
            auto_restart: false,
            auto_start: false,
            remark: None,
        };
        for name in ["c", "a", "b"] {
            insert_command(&pool, &mk(name)).await.unwrap();
        }
        let names: Vec<String> = list_commands(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, vec!["c", "a", "b"]);

        let ids: Vec<i64> = list_commands(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        // 反转顺序
        let mut reversed = ids.clone();
        reversed.reverse();
        reorder_commands(&pool, &reversed).await.unwrap();
        let names: Vec<String> = list_commands(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, vec!["b", "a", "c"]);
    }
}
