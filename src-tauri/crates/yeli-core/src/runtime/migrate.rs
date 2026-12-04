// runtime 迁移层 — chat_history DB → rollout 线程（一次性，2026-08-27 大爆炸重构）
// 对应 codex: app-server/src/external_agent_migration/session_importer.rs
//   （外部会话历史导入线程存储——yeli 变体: 前端 SQLite chat_history 表 → rollout JSONL）。
//
// 语义:
//   - 幂等: 标记文件 rollouts/.migrated 存在即跳过（含会话数记录，便于日志核对）。
//   - 每个前端会话（chat_history.session_id）→ 一条 rollout 线程
//     （thread_id = "migrated-{session_id}"，稳定可寻址——session↔thread 映射即由此建立）。
//   - 消息按 id 顺序映射 ResponseItem::Message（role/content 原样；
//     tool_entries/parts 是 UI 投影不进模型上下文——ContextManager 只消费 Message）。
//   - 迁移不删除 chat_history（前端 UI 继续读它渲染历史；rollout 是模型上下文真相）。

use std::path::Path;

use super::history::{ResponseItem, ResponseItemEnvelope, RolloutItem};
use super::thread_store::{CreateThreadParams, LocalThreadStore, ThreadStore};

/// 迁移行（chat_history 表投影）。
struct MigrateRow {
    session_id: String,
    role: String,
    content: String,
    turn_id: i64,
}

/// 迁移入口（RuntimeState::init 调用）。
pub(super) async fn migrate_chat_history_to_rollouts(
    store: &LocalThreadStore,
    data_dir: &Path,
) -> Result<(), String> {
    let marker = store.root().join(".migrated");
    if marker.exists() {
        return Ok(());
    }
    let db_path = data_dir.join("data").join("yeli.db");
    if !db_path.exists() {
        // 无旧库——写标记直接完成（新装用户）。
        write_marker(&marker, 0)?;
        return Ok(());
    }
    let rows = read_chat_history(&db_path).await?;
    let mut by_session: std::collections::BTreeMap<String, Vec<MigrateRow>> =
        std::collections::BTreeMap::new();
    for row in rows {
        by_session
            .entry(row.session_id.clone())
            .or_default()
            .push(row);
    }
    let sessions = by_session.len();
    for (session_id, rows) in by_session {
        migrate_session(store, &session_id, rows).await?;
    }
    write_marker(&marker, sessions)?;
    Ok(())
}

/// 读取 chat_history 全表（spawn_blocking: rusqlite 同步 IO）。
async fn read_chat_history(db_path: &Path) -> Result<Vec<MigrateRow>, String> {
    let db_path = db_path.to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        let conn =
            rusqlite::Connection::open(db_path).map_err(|e| format!("打开 yeli.db 失败: {e}"))?;
        // 表可能不存在（新库）——视作空。
        let has_table: bool = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='chat_history'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n > 0)
            .unwrap_or(false);
        if !has_table {
            return Ok(Vec::new());
        }
        // 回合边界: id 整段为一个 turn（旧写入 = 每回合 2 行 user/assistant）；
        // turn_id 用行 id 近似——仅用于 rollout 审计字段，无跨系统契约。
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, role, content FROM chat_history
                 ORDER BY session_id, id",
            )
            .map_err(|e| format!("查询 chat_history 失败: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(MigrateRow {
                    turn_id: r.get(0)?,
                    session_id: r.get(1)?,
                    role: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    content: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                })
            })
            .map_err(|e| format!("遍历 chat_history 失败: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| format!("读取行失败: {e}"))?);
        }
        Ok(out)
    })
    .await
    .map_err(|e| format!("迁移任务 join 失败: {e}"))?
}

/// 单会话 → rollout 线程。
async fn migrate_session(
    store: &LocalThreadStore,
    session_id: &str,
    rows: Vec<MigrateRow>,
) -> Result<(), String> {
    let thread_id = format!("migrated-{session_id}");
    // 已有线程（重复迁移防护——store 幂等性兜底）。
    if store.read_thread(&thread_id).await.ok().flatten().is_some() {
        return Ok(());
    }
    store
        .create_thread(CreateThreadParams {
            thread_id: thread_id.clone(),
            session_id: session_id.to_string(),
            originator: "migration".into(),
            forked_from: None,
            parent_thread: None,
            title: session_id.to_string(),
            rollout_id: None,
            history_base: None,
            interrupted_turn: None,
        })
        .await?;
    let items: Vec<RolloutItem> = rows
        .into_iter()
        .filter(|r| !r.content.trim().is_empty())
        .map(|r| {
            RolloutItem::ResponseItem(ResponseItemEnvelope {
                item: ResponseItem::Message {
                    id: None,
                    role: r.role,
                    content: r.content,
                },
                turn_id: Some(format!("migrated-{}", r.turn_id)),
            })
        })
        .collect();
    let count = items.len();
    if count > 0 {
        store
            .append_items(super::thread_store::AppendThreadItemsParams {
                thread_id: thread_id.clone(),
                items,
            })
            .await?;
    }
    // 关口: 迁移线程不驻留 live 记录器（zstd 收口释放句柄）。
    store.shutdown_thread(&thread_id).await?;
    Ok(())
}

fn write_marker(marker: &Path, sessions: usize) -> Result<(), String> {
    std::fs::write(marker, format!("sessions={sessions}"))
        .map_err(|e| format!("写迁移标记失败: {e}"))
}
