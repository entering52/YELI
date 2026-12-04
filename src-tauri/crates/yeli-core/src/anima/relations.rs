//! L3 Agent 核心层 — Anima 关系记忆 (v2.0)
//! 职责: 主体分区 / 统一 recall_scope / 关系演化 / 称呼建议
//! 规则: R3.4.1, R8.6.4
//! 设计规格: docs/anima-design/v1.6-v2.0.md

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use ts_rs::TS;

use crate::anima::commands::{anima_state, to_payload};
use crate::error::{AppError, ErrorPayload};
use crate::events::{RelationChangedPayload, EVENT_ANIMA_RELATION_CHANGED};

/// 关系演化步长（设计稿 §17 / 执行结果.md 的 `INTIMACY_STEP` / `TRUST_STEP`，
/// **非配置键**，仅把魔数提为有名常量提升可读性；配置键见 `RelationsConfig`）。
/// `intimacy += valence × INTIMACY_STEP`；
/// `trust += reliable ? TRUST_STEP_UP : -TRUST_STEP_DOWN`。
const INTIMACY_STEP: f32 = 0.05;
const TRUST_STEP_UP: f32 = 0.05;
const TRUST_STEP_DOWN: f32 = 0.2;

/// 关系记忆配置 — 读取 `anima.relations.enabled`（总开关）。
///
/// 2026-12-04：多主体门控整体移除——`trustGate`（信任门）与 `scopeEnforced`（只告警不放行的死开关）
/// 随 `apply_recall_scope` 一并删除。应用只有一位主人，非机主 IM 身份在入口（`im/router.ts`）就被丢弃；
/// 跨主体隔离只剩 `recall::scope_to_subject` 的精确匹配。旧配置文件里残留的这两个键无人读取，无害。
#[derive(Debug, Clone)]
pub struct RelationsConfig {
    /// `anima.relations.enabled` — 关系记忆总开关（关闭 ⇒ 关系冻结，不再演化亲密/信任）
    pub enabled: bool,
}

impl Default for RelationsConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl RelationsConfig {
    /// 单一读取点：key 未配置 → 默认开（正常态，静默）。
    pub fn from_config<R: tauri::Runtime>(cm: &crate::config::ConfigManager<R>) -> Self {
        Self {
            enabled: cm.get::<bool>("anima.relations.enabled").unwrap_or(true),
        }
    }

    /// 从 AppHandle 解析。ConfigManager 降级（启动时 `from_app` 失败）与「key 未配置」是两回事：
    /// 前者 warn 一条（配置已失效，按默认「开」执行），后者静默。该开关只决定关系是否演化，
    /// 不是安全门——两种结果都不涉及隐私边界。
    pub fn resolve<R: tauri::Runtime>(app: &AppHandle<R>) -> Self {
        match app.try_state::<crate::config::ConfigManager<R>>() {
            Some(cm) => Self::from_config(&cm),
            None => {
                crate::emit_log(
                    app,
                    "warn",
                    "Anima",
                    "ConfigManager 不可用（降级态）：anima.relations.enabled 未生效，按默认开启执行",
                );
                Self::default()
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct Relation {
    pub id: String,
    pub subject: String,
    pub channel: String,
    pub nickname: String,
    pub address_style: String,
    pub intimacy: f32,
    pub trust: f32,
    pub mood_weight: f32,
    #[ts(type = "number")]
    pub interaction_count: i64,
    #[ts(type = "number")]
    pub last_interaction_at: i64,
}

/// 确保关系行存在：按 subject（`{channel}:{user_id}`）查找，不存在则创建。
/// 返回关系行 id；user_name 非空时同步刷新昵称。
/// 说明：`anima_relations` 的行由这里（而非迁移）创建——IM 消息路由在把消息交给
/// AI 处理前会先调用 `anima_relation_interact` 命令，首次出现的人会在此落行。
pub fn ensure_relation(
    conn: &Connection,
    channel: &str,
    user_id: &str,
    user_name: &str,
    now: i64,
) -> Result<String, String> {
    let subject = format!("{channel}:{user_id}");
    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM anima_relations WHERE subject = ?1",
            rusqlite::params![subject],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("ensure_relation query: {e}"))?;

    match existing {
        Some(id) => {
            if !user_name.is_empty() {
                conn.execute(
                    "UPDATE anima_relations SET nickname = ?1 WHERE id = ?2",
                    rusqlite::params![user_name, id],
                )
                .map_err(|e| format!("ensure_relation nickname: {e}"))?;
            }
            Ok(id)
        }
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO anima_relations
                 (id, subject, channel, nickname, address_style, intimacy, trust, mood_weight,
                  interaction_count, last_interaction_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, '你', 0.5, 0.5, 1.0, 0, ?5, ?5)",
                rusqlite::params![id, subject, channel, user_name, now],
            )
            .map_err(|e| format!("ensure_relation insert: {e}"))?;
            Ok(id)
        }
    }
}

/// 关系演化：每次交互 intimacy += valence * 0.05，trust += reliable ? 0.05 : -0.2
///
/// 2026-09-22：新增 `cfg`（由调用点 `RelationsConfig::resolve(app)` 解析）。
/// `anima.relations.enabled=false` → 关系**冻结**（读一行现状返回、不写库）；默认 `true`
/// ⇒ 与改造前行为逐位一致。
pub fn on_interaction(
    conn: &Connection,
    rel_id: &str,
    valence: f32,
    reliable: bool,
    now: i64,
    cfg: &RelationsConfig,
) -> Result<Relation, String> {
    if !cfg.enabled {
        // 复用既有 get_relation 的列映射，避免手搓 Relation 字面量漏字段
        return get_relation(conn, rel_id);
    }
    let mut stmt = conn
        .prepare("SELECT intimacy, trust, interaction_count FROM anima_relations WHERE id = ?1")
        .map_err(|e| format!("on_interaction: {}", e))?;
    let (intimacy, trust, count): (f32, f32, i64) = stmt
        .query_row(rusqlite::params![rel_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|e| format!("on_interaction row: {}", e))?;
    let new_intimacy = (intimacy + valence * INTIMACY_STEP).clamp(0.0, 1.0);
    let new_trust = (trust
        + if reliable {
            TRUST_STEP_UP
        } else {
            -TRUST_STEP_DOWN
        })
    .clamp(0.05, 1.0);
    conn.execute(
        "UPDATE anima_relations SET intimacy=?1, trust=?2, interaction_count=?3, last_interaction_at=?4 WHERE id=?5",
        rusqlite::params![new_intimacy, new_trust, count + 1, now, rel_id],
    )
    .map_err(|e| format!("on_interaction update: {}", e))?;
    Ok(Relation {
        id: rel_id.to_string(),
        subject: String::new(),
        channel: String::new(),
        nickname: String::new(),
        address_style: suggest_address(new_intimacy),
        intimacy: new_intimacy,
        trust: new_trust,
        mood_weight: 1.0,
        interaction_count: count + 1,
        last_interaction_at: now,
    })
}

/// 称呼建议：<0.3 → "您"、0.3..0.7 → "你"、≥0.7 → "昵称"
pub fn suggest_address(intimacy: f32) -> String {
    if intimacy < 0.3 {
        "您".to_string()
    } else if intimacy < 0.7 {
        "你".to_string()
    } else {
        "昵称直呼".to_string()
    }
}

/// 单行查询（按 id）— 关系冻结（enabled=false）时回读现状复用
pub fn get_relation(conn: &Connection, id: &str) -> Result<Relation, String> {
    conn.query_row(
        "SELECT id, subject, channel, nickname, address_style, intimacy, trust, mood_weight, interaction_count, last_interaction_at FROM anima_relations WHERE id = ?1",
        rusqlite::params![id],
        |r| {
            Ok(Relation {
                id: r.get(0)?,
                subject: r.get(1)?,
                channel: r.get(2)?,
                nickname: r.get(3)?,
                address_style: r.get(4)?,
                intimacy: r.get(5)?,
                trust: r.get(6)?,
                mood_weight: r.get(7)?,
                interaction_count: r.get(8)?,
                last_interaction_at: r.get(9)?,
            })
        },
    )
    .map_err(|e| format!("get_relation: {e}"))
}

/// v2.0 关系记忆 — 记录一次 IM 交互：确保关系行存在并演化亲密/信任。
/// 由 IM 消息路由在把消息交给 AI 处理前调用（IM adapter 为前端架构，故经 IPC 进入）。
/// 成功后广播 `anima://relation-changed`，前端 RelationsCard 据此自动刷新。
#[tauri::command]
pub async fn anima_relation_interact<R: tauri::Runtime>(
    app: AppHandle<R>,
    channel: String,
    user_id: String,
    user_name: Option<String>,
) -> Result<Relation, ErrorPayload> {
    let state = anima_state(&app)?;
    let conn = state.conn.clone();
    let app_handle = app.clone();
    // 解析关系配置（anima.relations.*）；总开关关闭时仅确保关系行存在、不演化。
    let rel_cfg = RelationsConfig::resolve(&app);

    let result = tokio::task::spawn_blocking(move || -> Result<Relation, String> {
        let guard = conn.lock();
        let now = crate::runtime::history::now_secs();
        let rel_id = ensure_relation(
            &guard,
            &channel,
            &user_id,
            user_name.as_deref().unwrap_or(""),
            now,
        )?;
        if rel_cfg.enabled {
            // 普通 IM 互动默认视为轻度正向（valence=0.5, reliable=true）
            on_interaction(&guard, &rel_id, 0.5, true, now, &rel_cfg)
        } else {
            // 关系记忆总开关关闭：关系行已确保存在，但不再演化亲密/信任
            get_relation(&guard, &rel_id)
        }
    })
    .await
    .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {e}"))))?
    .map_err(|e| to_payload(AppError::Internal(e)))?;

    let _ = app_handle.emit(
        EVENT_ANIMA_RELATION_CHANGED,
        RelationChangedPayload {
            relation_id: result.id.clone(),
            intimacy: result.intimacy,
            trust: result.trust,
        },
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试本地包装（2026-09-22）：`on_interaction` 新增 `&RelationsConfig` 参数后，
    /// 用同名 5 参包装承接既有调用点——显式传 `Default`（enabled=true ⇒ 与改造前一致）。
    fn on_interaction(
        conn: &Connection,
        rel_id: &str,
        valence: f32,
        reliable: bool,
        now: i64,
    ) -> Result<Relation, String> {
        super::on_interaction(
            conn,
            rel_id,
            valence,
            reliable,
            now,
            &RelationsConfig::default(),
        )
    }

    /// 回归锚：RelationsConfig 默认值必须 == 当前行为（enabled=true 演化照常）。
    #[test]
    fn test_relations_config_default_equals_hardcoded() {
        assert!(RelationsConfig::default().enabled);
    }

    #[test]
    fn test_suggest_address_boundaries() {
        assert_eq!(suggest_address(0.2), "您");
        assert_eq!(suggest_address(0.5), "你");
        assert_eq!(suggest_address(0.8), "昵称直呼");
    }

    #[test]
    fn test_ensure_relation_then_on_interaction_populates_table() {
        let conn = Connection::open_in_memory().unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        let now = 1_700_000_000_i64;

        // 首次交互：ensure_relation 创建行 → on_interaction 演化
        let id = ensure_relation(&conn, "qq", "openid_1", "小明", now).unwrap();
        let rel = on_interaction(&conn, &id, 0.5, true, now).unwrap();
        assert_eq!(rel.interaction_count, 1);
        assert!(
            (rel.intimacy - 0.525).abs() < 1e-6,
            "0.5 + 0.5*0.05 = 0.525"
        );
        assert!((rel.trust - 0.55).abs() < 1e-6, "0.5 + 0.05 = 0.55");

        // 再次交互：同一行累计
        let rel2 = on_interaction(&conn, &id, 0.5, true, now + 60).unwrap();
        assert_eq!(rel2.interaction_count, 2);

        // ensure_relation 幂等：返回同一 id，并刷新昵称
        let id2 = ensure_relation(&conn, "qq", "openid_1", "小明新昵称", now + 120).unwrap();
        assert_eq!(id, id2);

        let rel = get_relation(&conn, &id).unwrap();
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM anima_relations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1, "表格应有且仅有一行");
        assert_eq!(rel.subject, "qq:openid_1");
        assert_eq!(rel.nickname, "小明新昵称");
        assert_eq!(rel.interaction_count, 2);
        assert_eq!(rel.channel, "qq");
    }

    /// 总开关关闭：关系冻结——`on_interaction` 只回读现状，不写库。
    #[test]
    fn test_on_interaction_frozen_when_disabled() {
        let conn = Connection::open_in_memory().unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        let id = ensure_relation(&conn, "local", "owner", "", 1_700_000_000).unwrap();
        let off = RelationsConfig { enabled: false };
        let rel = super::on_interaction(&conn, &id, 1.0, true, 1_700_000_060, &off).unwrap();
        assert_eq!(rel.interaction_count, 0, "冻结：不演化");
        assert!((rel.intimacy - 0.5).abs() < 1e-6 && (rel.trust - 0.5).abs() < 1e-6);
    }
}
