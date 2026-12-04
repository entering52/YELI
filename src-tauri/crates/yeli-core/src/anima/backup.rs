//! L4 IPC 通信层 — Anima 记忆**导出**（❗不是完整备份）
//! 职责: anima_export 命令，导出记忆主表（.jsonl）+ 关怀五表（.care.jsonl）+
//!       心境/联想/关系/审计衍生表（.full.jsonl）——三类各自独立的
//!       JSONL 文件。
//!
//! **口径（2026-12-03 核验后更正）**：本模块只是「部分导出」，不是完整备份，也没有导入：
//!   - 主文件只导出活跃、未归档、未撤销的记忆；
//!   - 向量/维度/模型名被 serde 跳过，JSONL 不能独立恢复原向量空间；
//!   - spontaneous_state、节律、队列、共享主体等清除范围内的状态表未导出；
//!   - 各表分批加锁读取，不是同一数据库快照；
//!   - 某些表读取失败只告警并跳过；
//!   - 没有导入命令与前端入口。
//!   对外（UI 文案/文档）一律称「导出」，不得称「备份」。若要真正的备份/恢复，需要另设计：
//!   同快照全量导出 + 事务化导入（含向量或重嵌入策略）。
//! 规则: R4.2.9, R8.6.4

use tauri::{AppHandle, Manager};

use crate::anima::commands::AnimaState;
use crate::anima::repository;
use crate::error::ErrorPayload;
use std::path::{Component, Path, PathBuf};

fn to_payload(msg: String) -> ErrorPayload {
    // 这一处 `msg` 既是给用户的话、也是全部已知原因（导出失败的原因就是那句话本身）⇒ detail 与
    // message 同值不是重复：它让 dispatch 边界那句日志不必回头再拼一次。
    ErrorPayload {
        code: "ANIMA_EXPORT_ERROR".into(),
        message: msg.clone(),
        retryable: false,
        detail: Some(msg),
    }
}

/// 导出路径的拒绝原因（R4：外部输入不得决定"写到哪"）。
///
/// 每一档都必须能渲染成一句给用户的话 —— `user_message()` 那条判据钉的就是这件事，
/// 因为漏一档就等于 UI 只能显示空串。
#[derive(Debug, PartialEq, Eq)]
enum ExportPathReject {
    Empty,
    NotAbsolute,
    HasParentDir,
    RootOnly,
    WrongExtension,
}

impl ExportPathReject {
    fn user_message(&self) -> &'static str {
        match self {
            Self::Empty => "路径为空",
            Self::NotAbsolute => "必须是绝对路径",
            Self::HasParentDir => "不允许包含上级目录（..）",
            Self::RootOnly => "不能只写到根目录",
            Self::WrongExtension => "扩展名必须是 .jsonl",
        }
    }
}

/// 校验调用方给的导出路径，返回规范化前的绝对路径。
///
/// ⚠️ 绝对性判 `is_absolute() || has_root()`：Windows 上 `"/home/x".is_absolute()` 为 **false**，
/// 只判前者会把合法的 POSIX 绝对路径误拒 ⇒ 换来的是功能回归而不是安全。
/// ⚠️ 只逐段判 `Component::ParentDir`，不做 `canonicalize()`：后者要求文件已存在，而"导出到哪里"
/// 这一刻文件还不存在；`..` 一律拒绝就够了（外部输入不得决定落点）。
/// ⚠️ 扩展名判**全等**而不是前缀：判 `starts_with("jsonl")` 的话 `a.jsonl2`、`a.jsonl.bak` 都会放行。
fn validate_export_path(raw: &str) -> Result<PathBuf, ExportPathReject> {
    if raw.trim().is_empty() {
        return Err(ExportPathReject::Empty);
    }
    let p = Path::new(raw);
    if !(p.is_absolute() || p.has_root()) {
        return Err(ExportPathReject::NotAbsolute);
    }
    let mut normal = 0;
    for c in p.components() {
        match c {
            Component::ParentDir => return Err(ExportPathReject::HasParentDir),
            Component::Normal(_) => normal += 1,
            _ => {}
        }
    }
    if normal == 0 {
        return Err(ExportPathReject::RootOnly);
    }
    if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
        return Err(ExportPathReject::WrongExtension);
    }
    Ok(p.to_path_buf())
}

/// 📤 导出所有活跃记忆到指定路径（JSONL 格式，每行一条记忆）。
///
/// 返回导出的记忆数量。
/// 失败时返回 ErrorPayload：路径无效、权限不足、DB 读取失败等。
#[tauri::command]
pub async fn anima_export<R: tauri::Runtime>(
    app: AppHandle<R>,
    path: String,
) -> Result<usize, ErrorPayload> {
    let Some(state) = app.try_state::<AnimaState>() else {
        return Err(to_payload("记忆系统未初始化".into()));
    };
    // R4 / 用户要求「验证所有输入」：`path` 来自前端对话框（IPC 签名本来就是 `String`），
    // **外部输入不得决定服务器写到哪**。这里只要校验的"判定结果"、不改 `path` 本身：
    // `PathBuf` 不实现 `Display`，而下游三处 `format!("{}.tmp", …)` 与成功文案要的都是这个字符串；
    // 校验函数内部已按 `components()` 逐段看过，判定通过就沿用原串，不会绕过任何一档。
    // 拒绝时给用户一句话（哪条规则没过），原始路径只进日志 —— 与 `to_payload` 的分工一致：
    // 文案要能读，详细上下文留在服务端。
    if let Err(reject) = validate_export_path(&path) {
        tracing::warn!(
            target: "AnimaExport",
            "导出路径被拒绝（{}）: {reject:?} raw={}",
            reject.user_message(),
            path
        );
        return Err(to_payload(format!(
            "导出路径无效：{}",
            reject.user_message()
        )));
    }
    let conn = state.conn.clone();
    let path_clone = path.clone();

    let count = tokio::task::spawn_blocking(move || -> Result<usize, String> {
        // D1 P2-⑦：先在锁内把数据读进内存，锁释放后再做文件 I/O，
        // 避免持 conn 锁跨磁盘写入（R2.5.4）。
        let memories = {
            let guard = conn.lock();
            repository::load_all_active(&guard)
                .map_err(|e| format!("failed to load memories: {}", e))?
        };
        // v14 关怀五表的导出（2026-09-14）：**与记忆在同一次锁内读取**——
        // 分两次加锁会让"记忆"与"关怀数据"来自不同时刻，那样的备份无法作为
        // 一致的回放依据。读取失败**不阻断**主导出（记忆是核心资产，关怀数据是附加），
        // 但要留下 warn，否则用户会以为导全了。
        let care = {
            let guard = conn.lock();
            let now = crate::session_loop::perception::store::now_epoch();
            match crate::session_loop::perception::store::export_snapshot(&guard, now) {
                Ok(c) => Some(c),
                Err(e) => {
                    tracing::warn!(
                        target = "AnimaExport",
                        "关怀数据读取失败（记忆仍会导出）: {e}"
                    );
                    None
                }
            }
        };

        // 原子写：先写 <path>.tmp → sync_all → rename，崩溃时目标文件保持完整或不存在，
        // 不会残留半截 JSONL（R2.3.3）。
        use std::io::Write;
        let tmp_path = format!("{}.tmp", path_clone);
        let mut file = std::fs::File::create(&tmp_path)
            .map_err(|e| format!("failed to create export file: {}", e))?;
        let count = memories.len();
        for m in &memories {
            let line =
                serde_json::to_string(m).map_err(|e| format!("serialization failed: {}", e))?;
            writeln!(file, "{}", line).map_err(|e| format!("write failed: {}", e))?;
        }
        // 落盘后再 rename，确保 rename 前数据已到磁盘
        file.sync_all().map_err(|e| format!("sync failed: {}", e))?;
        drop(file);
        std::fs::rename(&tmp_path, &path_clone).map_err(|e| format!("rename failed: {}", e))?;

        // 关怀数据写**伴生文件** `<path>.care.jsonl`，而不是混进主 JSONL：
        // 主文件的格式是"每行一条 Memory"，掺入别的记录类型会让任何既有消费者
        // （以及将来的导入器）无法按类型解析。伴生文件每行带 `table` 判别字段，
        // 自描述且互不干扰。同样走 tmp + rename 的原子写。
        if let Some(care) = care {
            let care_path = format!("{}.care.jsonl", path_clone);
            let care_tmp = format!("{}.tmp", care_path);
            let mut cf = std::fs::File::create(&care_tmp)
                .map_err(|e| format!("failed to create care export file: {}", e))?;
            // 判别字段 `table` 写在 JSON 内部（自描述），不作为函数参数——
            // 参数化的写法会出现"传了 A 却写了 B"的可能，而写在内里不可能不一致。
            let mut write_row = |v: serde_json::Value| -> Result<(), String> {
                let line = serde_json::to_string(&v)
                    .map_err(|e| format!("care serialization failed: {e}"))?;
                writeln!(cf, "{}", line).map_err(|e| format!("care write failed: {e}"))
            };
            for d in &care.deferred {
                write_row(serde_json::json!({
                    "table": "deferred_care", "id": d.id, "kind": d.kind,
                    "payload": d.payload, "importance": d.importance,
                    "created_at": d.created_at, "expires_at": d.expires_at,
                }))?;
            }
            for d in &care.decisions {
                write_row(serde_json::json!({
                    "table": "care_decisions", "id": d.id, "reason": d.reason,
                    "care_level": d.care_level, "memory": d.memory,
                    "interaction": d.interaction, "timing": d.timing,
                    "confidence": d.confidence, "gate": d.gate,
                    "created_at": d.created_at,
                }))?;
            }
            for s in &care.stats {
                write_row(serde_json::json!({
                    "table": "perception_stats", "ts": s.ts, "kind": s.kind,
                    "rule": s.rule, "category": s.category, "scores": s.scores,
                    "route": s.route, "deny_reason": s.deny_reason,
                }))?;
            }
            cf.sync_all()
                .map_err(|e| format!("care sync failed: {e}"))?;
            drop(cf);
            std::fs::rename(&care_tmp, &care_path)
                .map_err(|e| format!("care rename failed: {e}"))?;
        }

        // 补全导出（2026-12-02，见 load_extra_backup_rows 注释）：心境/联想/
        // 关系/审计——与记忆、关怀数据一样单独加锁读取，读失败不阻断主导出；
        // 写入独立伴生文件 `<path>.full.jsonl`，同样走 tmp + rename 原子写。
        let extra = {
            let guard = conn.lock();
            load_extra_backup_rows(&guard)
        };
        if !extra.is_empty() {
            let full_path = format!("{}.full.jsonl", path_clone);
            let full_tmp = format!("{}.tmp", full_path);
            let mut ff = std::fs::File::create(&full_tmp)
                .map_err(|e| format!("failed to create full backup file: {}", e))?;
            for v in &extra {
                let line = serde_json::to_string(v)
                    .map_err(|e| format!("full backup serialization failed: {e}"))?;
                writeln!(ff, "{}", line).map_err(|e| format!("full backup write failed: {e}"))?;
            }
            ff.sync_all()
                .map_err(|e| format!("full backup sync failed: {e}"))?;
            drop(ff);
            std::fs::rename(&full_tmp, &full_path)
                .map_err(|e| format!("full backup rename failed: {e}"))?;
        }
        Ok(count)
    })
    .await
    .map_err(|e| to_payload(format!("spawn_blocking join error: {}", e)))?
    .map_err(to_payload)?;

    crate::emit_log(
        &app,
        "info",
        "AnimaExport",
        &format!("exported {} memories to {}", count, path),
    );
    Ok(count)
}

/// 按一张表读取、转 JSON 行；表/查询/单行任一失败都只警告并跳过，不阻断其余表。
fn query_table_rows(
    conn: &rusqlite::Connection,
    sql: &str,
    table: &str,
    build: impl Fn(&rusqlite::Row) -> Result<serde_json::Value, rusqlite::Error>,
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut stmt = match conn.prepare(sql) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                target: "AnimaExport",
                "准备 {table} 查询失败（该表跳过，不阻断其余导出）: {e}"
            );
            return out;
        }
    };
    let mapped = match stmt.query_map([], |row| build(row)) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(
                target: "AnimaExport",
                "查询 {table} 失败（该表跳过，不阻断其余导出）: {e}"
            );
            return out;
        }
    };
    for r in mapped {
        match r {
            Ok(v) => out.push(v),
            Err(e) => tracing::warn!(
                target: "AnimaExport",
                "读取 {table} 某一行失败（跳过该行，不阻断其余导出）: {e}"
            ),
        }
    }
    out
}

/// 📤 补全导出：记忆主表之外的心境/联想/关系/审计衍生表。
///
/// 2026-12-02：此前 `anima_export` 只序列化 `anima_memories`（加关怀五表的
/// 伴生文件），心境时序、联想边、关系演化、审计日志不在导出范围。本函数把
/// 仍然存在的 anima_* 衍生表（不含 `anima_schema_migrations` 版本表）读成自描述 JSON 行
/// （2026-12-04：人格/梦境/情绪缓存等废表已由迁移 v22 DROP，不再导出）
/// （`table` 判别字段，写法同 care 伴生文件），某一表读失败只警告、不阻断
/// 其余表与主导出。
fn load_extra_backup_rows(conn: &rusqlite::Connection) -> Vec<serde_json::Value> {
    let mut rows = Vec::new();

    rows.extend(query_table_rows(
        conn,
        "SELECT ts, valence, arousal, trigger FROM anima_mood_log",
        "mood_log",
        |row| {
            Ok(serde_json::json!({
                "table": "mood_log",
                "ts": row.get::<_, i64>(0)?,
                "valence": row.get::<_, f64>(1)?,
                "arousal": row.get::<_, f64>(2)?,
                "trigger": row.get::<_, Option<String>>(3)?,
            }))
        },
    ));
    rows.extend(query_table_rows(
        conn,
        "SELECT from_id, to_id, strength FROM anima_associations",
        "associations",
        |row| {
            Ok(serde_json::json!({
                "table": "associations",
                "from_id": row.get::<_, String>(0)?,
                "to_id": row.get::<_, String>(1)?,
                "strength": row.get::<_, f64>(2)?,
            }))
        },
    ));
    rows.extend(query_table_rows(
        conn,
        "SELECT id, subject, channel, nickname, address_style, intimacy, trust, mood_weight, \
         interaction_count, last_interaction_at, created_at FROM anima_relations",
        "relations",
        |row| {
            Ok(serde_json::json!({
                "table": "relations",
                "id": row.get::<_, String>(0)?,
                "subject": row.get::<_, String>(1)?,
                "channel": row.get::<_, String>(2)?,
                "nickname": row.get::<_, String>(3)?,
                "address_style": row.get::<_, String>(4)?,
                "intimacy": row.get::<_, f64>(5)?,
                "trust": row.get::<_, f64>(6)?,
                "mood_weight": row.get::<_, f64>(7)?,
                "interaction_count": row.get::<_, i64>(8)?,
                "last_interaction_at": row.get::<_, i64>(9)?,
                "created_at": row.get::<_, i64>(10)?,
            }))
        },
    ));
    rows.extend(query_table_rows(
        conn,
        "SELECT id, op, memory_id, subject, detail, ts FROM anima_audit_log",
        "audit_log",
        |row| {
            Ok(serde_json::json!({
                "table": "audit_log",
                "id": row.get::<_, i64>(0)?,
                "op": row.get::<_, String>(1)?,
                "memory_id": row.get::<_, Option<String>>(2)?,
                "subject": row.get::<_, Option<String>>(3)?,
                "detail": row.get::<_, String>(4)?,
                "ts": row.get::<_, i64>(5)?,
            }))
        },
    ));

    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anima::ann;
    use crate::anima::embedder::{Embedder, EmbedderKind, HashEmbedder, ResolvedEmbedder};
    use crate::anima::model::{EmbedderStatusKind, EmbeddingStatus};
    use parking_lot::{Mutex, RwLock};
    use rusqlite::Connection;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    fn build_test_state() -> (AnimaState, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;",
        )
        .unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        let resolved = ResolvedEmbedder {
            kind: EmbedderKind::Hash,
            inner: Arc::new(HashEmbedder),
            degraded: false,
            reason: None,
        };
        let state = AnimaState {
            conn: Arc::new(Mutex::new(conn)),
            embedder: Arc::new(RwLock::new(resolved.clone())),
            mood: Arc::new(crate::anima::soul::MoodState::new()),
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
        };
        (state, dir)
    }

    /// 测试导出核心逻辑：空DB → 空文件
    #[test]
    fn test_export_empty_db_core() {
        let (state, dir) = build_test_state();
        let export_path = dir.path().join("empty_export.jsonl");

        // 直接测试 spawn_blocking 内部逻辑（不依赖 AppHandle）
        let conn = state.conn.clone();
        let path = export_path.to_str().unwrap().to_string();
        let result = std::thread::spawn(move || {
            let guard = conn.lock();
            let memories = repository::load_all_active(&guard).unwrap();
            let mut file = std::fs::File::create(&path).unwrap();
            use std::io::Write;
            let count = memories.len();
            for m in &memories {
                let line = serde_json::to_string(m).unwrap();
                writeln!(file, "{}", line).unwrap();
            }
            count
        })
        .join()
        .unwrap();
        assert_eq!(result, 0);
    }

    /// 测试导出核心逻辑：3条记忆 → JSONL 3行
    #[test]
    fn test_export_with_memories_core() {
        let (state, dir) = build_test_state();
        let now = crate::runtime::history::now_secs();

        {
            let guard = state.conn.lock();
            let emb = state.embedder.read();
            for i in 0..3 {
                let mem = crate::anima::model::Memory {
                    id: format!("exp-{}", i),
                    embedding: emb.embed(&format!("export test {}", i)),
                    content: format!("导出测试记忆 #{}", i),
                    memory_type: crate::anima::model::MemoryType::Episodic,
                    embedding_dim: emb.dimension(),
                    embedding_model: emb.kind().as_str().into(),
                    valence: 0.1 * i as f32,
                    arousal: 0.5,
                    stability: 1.0,
                    importance: (i + 1) as f32 * 0.3,
                    access_count: i as i64,
                    created_at: now,
                    last_accessed: now,
                    source: "test".into(),
                    tags: vec![],
                    is_archived: false,
                    base_stability: Some(1.0),
                    fatigue_at_write: 0.0,
                    fact_kind: "experienced".into(),
                    confidence: 0.5,
                    provenance: "[]".into(),
                    supersedes_id: None,
                    revision: 1,
                    is_revoked: false,
                    subject: "owner".into(),
                    relation_id: None,
                    expires_at: None,
                };
                repository::insert(&guard, &mem).unwrap();
            }
        }

        let export_path = dir.path().join("export.jsonl");
        let conn = state.conn.clone();
        let path = export_path.to_str().unwrap().to_string();

        let result = std::thread::spawn(move || {
            let guard = conn.lock();
            let memories = repository::load_all_active(&guard).unwrap();
            let mut file = std::fs::File::create(&path).unwrap();
            use std::io::Write;
            let count = memories.len();
            for m in &memories {
                let line = serde_json::to_string(m).unwrap();
                writeln!(file, "{}", line).unwrap();
            }
            count
        })
        .join()
        .unwrap();
        assert_eq!(result, 3);

        let content = std::fs::read_to_string(&export_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 3);
        for line in &lines {
            let mem: crate::anima::model::Memory = serde_json::from_str(line).unwrap();
            assert!(mem.content.contains("导出测试记忆"));
        }
    }
    #[test]
    fn validate_export_path_rejects_empty_and_whitespace() {
        assert_eq!(
            super::validate_export_path(""),
            Err(super::ExportPathReject::Empty)
        );
        assert_eq!(
            super::validate_export_path("   "),
            Err(super::ExportPathReject::Empty)
        );
        assert_eq!(
            super::validate_export_path("\t \n"),
            Err(super::ExportPathReject::Empty)
        );
    }

    #[test]
    fn validate_export_path_rejects_relative_forms() {
        use super::ExportPathReject as E;
        assert_eq!(
            super::validate_export_path("out.jsonl"),
            Err(E::NotAbsolute)
        );
        assert_eq!(
            super::validate_export_path("./out.jsonl"),
            Err(E::NotAbsolute)
        );
        assert_eq!(
            super::validate_export_path("../out.jsonl"),
            Err(E::NotAbsolute)
        );
    }

    #[test]
    fn validate_export_path_rejects_parent_dir_wherever_it_hides() {
        use super::ExportPathReject as E;
        assert_eq!(
            super::validate_export_path("/tmp/../etc/passwd.jsonl"),
            Err(E::HasParentDir)
        );
        assert_eq!(
            super::validate_export_path("/tmp/a/../../b.jsonl"),
            Err(E::HasParentDir)
        );
    }

    #[test]
    fn validate_export_path_rejects_bare_root() {
        assert_eq!(
            super::validate_export_path("/"),
            Err(super::ExportPathReject::RootOnly)
        );
    }

    #[test]
    fn validate_export_path_requires_extension_exactly_jsonl_not_prefixed() {
        use super::ExportPathReject as E;
        assert_eq!(
            super::validate_export_path("/tmp/a.txt"),
            Err(E::WrongExtension)
        );
        assert_eq!(
            super::validate_export_path("/tmp/a.json"),
            Err(E::WrongExtension)
        );
        assert_eq!(
            super::validate_export_path("/tmp/a.jsonl.bak"),
            Err(E::WrongExtension)
        );
        assert_eq!(
            super::validate_export_path("/tmp/a.jsonl2"),
            Err(E::WrongExtension)
        );
        assert_eq!(
            super::validate_export_path("/tmp/noext"),
            Err(E::WrongExtension)
        );
    }

    #[test]
    fn validate_export_path_accepts_both_platform_shapes() {
        assert_eq!(
            super::validate_export_path("/tmp/out.jsonl").as_deref(),
            Ok(Path::new("/tmp/out.jsonl"))
        );
        assert_eq!(
            super::validate_export_path("C:\\Users\\me\\Documents\\yeli-memories-1.jsonl")
                .as_deref(),
            Ok(Path::new("C:\\Users\\me\\Documents\\yeli-memories-1.jsonl"))
        );
        assert_eq!(
            super::validate_export_path("/home/x/a b.jsonl").as_deref(),
            Ok(Path::new("/home/x/a b.jsonl"))
        );
    }

    #[test]
    fn validate_export_path_accepts_posix_root_path_even_on_windows() {
        // 这条钉的是"为什么要有 has_root()"：只判 is_absolute 时它在 Windows 上是 false ⇒ 会误拒。
        let p = Path::new("/home/x/out.jsonl");
        assert!(
            p.has_root(),
            "前提：has_root 必须为真，否则这条判据没在测任何东西"
        );
        assert_eq!(
            super::validate_export_path("/home/x/out.jsonl"),
            Ok(PathBuf::from("/home/x/out.jsonl"))
        );
    }

    #[test]
    fn every_export_path_reject_has_a_user_message() {
        use super::ExportPathReject as E;
        for k in [
            E::Empty,
            E::NotAbsolute,
            E::HasParentDir,
            E::RootOnly,
            E::WrongExtension,
        ] {
            let m = k.user_message();
            assert!(!m.is_empty(), "{k:?} 没有可渲染文案 ⇒ UI 只能显示空串");
            assert!(m.chars().count() >= 4, "{k:?} 的文案短到不像一句话：{m}");
        }
    }

    /// 2026-12-02：anima_export 此前只覆盖 anima_memories（+关怀五表），心境/
    /// 联想/关系/审计衍生表不在导出范围。本测试钉住 load_extra_backup_rows 能把这些表读出来、
    /// 且用 `table` 判别字段区分；2026-12-04 起废表（人格/梦境/情绪缓存）已 DROP，不得再出现在导出里。
    #[test]
    fn test_load_extra_backup_rows_covers_mood_and_relations() {
        let (state, _dir) = build_test_state();
        let guard = state.conn.lock();
        let now = crate::runtime::history::now_secs();

        guard
            .execute(
                "INSERT INTO anima_mood_log (ts, valence, arousal, trigger) VALUES (?1, 0.2, 0.5, 'test')",
                rusqlite::params![now],
            )
            .unwrap();
        guard
            .execute(
                "INSERT INTO anima_relations (id, subject, channel, nickname, address_style, \
                 intimacy, trust, mood_weight, interaction_count, last_interaction_at, created_at) \
                 VALUES ('r1', 'qq:1', 'qq', '测试', '你', 0.5, 0.5, 1.0, 0, ?1, ?1)",
                rusqlite::params![now],
            )
            .unwrap();

        let rows = super::load_extra_backup_rows(&guard);
        drop(guard);

        let tables: std::collections::HashSet<&str> =
            rows.iter().map(|v| v["table"].as_str().unwrap()).collect();
        for dropped in [
            "persona",
            "persona_traits",
            "persona_audit",
            "dream_clusters",
            "dream_log",
            "dream_budget",
            "emotion_cache",
        ] {
            assert!(
                !tables.contains(dropped),
                "废表 {dropped} 已 DROP，导出里不得再出现: {rows:?}"
            );
        }
        assert!(tables.contains("mood_log"), "mood_log 表应被导出: {rows:?}");
        assert!(
            tables.contains("relations"),
            "relations 表应被导出: {rows:?}"
        );
    }
}
