//! 自发想念状态的持久化（`spontaneous_state` 表）与「清除全部」代际守卫。
//!
//! 单独成文件：`spontaneous.rs` 顶在行数棘轮上限，这批新增的行只能换地方放。

use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::Connection;

use super::SpontState;

/// 状态表 schema（幂等）。pub(crate)：repository::clear_all 需要在删除
/// spontaneous_state 前先确保表存在（该表由本模块调用点懒建，首次调度
/// tick 前可能还不存在）。
pub(crate) fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS spontaneous_state (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );",
    )
}

/// L10 修复（code review 2026-08-31）：解析失败不再静默回退默认值——返回 Err
/// 由调用方告警并做首窗口禁发兜底（默认态不应期/日限全失效，误发代价高于漏发）。
/// 读取持久化状态。`Ok(None)` = 尚无该行（首次运行 / DB 重建后的**正常空态**），
/// `Err` = 查询或解析真失败。二者分开，是为了让调用方不必把空态当故障告警——
/// 原实现把 QueryReturnedNoRows 一并格式化成「查询失败」，使首发日志误报为
/// 「状态加载失败」，把排查引向错误方向（实际只是还没写过第一次状态）。
pub(super) fn load_state(conn: &Connection) -> Result<Option<SpontState>, String> {
    let v = match conn.query_row(
        "SELECT value FROM spontaneous_state WHERE key = 'state'",
        [],
        |r| r.get::<_, String>(0),
    ) {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(e) => return Err(format!("查询失败: {e}")),
    };
    serde_json::from_str(&v)
        .map(Some)
        .map_err(|e| format!("解析失败: {e}"))
}

/// 清除代际守卫的保存：调用方持有 conn 锁（clear_all 在同一把锁内推进代际）。
/// 代际已变 = 内存状态是「清除全部」之前的旧快照，绝不能 UPSERT 回库（否则被删的行会复活）。
/// 返回 false = 已丢弃（调用方下一 tick 会按代际变化重置内存态）。
pub(super) fn save_state_if_current(conn: &Connection, st: &SpontState, epoch: i64) -> bool {
    if crate::anima::lifecycle::clear_epoch(conn) != epoch {
        tracing::info!("[spontaneous] 清除已发生，丢弃旧状态快照");
        return false;
    }
    save_state(conn, st);
    true
}

/// 读清除代际（持 conn 锁的短查询，放 spawn_blocking）。
pub(super) async fn read_clear_epoch(conn: &Arc<Mutex<Connection>>) -> i64 {
    let conn = Arc::clone(conn);
    tokio::task::spawn_blocking(move || {
        let guard = conn.lock();
        crate::anima::lifecycle::clear_epoch(&guard)
    })
    .await
    .unwrap_or(0)
}

/// 清除后的重置态：回到先验，并把不应期起点置为现在（与「首次运行」同语义，抑制首窗口）。
pub(super) fn reset_state_after_clear(now: i64) -> SpontState {
    SpontState {
        last_fired_at: now,
        ..Default::default()
    }
}

pub(super) fn save_state(conn: &Connection, st: &SpontState) {
    let ok = serde_json::to_string(st)
        .ok()
        .and_then(|v| {
            conn.execute(
                "INSERT INTO spontaneous_state (key, value) VALUES ('state', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![v],
            )
            .ok()
        })
        .is_some_and(|n| n > 0);
    if !ok {
        // best-effort：持久化失败不中断调度（内存态本 tick 仍一致，下次重启回退先验）
        // L3 修复（code review 2026-08-31）：eprintln! 违反项目日志规范，换 tracing。
        tracing::warn!("[spontaneous] state persist failed");
    }
}
