//! L3 Agent 核心层 — Anima 记忆星图只读查询（v1.3）
//! 职责: 联想网络可见化查询（keyset 分页 / focal BFS / 页内边 / 双向度 / 统计）
//!        + 激活扩散/图变更事件发射
//! 规则: R4.1.1（禁 embedding 过 IPC，显式 12 列查询）、R4.2.3（serde+ts camelCase 成对）、
//!       R2.5.4（DB 访问 spawn_blocking）、R2.2.3（错误不泄漏，to_payload 复用）、R8.6.4

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use ts_rs::TS;

use crate::anima::commands::{anima_state, log_side_failure, to_payload};
use crate::anima::embedder::Embedder;
use crate::anima::model::MemoryType;
use crate::error::{AppError, ErrorPayload};
use crate::events::{EVENT_ANIMA_GRAPH_ACTIVATION, EVENT_ANIMA_GRAPH_CHANGED};

// ─────────────────────────── 类型（wire 三件套） ───────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, rename_all = "camelCase")]
pub struct GraphQueryRequest {
    /// 焦点记忆 id：Some → BFS 半径查询；None → keyset 全图分页
    pub focal_id: Option<String>,
    /// BFS 半径（1..=4，服务端 clamp）
    pub radius_hops: u8,
    /// keyset 游标（首页为 None）
    pub cursor: Option<GraphCursor>,
    /// 页大小（1..=2000，服务端 clamp，默认 500）
    pub limit: usize,
    /// 边强度下限（0..=1，默认 0.3）
    pub min_strength: f32,
    /// 是否包含已归档记忆（默认 false）
    pub include_archived: bool,
    /// 每节点最多出边数（默认 12）
    pub max_edges_per_node: usize,
}

impl Default for GraphQueryRequest {
    fn default() -> Self {
        Self {
            focal_id: None,
            radius_hops: 2,
            cursor: None,
            limit: 500,
            min_strength: 0.3,
            include_archived: false,
            max_edges_per_node: 12,
        }
    }
}

/// 星图查询配置 — 读取 `anima.starmap.*`（缺失时用下方默认值，与改造前硬编码值一致）。
/// 注: `enabled` / `colorBlindSafe` / `showArchived` 是纯前端展示参数，后端无消费点，
/// 故此处不读取（避免硬造读取点）。仅接有后端语义的三个数值键。
#[derive(Debug, Clone, PartialEq)]
pub struct StarMapConfig {
    /// 分页默认页大小（`page.limit`）——服务端默认；前端显式给定时优先。
    pub page_limit: usize,
    /// 边强度下限默认（`minStrength`）。
    pub min_strength: f32,
    /// 页大小/节点数硬上限（`maxNodes`）——服务端 clamp 上界。
    pub max_nodes: usize,
}

impl Default for StarMapConfig {
    fn default() -> Self {
        // 与改造前 GraphQueryRequest::default() 及 run_query clamp(1,2000) 一致
        Self {
            page_limit: 500,
            min_strength: 0.3,
            max_nodes: 2000,
        }
    }
}

impl StarMapConfig {
    /// 单处真相源：配置键 → 字段映射只在这里。
    pub fn from_config<R: tauri::Runtime>(cm: &crate::config::ConfigManager<R>) -> Self {
        Self {
            page_limit: cm.get::<i64>("anima.starmap.page.limit").unwrap_or(500) as usize,
            min_strength: cm.get::<f64>("anima.starmap.minStrength").unwrap_or(0.3) as f32,
            max_nodes: cm.get::<i64>("anima.starmap.maxNodes").unwrap_or(2000) as usize,
        }
    }

    /// 从 AppHandle 解析（无 ConfigManager 时兜底默认值，不 panic）。
    pub fn resolve<R: tauri::Runtime>(app: &AppHandle<R>) -> Self {
        app.try_state::<crate::config::ConfigManager<R>>()
            .map(|cm| Self::from_config(&cm))
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GraphCursor {
    pub last_id: String,
    #[ts(type = "number")]
    pub last_importance: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GraphDetailRequest {
    pub id: String,
}

/// 星图节点 — ⭐ 显式不含 embedding（防 IPC 体积爆炸，R4.1.1）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String,
    /// 服务端截断 60 字符（显示级摘要，全文走 anima_graph_detail）
    pub content: String,
    #[ts(type = "string")]
    pub memory_type: MemoryType,
    pub valence: f32,
    pub arousal: f32,
    pub importance: f32,
    /// 服务端 `soul::retention` 计算（请求时刻）——**与召回打分同一公式内核**，
    /// 数值与 `soul::retention(&同一条 Memory, now)` 逐位相等（2026-09-23 收敛）。
    pub retention: f32,
    #[ts(type = "number")]
    pub access_count: i64,
    #[ts(type = "number")]
    pub created_at: i64,
    pub is_archived: bool,
    /// 双向度（入+出）
    pub degree: usize,
    pub tags: Vec<String>,
    /// v1.6: experienced / inferred / reported（免疫状态，详情卡展示）
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub fact_kind: Option<String>,
    /// v1.6: 置信度 [0.05, 0.95]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub confidence: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GraphEdge {
    pub from_id: String,
    pub to_id: String,
    pub strength: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GraphPage {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub next_cursor: Option<GraphCursor>,
    /// 节点数达到 limit 被截断（有更多可拉取）
    pub truncated: bool,
    pub total_active: usize,
    #[ts(type = "number")]
    pub earliest_created: i64,
    #[ts(type = "number")]
    pub latest_created: i64,
}

/// 激活扩散来源类型
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum GraphActivationKind {
    Recall,
    Wander,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GraphActivationPayload {
    pub source_ids: Vec<String>,
    pub kind: GraphActivationKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GraphChangedPayload {
    #[ts(type = "number")]
    pub changed_at: i64,
}

// ─────────────────────────── scope 谓词（唯一谓词源） ───────────────────────────

/// 唯一的记忆范围谓词源 — 所有 graph SQL 都必须经此拼接（谓词单一性回归测试兜底）。
/// v1.1 起并入 embedding_model = 当前模型（跨模型比较视为未定义行为）；
/// v1.6 并入 is_revoked = 0（被遗忘权软撤销记忆不得出现在星图）；
/// v2.0 将再并入 subject。
pub fn scope_where(embedding_model: &str, include_archived: bool) -> String {
    // 防御性清洗：model 名以字符串字面量内插进 SQL（当前调用方是封闭枚举
    // EmbedderKind::as_str()，合法值恒安全）；清洗确保未来任何调用方传入用户可控
    // 字符串时也无法用引号/分号/空格逃出字面量（纵深防御）
    let model: String = embedding_model
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
        .collect();
    let archived = if include_archived { "1" } else { "0" };
    format!("is_archived = {archived} AND is_revoked = 0 AND embedding_model = '{model}'")
}

// ─────────────────────────── 事件发射辅助 ───────────────────────────

/// 激活扩散事件（recall/wander 成功路径尾部调用）— 可视化失败不影响主流程
pub fn emit_graph_activation<R: tauri::Runtime>(
    app: &AppHandle<R>,
    source_ids: Vec<String>,
    kind: GraphActivationKind,
) {
    if let Err(e) = app.emit(
        EVENT_ANIMA_GRAPH_ACTIVATION,
        GraphActivationPayload { source_ids, kind },
    ) {
        log_side_failure(app, "emit graph-activation", &e);
    }
}

/// 图变更事件（remember/delete/clear/dream 等写入口成功后调用）
pub fn emit_graph_changed<R: tauri::Runtime>(app: &AppHandle<R>) {
    let changed_at = crate::runtime::history::now_ms();
    if let Err(e) = app.emit(
        EVENT_ANIMA_GRAPH_CHANGED,
        GraphChangedPayload { changed_at },
    ) {
        log_side_failure(app, "emit graph-changed", &e);
    }
}

// ─────────────────────────── 查询实现（同步，供 spawn_blocking） ───────────────────────────

/// SQL-A 列（显式 15 列，⚠️ 不含 embedding — R4.1.1）
/// 列序：0 id, 1 content, 2 memory_type, 3 valence, 4 arousal, 5 importance,
///       6 stability, 7 access_count, 8 created_at, 9 last_accessed,
///       10 is_archived, 11 tags, 12 fact_kind, 13 confidence, 14 base_stability
/// ⚠️ `base_stability`（14）是 `soul::retention` 的衰减基准，**必须查**——它可空（v1.5 之前的行），
/// 回退逻辑在 `soul::effective_stability` 内统一处理。
const NODE_COLS: &str = "id, content, memory_type, valence, arousal, importance, stability,
    access_count, created_at, last_accessed, is_archived, tags, fact_kind, confidence,
    base_stability";

/// 构造 GraphNode（degree 稍后经 SQL-E 回填；fact_kind/confidence 供详情卡免疫状态展示）
fn node_from_row(row: &rusqlite::Row, now: i64) -> rusqlite::Result<GraphNode> {
    let stability: f32 = row.get(6)?;
    let importance: f32 = row.get(5)?;
    let last_accessed: i64 = row.get(9)?;
    let tags_str: String = row.get(11)?;
    let content: String = row.get(1)?;
    let valence: f32 = row.get(3)?;
    let arousal: f32 = row.get(4)?;
    let base_stability: Option<f32> = row.get(14)?;
    Ok(GraphNode {
        id: row.get(0)?,
        content: crate::runtime::history::truncate_str(&content, 60),
        memory_type: MemoryType::parse_kind(&row.get::<_, String>(2)?),
        valence,
        arousal,
        importance,
        retention: retention_of(
            base_stability,
            stability,
            valence,
            arousal,
            importance,
            last_accessed,
            now,
        ),
        access_count: row.get(7)?,
        created_at: row.get(8)?,
        is_archived: row.get::<_, i64>(10)? != 0,
        degree: 0,
        tags: serde_json::from_str(&tags_str).unwrap_or_default(),
        fact_kind: Some(row.get(12)?),
        confidence: Some(row.get(13)?),
    })
}

/// 节点保留度 —— **与 `soul::retention` 同一公式内核**（2026-09-23 收敛，此前是两套）。
///
/// 历史（第二轮裁决 A-6 / §11 登记项，用户本轮授权自行决策后收敛）：本函数曾是**第二份实现**——
/// ① 缺 `emotional_shield`（`1 + arousal×1.5 + |valence|×0.5`）；② 用**疲劳折扣过的**
/// `stability` 而非永不折扣的 `base_stability`。⇒ 同一条记忆在星图 tooltip 的"鲜活度"与
/// 召回打分的"鲜活度"**系统性不一致**，情绪强烈 / 疲劳写入的记忆偏差最大（本用例实测
/// 0.007 vs 0.629）。这与 `memoryColor` 双公式漂移（5 个亮度点）同型，属"同一量两套口径"。
///
/// 现改为直接委托 `soul::retention_from_parts` —— 星图侧**不再持有任何算术**，
/// 与召回侧数值逐位相等（锚：`test_graph_retention_matches_soul_retention`）。
fn retention_of(
    base_stability: Option<f32>,
    stability: f32,
    valence: f32,
    arousal: f32,
    importance: f32,
    last_accessed: i64,
    now: i64,
) -> f32 {
    crate::anima::soul::retention_from_parts(
        base_stability,
        stability,
        valence,
        arousal,
        importance,
        last_accessed,
        now,
    )
}

/// 查询主体 — 无 focal：keyset 种子页；有 focal：BFS 半径 + scope 复查 + 排序截断
fn run_query(
    conn: &rusqlite::Connection,
    embedder: &dyn Embedder,
    req: &GraphQueryRequest,
    cfg: &StarMapConfig,
) -> Result<GraphPage, rusqlite::Error> {
    let now = crate::runtime::history::now_secs();
    let model = embedder.kind().as_str();
    let scope = scope_where(model, req.include_archived);
    let limit = req.limit.clamp(1, cfg.max_nodes);
    let min_strength = req.min_strength.clamp(0.0, 1.0);
    let max_edges = req.max_edges_per_node.max(1);

    // SQL-F 统计（同 scope）
    let (total_active, earliest, latest): (i64, i64, i64) = conn.query_row(
        &format!(
            "SELECT COUNT(*), COALESCE(MIN(created_at), 0), COALESCE(MAX(created_at), 0)
             FROM anima_memories WHERE {scope}"
        ),
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;

    let page_ids: Vec<String> = if let Some(focal) = &req.focal_id {
        bfs_page_ids(
            conn,
            &scope,
            focal,
            req.radius_hops.clamp(1, 4),
            min_strength,
            limit,
        )?
    } else {
        keyset_page_ids(conn, &scope, req.cursor.as_ref(), limit)?
    };
    let truncated = page_ids.len() >= limit;

    // SQL-D 页内边（两端都在本页，strength 降序）
    let mut edges: Vec<GraphEdge> = Vec::new();
    if !page_ids.is_empty() {
        let mut stmt = conn.prepare(&format!(
            "SELECT from_id, to_id, strength FROM anima_associations
             WHERE strength >= ?1 AND from_id IN ({}) AND to_id IN ({})
             ORDER BY strength DESC",
            placeholders(page_ids.len()),
            placeholders(page_ids.len())
        ))?;
        let params: Vec<rusqlite::types::Value> = page_ids
            .iter()
            .map(|id| rusqlite::types::Value::Text(id.clone()))
            .collect();
        let mut full = vec![rusqlite::types::Value::Real(min_strength as f64)];
        full.extend(params.iter().cloned());
        full.extend(params.iter().cloned());
        let rows = stmt.query_map(rusqlite::params_from_iter(full), |r| {
            Ok(GraphEdge {
                from_id: r.get(0)?,
                to_id: r.get(1)?,
                strength: r.get(2)?,
            })
        })?;
        for e in rows {
            edges.push(e?);
        }
    }
    // 每节点出边截断 max_edges_per_node（按 strength 降序已排好）
    let mut per_from: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    edges.retain(|e| {
        let n = per_from.entry(e.from_id.clone()).or_insert(0);
        if *n < max_edges {
            *n += 1;
            true
        } else {
            false
        }
    });

    // 节点详情 + SQL-E 双向度
    let mut nodes: Vec<GraphNode> = Vec::new();
    if !page_ids.is_empty() {
        let mut stmt = conn.prepare(&format!(
            "SELECT {NODE_COLS} FROM anima_memories WHERE id IN ({})",
            placeholders(page_ids.len())
        ))?;
        let params: Vec<rusqlite::types::Value> = page_ids
            .iter()
            .map(|id| rusqlite::types::Value::Text(id.clone()))
            .collect();
        let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| {
            node_from_row(r, now)
        })?;
        // 按 page_ids 顺序重排（IN 查询返回顺序任意，keyset 尾元素必须对应 ORDER BY 末位）
        let mut by_id: std::collections::HashMap<String, GraphNode> =
            std::collections::HashMap::new();
        for n in rows {
            let n = n?;
            by_id.insert(n.id.clone(), n);
        }
        // 双向度
        let mut stmt = conn.prepare(&format!(
            "SELECT nid, COUNT(*) FROM (
                 SELECT to_id AS nid FROM anima_associations WHERE from_id IN ({})
                 UNION ALL
                 SELECT from_id AS nid FROM anima_associations WHERE to_id IN ({})
             ) GROUP BY nid",
            placeholders(page_ids.len()),
            placeholders(page_ids.len())
        ))?;
        let params: Vec<rusqlite::types::Value> = page_ids
            .iter()
            .map(|id| rusqlite::types::Value::Text(id.clone()))
            .collect();
        let mut full = params.clone();
        full.extend(params);
        let rows = stmt.query_map(rusqlite::params_from_iter(full), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut degrees: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for d in rows {
            let (id, deg) = d?;
            degrees.insert(id, deg as usize);
        }
        for n in by_id.values_mut() {
            n.degree = degrees.get(&n.id).copied().unwrap_or(0);
        }
        // 按 page_ids 顺序重建（IN 查询无 ORDER BY，返回顺序任意；
        // keyset 尾元素必须对应 ORDER BY importance DESC, id ASC 的末位）
        nodes = page_ids
            .iter()
            .filter_map(|id| by_id.get(id).cloned())
            .collect();
    }

    // next_cursor：非 focal + 截断时按最后一节点（importance, id）生成
    let next_cursor = if req.focal_id.is_none() && truncated {
        nodes.last().map(|n| GraphCursor {
            last_id: n.id.clone(),
            last_importance: n.importance,
        })
    } else {
        None
    };

    Ok(GraphPage {
        nodes,
        edges,
        next_cursor,
        truncated,
        total_active: total_active as usize,
        earliest_created: earliest,
        latest_created: latest,
    })
}

/// keyset 种子页（SQL-A）— ORDER BY importance DESC, id ASC + 游标
fn keyset_page_ids(
    conn: &rusqlite::Connection,
    scope: &str,
    cursor: Option<&GraphCursor>,
    limit: usize,
) -> Result<Vec<String>, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id FROM anima_memories WHERE {scope}
           AND (?1 IS NULL OR importance < ?2
               OR (importance = ?2 AND id > ?3))
         ORDER BY importance DESC, id ASC LIMIT ?4"
    ))?;
    let (last_imp, last_id): (Option<f32>, Option<&str>) = match cursor {
        Some(c) => (Some(c.last_importance), Some(c.last_id.as_str())),
        None => (None, None),
    };
    let rows = stmt.query_map(
        rusqlite::params![last_id, last_imp, last_id, limit as i64],
        |r| r.get::<_, String>(0),
    )?;
    rows.collect()
}

/// focal BFS（SQL-B 双向 + SQL-C scope 复查）
fn bfs_page_ids(
    conn: &rusqlite::Connection,
    scope: &str,
    focal: &str,
    hops: u8,
    min_strength: f32,
    limit: usize,
) -> Result<Vec<String>, rusqlite::Error> {
    // focal 必须存在于 scope 内，否则空结果
    let focal_ok: bool = conn.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM anima_memories WHERE id = ?1 AND {scope})"),
        rusqlite::params![focal],
        |r| r.get(0),
    )?;
    if !focal_ok {
        return Ok(Vec::new());
    }

    let mut visited: Vec<String> = vec![focal.to_string()];
    let mut frontier: Vec<String> = vec![focal.to_string()];
    for _hop in 0..hops {
        if frontier.is_empty() || visited.len() >= limit {
            break;
        }
        let mut next: Vec<String> = Vec::new();
        for chunk in frontier.chunks(500) {
            let in_place = placeholders(chunk.len());
            // 参数布局：?1=strength，随后 chunk（from_id 侧），随后 chunk（to_id 侧）
            let mut stmt = conn.prepare(&format!(
                "SELECT nid FROM (
                     SELECT to_id AS nid, strength FROM anima_associations WHERE strength >= ?1 AND from_id IN ({in_place})
                     UNION
                     SELECT from_id AS nid, strength FROM anima_associations WHERE strength >= ?1 AND to_id IN ({in_place})
                 )"
            ))?;
            let ids: Vec<rusqlite::types::Value> = chunk
                .iter()
                .map(|id| rusqlite::types::Value::Text(id.clone()))
                .collect();
            let mut params: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Real(min_strength as f64)];
            params.extend(ids.clone());
            params.extend(ids);
            let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| {
                r.get::<_, String>(0)
            })?;
            for id in rows {
                let id = id?;
                if !visited.iter().any(|v| v == &id) {
                    visited.push(id.clone());
                    next.push(id);
                }
            }
        }
        frontier = next;
    }

    // SQL-C：BFS 邻居必须再过 scope 谓词（谓词唯一性）
    let mut page: Vec<String> = Vec::new();
    for chunk in visited.chunks(500) {
        let in_place = placeholders(chunk.len());
        let mut stmt = conn.prepare(&format!(
            "SELECT id FROM anima_memories WHERE id IN ({in_place}) AND {scope}"
        ))?;
        let params: Vec<rusqlite::types::Value> = chunk
            .iter()
            .map(|id| rusqlite::types::Value::Text(id.clone()))
            .collect();
        let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| {
            r.get::<_, String>(0)
        })?;
        for id in rows {
            page.push(id?);
        }
    }
    page.truncate(limit);
    Ok(page)
}

fn placeholders(n: usize) -> String {
    (0..n).map(|_| "?").collect::<Vec<_>>().join(",")
}

/// 单节点详情（anima_graph_detail）— 复用 NODE_COLS 显式列
fn run_detail(
    conn: &rusqlite::Connection,
    embedder: &dyn Embedder,
    id: &str,
) -> Result<GraphNode, rusqlite::Error> {
    let now = crate::runtime::history::now_secs();
    let model = embedder.kind().as_str();
    // 详情需可查任意归档状态（悬停归档节点也应出卡），但软撤销（is_revoked）记忆
    // 不得出卡（被遗忘权，与 scope_where 语义对齐）
    let mut stmt = conn.prepare(&format!(
        "SELECT {NODE_COLS} FROM anima_memories WHERE id = ?1 AND is_revoked = 0 AND embedding_model = '{model}'"
    ))?;
    let mut rows = stmt.query_map(rusqlite::params![id], |r| node_from_row(r, now))?;
    match rows.next() {
        Some(node) => node,
        None => Err(rusqlite::Error::QueryReturnedNoRows),
    }
}

// ─────────────────────────── Tauri 命令 ───────────────────────────

/// 星图查询（只读）— 返回一页节点/边 + 游标
#[tauri::command]
pub async fn anima_graph_query<R: tauri::Runtime>(
    app: AppHandle<R>,
    request: GraphQueryRequest,
) -> Result<GraphPage, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = state.conn.clone();
    let embedder = state.embedder.read().clone();
    // 服务端默认：仅当请求字段等于改造前硬编码默认（前端未显式覆盖）时套用配置，
    // 保证「用户未配置」时行为逐位等于改造前；前端显式值优先。
    let cfg = StarMapConfig::resolve(&app);
    let mut request = request;
    if request.limit == GraphQueryRequest::default().limit {
        request.limit = cfg.page_limit;
    }
    if (request.min_strength - GraphQueryRequest::default().min_strength).abs() < 1e-6 {
        request.min_strength = cfg.min_strength;
    }
    let page = tokio::task::spawn_blocking(move || {
        let c = conn.lock();
        run_query(&c, &embedder, &request, &cfg).map_err(AppError::Db)
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(e.to_string())))?
    .map_err(to_payload)?;
    Ok(page)
}

/// 星图节点详情（只读）— 全文 + 完整元信息
#[tauri::command]
pub async fn anima_graph_detail<R: tauri::Runtime>(
    app: AppHandle<R>,
    request: GraphDetailRequest,
) -> Result<GraphNode, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = state.conn.clone();
    let embedder = state.embedder.read().clone();
    let node = tokio::task::spawn_blocking(move || {
        let c = conn.lock();
        run_detail(&c, &embedder, &request.id).map_err(AppError::Db)
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(e.to_string())))?
    .map_err(to_payload)?;
    Ok(node)
}

// ─────────────────────────── 测试 ───────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anima::db;
    use crate::anima::embedder::{to_blob, HashEmbedder};
    use crate::anima::model::{Memory, MemoryType};

    fn test_conn() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        db::init_tables(&conn).unwrap();
        conn
    }

    fn make_mem(
        id: &str,
        content: &str,
        importance: f32,
        created_at: i64,
        archived: bool,
    ) -> Memory {
        Memory {
            id: id.to_string(),
            content: content.to_string(),
            memory_type: MemoryType::Episodic,
            embedding: vec![0.0; 256],
            embedding_dim: 256,
            embedding_model: "hash".to_string(),
            valence: 0.2,
            arousal: 0.3,
            stability: 1.0,
            importance,
            access_count: 0,
            created_at,
            last_accessed: created_at,
            source: "test".to_string(),
            tags: Vec::new(),
            is_archived: archived,
            base_stability: Some(1.0),
            fatigue_at_write: 0.0,
            fact_kind: "experienced".to_string(),
            confidence: 0.5,
            provenance: "[]".to_string(),
            supersedes_id: None,
            revision: 1,
            is_revoked: false,
            subject: "owner".to_string(),
            relation_id: None,
            expires_at: None,
        }
    }

    fn insert_mem(conn: &rusqlite::Connection, m: &Memory) {
        // `base_stability` 与 `repository::insert` 同口径落列（缺省回退 `stability`）——
        // 它是 `soul::retention` 的衰减基准，星图侧的收敛锚必须能覆盖"两者不相等"的行。
        conn.execute(
            "INSERT INTO anima_memories (id, content, memory_type, embedding, valence, arousal,
                stability, importance, access_count, created_at, last_accessed, source,
                embedding_dim, embedding_model, tags, is_archived, base_stability)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            rusqlite::params![
                m.id,
                m.content,
                m.memory_type.as_str(),
                to_blob(&m.embedding),
                m.valence,
                m.arousal,
                m.stability,
                m.importance,
                m.access_count,
                m.created_at,
                m.last_accessed,
                m.source,
                m.embedding_dim as i64,
                m.embedding_model,
                serde_json::to_string(&m.tags).unwrap_or_default(),
                m.is_archived as i64,
                m.base_stability.unwrap_or(m.stability)
            ],
        )
        .unwrap();
    }

    /// ⭐ **收敛锚（2026-09-23）**：星图保留度与召回保留度必须是**同一个数**。
    ///
    /// 拦截对象：`graph::retention_of` 退回任何"第二份公式"——缺 `emotional_shield`
    /// （`1 + arousal×1.5 + |valence|×0.5`）或改用疲劳折扣后的 `stability`（而非
    /// 永不折扣的 `base_stability`）。变异验证：把 `retention_of` 改回旧式
    /// `stability × (0.5 + importance)`（f64 路径）→ 本测试**变红**。
    ///
    /// **为何 `assert_eq!` 而不是 epsilon**：两侧执行的是**同一条 f32 指令序列**
    /// （`retention_of` 只是 `soul::retention_from_parts` 的纯转发，零算术、零类型转换），
    /// 因此浮点误差恒为 0，不存在需要 epsilon 吸收的噪声。一旦出现差值，必然是
    /// 「公式真的分叉了」——用 epsilon 恰好会掩盖本测试存在的唯一理由
    /// （本项目已有先例：`memoryColor` 双公式漂移 5 个亮度点、参数副本漂移让 golden 假绿）。
    #[test]
    fn test_graph_retention_matches_soul_retention() {
        let now: i64 = 1_700_000_000;
        // (valence, arousal, stability, base_stability, importance, 距今秒数)
        let cases: [(f32, f32, f32, Option<f32>, f32, i64); 5] = [
            // 新鲜记忆
            (0.0, 0.3, 1.0, Some(1.0), 0.5, 0),
            // 平淡旧记忆：情感护盾 ≈ 1.0 —— 两套公式在此处最接近，防"只测这一种就以为安全"
            (0.0, 0.3, 1.0, Some(1.0), 0.5, 30 * 86_400),
            // ⭐ 旧公式偏差最大的场景：高 arousal + 疲劳写入（stability 被折扣、base 未折扣）
            (-0.7, 0.9, 0.5, Some(2.0), 0.7, 3 * 86_400),
            // 强正面高唤醒 + 多轮强化过的 base
            (0.8, 1.0, 0.75, Some(3.0), 0.9, 10 * 86_400),
            // base_stability 缺失（v1.5 之前的行）→ 两侧都必须回退 stability
            (0.3, 0.4, 1.2, None, 0.6, 7 * 86_400),
        ];
        for (valence, arousal, stability, base_stability, importance, age_secs) in cases {
            let mem = Memory {
                valence,
                arousal,
                stability,
                base_stability,
                importance,
                last_accessed: now - age_secs,
                ..make_mem("anchor", "收敛锚", importance, now - age_secs, false)
            };
            let from_memory = crate::anima::soul::retention(&mem, now);
            let from_graph_parts = retention_of(
                base_stability,
                stability,
                valence,
                arousal,
                importance,
                mem.last_accessed,
                now,
            );
            assert_eq!(
                from_graph_parts, from_memory,
                "星图保留度必须与召回保留度逐位相等 \
                 (valence={valence}, arousal={arousal}, stability={stability}, \
                 base={base_stability:?}, importance={importance}, age={age_secs}s)"
            );
        }
    }

    /// ⭐ **端到端锚**：经 DB 列（`NODE_COLS` → `node_from_row`）算出的节点保留度，
    /// 也必须等于 `soul::retention`。下列任一被破坏都会红：
    /// ① `retention_of` 退回旧公式；② `NODE_COLS` 漏查 `base_stability`（索引错位）；
    /// ③ `node_from_row` 的列序写错。
    ///
    /// 场景 = 旧公式偏差最大的那一种：高 arousal + 疲劳写入（`stability` 折扣到 0.5、
    /// `base_stability` 保持 2.0）。旧公式给 ≈0.007，新公式给 ≈0.629。
    #[test]
    fn test_graph_node_retention_matches_soul_retention() {
        let conn = test_conn();
        let now = crate::runtime::history::now_secs();
        let mut m = make_mem("f1", "疲劳写入的高唤醒记忆", 0.7, now - 3 * 86_400, false);
        m.valence = -0.7;
        m.arousal = 0.9;
        m.stability = 0.5; // 写入时疲劳折扣后的值
        m.base_stability = Some(2.0); // 永不折扣的基准
        m.last_accessed = now - 3 * 86_400;
        insert_mem(&conn, &m);

        let emb = hash_embedder();
        let node = run_detail(&conn, &emb, "f1").unwrap();
        let expected = crate::anima::soul::retention(&m, now);
        // **为何这里要 epsilon**：`run_detail` 内部自取 `now`（与上面的 `now` 最多差 1 秒），
        // 无法逐位对齐。1e-3 的容差远大于该抖动（本场景实测 1 秒 ≈ 1.1e-6 的保持率变化），
        // 又远小于旧公式的偏差（0.62 量级）—— 既拦得住回归，也不会偶发假红。
        assert!(
            (node.retention - expected).abs() < 1e-3,
            "星图节点保留度 {} 必须等于 soul::retention {}",
            node.retention,
            expected
        );
        // 同时证明"偏离是可观测的"：防两侧一起退化到同一个错内核而断言仍然通过。
        assert!(
            node.retention > 0.5,
            "新公式下该记忆保留度应 > 0.5（旧公式仅 ≈0.007），实际 {}",
            node.retention
        );
    }

    fn insert_edge(conn: &rusqlite::Connection, from: &str, to: &str, strength: f32) {
        conn.execute(
            "INSERT INTO anima_associations (from_id, to_id, strength) VALUES (?1, ?2, ?3)",
            rusqlite::params![from, to, strength],
        )
        .unwrap();
    }

    fn hash_embedder() -> crate::anima::embedder::ResolvedEmbedder {
        crate::anima::embedder::ResolvedEmbedder {
            kind: crate::anima::embedder::EmbedderKind::Hash,
            inner: std::sync::Arc::new(HashEmbedder),
            degraded: false,
            reason: None,
        }
    }

    #[test]
    fn test_scope_where_single_source() {
        assert_eq!(
            scope_where("hash", false),
            "is_archived = 0 AND is_revoked = 0 AND embedding_model = 'hash'"
        );
        assert_eq!(
            scope_where("bge-small-zh", true),
            "is_archived = 1 AND is_revoked = 0 AND embedding_model = 'bge-small-zh'"
        );
    }

    /// 纵深防御回归：恶意 model 名（引号/分号/空格）被清洗，无法逃出 SQL 字符串
    /// 字面量（`-` 是合法字符——bge-small-zh 需要——故保留；当前调用方是封闭枚举，
    /// 此测试防未来回归）
    #[test]
    fn test_scope_where_sanitizes_injection_characters() {
        let s = scope_where("a'b; --", false);
        // 引号/分号/空格剥除，连字符保留
        assert!(
            s.ends_with("embedding_model = 'ab--'"),
            "注入字符必须被剥除: {s}"
        );
        // 清洗后字面量内不得再出现引号（唯一一对包裹引号之外）
        let literal = s.rsplit("embedding_model = ").next().unwrap();
        assert_eq!(literal.matches('\'').count(), 2, "只允许一对包裹引号: {s}");
    }

    #[test]
    fn test_starmap_config_default_equals_legacy_hardcoded() {
        // 回归锚：默认值必须与改造前硬编码值逐位相等（limit=500 / minStrength=0.3 / maxNodes=2000）
        let c = StarMapConfig::default();
        assert_eq!(c.page_limit, 500);
        assert!((c.min_strength - 0.3).abs() < 1e-6);
        assert_eq!(c.max_nodes, 2000);
        // 与 GraphQueryRequest 默认一致（服务端默认来源）
        assert_eq!(c.page_limit, GraphQueryRequest::default().limit);
        assert!((c.min_strength - GraphQueryRequest::default().min_strength).abs() < 1e-6);
    }

    #[test]
    fn test_keyset_pages_contiguous_no_dup_no_loss() {
        let conn = test_conn();
        for i in 0..7 {
            insert_mem(
                &conn,
                &make_mem(
                    &format!("m{i}"),
                    &format!("记忆 {i}"),
                    (i as f32) / 10.0,
                    1000 + i,
                    false,
                ),
            );
        }
        let emb = hash_embedder();
        let req = GraphQueryRequest {
            limit: 3,
            ..Default::default()
        };
        let p1 = run_query(&conn, &emb, &req, &StarMapConfig::default()).unwrap();
        assert_eq!(p1.nodes.len(), 3);
        assert!(p1.truncated);
        let cur = p1.next_cursor.clone().unwrap();
        let req2 = GraphQueryRequest {
            limit: 3,
            cursor: Some(cur),
            ..Default::default()
        };
        let p2 = run_query(&conn, &emb, &req2, &StarMapConfig::default()).unwrap();
        assert_eq!(p2.nodes.len(), 3);
        let req3 = GraphQueryRequest {
            limit: 3,
            cursor: p2.next_cursor.clone(),
            ..Default::default()
        };
        let p3 = run_query(&conn, &emb, &req3, &StarMapConfig::default()).unwrap();
        assert_eq!(p3.nodes.len(), 1);
        assert!(!p3.truncated);

        let all: Vec<String> = [&p1, &p2, &p3]
            .iter()
            .flat_map(|p| p.nodes.iter().map(|n| n.id.clone()))
            .collect();
        assert_eq!(all.len(), 7);
        let uniq: std::collections::HashSet<&String> = all.iter().collect();
        assert_eq!(uniq.len(), 7, "keyset 三页无重复无遗漏");
    }

    #[test]
    fn test_focal_bfs_hops_monotonic_closure() {
        let conn = test_conn();
        for i in 0..8 {
            insert_mem(
                &conn,
                &make_mem(&format!("m{i}"), &format!("记忆 {i}"), 0.5, 1000 + i, false),
            );
        }
        insert_edge(&conn, "m0", "m1", 0.8);
        insert_edge(&conn, "m1", "m2", 0.8);
        insert_edge(&conn, "m2", "m3", 0.8);
        insert_edge(&conn, "m0", "m4", 0.9);
        insert_edge(&conn, "m4", "m5", 0.7);
        let emb = hash_embedder();

        let req1 = GraphQueryRequest {
            focal_id: Some("m0".into()),
            radius_hops: 1,
            min_strength: 0.5,
            ..Default::default()
        };
        let p1 = run_query(&conn, &emb, &req1, &StarMapConfig::default()).unwrap();
        let ids1: std::collections::HashSet<String> =
            p1.nodes.iter().map(|n| n.id.clone()).collect();
        // 1 跳：m0, m1, m4（m5 需 2 跳）
        assert!(ids1.contains("m0") && ids1.contains("m1") && ids1.contains("m4"));

        let req2 = GraphQueryRequest {
            focal_id: Some("m0".into()),
            radius_hops: 2,
            min_strength: 0.5,
            ..Default::default()
        };
        let p2 = run_query(&conn, &emb, &req2, &StarMapConfig::default()).unwrap();
        let ids2: std::collections::HashSet<String> =
            p2.nodes.iter().map(|n| n.id.clone()).collect();
        assert!(ids1.is_subset(&ids2), "2 跳必须包含 1 跳闭包");
        assert!(ids2.contains("m2") && ids2.contains("m5"));
        assert!(ids1.len() < ids2.len());
    }

    #[test]
    fn test_min_strength_and_max_edges_per_node() {
        let conn = test_conn();
        for i in 0..5 {
            insert_mem(
                &conn,
                &make_mem(&format!("m{i}"), &format!("记忆 {i}"), 0.5, 1000 + i, false),
            );
        }
        insert_edge(&conn, "m0", "m1", 0.9);
        insert_edge(&conn, "m0", "m2", 0.6);
        insert_edge(&conn, "m0", "m3", 0.4);
        insert_edge(&conn, "m0", "m4", 0.3);
        let emb = hash_embedder();

        let req = GraphQueryRequest {
            focal_id: Some("m0".into()),
            radius_hops: 1,
            min_strength: 0.5,
            max_edges_per_node: 2,
            ..Default::default()
        };
        let p = run_query(&conn, &emb, &req, &StarMapConfig::default()).unwrap();
        assert_eq!(p.nodes.len(), 3, "弱边 0.4/0.3 被滤除");
        let from0: Vec<&GraphEdge> = p.edges.iter().filter(|e| e.from_id == "m0").collect();
        assert_eq!(from0.len(), 2, "max_edges_per_node=2 截断出边");
        assert!(from0.iter().all(|e| e.strength >= 0.5));
    }

    #[test]
    fn test_detail_returns_node_and_no_embedding_in_json() {
        let conn = test_conn();
        let mut m = make_mem(
            "m0",
            "这是一条很长的内容用于测试截断行为是否正常工作",
            0.7,
            1000,
            false,
        );
        m.content = "长".repeat(100);
        insert_mem(&conn, &m);
        let emb = hash_embedder();
        let node = run_detail(&conn, &emb, "m0").unwrap();
        assert!(
            node.content.chars().count() <= 61,
            "内容截断 60 字符+省略号"
        );

        let json = serde_json::to_string(&node).unwrap();
        assert!(
            !json.contains("embedding"),
            "GraphNode 序列化不得含 embedding 键"
        );
    }

    #[test]
    fn test_graph_page_serializes_without_embedding_key() {
        let conn = test_conn();
        for i in 0..4 {
            insert_mem(
                &conn,
                &make_mem(&format!("m{i}"), &format!("记忆 {i}"), 0.5, 1000 + i, false),
            );
        }
        insert_edge(&conn, "m0", "m1", 0.8);
        insert_edge(&conn, "m1", "m2", 0.8);
        let emb = hash_embedder();
        let page = run_query(
            &conn,
            &emb,
            &GraphQueryRequest::default(),
            &StarMapConfig::default(),
        )
        .unwrap();
        let json = serde_json::to_string(&page).unwrap();
        assert!(
            !json.contains("embedding"),
            "GraphPage 序列化不得含 embedding 键"
        );
        assert!(
            !json.contains("embedding_model"),
            "GraphPage 序列化不得含 embedding_model 键"
        );
    }

    #[test]
    fn test_detail_includes_fact_kind_and_confidence() {
        let conn = test_conn();
        insert_mem(&conn, &make_mem("m0", "带免疫字段的记忆", 0.7, 1000, false));
        let emb = hash_embedder();
        let node = run_detail(&conn, &emb, "m0").unwrap();
        assert_eq!(node.fact_kind.as_deref(), Some("experienced"));
        assert_eq!(node.confidence, Some(0.5));
        let json = serde_json::to_string(&node).unwrap();
        assert!(json.contains("\"factKind\""), "detail 序列化应含 factKind");
        assert!(
            json.contains("\"confidence\""),
            "detail 序列化应含 confidence"
        );
    }

    #[test]
    fn test_revoked_memory_excluded_from_scope_and_detail() {
        let conn = test_conn();
        let mut revoked = make_mem("r1", "已撤销", 0.9, 1000, false);
        revoked.is_revoked = true;
        conn.execute(
            "INSERT INTO anima_memories (id, content, memory_type, embedding, valence, arousal,
                stability, importance, access_count, created_at, last_accessed, source,
                embedding_dim, embedding_model, tags, is_archived, fact_kind, confidence,
                provenance, supersedes_id, revision, is_revoked, subject, relation_id)
             VALUES (?1, ?2, 'episodic', ?3, 0.1, 0.3, 1.0, 0.9, 0, 1000, 1000, 'test',
                 ?4, 'hash', '[]', 0, 'experienced', 0.5, '[]', NULL, 1, 1, 'owner', NULL)",
            rusqlite::params![
                revoked.id,
                revoked.content,
                crate::anima::embedder::to_blob(&revoked.embedding),
                revoked.embedding_dim as i64
            ],
        )
        .unwrap();
        insert_mem(&conn, &make_mem("a1", "活跃", 0.8, 2000, false));
        let emb = hash_embedder();
        let page = run_query(
            &conn,
            &emb,
            &GraphQueryRequest::default(),
            &StarMapConfig::default(),
        )
        .unwrap();
        assert_eq!(page.nodes.len(), 1, "撤销记忆必须被 scope_where 排除");
        assert_eq!(page.nodes[0].id, "a1");
        assert!(
            run_detail(&conn, &emb, "r1").is_err(),
            "撤销记忆详情必须不可查"
        );
    }

    #[test]
    fn test_archived_excluded_by_default() {
        let conn = test_conn();
        insert_mem(&conn, &make_mem("a1", "活跃", 0.8, 1000, false));
        insert_mem(&conn, &make_mem("a2", "归档", 0.9, 2000, true));
        let emb = hash_embedder();
        let req = GraphQueryRequest::default();
        let p = run_query(&conn, &emb, &req, &StarMapConfig::default()).unwrap();
        assert_eq!(p.nodes.len(), 1);
        assert_eq!(p.nodes[0].id, "a1");
        assert_eq!(p.total_active, 1);
    }
}
