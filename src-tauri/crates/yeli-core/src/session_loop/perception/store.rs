// L3 Agent 核心层 — 感知关怀的持久化层（anima v14 五表的 CRUD）
//
// 职责：把感知关怀系统的三类状态落进 anima 库——感知统计、决策审计、延迟关怀池、
//       后台 LLM 预算。**只做 SQL，不做判定**：没有 Tauri、没有 Win32、
//       没有 async、不读配置；所有函数吃 `&Connection`，因此可在内存库上完整测试。
//
// 为什么落 anima 库而不是另开一个库（设计定稿 §21 决策 2）：
//   `memory_erase` / `restore` / `history` / `export` / 备份 / 「一键清除所有数据」
//   都已覆盖 `anima_*` 前缀。新表纳入同一体系，用户主权与数据可迁性零额外成本。
//   ⚠️ 两个**硬编码清单**必须在新增表时同步：`repository::clear_all`（清除）与
//   `backup.rs`（导出）。`clear_all` 已于 v14 一并覆盖；导出见 PR-13。
//
// 时间口径：所有 `day` 列都是**本地自然日**字符串 `"YYYY-MM-DD"`（与 `anima_dream_budget`
//   同格式）。**不用 UTC 日**：对 UTC+8 用户，UTC 日会把凌晨 0–8 点的活动算进前一天，
//   于是"今日预算"在每天上午错位重置——而预算错位意味着要么白烧钱、要么功能静默失效。
//
// 保留策略：统计 90 天（标定脚本要 30 天样本，留三倍余量）、审计 30 天、
//   池类按 `expires_at` 滚动淘汰。清理函数是**显式调用**的（不在这里起定时器）——
//   本层不持有时钟也不持有后台任务，调用时机由采样线程决定。
//
// 规则：R12（非测试代码无 unwrap/expect/panic）、R20（禁裸 serde_json::Value 传参）、
//       R24/R25（版本化迁移，表由 db.rs 的 migrate_v14 创建）、R26（DB 操作不在主线程——
//       调用方负责放进 spawn_blocking）、R73（文件头注释）

use rusqlite::{params, Connection};

use crate::anima::db::with_immediate_tx;
use crate::session_loop::perception::scores::Scores;

// ── 保留策略与容量上限 ───────────────────────────────────────────────────

/// 感知统计保留天数。标定脚本用 30 天样本，留三倍余量；
/// 再长没有意义——统计的价值在"最近的行为分布"，而人的习惯会变。
pub const STATS_RETENTION_DAYS: i64 = 90;

/// 决策审计保留天数。审计是"我为什么这么判"的可追溯窗口，一个月足够复盘。
pub const DECISIONS_RETENTION_DAYS: i64 = 30;

/// 延迟关怀池上限（设计定稿 §八：常驻内存与库都 ≤ 50 条）。
/// 池是"素材"不是"档案"——满了先淘汰**最近最少用**的（见 `list_active_deferred` 的排序）。
pub const DEFERRED_CAP: i64 = 50;

/// 后台 LLM 预算的 scope 名（与 dreamer 的预算分账，互不吃额度）。
pub const LLM_BUDGET_SCOPE_CARE: &str = "perception_care";

// ── 时间口径 ─────────────────────────────────────────────────────────────

/// epoch 秒 → 本地自然日 `"YYYY-MM-DD"`。
///
/// 取不到本地时间（时区库异常）时回退为按 UTC 日切分——**宁可错切一天也不能丢记录**：
/// 统计缺行会让标定样本变少，而丢行会让"总额度"算少（可能超支）。回退路径会写一次
/// `warn` 以便发现，但不阻断。
pub fn day_key(ts: i64) -> String {
    use chrono::TimeZone as _;
    match chrono::Local.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d").to_string(),
        None => {
            tracing::warn!(
                target = "Perception",
                "本地时间不可用（ts={ts}），统计按 UTC 日切分"
            );
            chrono::Utc
                .timestamp_opt(ts, 0)
                .single()
                .map(|dt| dt.format("%Y-%m-%d").to_string())
                .unwrap_or_else(|| "1970-01-01".to_string())
        }
    }
}

/// 当前 epoch 秒。本层不持有时钟，但调用方（采样线程/测试）需要一个统一的取法，
/// 故在此提供一个——**不缓存、每次真取**，避免长期运行后时钟偏移累积。
/// 实现统一走 `runtime::history::now_secs`（全 crate 唯一时钟取法）。
pub fn now_epoch() -> i64 {
    crate::runtime::history::now_secs()
}

// ═══════════════════════════════════════════════════════════════════════════
// 一、感知统计（shadow scoring 的**唯一**数据源）
// ═══════════════════════════════════════════════════════════════════════════

/// 一行感知统计。
///
/// ★ `scores` 复用 `scores::Scores` 而不是把八个维度摊成八个字段：维度集合只有
///   一处定义，加/改维度时不会出现"表改了、结构体没改"的静默错位。
///   `None` 表示该事件**未经过评分**（如纯门禁拒绝）——与"评出来是 0 分"是两回事。
#[derive(Clone, Debug, PartialEq)]
pub struct StatRow {
    pub ts: i64,
    /// 事件种类（如 `"activity_end"` / `"rule_hit"` / `"gate_deny"`）
    pub kind: String,
    /// 触发规则 id（无则 None）
    pub rule: Option<String>,
    /// 应用类别（`AppCategory` 的线格式；无则 None）
    pub category: Option<String>,
    /// 五维 + 饱和度 + NEVA
    pub scores: Option<Scores>,
    /// 四档分流结果（`scores::Route::as_str()`）
    pub route: String,
    /// 被门拦下时的原因短码（`gate::DenyReason::code()`）
    pub deny_reason: Option<String>,
}

/// 批量写入统计（单事务）。
///
/// **必须批量**：设计定稿 §八.1 的 DB 写预算（≤ 1 次/5min 或每 20 条）只有在
/// 攒批时才能满足；逐条 `execute` 会把 WAL 写放大到不可接受。
pub fn insert_stats_batch(conn: &Connection, rows: &[StatRow]) -> Result<usize, rusqlite::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    with_immediate_tx(conn, |tx| {
        let mut stmt = tx.prepare_cached(
            "INSERT INTO anima_perception_stats
                (day, ts, kind, rule, category, importance, novelty, duration,
                 relevance, user_state, satiety, care_score, neva, route, deny_reason)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        )?;
        let mut n = 0usize;
        for r in rows {
            let s = r.scores;
            stmt.execute(params![
                day_key(r.ts),
                r.ts,
                r.kind,
                r.rule,
                r.category,
                s.map(|v| v.importance),
                s.map(|v| v.novelty),
                s.map(|v| v.duration),
                s.map(|v| v.relevance),
                s.map(|v| v.user_state),
                s.map(|v| v.satiety),
                s.map(|v| v.care),
                s.and_then(|v| v.neva),
                r.route,
                r.deny_reason,
            ])?;
            n += 1;
        }
        Ok(n)
    })
}

/// 某本地日的全部统计（标定脚本 / 导出用；按时间升序）。
pub fn list_stats_by_day(conn: &Connection, day: &str) -> Result<Vec<StatRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT ts, kind, rule, category, importance, novelty, duration, relevance,
                user_state, satiety, care_score, neva, route, deny_reason
           FROM anima_perception_stats WHERE day = ?1 ORDER BY ts ASC, id ASC",
    )?;
    let rows = stmt.query_map(params![day], |row| {
        Ok(StatRow {
            ts: row.get(0)?,
            kind: row.get(1)?,
            rule: row.get(2)?,
            category: row.get(3)?,
            scores: scores_from_row(row, 4)?,
            route: row.get(12)?,
            deny_reason: row.get(13)?,
        })
    })?;
    rows.collect()
}

/// 各地区/分档的计数（统计面板用）：`(route, count)` 按 count 降序。
pub fn stats_route_counts(
    conn: &Connection,
    day: &str,
) -> Result<Vec<(String, i64)>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT route, COUNT(*) FROM anima_perception_stats
           WHERE day = ?1 GROUP BY route ORDER BY COUNT(*) DESC",
    )?;
    let rows = stmt.query_map(params![day], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

/// 删除早于 `before_day`（含）的统计。返回删除行数。
pub fn purge_stats_before(conn: &Connection, before_day: &str) -> Result<usize, rusqlite::Error> {
    conn.execute(
        "DELETE FROM anima_perception_stats WHERE day <= ?1",
        params![before_day],
    )
}

/// 由 `scores` 的八个值重建 `Scores`（全 NULL → `None`）。
fn scores_from_row(
    row: &rusqlite::Row<'_>,
    base: usize,
) -> Result<Option<Scores>, rusqlite::Error> {
    let importance: Option<f32> = row.get(base)?;
    let novelty: Option<f32> = row.get(base + 1)?;
    let duration: Option<f32> = row.get(base + 2)?;
    let relevance: Option<f32> = row.get(base + 3)?;
    let user_state: Option<f32> = row.get(base + 4)?;
    let satiety: Option<f32> = row.get(base + 5)?;
    let care: Option<f32> = row.get(base + 6)?;
    let neva: Option<f32> = row.get(base + 7)?;
    // care_score 是"是否算过分"的判据：它为 NULL 就没有分可谈
    let Some(care) = care else {
        return Ok(None);
    };
    Ok(Some(Scores {
        care,
        importance: importance.unwrap_or(0.0),
        novelty: novelty.unwrap_or(0.0),
        duration: duration.unwrap_or(0.0),
        relevance: relevance.unwrap_or(0.0),
        user_state: user_state.unwrap_or(0.0),
        satiety: satiety.unwrap_or(0.0),
        neva,
    }))
}

// ═══════════════════════════════════════════════════════════════════════════
// 二、决策审计
// ═══════════════════════════════════════════════════════════════════════════

/// 一条关怀决策审计。
///
/// ★ **不含窗口标题**（`reason` 由 care.rs 的 prompt 契约约束，本层不做启发式剥离）。
#[derive(Clone, Debug, PartialEq)]
pub struct DecisionRow {
    pub id: String,
    pub reason: String,
    pub care_level: f32,
    pub memory: String,
    pub interaction: String,
    pub timing: String,
    pub confidence: f32,
    /// 五维分值的 JSON（审计要能回答"当时为什么这么判"）
    pub scores_json: String,
    /// gate 的裁决短码（`None` = 尚未过门）
    pub gate: Option<String>,
    pub created_at: i64,
}

pub fn insert_decision(conn: &Connection, d: &DecisionRow) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO anima_care_decisions
            (id, reason, care_level, memory, interaction, timing, confidence, scores, gate,
             created_at, consumed_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,NULL)",
        params![
            d.id,
            d.reason,
            d.care_level,
            d.memory,
            d.interaction,
            d.timing,
            d.confidence,
            d.scores_json,
            d.gate,
            d.created_at,
        ],
    )?;
    Ok(())
}

/// 最近 N 条决策（最新在前；审计视图用）。
pub fn list_decisions(conn: &Connection, limit: i64) -> Result<Vec<DecisionRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT id, reason, care_level, memory, interaction, timing, confidence, scores, gate, created_at
           FROM anima_care_decisions ORDER BY created_at DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit], |row| {
        Ok(DecisionRow {
            id: row.get(0)?,
            reason: row.get(1)?,
            care_level: row.get(2)?,
            memory: row.get(3)?,
            interaction: row.get(4)?,
            timing: row.get(5)?,
            confidence: row.get(6)?,
            scores_json: row.get(7)?,
            gate: row.get(8)?,
            created_at: row.get(9)?,
        })
    })?;
    rows.collect()
}

/// 标记决策已被消费（投递过或已注入对话）——幂等。
pub fn mark_decision_consumed(
    conn: &Connection,
    id: &str,
    now: i64,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE anima_care_decisions SET consumed_at = ?1 WHERE id = ?2 AND consumed_at IS NULL",
        params![now, id],
    )?;
    Ok(())
}

pub fn purge_decisions_before(conn: &Connection, before_ts: i64) -> Result<usize, rusqlite::Error> {
    conn.execute(
        "DELETE FROM anima_care_decisions WHERE created_at < ?1",
        params![before_ts],
    )
}

// ═══════════════════════════════════════════════════════════════════════════
// 三、延迟关怀池
// ═══════════════════════════════════════════════════════════════════════════

/// 池内素材。`payload` 是自然语言内容（**由上游保证不含窗口标题**）。
#[derive(Clone, Debug, PartialEq)]
pub struct DeferredRow {
    pub id: String,
    pub kind: String,
    pub payload: String,
    pub importance: f32,
    pub created_at: i64,
    pub expires_at: i64,
    /// 偏好的投递形态 JSON（如 `["idle","next_conversation"]`）
    pub preferred: String,
}

/// 入池。**超额时先淘汰**（不是拒绝入池）——新的素材比旧的更贴近当下。
pub fn insert_deferred(conn: &Connection, d: &DeferredRow) -> Result<(), rusqlite::Error> {
    with_immediate_tx(conn, |tx| {
        tx.execute(
            "INSERT INTO anima_deferred_care
                (id, kind, payload, importance, created_at, expires_at, preferred, consumed_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,NULL)",
            params![
                d.id,
                d.kind,
                d.payload,
                d.importance,
                d.created_at,
                d.expires_at,
                d.preferred
            ],
        )?;
        // 超额淘汰：按 importance 升序、created_at 升序删到上限以内
        //（先丢"最不重要且最旧"的，与 `list_active_deferred` 的取出顺序互为镜像）
        tx.execute(
            "DELETE FROM anima_deferred_care WHERE consumed_at IS NULL AND id IN (
                 SELECT id FROM anima_deferred_care WHERE consumed_at IS NULL
                  ORDER BY importance ASC, created_at ASC
                  LIMIT MAX(0, (SELECT COUNT(*) FROM anima_deferred_care
                                  WHERE consumed_at IS NULL) - ?1))",
            params![DEFERRED_CAP],
        )?;
        Ok(())
    })
}

/// 未消费且未过期的素材，按「越重要越靠前、同重要度越新越靠前」。
///
/// ★ 过期项**不返回**（也由 `purge_expired_deferred` 物理清除）：设计定稿 §四.6
/// 的「过期优先于投递」——过期的关怀比不说更糟（"你昨天写了很久"）。
pub fn list_active_deferred(
    conn: &Connection,
    now: i64,
) -> Result<Vec<DeferredRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT id, kind, payload, importance, created_at, expires_at, preferred
           FROM anima_deferred_care
          WHERE consumed_at IS NULL AND expires_at > ?1
          ORDER BY importance DESC, created_at DESC",
    )?;
    let rows = stmt.query_map(params![now], |row| {
        Ok(DeferredRow {
            id: row.get(0)?,
            kind: row.get(1)?,
            payload: row.get(2)?,
            importance: row.get(3)?,
            created_at: row.get(4)?,
            expires_at: row.get(5)?,
            preferred: row.get(6)?,
        })
    })?;
    rows.collect()
}

/// 标记已消费（幂等）。**不物理删除**：留痕才能回答"这条为什么没再出现"。
pub fn consume_deferred(conn: &Connection, id: &str, now: i64) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE anima_deferred_care SET consumed_at = ?1 WHERE id = ?2 AND consumed_at IS NULL",
        params![now, id],
    )?;
    Ok(())
}

/// 物理清除过期项。返回删除行数。
pub fn purge_expired_deferred(conn: &Connection, now: i64) -> Result<usize, rusqlite::Error> {
    conn.execute(
        "DELETE FROM anima_deferred_care WHERE expires_at <= ?1",
        params![now],
    )
}

// 四、记忆候选池已删除（2026-12-01）：生产零写者，表与函数见提交历史。

// ═══════════════════════════════════════════════════════════════════════════
// 五、后台 LLM 预算
// ═══════════════════════════════════════════════════════════════════════════

/// 某 scope 某日的用量：`(calls, tokens_used, last_call_at)`。`None` = 今日还没调用过。
pub fn get_llm_budget(
    conn: &Connection,
    scope: &str,
    day: &str,
) -> Result<Option<(i64, i64, Option<i64>)>, rusqlite::Error> {
    conn.query_row(
        "SELECT calls, tokens_used, last_call_at FROM anima_llm_budget
          WHERE scope = ?1 AND day = ?2",
        params![scope, day],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .map(Some)
    .or_else(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        other => Err(other),
    })
}

/// 记账（累加）。**成败都要记**：失败的调用同样消耗了时间与（可能的）配额，
/// 不记会让"预算用尽"永远不触发，于是失败时反复重试直到把额度吃光。
pub fn bump_llm_budget(
    conn: &Connection,
    scope: &str,
    day: &str,
    tokens: i64,
    now: i64,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO anima_llm_budget (scope, day, calls, tokens_used, last_call_at)
         VALUES (?1, ?2, 1, ?3, ?4)
         ON CONFLICT(scope, day) DO UPDATE SET
            calls = calls + 1,
            tokens_used = tokens_used + ?3,
            last_call_at = ?4",
        params![scope, day, tokens, now],
    )?;
    Ok(())
}

/// 今日该 scope 是否还在预算内。判据集中在**一处**，避免调用方各自比较。
///
/// ★ 今日无记录时按 `calls = 0` 参与比较，**不是**直接放行：`max_calls_per_day = 0`
///   是有意义的值（紧急刹车 = 不许调用），而"无记录"必须与"已用 0 次"同义。
///   直接 `None => Ok(true)` 会让 0 变成"不限量"——语义正好反过来，且这个错误
///   只在"设了 0 且今天还没调用过"时显形（最该生效的那一刻失效）。
pub fn llm_budget_allows(
    conn: &Connection,
    scope: &str,
    now: i64,
    max_calls_per_day: i64,
) -> Result<bool, rusqlite::Error> {
    let day = day_key(now);
    let calls = get_llm_budget(conn, scope, &day)?
        .map(|(c, _, _)| c)
        .unwrap_or(0);
    Ok(calls < max_calls_per_day)
}

/// 本地日的 epoch 区间 `[起, 止)`。
///
/// 用**本地日边界**而不是 `now - 86400`：夏令时切换的那一天是 23 或 25 小时长，
/// 用固定 86400 会把边界算错一小时——而这一小时恰好落在"凌晨"附近，正是日限频
/// 与预算最敏感的时段。取不到本地时间时回退固定 86400（宁可边界差一小时，
/// 不能让预算查询整段失败）。
pub fn day_bounds(now: i64) -> (i64, i64) {
    use chrono::{Local, NaiveTime, TimeZone as _};
    let fallback = || {
        (
            now - now.rem_euclid(86_400),
            now - now.rem_euclid(86_400) + 86_400,
        )
    };
    let Some(dt) = Local.timestamp_opt(now, 0).single() else {
        return fallback();
    };
    let date = dt.date_naive();
    let midnight = NaiveTime::from_hms_opt(0, 0, 0).unwrap_or_default();
    // `earliest()`：夏令时"跳过"的那个午夜不存在时取第一个合法时刻
    let start = date
        .and_time(midnight)
        .and_local_timezone(Local)
        .earliest()
        .or_else(|| date.and_time(midnight).and_local_timezone(Local).latest());
    let next_midnight = date.succ_opt().map(|d| d.and_time(midnight));
    let end = next_midnight.and_then(|naive| {
        naive
            .and_local_timezone(Local)
            .earliest()
            .or_else(|| naive.and_local_timezone(Local).latest())
    });
    match (start, end) {
        (Some(s), Some(e)) => (s.timestamp(), e.timestamp()),
        _ => fallback(),
    }
}

/// 今日**已投递**的关怀交互数（satiety 的分子）。
///
/// 判据是 `consumed_at`（真的投出去/注入过），不是 `created_at`（决策产生）——
/// 饱和度回答的是"今天已经打扰过几次"，而产生了决策却被门拦下的那些**没有打扰任何人**。
/// 把它算进去会让系统"因为说得多而更不想说"，方向就反了（越拦越沉默）。
///
/// ⚠️ 口径边界：这里只数**关怀通道**（LLM 决策）的投递。存量 6 条规则的轻气泡
/// 有自己的 per-rule 日限（`FOCUS_MAX_PER_DAY` 等），不并入本计数——两套节流
/// 各管一段，合并会让"调规则日限"意外改动全局预算的语义。
pub fn delivered_today(conn: &Connection, now: i64) -> Result<i64, rusqlite::Error> {
    let (start, end) = day_bounds(now);
    conn.query_row(
        "SELECT COUNT(*) FROM anima_care_decisions
          WHERE consumed_at IS NOT NULL AND consumed_at >= ?1 AND consumed_at < ?2",
        params![start, end],
        |row| row.get(0),
    )
}

/// 惊奇度所需的两个计数：`(该 (category, rule) 的命中数, 全部事件数)`，
/// 统计窗口为 `since_day`（含）起的本地日。
///
/// `category` 为 `None` 时按 `category IS NULL` 计（与 `scores::novelty` 的入参对应）。
pub fn novelty_counts(
    conn: &Connection,
    since_day: &str,
    category: Option<&str>,
    rule: Option<&str>,
) -> Result<(u64, u64), rusqlite::Error> {
    // 总数：窗口内全部事件
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM anima_perception_stats WHERE day >= ?1",
        params![since_day],
        |row| row.get(0),
    )?;
    // 命中数：同 (category, rule)。NULL 比较必须用 IS，不能写 = NULL（恒假）
    let hits: i64 = match (category, rule) {
        (Some(c), Some(r)) => conn.query_row(
            "SELECT COUNT(*) FROM anima_perception_stats
              WHERE day >= ?1 AND category = ?2 AND rule = ?3",
            params![since_day, c, r],
            |row| row.get(0),
        )?,
        (Some(c), None) => conn.query_row(
            "SELECT COUNT(*) FROM anima_perception_stats
              WHERE day >= ?1 AND category = ?2 AND rule IS NULL",
            params![since_day, c],
            |row| row.get(0),
        )?,
        (None, Some(r)) => conn.query_row(
            "SELECT COUNT(*) FROM anima_perception_stats
              WHERE day >= ?1 AND category IS NULL AND rule = ?2",
            params![since_day, r],
            |row| row.get(0),
        )?,
        (None, None) => conn.query_row(
            "SELECT COUNT(*) FROM anima_perception_stats
              WHERE day >= ?1 AND category IS NULL AND rule IS NULL",
            params![since_day],
            |row| row.get(0),
        )?,
    };
    Ok((hits.max(0) as u64, total.max(0) as u64))
}

/// 惊奇度窗口的起始本地日（近 7 日）。
pub fn novelty_since_day(now: i64) -> String {
    day_key(now - 7 * 86_400)
}

/// 全部统计（不按日切）。导出用——导出是"把库搬走"，不该按当天切。
pub fn list_all_stats(conn: &Connection) -> Result<Vec<StatRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT ts, kind, rule, category, importance, novelty, duration, relevance,
                user_state, satiety, care_score, neva, route, deny_reason
           FROM anima_perception_stats ORDER BY ts ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(StatRow {
            ts: row.get(0)?,
            kind: row.get(1)?,
            rule: row.get(2)?,
            category: row.get(3)?,
            scores: scores_from_row(row, 4)?,
            route: row.get(12)?,
            deny_reason: row.get(13)?,
        })
    })?;
    rows.collect()
}

/// 全部决策审计（不分页、不按时间切）。导出用。
pub fn list_all_decisions(conn: &Connection) -> Result<Vec<DecisionRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT id, reason, care_level, memory, interaction, timing, confidence, scores, gate, created_at
           FROM anima_care_decisions ORDER BY created_at ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(DecisionRow {
            id: row.get(0)?,
            reason: row.get(1)?,
            care_level: row.get(2)?,
            memory: row.get(3)?,
            interaction: row.get(4)?,
            timing: row.get(5)?,
            confidence: row.get(6)?,
            scores_json: row.get(7)?,
            gate: row.get(8)?,
            created_at: row.get(9)?,
        })
    })?;
    rows.collect()
}

/// 备份导出用的关怀数据快照（**一次锁内取全**——分次加锁会让各部分来自不同时刻，
/// 那样的"备份"无法作为一致的回放依据）。
#[derive(Debug, Default)]
pub struct CareExport {
    /// 未消费且未过期的素材（过期的没有导出价值：它的语义就是"到点作废"）
    pub deferred: Vec<DeferredRow>,
    /// 全部决策审计（审计的价值在完整）
    pub decisions: Vec<DecisionRow>,
    /// 全部统计（标定脚本的输入）
    pub stats: Vec<StatRow>,
}

/// 见 [`CareExport`]。
pub fn export_snapshot(conn: &Connection, now: i64) -> Result<CareExport, rusqlite::Error> {
    Ok(CareExport {
        deferred: list_active_deferred(conn, now)?,
        decisions: list_all_decisions(conn)?,
        stats: list_all_stats(conn)?,
    })
}

// ═══════════════════════════════════════════════════════════════════════════
// 六、关怀事件队列（事务性发件箱）
// ═══════════════════════════════════════════════════════════════════════════

/// 同一条事件的最大尝试次数。到上限即丢弃——**毒丸保护**：
/// 某条事件若反复让处理失败（或进程反复在它上面崩），没有这道闸就会每次启动
/// 都卡在同一处，而症状是"关怀系统整个不起作用"（不是"少了一条关怀"）。
pub const CARE_QUEUE_MAX_ATTEMPTS: i64 = 3;

/// 队列深度上限。超过即拒绝入队——宁可丢一次关怀，也不让队列无界增长
/// （无界增长会同时吃掉磁盘与内存，而"DB 写失败"这类故障恰恰会让它只增不减）。
pub const CARE_QUEUE_MAX_DEPTH: i64 = 200;

/// 队列行的陈旧上界（秒）。超过即清掉：一条 24 小时前的事件现在才分析，
/// 得出的关怀早已不是"此刻"的关怀——它的价值随时间归零，留着只占地方。
pub const CARE_QUEUE_STALE_SECS: i64 = 24 * 3600;

/// 队列中的一条待处理事件（`payload` 是 `CareEvent` 的 JSON）。
#[derive(Clone, Debug, PartialEq)]
pub struct QueuedCareEvent {
    pub id: String,
    pub created_at: i64,
    pub attempts: i64,
    pub payload: String,
}

/// 入队（事件先落库，再用 id 唤醒消费者）。
pub fn enqueue_care_event(
    conn: &Connection,
    id: &str,
    created_at: i64,
    payload: &str,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO anima_care_queue (id, created_at, attempts, payload) VALUES (?1, ?2, 0, ?3)",
        params![id, created_at, payload],
    )?;
    Ok(())
}

/// 按到达顺序取待处理事件（FIFO：先发生的事件先被分析）。
pub fn list_pending_care_events(
    conn: &Connection,
    limit: i64,
) -> Result<Vec<QueuedCareEvent>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT id, created_at, attempts, payload FROM anima_care_queue
          ORDER BY created_at ASC, id ASC LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit.max(0)], |row| {
        Ok(QueuedCareEvent {
            id: row.get(0)?,
            created_at: row.get(1)?,
            attempts: row.get(2)?,
            payload: row.get(3)?,
        })
    })?;
    rows.collect()
}

pub fn care_queue_len(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("SELECT COUNT(*) FROM anima_care_queue", [], |row| {
        row.get(0)
    })
}

/// 处理完（或主动丢弃）即删除。返回是否删到了行。
pub fn delete_care_event(conn: &Connection, id: &str) -> Result<bool, rusqlite::Error> {
    Ok(conn.execute("DELETE FROM anima_care_queue WHERE id = ?1", params![id])? > 0)
}

/// 记一次尝试，返回**新的** attempts 值（调用方据此判断是否到毒丸上限）。
pub fn bump_care_event_attempts(conn: &Connection, id: &str) -> Result<i64, rusqlite::Error> {
    conn.execute(
        "UPDATE anima_care_queue SET attempts = attempts + 1 WHERE id = ?1",
        params![id],
    )?;
    conn.query_row(
        "SELECT attempts FROM anima_care_queue WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )
    .or(Ok(0)) // 行已被删（并发路径）→ 视为 0，不报错
}

/// 清掉陈旧队列行。返回删除行数。
pub fn purge_stale_care_events(
    conn: &Connection,
    before_ts: i64,
) -> Result<usize, rusqlite::Error> {
    conn.execute(
        "DELETE FROM anima_care_queue WHERE created_at < ?1",
        params![before_ts],
    )
}

/// 清理早于保留期的统计与审计（采样线程每天调用一次即可）。返回 `(统计, 审计)` 行数。
///
/// **调用方在 `snapshot.rs` 的采样循环里**（按 `day_key` 日切，一天最多一次）。
/// 这句是后加的：函数与它的 3 个单测早就在（本文件里 `purge_old(&conn, now)` 共 3 处），
/// 但曾**没有任何生产调用方** ⇒ 四张表照旧无界增长。退化风险由
/// `test_purge_old_has_a_production_caller` 机械拦住：它扫本模块目录里每个文件的
/// 「生产段」（`#[cfg(test)]` 之前）中的非注释行，只认带模块前缀的调用写法——
/// 本文件的定义行与文档注释都不带那个前缀，因此既不会被自己的文档喂绿，
/// 也不会把"只有测试在调"算成通过。
pub fn purge_old(conn: &Connection, now: i64) -> Result<(usize, usize), rusqlite::Error> {
    let stats_before = day_key(now - STATS_RETENTION_DAYS * 86_400);
    let n_stats = purge_stats_before(conn, &stats_before)?;
    let n_decis = purge_decisions_before(conn, now - DECISIONS_RETENTION_DAYS * 86_400)?;
    let n_deferred = purge_expired_deferred(conn, now)?;
    let n_queue = purge_stale_care_events(conn, now - CARE_QUEUE_STALE_SECS)?;
    tracing::debug!(
        target = "Perception",
        "保留期清理：统计 {n_stats} / 审计 {n_decis} / 过期素材 {n_deferred} / 陈旧队列 {n_queue}"
    );
    Ok((n_stats, n_decis))
}

// ═══════════════════════════════════════════════════════════════════════════
// 测试
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        conn
    }

    fn stat(ts: i64, route: &str) -> StatRow {
        StatRow {
            ts,
            kind: "activity_end".into(),
            rule: Some("long_session_end".into()),
            category: Some("programming".into()),
            scores: Some(Scores {
                care: 0.8,
                importance: 0.85,
                novelty: 0.4,
                duration: 0.99,
                relevance: 1.0,
                user_state: 0.65,
                satiety: 0.0,
                neva: Some(0.3),
            }),
            route: route.into(),
            deny_reason: None,
        }
    }

    #[test]
    fn test_day_key_is_local_yyyy_mm_dd() {
        let d = day_key(1_700_000_000);
        assert_eq!(d.len(), 10, "YYYY-MM-DD: {d}");
        assert_eq!(d.matches('-').count(), 2);
        assert_eq!(&d[4..5], "-");
    }

    /// **统计必须把被 Ignore 的事件也写进去**——它们才是标定权重时最缺的样本。
    /// 这条测试是"统计不是计数器"的锚。
    #[test]
    fn test_stats_batch_records_ignored_events_too() {
        let conn = db();
        let now = 1_700_000_000;
        let n = insert_stats_batch(
            &conn,
            &[
                stat(now, "care_llm_queue"),
                stat(now + 1, "ignore"),
                stat(now + 2, "short_term"),
            ],
        )
        .unwrap();
        assert_eq!(n, 3);
        let day = day_key(now);
        let rows = list_stats_by_day(&conn, &day).unwrap();
        assert_eq!(rows.len(), 3);
        // 被 Ignore 的那条必须在，且分值完整（否则无法标定）
        let ignored = rows
            .iter()
            .find(|r| r.route == "ignore")
            .expect("ignore 行必须落库");
        let s = ignored.scores.expect("分值必须保留");
        assert_eq!(s.care, 0.8);
        assert_eq!(s.importance, 0.85);
        // 分档计数
        let counts = stats_route_counts(&conn, &day).unwrap();
        assert_eq!(counts.len(), 3);
        assert!(counts.iter().all(|(_, c)| *c == 1));
    }

    #[test]
    fn test_stats_row_without_scores_keeps_nulls() {
        let conn = db();
        let now = 1_700_000_000;
        let mut r = stat(now, "gate_deny");
        r.scores = None;
        r.deny_reason = Some("hard_block".into());
        insert_stats_batch(&conn, &[r]).unwrap();
        let rows = list_stats_by_day(&conn, &day_key(now)).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].scores.is_none(), "未评分的事件不得伪造 0 分");
        assert_eq!(rows[0].deny_reason.as_deref(), Some("hard_block"));
    }

    #[test]
    fn test_stats_batch_empty_is_noop() {
        let conn = db();
        assert_eq!(insert_stats_batch(&conn, &[]).unwrap(), 0);
    }

    #[test]
    fn test_purge_stats_before_keeps_recent() {
        let conn = db();
        let old = 1_600_000_000;
        let new = 1_700_000_000;
        insert_stats_batch(&conn, &[stat(old, "ignore"), stat(new, "ignore")]).unwrap();
        let cutoff = day_key(old);
        assert_eq!(
            purge_stats_before(&conn, &cutoff).unwrap(),
            1,
            "只删 <= cutoff 的"
        );
        assert_eq!(list_stats_by_day(&conn, &day_key(new)).unwrap().len(), 1);
    }

    #[test]
    fn test_decision_insert_list_and_consume() {
        let conn = db();
        let d = DecisionRow {
            id: "d1".into(),
            reason: "深夜仍在工作".into(),
            care_level: 0.8,
            memory: "long_term".into(),
            interaction: "later".into(),
            timing: "next_conversation".into(),
            confidence: 0.9,
            scores_json: "{}".into(),
            gate: Some("cooldown".into()),
            created_at: 1_700_000_000,
        };
        insert_decision(&conn, &d).unwrap();
        insert_decision(
            &conn,
            &DecisionRow {
                id: "d2".into(),
                created_at: 1_700_000_100,
                ..d.clone()
            },
        )
        .unwrap();
        let list = list_decisions(&conn, 10).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "d2", "最新在前");
        mark_decision_consumed(&conn, "d1", 1_700_000_200).unwrap();
        mark_decision_consumed(&conn, "d1", 1_700_000_300).unwrap(); // 幂等
        let list = list_decisions(&conn, 10).unwrap();
        let d1 = list.iter().find(|x| x.id == "d1").unwrap();
        assert_eq!(d1.gate.as_deref(), Some("cooldown"));
    }

    fn deferred(id: &str, importance: f32, created: i64, expires: i64) -> DeferredRow {
        DeferredRow {
            id: id.into(),
            kind: "long_work_session".into(),
            payload: "写了很久代码".into(),
            importance,
            created_at: created,
            expires_at: expires,
            preferred: "[]".into(),
        }
    }

    #[test]
    fn test_deferred_active_listing_orders_and_filters() {
        let conn = db();
        let now = 1_700_000_000;
        insert_deferred(&conn, &deferred("a", 0.5, now - 10, now + 1000)).unwrap();
        insert_deferred(&conn, &deferred("b", 0.9, now - 20, now + 1000)).unwrap();
        insert_deferred(&conn, &deferred("c", 0.9, now - 5, now + 1000)).unwrap();
        // 过期项
        insert_deferred(&conn, &deferred("expired", 0.99, now - 100, now - 1)).unwrap();
        let list = list_active_deferred(&conn, now).unwrap();
        let ids: Vec<&str> = list.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["c", "b", "a"],
            "同重要度新的在前；过期的完全不出现"
        );

        // 过期项由 purge 物理清除
        assert_eq!(purge_expired_deferred(&conn, now).unwrap(), 1);
        assert_eq!(list_active_deferred(&conn, now).unwrap().len(), 3);
    }

    #[test]
    fn test_deferred_consume_is_idempotent_and_hides_from_listing() {
        let conn = db();
        let now = 1_700_000_000;
        insert_deferred(&conn, &deferred("a", 0.5, now, now + 1000)).unwrap();
        consume_deferred(&conn, "a", now).unwrap();
        consume_deferred(&conn, "a", now + 1).unwrap(); // 幂等
        assert!(list_active_deferred(&conn, now).unwrap().is_empty());
    }

    #[test]
    fn test_deferred_cap_evicts_least_important_oldest() {
        let conn = db();
        let now = 1_700_000_000;
        // 塞满到上限
        for i in 0..DEFERRED_CAP {
            insert_deferred(
                &conn,
                &deferred(
                    &format!("k{i}"),
                    0.5 + (i as f32) * 0.001,
                    now + i,
                    now + 100_000,
                ),
            )
            .unwrap();
        }
        // 再加一条：应挤掉"最不重要且最旧"的 k0
        insert_deferred(&conn, &deferred("new", 0.99, now + 999, now + 100_000)).unwrap();
        let list = list_active_deferred(&conn, now).unwrap();
        assert_eq!(list.len(), DEFERRED_CAP as usize, "上限必须被维持");
        assert!(list.iter().any(|r| r.id == "new"), "新素材必须进池");
        assert!(
            !list.iter().any(|r| r.id == "k0"),
            "最不重要且最旧的应被淘汰"
        );
    }

    #[test]
    fn test_llm_budget_accumulates_and_gates() {
        let conn = db();
        let now = 1_700_000_000;
        let day = day_key(now);
        assert_eq!(
            get_llm_budget(&conn, LLM_BUDGET_SCOPE_CARE, &day).unwrap(),
            None
        );
        assert!(llm_budget_allows(&conn, LLM_BUDGET_SCOPE_CARE, now, 2).unwrap());

        bump_llm_budget(&conn, LLM_BUDGET_SCOPE_CARE, &day, 120, now).unwrap();
        bump_llm_budget(&conn, LLM_BUDGET_SCOPE_CARE, &day, 80, now + 5).unwrap();
        let (calls, tokens, last) = get_llm_budget(&conn, LLM_BUDGET_SCOPE_CARE, &day)
            .unwrap()
            .expect("应有记录");
        assert_eq!(calls, 2);
        assert_eq!(tokens, 200, "token 累加");
        assert_eq!(last, Some(now + 5), "上次调用时刻被更新");
        assert!(
            !llm_budget_allows(&conn, LLM_BUDGET_SCOPE_CARE, now, 2).unwrap(),
            "达上限即拒"
        );

        // scope 分账：别的 scope 不受影响
        assert!(llm_budget_allows(&conn, "dream", now, 2).unwrap());
        bump_llm_budget(&conn, "dream", &day, 10, now).unwrap();
        let (c, _, _) = get_llm_budget(&conn, "dream", &day).unwrap().unwrap();
        assert_eq!(c, 1);
    }

    #[test]
    fn test_llm_budget_is_per_local_day() {
        let conn = db();
        let now = 1_700_000_000;
        bump_llm_budget(&conn, LLM_BUDGET_SCOPE_CARE, &day_key(now), 10, now).unwrap();
        // 次日（+1 天）应是全新额度
        let tomorrow = now + 86_400;
        assert!(llm_budget_allows(&conn, LLM_BUDGET_SCOPE_CARE, tomorrow, 1).unwrap());
        assert_eq!(
            get_llm_budget(&conn, LLM_BUDGET_SCOPE_CARE, &day_key(tomorrow)).unwrap(),
            None
        );
    }

    /// `purge_old` 必须把三类过期数据都清掉（返回统计与审计的行数）
    #[test]
    fn test_purge_old_clears_all_three_kinds() {
        let conn = db();
        let now = 1_700_000_000;
        let long_ago = now - (STATS_RETENTION_DAYS + 5) * 86_400;
        insert_stats_batch(&conn, &[stat(long_ago, "ignore")]).unwrap();
        insert_decision(
            &conn,
            &DecisionRow {
                id: "old".into(),
                reason: "旧".into(),
                care_level: 0.1,
                memory: "none".into(),
                interaction: "none".into(),
                timing: "never".into(),
                confidence: 0.5,
                scores_json: "{}".into(),
                gate: None,
                created_at: now - (DECISIONS_RETENTION_DAYS + 5) * 86_400,
            },
        )
        .unwrap();
        insert_deferred(&conn, &deferred("exp", 0.5, now - 100, now - 1)).unwrap();

        let (n_stats, n_decis) = purge_old(&conn, now).unwrap();
        assert_eq!((n_stats, n_decis), (1, 1));
        assert!(list_stats_by_day(&conn, &day_key(long_ago))
            .unwrap()
            .is_empty());
        assert!(list_decisions(&conn, 10).unwrap().is_empty());
        assert!(list_active_deferred(&conn, now).unwrap().is_empty());
    }

    #[test]
    fn test_day_bounds_covers_exactly_one_day() {
        let now = 1_700_000_000;
        let (start, end) = day_bounds(now);
        assert!(
            start <= now && now < end,
            "now 必须落在区间内: {start}..{end}"
        );
        // 区间长度是 23~25 小时（夏令时切换日会偏离 24h）
        let hours = (end - start) as f64 / 3600.0;
        assert!(
            (23.0..=25.0).contains(&hours),
            "本地日长度应在 23~25h: {hours}"
        );
        // start 必须是本地零点
        assert_eq!(day_key(start), day_key(now), "区间起点应属同一本地日");
    }

    #[test]
    fn test_novelty_counts_matches_category_and_rule() {
        let conn = db();
        let now = 1_700_000_000;
        let mut a = stat(now, "ignore");
        a.rule = Some("long_session_end".into());
        a.category = Some("programming".into());
        let mut b = stat(now, "short_term");
        b.rule = Some("focus_streak".into());
        b.category = Some("programming".into());
        let mut c = stat(now, "ignore");
        c.rule = Some("long_session_end".into());
        c.category = Some("gaming".into());
        insert_stats_batch(&conn, &[a, b, c]).unwrap();

        let since = novelty_since_day(now);
        // 同 (programming, long_session_end) → 1 命中 / 3 总
        assert_eq!(
            novelty_counts(&conn, &since, Some("programming"), Some("long_session_end")).unwrap(),
            (1, 3)
        );
        // 同 category 不同 rule
        assert_eq!(
            novelty_counts(&conn, &since, Some("programming"), Some("focus_streak")).unwrap(),
            (1, 3)
        );
        // 不存在的组合 → 0 命中但仍能看到总数（scores::novelty 需要 total 才能算 p̂）
        assert_eq!(
            novelty_counts(&conn, &since, Some("media"), Some("x")).unwrap(),
            (0, 3)
        );
        // 窗口之外的日不算
        assert_eq!(
            novelty_counts(
                &conn,
                &day_key(now + 100 * 86_400),
                Some("programming"),
                Some("long_session_end")
            )
            .unwrap(),
            (0, 0)
        );
    }

    /// 饱和度只数**真的投递过**的（`consumed_at` 非空），不数"产生了决策但被拦下"的
    /// ——否则会形成"越拦越沉默"的反向激励。
    #[test]
    fn test_delivered_today_counts_only_consumed() {
        let conn = db();
        let now = 1_700_000_000;
        let mk = |id: &str| DecisionRow {
            id: id.into(),
            reason: "理由".into(),
            care_level: 0.7,
            memory: "short_term".into(),
            interaction: "later".into(),
            timing: "later".into(),
            confidence: 0.8,
            scores_json: "{}".into(),
            gate: None,
            created_at: now,
        };
        insert_decision(&conn, &mk("a")).unwrap();
        insert_decision(&conn, &mk("b")).unwrap();
        insert_decision(&conn, &mk("c")).unwrap();
        assert_eq!(
            delivered_today(&conn, now).unwrap(),
            0,
            "只产生决策不算打扰"
        );
        mark_decision_consumed(&conn, "a", now).unwrap();
        mark_decision_consumed(&conn, "b", now + 60).unwrap();
        assert_eq!(delivered_today(&conn, now).unwrap(), 2);
        // 昨天投递的不算今天
        let tomorrow = now + 86_400;
        assert_eq!(delivered_today(&conn, tomorrow).unwrap(), 0);
    }

    /// 队列按到达顺序（FIFO）取出、深度可查
    #[test]
    fn test_care_queue_is_fifo_with_depth() {
        let conn = db();
        assert_eq!(care_queue_len(&conn).unwrap(), 0);
        for (i, id) in ["a", "b", "c"].iter().enumerate() {
            enqueue_care_event(&conn, id, 1_700_000_000 + i as i64, "{}").unwrap();
        }
        assert_eq!(care_queue_len(&conn).unwrap(), 3);
        let got: Vec<String> = list_pending_care_events(&conn, 10)
            .unwrap()
            .into_iter()
            .map(|q| q.id)
            .collect();
        assert_eq!(got, vec!["a", "b", "c"], "先发生的事件先被分析");
        // limit 生效
        assert_eq!(list_pending_care_events(&conn, 2).unwrap().len(), 2);
    }

    #[test]
    fn test_care_queue_delete_is_idempotent_and_attempts_bump() {
        let conn = db();
        enqueue_care_event(&conn, "x", 1_700_000_000, "{}").unwrap();
        assert_eq!(
            bump_care_event_attempts(&conn, "x").unwrap(),
            1,
            "首次尝试 → 1"
        );
        assert_eq!(bump_care_event_attempts(&conn, "x").unwrap(), 2);
        assert!(delete_care_event(&conn, "x").unwrap(), "删到行 → true");
        assert!(
            !delete_care_event(&conn, "x").unwrap(),
            "重复删除 → false（幂等）"
        );
        // 行已删时 bump 不报错（并发路径：消费者删了、记账线程还在）
        assert_eq!(bump_care_event_attempts(&conn, "x").unwrap(), 0);
    }

    #[test]
    fn test_care_queue_stale_purge() {
        let conn = db();
        let now = 1_700_000_000;
        let cutoff = now - CARE_QUEUE_STALE_SECS;
        // 恰好早于上界（含边界：`< cutoff` 删，等于 cutoff 的保留）
        enqueue_care_event(&conn, "stale", cutoff - 1, "{}").unwrap();
        enqueue_care_event(&conn, "edge", cutoff, "{}").unwrap();
        // 只是"几小时前"的行**不该**被清——24h 内的关怀仍然新鲜
        enqueue_care_event(&conn, "fresh", now - 10_000, "{}").unwrap();
        assert_eq!(
            purge_stale_care_events(&conn, cutoff).unwrap(),
            1,
            "只删早于上界的"
        );
        let ids: Vec<String> = list_pending_care_events(&conn, 10)
            .unwrap()
            .into_iter()
            .map(|q| q.id)
            .collect();
        assert_eq!(ids, vec!["edge", "fresh"], "边界与新鲜行都保留");
    }

    /// `purge_old` 也必须清陈旧队列行（它挂在每日清理上）
    #[test]
    fn test_purge_old_clears_stale_queue() {
        let conn = db();
        let now = 1_700_000_000;
        enqueue_care_event(&conn, "stale", now - CARE_QUEUE_STALE_SECS - 60, "{}").unwrap();
        purge_old(&conn, now).unwrap();
        assert_eq!(care_queue_len(&conn).unwrap(), 0);
    }

    /// 未来日期的统计不得被误删（保留期只删"更早"的）
    #[test]
    fn test_purge_old_keeps_today() {
        let conn = db();
        let now = 1_700_000_000;
        insert_stats_batch(&conn, &[stat(now, "ignore")]).unwrap();
        insert_decision(
            &conn,
            &DecisionRow {
                id: "today".into(),
                reason: "今天".into(),
                care_level: 0.5,
                memory: "short_term".into(),
                interaction: "later".into(),
                timing: "later".into(),
                confidence: 0.6,
                scores_json: "{}".into(),
                gate: None,
                created_at: now,
            },
        )
        .unwrap();
        let (n_stats, n_decis) = purge_old(&conn, now).unwrap();
        assert_eq!((n_stats, n_decis), (0, 0));
        assert_eq!(list_decisions(&conn, 10).unwrap().len(), 1);
    }

    /// 「写了但没人调」的机械闸：`purge_old` 必须有**生产**调用方。
    ///
    /// 这条测试存在的理由就是它曾经真的没通过：TTL 逻辑与本文件 3 个单测都齐了，
    /// 采样线程却没接线 ⇒ `anima_perception_stats` / `anima_care_decisions` /
    /// `anima_memory_candidates` / `anima_care_queue` 照旧无界增长。
    /// 判据用调用点写法（`store::` 前缀 + 函数名 + 左括号）：本文件的定义行没有前缀，
    /// 不会自证；同目录调用方一律带前缀。
    /// 只扫每文件的 `#[cfg(test)]` **之前**那段，且**跳过注释行**——否则"只有测试在调"
    /// 会被当成通过，而本闸的文档里恰好写着那个写法（第一版就是这样自证的，被突变测出）。
    #[test]
    fn test_purge_old_has_a_production_caller() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/session_loop/perception");
        let needle = concat!("store", "::", "purge_old", "(");
        let mut callers: Vec<String> = Vec::new();
        let mut scanned = 0usize;
        for entry in std::fs::read_dir(&dir).expect("感知模块目录应可读") {
            let path = entry.expect("read_dir 条目").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            scanned += 1;
            let src = std::fs::read_to_string(&path).expect("模块源文件应可读");
            let prod = src.split("#[cfg(test)]").next().unwrap_or("");
            let hit = prod.lines().any(|l| {
                let t = l.trim_start();
                // 注释里出现的路径不是调用
                !(t.starts_with("//") || t.starts_with('*')) && t.contains(needle)
            });
            if hit {
                callers.push(
                    path.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                );
            }
        }
        assert!(
            scanned >= 10,
            "只扫到 {scanned} 个文件——路径或模块布局变了，本闸已失去意义"
        );
        assert!(
            !callers.is_empty(),
            "`purge_old` 没有生产调用方（扫了 {scanned} 个文件）：四张感知表的 TTL 又变成写了没接"
        );
    }
}
