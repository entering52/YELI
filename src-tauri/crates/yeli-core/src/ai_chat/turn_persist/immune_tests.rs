use super::*;

// ── v1.6 矛盾→修订链路 L2（2026-09-22）——
// 全部走**真实 SQLite 文件 + 完整调用链**（tempfile + mock runtime），
// 与 `anima/e2e.rs` 同一模式：只把 LLM 换成 `MockLlmCaller`，其余（L1 候选挑选、
// 事务、audit、事件广播、取消）都不 mock。

use crate::ai_chat::types::CancelToken;
use crate::anima::immune::{ConfidenceConfig, ConflictCandidate};
use crate::anima::llm_caller::{LlmCallError, LlmResponse, MockLlmCaller};
use crate::events::{MemoryRevisedPayload, EVENT_ANIMA_MEMORY_REVISED};
use parking_lot::Mutex as ParkingMutex;
use rusqlite::Connection;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::Arc;
use tauri::Listener;

/// 一条"几乎相同但断言相反"的记忆对：hash 空间余弦远高于 0.85、极性相反、
/// |效价差| = 1.4。用长句而非「我喜欢猫」/「我讨厌猫」——hash 是 char 2/3-gram
/// 随机符号哈希，短句换个词就**没有共同 gram**（余弦≈0），那样测到的会是
/// "余弦门拦住了它"，而不是 L1 判据本身。
const OLD_CONTENT: &str = "用户喜欢猫，家里养了两只英短，已经三年了，很粘人";
const NEW_CONTENT: &str = "用户不喜欢猫，家里养了两只英短，已经三年了，很粘人";
const OLD_VALENCE: f32 = 0.9;
const NEW_VALENCE: f32 = -0.5;

fn test_mem(
    id: &str,
    content: &str,
    valence: f32,
    last_accessed: i64,
) -> crate::anima::model::Memory {
    use crate::anima::embedder::{Embedder, HashEmbedder};
    let embedding = HashEmbedder.embed(content);
    crate::anima::model::Memory {
        id: id.into(),
        content: content.into(),
        memory_type: crate::anima::model::MemoryType::Episodic,
        embedding,
        embedding_dim: 256,
        embedding_model: "hash".into(),
        valence,
        arousal: 0.3,
        stability: 1.0,
        importance: 0.5,
        access_count: 0,
        created_at: last_accessed,
        last_accessed,
        source: "test".into(),
        tags: vec![],
        is_archived: false,
        base_stability: Some(1.0),
        fatigue_at_write: 0.0,
        fact_kind: "inferred".into(),
        confidence: 0.5,
        provenance: "[]".into(),
        supersedes_id: None,
        revision: 1,
        is_revoked: false,
        subject: "owner".into(),
        relation_id: None,
        expires_at: None,
    }
}

struct Harness {
    _dir: tempfile::TempDir,
    handle: tauri::AppHandle<tauri::test::MockRuntime>,
    conn: Arc<ParkingMutex<Connection>>,
}

fn setup() -> Harness {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let conn = Connection::open(dir.path().join("yeli.db")).expect("open db failed");
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;")
        .expect("pragma failed");
    crate::anima::db::init_tables(&conn).expect("init_tables failed");
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    Harness {
        _dir: dir,
        handle,
        conn: Arc::new(ParkingMutex::new(conn)),
    }
}

/// 落「我喜欢猫」（旧，效价 +0.9）与「我不喜欢猫」（新，效价 -0.5），
/// 再走**生产同款 L1**（`pick_conflict_candidates`）挑出候选。
/// 断言候选存在即证明 L1 判据（极性相反 + 效价差 ≥0.6 + 余弦 ≥ 查表阈值）成立。
fn seed_and_pick(h: &Harness, cfg: &ConfidenceConfig) -> ConflictCandidate {
    let old = test_mem("old-1", OLD_CONTENT, OLD_VALENCE, 1_000);
    let new = test_mem("new-1", NEW_CONTENT, NEW_VALENCE, 2_000);
    let guard = h.conn.lock();
    crate::anima::repository::insert(&guard, &old).expect("insert old failed");
    crate::anima::repository::insert(&guard, &new).expect("insert new failed");
    let min_cosine = crate::anima::immune::resolve_min_cosine(
        cfg,
        "hash",
        &crate::anima::embedder::ThresholdOverrides::default(),
    );
    let mut hits = crate::anima::immune::pick_conflict_candidates(
        &guard,
        &new.id,
        &new.embedding,
        &new.content,
        new.valence,
        "hash",
        min_cosine,
        cfg,
    )
    .expect("pick_conflict_candidates failed");
    assert_eq!(
        hits.len(),
        1,
        "前置条件：L1 必须命中 1 个候选（否则后面的断言都是在测空气）"
    );
    hits.remove(0)
}

/// 行状态（supersedes_id, revision）
fn row_state(h: &Harness, id: &str) -> (Option<String>, i64) {
    let guard = h.conn.lock();
    guard
        .query_row(
            "SELECT supersedes_id, revision FROM anima_memories WHERE id = ?1",
            rusqlite::params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("row_state failed")
}

fn revise_audit_count(h: &Harness, id: &str) -> i64 {
    let guard = h.conn.lock();
    guard
        .query_row(
            "SELECT COUNT(*) FROM anima_audit_log WHERE op = 'revise' AND memory_id = ?1",
            rusqlite::params![id],
            |r| r.get(0),
        )
        .unwrap_or(-1)
}

/// 事件收集（`select!`/`try_send` 那套是给"流式 + 固定超时"用的；
/// 这里 emit 在调用栈内**同步**派发，`await` 返回后再读即可，不会错过）。
fn collect_events(
    handle: &tauri::AppHandle<tauri::test::MockRuntime>,
) -> Arc<ParkingMutex<Vec<MemoryRevisedPayload>>> {
    let seen: Arc<ParkingMutex<Vec<MemoryRevisedPayload>>> = Arc::new(ParkingMutex::new(vec![]));
    let sink = seen.clone();
    handle.listen(EVENT_ANIMA_MEMORY_REVISED, move |ev| {
        if let Ok(p) = serde_json::from_str::<MemoryRevisedPayload>(ev.payload()) {
            sink.lock().push(p);
        }
    });
    seen
}

fn collect_graph_changed(
    handle: &tauri::AppHandle<tauri::test::MockRuntime>,
) -> Arc<ParkingMutex<usize>> {
    let n: Arc<ParkingMutex<usize>> = Arc::new(ParkingMutex::new(0));
    let sink = n.clone();
    handle.listen(crate::events::EVENT_ANIMA_GRAPH_CHANGED, move |_| {
        *sink.lock() += 1;
    });
    n
}

/// (level, message) 日志收集 —— 走 `EVENT_BROADCAST_LOG`（`emit_log` 的真实出口）
fn collect_logs(
    handle: &tauri::AppHandle<tauri::test::MockRuntime>,
) -> Arc<ParkingMutex<Vec<(String, String)>>> {
    let logs: Arc<ParkingMutex<Vec<(String, String)>>> = Arc::new(ParkingMutex::new(vec![]));
    let sink = logs.clone();
    handle.listen(crate::events::EVENT_BROADCAST_LOG, move |ev| {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(ev.payload()) {
            let level = v["level"].as_str().unwrap_or("").to_string();
            let msg = v["message"].as_str().unwrap_or("").to_string();
            sink.lock().push((level, msg));
        }
    });
    logs
}

fn ok_verdict(json: &str) -> Result<LlmResponse, LlmCallError> {
    Ok(LlmResponse {
        text: json.to_string(),
        tokens_in: 5,
        tokens_out: 5,
    })
}

/// **验收 #1（全链）**：L1 候选（真实 DB + 真实 pick）→ L2 判定（mock LLM 判冲突 0.9）
/// → `apply_revision` 落地 → audit → 事件。
///
/// 断言链覆盖验收表的全部要素：`revision==2` / `supersedes_id==旧 id` /
/// `anima_audit_log` 有 `op='revise'` 行 / `effective_score(false,false,cfg)==0.3` /
/// 收到 `anima://memory-revised` 且 payload 四字段正确 / 旧行不删不 revoke。
#[tokio::test]
async fn test_l2_full_chain_revises_and_emits_event() {
    let h = setup();
    // L2 已开启（灰度默认是关；"开了之后确实会修订"是本用例要证的事）
    let cfg = ConfidenceConfig {
        llm_judge: true,
        ..ConfidenceConfig::default()
    };
    let cand = seed_and_pick(&h, &cfg);
    let seen = collect_events(&h.handle);
    let graph = collect_graph_changed(&h.handle);
    let mock = Arc::new(MockLlmCaller::new(vec![ok_verdict(
        r#"{"conflict":true,"confidence":0.9}"#,
    )]));

    let out = run_conflict_revision(
        &h.handle,
        h.conn.clone(),
        cand,
        &cfg,
        &CancelToken::new(),
        Some(mock.clone()),
    )
    .await;

    assert_eq!(out, Some(2), "L2 判定通过后应返回新版本号 2");
    assert_eq!(mock.call_count(), 1, "只判定一次（单候选、不重试）");

    let (supersedes, revision) = row_state(&h, "new-1");
    assert_eq!(
        supersedes.as_deref(),
        Some("old-1"),
        "新记忆 supersedes 旧 id"
    );
    assert_eq!(revision, 2, "revision = 旧 revision + 1");
    assert_eq!(
        revise_audit_count(&h, "new-1"),
        1,
        "必须留一条 op='revise' 审计"
    );

    // 旧行**不删不 revoke**（修正不覆盖 —— 文档 §16.2 第 3 条）
    {
        let guard = h.conn.lock();
        let (revoked, archived): (i64, i64) = guard
            .query_row(
                "SELECT is_revoked, is_archived FROM anima_memories WHERE id = 'old-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(revoked, 0, "旧版不得被 revoke");
        assert_eq!(archived, 0, "旧版不得被归档（单簇活跃版本未超上限）");
    }

    // 旧版降权 ×0.3 —— 这正是"修正不覆盖"的可观测后果
    assert!(
        (crate::anima::immune::effective_score(false, false, &cfg) - 0.3).abs() < 1e-6,
        "被 supersede 的旧版有效得分必须是 supersededDecay(0.3)"
    );
    assert!((cfg.superseded_decay - 0.3).abs() < 1e-6);

    // 事件：payload 四字段严格照 `扩展规格` 的 v1.6/v2.0「events_ipc」节
    let seen = seen.lock();
    assert_eq!(seen.len(), 1, "恰好一条 anima://memory-revised");
    let p = &seen[0];
    assert_eq!(p.memory_id, "new-1");
    assert_eq!(p.superseded_id, "old-1");
    assert_eq!(p.revision, 2);
    assert!((p.confidence - 0.9).abs() < 1e-6);
    assert_eq!(*graph.lock(), 1, "修订后必须通知星图失效（节点权重变了）");
}

/// **验收 #2（灰度默认）**：`llmJudge` 未配置 = `false` → L1 命中**只记日志、不动数据**。
///
/// 刻意用 `ConfidenceConfig::default()`：这条用例同时钉住"默认值是 false"这一裁决
/// （文档字面写 true 的显式偏离）。变异验证：把默认值改回 `true` → 本用例变红
/// （mock 会被调用、revision 会变 2、info 日志会变成别的）。
#[tokio::test]
async fn test_llm_judge_off_logs_only_and_touches_no_data() {
    let h = setup();
    // 刻意用 `ConfidenceConfig::default()`：这条用例钉住"**未配置** → 关闭 L2"
    // 这一灰度默认值（文档字面写 true 的显式偏离）。
    // ⚠️ 这里**不写前置断言** `assert!(!cfg.llm_judge)`：那会让"默认值被人改回 true"
    // 这种变异在**前置条件**处就短路失败，从而掩盖"行为断言是否真的抓得住它"。
    // 默认值本身由 `immune::test_confidence_config_default_llm_judge_off` 单点钉住。
    let cfg = ConfidenceConfig::default();
    let cand = seed_and_pick(&h, &cfg);
    let seen = collect_events(&h.handle);
    let logs = collect_logs(&h.handle);
    let mock = Arc::new(MockLlmCaller::new(vec![ok_verdict(
        r#"{"conflict":true,"confidence":0.99}"#,
    )]));

    let out = run_conflict_revision(
        &h.handle,
        h.conn.clone(),
        cand,
        &cfg,
        &CancelToken::new(),
        Some(mock.clone()),
    )
    .await;

    assert!(out.is_none(), "llmJudge 关闭时不得修订");
    assert_eq!(
        mock.call_count(),
        0,
        "llmJudge 关闭时**不得**发起任何 LLM 调用"
    );
    let (supersedes, revision) = row_state(&h, "new-1");
    assert!(supersedes.is_none(), "supersedes_id 必须仍为 NULL");
    assert_eq!(revision, 1, "revision 必须仍为 1");
    assert_eq!(revise_audit_count(&h, "new-1"), 0, "不得有 revise 审计行");
    assert!(seen.lock().is_empty(), "不得发 memory-revised 事件");

    let logs = logs.lock();
    assert!(
        logs.iter()
            .any(|(lvl, msg)| lvl == "info" && msg.contains("llmJudge 关闭")),
        "必须留下 L1 命中的 info 日志（灰度期唯一可观测面），实际: {logs:?}"
    );
}

/// **验收 #3（置信度不足）**：L2 判了 conflict 但 confidence 0.5 < 门槛 0.8 → 不修订。
#[tokio::test]
async fn test_l2_low_confidence_does_not_revise() {
    let h = setup();
    let cfg = ConfidenceConfig {
        llm_judge: true,
        ..ConfidenceConfig::default()
    };
    let cand = seed_and_pick(&h, &cfg);
    let seen = collect_events(&h.handle);
    let mock = Arc::new(MockLlmCaller::new(vec![ok_verdict(
        r#"{"conflict":true,"confidence":0.5}"#,
    )]));

    let out = run_conflict_revision(
        &h.handle,
        h.conn.clone(),
        cand,
        &cfg,
        &CancelToken::new(),
        Some(mock),
    )
    .await;

    assert!(out.is_none(), "confidence 0.5 < 0.8 不得修订");
    let (supersedes, revision) = row_state(&h, "new-1");
    assert!(supersedes.is_none());
    assert_eq!(revision, 1);
    assert_eq!(revise_audit_count(&h, "new-1"), 0);
    assert!(seen.lock().is_empty());
}

/// **独立复核（2026-09-22，验证 agent 新增）**：provider 返回**非 JSON 散文**时必须走
/// 与 transport 失败**同一条降级路径**（warn + 不动数据），而**不是**被当成「判为无矛盾」。
///
/// 为什么加这条：既有 `test_l2_llm_failure_degrades_without_touching_data` 覆盖的是
/// 调用器返 `Err`（超时/网络），而真实 provider 的**常见**失败面是"拿到了响应但内容不可解析"
/// （回散文、回 markdown、回别的 schema）。两者不是同一件事：把 parse 失败静默折成
/// `ConflictVerdict { conflict: false }` 会让 L2 在真实 provider 上**永远不动作**，
/// 且与"真的判了无矛盾"在日志上不可区分——正是本项目记过的「静默失效比报错更难查」形态。
///
/// 变异验证：把 `judge_conflict` 的 `parse_conflict_verdict(&resp.text).ok_or_else(..)` 换成
/// `.unwrap_or(ConflictVerdict { conflict: false, confidence: 0.0 })` → 本用例的 warn 断言变红
/// （只剩"常态"的 info 日志，用户看到的是"判过了、不冲突"）。
#[tokio::test]
async fn test_l2_unparsable_llm_text_degrades_like_failure() {
    let h = setup();
    let cfg = ConfidenceConfig {
        llm_judge: true,
        ..ConfidenceConfig::default()
    };
    let cand = seed_and_pick(&h, &cfg);
    let seen = collect_events(&h.handle);
    let logs = collect_logs(&h.handle);
    // 典型真实输出：模型没按 schema 回，而是一句结论性散文
    let mock = Arc::new(MockLlmCaller::new(vec![ok_verdict(
        "这两条记忆并不冲突，可以并存。",
    )]));

    let out = run_conflict_revision(
        &h.handle,
        h.conn.clone(),
        cand,
        &cfg,
        &CancelToken::new(),
        Some(mock.clone()),
    )
    .await;

    assert!(out.is_none(), "解析不了的响应不得导致修订");
    assert_eq!(
        mock.call_count(),
        1,
        "确实发起了判定（否则本用例测的是别的路径）"
    );
    let (supersedes, revision) = row_state(&h, "new-1");
    assert!(supersedes.is_none(), "supersedes_id 必须仍为 NULL");
    assert_eq!(revision, 1, "revision 必须仍为 1");
    assert_eq!(revise_audit_count(&h, "new-1"), 0, "不得有 revise 审计行");
    assert!(seen.lock().is_empty(), "不得发 memory-revised 事件");

    let logs = logs.lock();
    assert!(
        logs.iter()
            .any(|(lvl, msg)| lvl == "warn" && msg.contains("合法 JSON")),
        "必须留一条 warn（解析失败 ≠ 判为无矛盾），实际: {logs:?}"
    );
}

/// **验收 #4（LLM 失败降级）**：调用器返 `Err` → 不修订、不动数据、有 warn 日志。
#[tokio::test]
async fn test_l2_llm_failure_degrades_without_touching_data() {
    let h = setup();
    let cfg = ConfidenceConfig {
        llm_judge: true,
        ..ConfidenceConfig::default()
    };
    let cand = seed_and_pick(&h, &cfg);
    let seen = collect_events(&h.handle);
    let logs = collect_logs(&h.handle);
    let mock = Arc::new(MockLlmCaller::new(vec![Err(LlmCallError {
        timed_out: true,
        message: "模拟超时".into(),
    })]));

    let out = run_conflict_revision(
        &h.handle,
        h.conn.clone(),
        cand,
        &cfg,
        &CancelToken::new(),
        Some(mock),
    )
    .await;

    assert!(out.is_none(), "LLM 失败不得修订");
    let (supersedes, revision) = row_state(&h, "new-1");
    assert!(supersedes.is_none());
    assert_eq!(revision, 1);
    assert_eq!(revise_audit_count(&h, "new-1"), 0);
    assert!(seen.lock().is_empty());
    let logs = logs.lock();
    assert!(
        logs.iter().any(|(lvl, msg)| lvl == "warn"
            && msg.contains("L2 矛盾判定失败")
            && msg.contains("timed_out=true")),
        "降级必须留 warn（且带 timed_out 事实），实际: {logs:?}"
    );
}

/// **验收 #6（取消）**：`cancel.set()` 后启动 L2 → 不发生 `apply_revision`，且立即退出。
#[tokio::test]
async fn test_l2_cancel_before_llm_skips_revision() {
    let h = setup();
    let cfg = ConfidenceConfig {
        llm_judge: true,
        ..ConfidenceConfig::default()
    };
    let cand = seed_and_pick(&h, &cfg);
    let seen = collect_events(&h.handle);
    let mock = Arc::new(MockLlmCaller::new(vec![ok_verdict(
        r#"{"conflict":true,"confidence":0.99}"#,
    )]));
    let cancel = CancelToken::new();
    cancel.cancel();

    let started = std::time::Instant::now();
    let out = run_conflict_revision(
        &h.handle,
        h.conn.clone(),
        cand,
        &cfg,
        &cancel,
        Some(mock.clone()),
    )
    .await;
    let elapsed = started.elapsed();

    assert!(out.is_none(), "已取消 → 不得修订");
    assert_eq!(mock.call_count(), 0, "已取消 → 连 LLM 都不该发");
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "已取消必须立刻退出（实际 {elapsed:?}）"
    );
    assert_eq!(row_state(&h, "new-1").1, 1, "revision 仍为 1");
    assert!(seen.lock().is_empty());
}

/// **取消检查点 3（`apply_revision` 前）**：LLM 已返回、期间令牌被置位 →
/// 必须**在改数据之前**打住（关机路径 3s join 承诺依赖这一点）。
#[tokio::test]
async fn test_l2_cancel_after_llm_skips_revision() {
    struct CancellingCaller {
        token: CancelToken,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl crate::anima::llm_caller::LlmCaller for CancellingCaller {
        async fn complete(
            &self,
            _prompt: &str,
            _max_tokens: u64,
            _temperature: f32,
        ) -> Result<LlmResponse, LlmCallError> {
            self.calls.fetch_add(1, AtomicOrdering::SeqCst);
            // 模拟"关机会话正好在 LLM 往返期间发生"
            self.token.cancel();
            ok_verdict(r#"{"conflict":true,"confidence":0.99}"#)
        }
    }

    let h = setup();
    let cfg = ConfidenceConfig {
        llm_judge: true,
        ..ConfidenceConfig::default()
    };
    let cand = seed_and_pick(&h, &cfg);
    let seen = collect_events(&h.handle);
    let caller = Arc::new(CancellingCaller {
        token: CancelToken::new(),
        calls: AtomicUsize::new(0),
    });

    let out = run_conflict_revision(
        &h.handle,
        h.conn.clone(),
        cand,
        &cfg,
        &caller.token.clone(),
        Some(caller.clone()),
    )
    .await;

    assert!(out.is_none(), "LLM 返回后令牌已置位 → 不得修订");
    assert_eq!(caller.calls.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(row_state(&h, "new-1").1, 1, "revision 仍为 1");
    assert_eq!(revise_audit_count(&h, "new-1"), 0);
    assert!(seen.lock().is_empty());
}

/// **验收 #7（事务原子性，走完整 L2 路径）**：audit 写入失败 →
/// `supersedes_id`/`revision` 必须**未被修改**（ROLLBACK 生效），且不发事件。
/// 变异验证：把 `apply_revision` 的 `Transaction::new_unchecked(IMMEDIATE)` 去掉
/// → UPDATE 会留下 → 本用例变红。
#[tokio::test]
async fn test_l2_apply_revision_failure_leaves_data_untouched() {
    let h = setup();
    let cfg = ConfidenceConfig {
        llm_judge: true,
        ..ConfidenceConfig::default()
    };
    let cand = seed_and_pick(&h, &cfg);
    let seen = collect_events(&h.handle);
    let logs = collect_logs(&h.handle);
    // 让 audit 插入必失败（真实磁盘/迁移故障形态：表不存在）
    {
        let guard = h.conn.lock();
        guard
            .execute_batch("ALTER TABLE anima_audit_log RENAME TO anima_audit_log_bak")
            .unwrap();
    }
    let mock = Arc::new(MockLlmCaller::new(vec![ok_verdict(
        r#"{"conflict":true,"confidence":0.9}"#,
    )]));

    let out = run_conflict_revision(
        &h.handle,
        h.conn.clone(),
        cand,
        &cfg,
        &CancelToken::new(),
        Some(mock),
    )
    .await;

    assert!(out.is_none(), "apply_revision 失败 → 不得报告修订成功");
    let (supersedes, revision) = row_state(&h, "new-1");
    assert!(
        supersedes.is_none(),
        "audit 失败必须整笔回滚：supersedes_id 仍是 NULL，实际 {supersedes:?}"
    );
    assert_eq!(revision, 1, "audit 失败必须整笔回滚：revision 仍是 1");
    assert!(seen.lock().is_empty(), "未提交成功不得发事件");
    assert!(
        logs.lock()
            .iter()
            .any(|(lvl, msg)| lvl == "warn" && msg.contains("已回滚")),
        "回滚必须留 warn（不许静默）"
    );
}
