// L3 Agent 核心层 + L4 IPC 面向 — 感知关怀系统只读视图（Tauri 命令）
//
// 职责：把感知关怀系统的三张**只读**视图暴露给前端——
//   ① `anima_deferred_care_list` 延迟关怀池（未消费且未过期的素材）
//   ② `anima_care_decisions`     关怀决策审计（最近 N 条）
//   ③ `anima_perception_stats`   某本地日的分档统计
//
// 分层：本文件只做「取数 + 形状转换 + 入参校验」。SQL 全在 `store.rs`（L3 数据层，
//   唯一持有表结构知识的地方），判定/门禁/写入在 `care_runner`（L3 业务层）。
//   本层**不含任何写语句、不复述任何门禁逻辑、不持有时钟**（时间口径一律经
//   `store::now_epoch` / `store::day_key`，与落库时同一把尺子）。
//
// 为什么决策审计**不下发 `scores_json`**：它是**标定脚本的输入**（五维原始分值 +
//   批次号），而前端审计视图要回答的是"她当时为什么这么说"（reason / care_level /
//   interaction / gate）。把原始分值下发给渲染进程有两个坏处：① UI 有机会**自己再算
//   一遍阈值**——两套判据必然漂移，而漂移的是"为什么说/为什么不说"这种没人能靠肉眼
//   发现的地方；② 分值序列可被反向用来刻画用户行为画像，但它并不服务于任何 UI 需求。
//   要分值请走导出（`store::CareExport`）这条显式的、有意识的通道。
//
// 为什么 `day` 必须**严格校验**而不是"非法就当今天"：静默兜底会让前端拿着 `2026-13`
//   这样的日期显示"今天的统计"，而错误只有在"数字对不上"时才暴露——那时排查方向已经
//   跑到采样线程/时区上去了。参数错就报参数错（fail-closed，与 gate 同一条纪律）。
//
// 为什么 `total` 由 `by_route` **同源求和**而不是再查一次 `COUNT(*)`：两次独立查询在
//   并发写入下（采样线程正在批量落库）取自不同事务快照，于是前端会看到"总数 10、
//   分档相加 8"的自相矛盾面板，且无从判断哪个数是真的。同源求和让二者**恒等**。
//
// 规则：R12（非测试代码无 unwrap/expect/panic）、R20（入参/返回值均为具体 struct，
//       禁裸 serde_json::Value）、R21/R72（`serde` 与 `ts` 的 rename_all 成对）、
//       R26（DB 操作必须进 spawn_blocking，不阻塞 IPC 线程）、R73（文件头注释）

use std::collections::HashMap;

use rusqlite::Connection;
use tauri::{AppHandle, Manager};
use ts_rs::TS;

use crate::anima::commands::AnimaState;
use crate::error::ErrorPayload;
use crate::session_loop::perception::store::{self, DecisionRow, DeferredRow};

// ── 入参边界 ─────────────────────────────────────────────────────────────

/// 决策审计的默认条数。
const DECISIONS_DEFAULT_LIMIT: u32 = 50;
/// 决策审计的最大条数（钳制上限）。
const DECISIONS_MAX_LIMIT: u32 = 200;
/// 决策审计的最小条数（`limit: 0` 是有歧义的入参——"一条都不要"与"没传"无法区分，
/// 统一上钳到 1：调用方要么不传、要么说清要几条）。
const DECISIONS_MIN_LIMIT: u32 = 1;

// ── IPC 类型 ─────────────────────────────────────────────────────────────

/// 延迟关怀池条目（IPC 面）。
///
/// 为什么不直接下发 `store::DeferredRow`：它含 `preferred`（投递形态偏好的 JSON）等
/// **投递通道内部字段**——那是 care_runner 的路由输入，前端拿到只会多一份需要维护的
/// 契约面，且它的形状随时可能随投递策略变化（而前端不该被这种变化牵动）。
#[derive(Clone, serde::Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct DeferredCareItem {
    pub id: String,
    /// 素材种类（如 `"long_work_session"`）
    pub kind: String,
    /// 自然语言内容（由上游保证不含窗口标题）
    pub payload: String,
    pub importance: f32,
    /// 产出时刻（epoch 秒）。`#[ts(type)]`：i64 在线上是 JSON number，ts-rs 默认的 bigint 与运行时不符
    #[ts(type = "number")]
    pub created_at: i64,
    /// 失效时刻（epoch 秒）
    #[ts(type = "number")]
    pub expires_at: i64,
}

/// 关怀决策审计条目（IPC 面；**不含 `scores_json`**，理由见文件头）。
#[derive(Clone, serde::Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct CareDecisionItem {
    pub id: String,
    pub reason: String,
    pub care_level: f32,
    pub memory: String,
    pub interaction: String,
    pub timing: String,
    pub confidence: f32,
    /// gate 的裁决短码（`None` = 尚未过门）；可能值形如
    /// `allow` / `hard_block` / `cooldown` / `user_chatting`
    pub gate: Option<String>,
    /// 产出时刻（epoch 秒）
    #[ts(type = "number")]
    pub created_at: i64,
    /// 投递时刻（epoch 秒；`None` = 产生了决策但还没投出去——被门拦下或仍在池里等时机）。
    /// 审计视图靠它区分"说过"与"想说没说"，两者的事后价值完全不同。
    #[ts(type = "number | null")]
    pub consumed_at: Option<i64>,
}

/// 一天的统计分档。
#[derive(Clone, serde::Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct RouteCount {
    pub route: String,
    #[ts(type = "number")]
    pub count: i64,
}

#[derive(Clone, serde::Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct PerceptionStatsDay {
    /// 本地自然日 `"YYYY-MM-DD"`（校验/规范化后回显，前端据此确认统计的是哪一天）
    pub day: String,
    /// 当日事件总数（各档之和）
    #[ts(type = "number")]
    pub total: i64,
    pub by_route: Vec<RouteCount>,
}

// ── 错误载荷 ─────────────────────────────────────────────────────────────

/// 统一错误载荷。`message` 只给**可操作**的信息（参数格式/未初始化），
/// DB/IO 细节不进载荷（R2.2.3：不向前端泄漏内部错误详情），只进日志。
fn to_payload(msg: String) -> ErrorPayload {
    // `detail: None` 是**这里已经不再持有原因**：DB/IO 的原始错误在调用点（`db_error` 等）已经
    // `tracing::warn!` 过，本函数只拿到给用户的那句话。写 `None` 而不是复制 message，是为了让
    // "细节在哪一步消失"这件事在代码里显式可见。
    ErrorPayload {
        code: "PERCEPTION_ERROR".into(),
        message: msg,
        retryable: false,
        detail: None,
    }
}

/// DB 读取失败：细节落日志（不打给前端），载荷只给通用文案。
fn db_error(e: rusqlite::Error) -> ErrorPayload {
    tracing::warn!(target = "Perception", "关怀视图读取失败: {e}");
    to_payload("感知关怀数据读取失败".into())
}

// ── 纯函数（校验 / 钳制 / 形状转换）────────────────────────────────────────

/// `limit` 钳制到 `[1, 200]`；缺省 `50`。返回 `i64` 是因为 `store::list_decisions`
/// 的入参是 `i64 LIMIT`——把转换收在这一处，命令体里不再出现 `as` 强转。
pub(crate) fn clamp_decision_limit(limit: Option<u32>) -> i64 {
    let n = limit.unwrap_or(DECISIONS_DEFAULT_LIMIT);
    n.clamp(DECISIONS_MIN_LIMIT, DECISIONS_MAX_LIMIT) as i64
}

/// 校验并规范化 `day` 入参；`None` → 今天（本地日）。
///
/// 校验用 `parse + 回写比对`：比"长度 10 + 数两个 `-`"更严——后者会放行
/// `2026-1-01`（形状像日期、`day = ?1` 精确相等却永远匹配不到任何行），于是前端
/// 拿到一个空面板并显示成"这天没有数据"。回写比对同时覆盖了日历合法性
/// （`2026-13-01` / `2026-02-30` 都被拒），因此"非法月份"不会伪装成"没数据"。
pub(crate) fn normalize_day(day: Option<String>) -> Result<String, String> {
    let Some(raw) = day else {
        return Ok(store::day_key(store::now_epoch()));
    };
    if raw.is_empty() {
        return Err("day 不能为空字符串（缺省请省略该参数）".into());
    }
    let parsed = chrono::NaiveDate::parse_from_str(&raw, "%Y-%m-%d")
        .map_err(|_| format!("day 格式非法（期望 YYYY-MM-DD）: {raw}"))?;
    if parsed.format("%Y-%m-%d").to_string() != raw {
        return Err(format!("day 格式非法（期望 YYYY-MM-DD，需补零）: {raw}"));
    }
    Ok(raw)
}

/// `DeferredRow` → IPC 条目。
pub(crate) fn to_deferred_item(r: &DeferredRow) -> DeferredCareItem {
    DeferredCareItem {
        id: r.id.clone(),
        kind: r.kind.clone(),
        payload: r.payload.clone(),
        importance: r.importance,
        created_at: r.created_at,
        expires_at: r.expires_at,
    }
}

/// `DecisionRow` + 投递时刻 → IPC 条目。`consumed_at` 单独传入见 [`consumed_at_map`]。
pub(crate) fn to_decision_item(r: &DecisionRow, consumed_at: Option<i64>) -> CareDecisionItem {
    CareDecisionItem {
        id: r.id.clone(),
        reason: r.reason.clone(),
        care_level: r.care_level,
        memory: r.memory.clone(),
        interaction: r.interaction.clone(),
        timing: r.timing.clone(),
        confidence: r.confidence,
        gate: r.gate.clone(),
        created_at: r.created_at,
        consumed_at,
    }
}

/// `(route, count)` 列表 → 统计面板。`total` **由分档同源求和**（见文件头）。
pub(crate) fn to_stats_day(day: String, counts: Vec<(String, i64)>) -> PerceptionStatsDay {
    let by_route: Vec<RouteCount> = counts
        .into_iter()
        .map(|(route, count)| RouteCount { route, count })
        .collect();
    let total = by_route.iter().map(|r| r.count).sum();
    PerceptionStatsDay {
        day,
        total,
        by_route,
    }
}

/// 这批决策里**已投递**的那些的投递时刻 `{id: consumed_at}`。
///
/// 为什么需要一次补充读：`store::list_decisions` 的 SELECT 刻意不含 `consumed_at`
/// （它服务的是"审计正文"），而 IPC 契约要求下发"是否已投递"。这里只按 id 精确取
/// **一列**，不重复审计查询的排序/过滤/正文列——即数据层仍是审计内容的唯一来源，
/// 本函数只是一个"投递标记"的定点查询（不分页、不排序、无 NULL 行）。
fn consumed_at_map(
    conn: &Connection,
    ids: &[String],
) -> Result<HashMap<String, i64>, rusqlite::Error> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    // 占位符按 id 数量生成（**不含任何用户数据**，只是 `?,?,?`）
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT id, consumed_at FROM anima_care_decisions
          WHERE consumed_at IS NOT NULL AND id IN ({placeholders})"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(ids.iter()), |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    rows.collect()
}

// ── 命令 ─────────────────────────────────────────────────────────────────

/// 未消费且未过期的延迟关怀素材（最新在前）。
#[tauri::command]
pub async fn anima_deferred_care_list<R: tauri::Runtime>(
    app: AppHandle<R>,
) -> Result<Vec<DeferredCareItem>, ErrorPayload> {
    let Some(state) = app.try_state::<AnimaState>() else {
        return Err(to_payload("记忆系统未初始化".into()));
    };
    let conn = state.conn.clone();
    // R26：DB 读必须在 spawn_blocking（parking_lot 锁不可跨 await 持有）
    tokio::task::spawn_blocking(move || {
        let now = store::now_epoch();
        let rows = {
            let guard = conn.lock();
            store::list_active_deferred(&guard, now).map_err(db_error)?
        };
        Ok(rows.iter().map(to_deferred_item).collect())
    })
    .await
    .map_err(|e| to_payload(format!("读取任务失败: {e}")))?
}

/// 最近的关怀决策审计（最新在前）。
#[tauri::command]
pub async fn anima_care_decisions<R: tauri::Runtime>(
    app: AppHandle<R>,
    limit: Option<u32>,
) -> Result<Vec<CareDecisionItem>, ErrorPayload> {
    let limit = clamp_decision_limit(limit);
    let Some(state) = app.try_state::<AnimaState>() else {
        return Err(to_payload("记忆系统未初始化".into()));
    };
    let conn = state.conn.clone();
    tokio::task::spawn_blocking(move || {
        let guard = conn.lock();
        let rows = store::list_decisions(&guard, limit).map_err(db_error)?;
        // 投递标记：按 id 定点补齐（见 consumed_at_map 的注释）
        let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
        let consumed = consumed_at_map(&guard, &ids).map_err(db_error)?;
        Ok(rows
            .iter()
            .map(|r| to_decision_item(r, consumed.get(&r.id).copied()))
            .collect())
    })
    .await
    .map_err(|e| to_payload(format!("读取任务失败: {e}")))?
}

/// 某本地日的感知统计（`day` 缺省 = 今天，格式 `"YYYY-MM-DD"`）。
#[tauri::command]
pub async fn anima_perception_stats<R: tauri::Runtime>(
    app: AppHandle<R>,
    day: Option<String>,
) -> Result<PerceptionStatsDay, ErrorPayload> {
    // 先校验入参：参数错与"系统不可用"是两类错，前者不该被后者掩盖
    let day = normalize_day(day).map_err(to_payload)?;
    let Some(state) = app.try_state::<AnimaState>() else {
        return Err(to_payload("记忆系统未初始化".into()));
    };
    let conn = state.conn.clone();
    tokio::task::spawn_blocking(move || {
        let counts = {
            let guard = conn.lock();
            store::stats_route_counts(&guard, &day).map_err(db_error)?
        };
        Ok(to_stats_day(day, counts))
    })
    .await
    .map_err(|e| to_payload(format!("读取任务失败: {e}")))?
}

// ═══════════════════════════════════════════════════════════════════════════
// 测试
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    use parking_lot::{Mutex, RwLock};
    use rusqlite::Connection;
    use tauri::{AppHandle, Manager};

    use super::*;
    use crate::anima::commands::AnimaState;
    use crate::anima::embedder::{EmbedderKind, HashEmbedder, ResolvedEmbedder};
    use crate::anima::model::{EmbedderStatusKind, EmbeddingStatus};
    use crate::anima::soul::MoodState;
    use crate::anima::{ann, db};
    use crate::session_loop::perception::store::{DecisionRow, DeferredRow, StatRow};

    // ── 夹具 ─────────────────────────────────────────────────────────────

    /// 内存库（纯形状/序列化测试用；不需要真实文件与完整 anima 状态）
    fn mem_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        db::init_tables(&conn).expect("init_tables");
        conn
    }

    /// 真实链路用的完整 AnimaState（模式同 `anima/e2e.rs`：真实 SQLite 文件 +
    /// 手构状态，命令函数照常走 `try_state` → spawn_blocking → store）。
    fn build_state(dir: &tempfile::TempDir) -> AnimaState {
        let db_path = dir.path().join("yeli.db");
        let conn = Connection::open(&db_path).expect("open db failed");
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")
            .expect("pragma failed");
        db::init_tables(&conn).expect("init_tables failed");
        let resolved = ResolvedEmbedder {
            kind: EmbedderKind::Hash,
            inner: Arc::new(HashEmbedder),
            degraded: false,
            reason: None,
        };
        AnimaState {
            conn: Arc::new(Mutex::new(conn)),
            embedder: Arc::new(RwLock::new(resolved)),
            mood: Arc::new(MoodState::new()),
            anima_running: Arc::new(AtomicBool::new(false)),
            mood_loop_active: Arc::new(AtomicBool::new(false)),
            reembed_running: Arc::new(AtomicBool::new(false)),
            reembed_cancel: Arc::new(AtomicBool::new(false)),
            embed_status: Arc::new(RwLock::new(EmbeddingStatus {
                kind: "hash".into(),
                dim: 256,
                status: EmbedderStatusKind::Hash,
                degraded: false,
                reason: None,
                pending: 0,
                processed: 0,
            })),
            ann: Arc::new(RwLock::new(ann::AnnIndex::new("hash", 256))),
        }
    }

    fn build_app(state: AnimaState) -> AppHandle<tauri::test::MockRuntime> {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle();
        handle.manage(state);
        handle.clone()
    }

    fn deferred(id: &str, importance: f32, created: i64, expires: i64) -> DeferredRow {
        DeferredRow {
            id: id.into(),
            kind: "long_work_session".into(),
            payload: "写了很久代码".into(),
            importance,
            created_at: created,
            expires_at: expires,
            preferred: "[\"idle\"]".into(),
        }
    }

    fn decision(id: &str, created: i64, gate: Option<&str>) -> DecisionRow {
        DecisionRow {
            id: id.into(),
            reason: "深夜仍在工作".into(),
            care_level: 0.8,
            memory: "long_term".into(),
            interaction: "later".into(),
            timing: "next_conversation".into(),
            confidence: 0.9,
            scores_json: "{\"care\":0.8,\"neva\":0.3}".into(),
            gate: gate.map(|g| g.to_string()),
            created_at: created,
        }
    }

    fn stat(ts: i64, route: &str) -> StatRow {
        StatRow {
            ts,
            kind: "activity_end".into(),
            rule: Some("long_session_end".into()),
            category: Some("programming".into()),
            scores: None,
            route: route.into(),
            deny_reason: None,
        }
    }

    // ── ① 形状映射与 camelCase ────────────────────────────────────────────

    #[test]
    fn test_deferred_item_maps_fields() {
        let row = deferred("d1", 0.75, 1_700_000_000, 1_700_003_600);
        let item = to_deferred_item(&row);
        // 字段一一对应（少一个字段 = 前端拿到 undefined 而不报错，必须逐项锚定）
        assert_eq!(item.id, "d1");
        assert_eq!(item.kind, "long_work_session");
        assert_eq!(item.payload, "写了很久代码");
        assert_eq!(item.importance, 0.75);
        assert_eq!(item.created_at, 1_700_000_000);
        assert_eq!(item.expires_at, 1_700_003_600);
        // `preferred` 是投递通道内部字段，**不得**出现在 IPC 面上
        let json = serde_json::to_string(&item).expect("serialize");
        assert!(!json.contains("preferred"), "preferred 不应下发: {json}");
        // camelCase（R21/R72：serde 与 ts 成对）
        assert!(json.contains("\"createdAt\""), "缺 createdAt: {json}");
        assert!(json.contains("\"expiresAt\""), "缺 expiresAt: {json}");
        assert!(
            !json.contains("created_at"),
            "不得同时出现 snake_case: {json}"
        );
    }

    #[test]
    fn test_decision_item_omits_scores_json() {
        let row = decision("x", 1_700_000_000, Some("cooldown"));
        let item = to_decision_item(&row, Some(1_700_000_100));
        assert_eq!(item.id, "x");
        assert_eq!(item.reason, "深夜仍在工作");
        assert_eq!(item.care_level, 0.8);
        assert_eq!(item.memory, "long_term");
        assert_eq!(item.interaction, "later");
        assert_eq!(item.timing, "next_conversation");
        assert_eq!(item.confidence, 0.9);
        assert_eq!(item.created_at, 1_700_000_000);
        assert_eq!(item.consumed_at, Some(1_700_000_100));
        let json = serde_json::to_string(&item).expect("serialize");
        // 标定数据（五维分值 + 批次）不得流向前端渲染进程
        assert!(!json.contains("scores"), "scores 不得下发: {json}");
        assert!(!json.contains("scoresJson"), "scoresJson 不得下发: {json}");
        assert!(json.contains("\"careLevel\""), "缺 careLevel: {json}");
        assert!(json.contains("\"consumedAt\""), "缺 consumedAt: {json}");
    }

    // ── ② gate 短码往返 ──────────────────────────────────────────────────

    #[test]
    fn test_gate_code_roundtrip() {
        // 尚未过门 → null（不是 ""、不是 "none"：前端靠 null 区分"未裁决"）
        let pending = to_decision_item(&decision("a", 1, None), None);
        let json = serde_json::to_string(&pending).expect("serialize");
        assert!(json.contains("\"gate\":null"), "未过门应为 null: {json}");
        assert!(
            json.contains("\"consumedAt\":null"),
            "未投递应为 null: {json}"
        );
        // 已过门 → 短码原样透出（大小写不转换：短码是 gate 的线契约）
        let blocked = to_decision_item(&decision("b", 2, Some("hard_block")), Some(9));
        let json = serde_json::to_string(&blocked).expect("serialize");
        assert!(
            json.contains("\"gate\":\"hard_block\""),
            "短码必须原样透出: {json}"
        );
    }

    // ── ③ 统计同源求和 ───────────────────────────────────────────────────

    #[test]
    fn test_stats_total_is_sum_of_routes() {
        let counts = vec![
            ("ignore".to_string(), 7i64),
            ("care_llm_queue".to_string(), 2),
            ("short_term".to_string(), 1),
        ];
        let day = to_stats_day("2026-09-14".into(), counts);
        assert_eq!(day.day, "2026-09-14");
        assert_eq!(day.total, 10, "total 必须是分档之和");
        assert_eq!(
            day.total,
            day.by_route.iter().map(|r| r.count).sum::<i64>(),
            "total 与 by_route 恒等（不得另查一次 COUNT）"
        );
        assert_eq!(day.by_route.len(), 3);
        // 空日：0 档 0 条——total 必须是 0 而不是报错
        let empty = to_stats_day("2026-09-15".into(), vec![]);
        assert_eq!(empty.total, 0);
        assert!(empty.by_route.is_empty());
    }

    // ── ④ 日期严格校验（真实链路）─────────────────────────────────────────

    /// 非法 `day` 必须在**进来时**就被拒，而不是"当成今天"静默返回。
    /// 走真实命令函数（mock app + 真实 SQLite），确保校验点长在命令入口上。
    #[tokio::test]
    async fn test_invalid_day_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let handle = build_app(build_state(&dir));

        for bad in [
            "2026-13",
            "today",
            "",
            "2026-1-01",
            "2026-13-01",
            "20260914",
        ] {
            let r = anima_perception_stats(handle.clone(), Some(bad.to_string())).await;
            let err = r
                .err()
                .unwrap_or_else(|| panic!("非法 day 必须被拒: {bad}"));
            assert_eq!(err.code, "PERCEPTION_ERROR");
        }
        // 合法日（含缺省 = 今天）必须放行，且回显规范化后的日期
        let ok = anima_perception_stats(handle.clone(), Some("2026-09-14".into()))
            .await
            .expect("合法日应通过");
        assert_eq!(ok.day, "2026-09-14");
        assert_eq!(ok.total, 0);
        let today = anima_perception_stats(handle, None)
            .await
            .expect("缺省应取今天");
        assert_eq!(today.day, store::day_key(store::now_epoch()));
    }

    // ── ⑤ limit 钳制 ────────────────────────────────────────────────────

    #[test]
    fn test_limit_is_clamped() {
        assert_eq!(clamp_decision_limit(None), 50, "缺省 50");
        assert_eq!(clamp_decision_limit(Some(0)), 1, "0 上钳到 1");
        assert_eq!(clamp_decision_limit(Some(9999)), 200, "超限下钳到 200");
        assert_eq!(clamp_decision_limit(Some(1)), 1);
        assert_eq!(clamp_decision_limit(Some(200)), 200);
        assert_eq!(clamp_decision_limit(Some(17)), 17, "区间内原样");
    }

    // ── ⑥ 真实链路：三个命令 ─────────────────────────────────────────────

    /// 延迟关怀池：过期项不出现；字段直通 IPC 面。
    #[tokio::test]
    async fn test_chain_deferred_care_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = build_state(&dir);
        let now = store::now_epoch();
        {
            let guard = state.conn.lock();
            store::insert_deferred(&guard, &deferred("live", 0.9, now - 10, now + 3600))
                .expect("insert live");
            store::insert_deferred(&guard, &deferred("gone", 0.99, now - 100, now - 1))
                .expect("insert expired");
        }
        let handle = build_app(state);

        let items = anima_deferred_care_list(handle).await.expect("list");
        assert_eq!(items.len(), 1, "过期素材不得出现在只读视图里");
        assert_eq!(items[0].id, "live");
        assert_eq!(items[0].kind, "long_work_session");
    }

    /// 决策审计：最新在前 + `consumed_at` 反映真实投递（已投递 Some / 未投递 None）。
    #[tokio::test]
    async fn test_chain_care_decisions_reports_consumed_at() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = build_state(&dir);
        let now = store::now_epoch();
        {
            let guard = state.conn.lock();
            store::insert_decision(&guard, &decision("old", now - 60, Some("cooldown")))
                .expect("insert old");
            store::insert_decision(&guard, &decision("new", now, None)).expect("insert new");
            store::mark_decision_consumed(&guard, "old", now - 30).expect("mark consumed");
        }
        let handle = build_app(state);

        let items = anima_care_decisions(handle, None).await.expect("decisions");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "new", "最新在前");
        assert_eq!(items[0].consumed_at, None, "未投递必须是 None（非 0）");
        assert_eq!(items[0].gate, None);
        assert_eq!(items[1].id, "old");
        assert_eq!(items[1].consumed_at, Some(now - 30), "投递时刻来自库");
        assert_eq!(items[1].gate.as_deref(), Some("cooldown"));
        // 空库不报错
        let dir2 = tempfile::tempdir().expect("tempdir");
        let empty = anima_care_decisions(build_app(build_state(&dir2)), Some(10))
            .await
            .expect("empty");
        assert!(empty.is_empty());
    }

    /// 统计：分档计数来自本日行，`total` 与分档同源一致；跨日不串。
    #[tokio::test]
    async fn test_chain_perception_stats_counts_today_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = build_state(&dir);
        let now = store::now_epoch();
        let day = store::day_key(now);
        {
            let guard = state.conn.lock();
            store::insert_stats_batch(
                &guard,
                &[
                    stat(now, "ignore"),
                    stat(now + 1, "ignore"),
                    stat(now + 2, "care_llm_queue"),
                ],
            )
            .expect("insert stats");
            // 昨日一行：不得混进今日统计
            store::insert_stats_batch(&guard, &[stat(now - 3 * 86_400, "ignore")])
                .expect("insert yesterday");
        }
        let handle = build_app(state);

        let today = anima_perception_stats(handle, Some(day.clone()))
            .await
            .expect("stats");
        assert_eq!(today.day, day);
        assert_eq!(today.total, 3, "只数本日");
        assert_eq!(
            today.total,
            today.by_route.iter().map(|r| r.count).sum::<i64>()
        );
        let ignore = today
            .by_route
            .iter()
            .find(|r| r.route == "ignore")
            .expect("ignore 档必须在（被忽略的事件也要被统计）");
        assert_eq!(ignore.count, 2);
        assert_eq!(today.by_route.len(), 2);
    }

    /// 未初始化（state 缺失）→ 明确错误，而不是空数组（空数组会被 UI 渲染成"没有数据"）
    #[tokio::test]
    async fn test_missing_state_is_error_not_empty() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        assert!(anima_deferred_care_list(handle.clone()).await.is_err());
        assert!(anima_care_decisions(handle.clone(), None).await.is_err());
        assert!(anima_perception_stats(handle, None).await.is_err());
    }

    /// `consumed_at_map`：空 id 列表不发查询；只回已投递的那些。
    #[test]
    fn test_consumed_at_map_is_point_lookup() {
        let conn = mem_conn();
        store::insert_decision(&conn, &decision("a", 1, None)).expect("insert a");
        store::insert_decision(&conn, &decision("b", 2, None)).expect("insert b");
        store::mark_decision_consumed(&conn, "b", 42).expect("mark b");

        assert!(consumed_at_map(&conn, &[]).expect("empty").is_empty());
        let map = consumed_at_map(&conn, &["a".to_string(), "b".to_string()]).expect("lookup");
        assert_eq!(map.get("b").copied(), Some(42));
        assert!(!map.contains_key("a"), "未投递的不进映射");
        // 不存在的 id 静默缺席（不报错：审计列表里可能有已被清理的行）
        let none = consumed_at_map(&conn, &["ghost".to_string()]).expect("ghost");
        assert!(none.is_empty());
    }
}
