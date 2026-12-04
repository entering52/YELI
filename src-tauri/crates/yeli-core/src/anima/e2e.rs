//! L3 Agent 核心层 — Anima 记忆系统端到端（e2e）测试
//!
//! 用真实 SQLite 文件（tempfile）+ tauri mock runtime + 完整 anima_* 命令函数调用链，
//! 覆盖命令全功能：remember / recall / get_mood / reflect /
//! wander / stats / delete_memory / export / clear_all。（做梦命令已随梦境模块下线）
//! 规则: R3.4.1, R8.6.4, 限制 67（检索排序行为断言）

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use rusqlite::{params, Connection};
use tauri::{AppHandle, Manager};

use super::ann;
use super::backup::anima_export;
use super::commands::{
    anima_clear_all, anima_delete_memory, anima_get_mood, anima_recall, anima_reflect,
    anima_remember, anima_start_reembed, anima_stats, anima_stop_reembed, anima_wander,
    spawn_auto_reembed_if_stale, AnimaState,
};
use super::embedder::{Embedder, EmbedderKind, HashEmbedder, ResolvedEmbedder};
use super::model::{EmbedderStatusKind, EmbeddingStatus, Memory, MemoryType, RememberInput};
use super::retrieval::UI_DEFAULT_TOP_K;
use super::soul::MoodState;
use super::{db, repository};

use crate::runtime::history::now_secs;

/// 梦境聚类用的相似文本簇（相互余弦需 > 0.75）
const CLUSTER_TEXTS: [&str; 4] = [
    "今天在公园散步很开心",
    "今天在公园散步很开心呀",
    "今天在公园散步很开心呢",
    "今天在公园散步很开心哦",
];
const CLUSTER_QUERY: &str = "今天在公园散步";
const UNRELATED_TEXT: &str = "数据库索引性能优化";

/// 真实 SQLite 文件 + 完整表结构 + 手构 AnimaState（与 commands.rs 测试同一模式）
fn build_state(dir: &tempfile::TempDir) -> AnimaState {
    let db_path = dir.path().join("yeli.db");
    let conn = Connection::open(&db_path).expect("open db failed");
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;",
    )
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
        embedder: Arc::new(RwLock::new(resolved.clone())),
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

async fn remember(handle: &AppHandle<tauri::test::MockRuntime>, content: &str) -> Memory {
    remember_full(handle, content, None, None, None, None, None).await
}

async fn remember_full(
    handle: &AppHandle<tauri::test::MockRuntime>,
    content: &str,
    memory_type: Option<MemoryType>,
    valence: Option<f32>,
    arousal: Option<f32>,
    importance: Option<f32>,
    tags: Option<Vec<String>>,
) -> Memory {
    anima_remember(
        handle.clone(),
        RememberInput {
            content: content.to_string(),
            memory_type,
            valence,
            arousal,
            importance,
            tags,
            ..Default::default()
        },
    )
    .await
    .expect("anima_remember failed")
}

/// 直接构造一条已归档记忆（模拟历史数据）
fn insert_archived_memory(conn: &Connection, content: &str, id: &str, age_days: i64) {
    let now = now_secs();
    let mem = Memory {
        id: id.to_string(),
        content: content.to_string(),
        memory_type: MemoryType::Episodic,
        embedding: HashEmbedder.embed(content),
        embedding_dim: 256,
        embedding_model: "hash".into(),
        valence: 0.0,
        arousal: 0.3,
        stability: 0.5,
        importance: 0.1,
        access_count: 0,
        created_at: now - age_days * 86_400,
        last_accessed: now - age_days * 86_400,
        source: "test".into(),
        tags: vec![],
        is_archived: true,
        base_stability: Some(0.5),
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
    repository::insert(conn, &mem).expect("insert archived failed");
}

fn count_rows(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {}", table), [], |r| r.get(0))
        .expect("count failed")
}

// ── ① remember: 自动情绪估计 / 显式覆盖 / tags / mood log ──────────

#[tokio::test]
async fn test_e2e_remember_auto_emotion_and_overrides() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    // 自动情绪估计：开心 +0.3 valence，「！」高唤醒 +0.2 arousal
    let mem1 = remember(&handle, "今天在公园散步很开心！").await;
    assert!(mem1.valence > 0.2, "auto valence = {}", mem1.valence);
    assert!(mem1.arousal > 0.3, "auto arousal = {}", mem1.arousal);
    assert!(matches!(mem1.memory_type, MemoryType::Episodic));
    assert_eq!(mem1.importance, 0.5);
    assert_eq!(mem1.access_count, 0);
    assert_eq!(mem1.source, "user");
    assert!(!mem1.is_archived);
    assert!((mem1.stability - (1.0 + mem1.arousal * 2.0)).abs() < 1e-6);
    // 疲劳机制已随节律模块下线：fatigue_at_write 恒落 0
    assert_eq!(mem1.fatigue_at_write, 0.0);
    assert!(mem1.tags.is_empty());
    assert!(!mem1.id.is_empty());

    // 显式覆盖 + 自定义 tags
    let mem2 = remember_full(
        &handle,
        "中立内容",
        Some(MemoryType::Semantic),
        Some(-0.7),
        Some(0.2),
        Some(0.9),
        Some(vec!["测试".to_string(), "tag2".to_string()]),
    )
    .await;
    assert_eq!(mem2.valence, -0.7);
    assert_eq!(mem2.arousal, 0.2);
    assert_eq!(mem2.importance, 0.9);
    assert!(matches!(mem2.memory_type, MemoryType::Semantic));
    assert_eq!(mem2.tags, vec!["测试".to_string(), "tag2".to_string()]);

    // 每次 remember 写一条 mood_log
    {
        let guard = conn.lock();
        assert_eq!(count_rows(&guard, "anima_mood_log"), 2);
    }

    let stats = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats.active_count, 2);
}

// ── ② recall: 五维检索排序 / 强化持久化 / 联想边 ────────────────────

#[tokio::test]
async fn test_e2e_recall_reinforces_and_associates() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    for t in &CLUSTER_TEXTS[..3] {
        remember(&handle, t).await;
    }
    remember(&handle, UNRELATED_TEXT).await;

    let results = anima_recall(
        handle.clone(),
        CLUSTER_QUERY.to_string(),
        Some(5),
        None,
        None,
    )
    .await
    .expect("recall failed");
    assert!(!results.is_empty());

    // 语义最相关的记忆排第一
    let contents: Vec<&str> = results.iter().map(|r| r.memory.content.as_str()).collect();
    assert!(
        CLUSTER_TEXTS[..3].contains(&contents[0]),
        "top result should be cluster memory, got: {contents:?}"
    );
    assert!(
        CLUSTER_TEXTS[..3].iter().all(|t| contents.contains(t)),
        "all cluster memories should be recalled: {contents:?}"
    );

    // 五维打分产物：relevance / retention / final_score / feeling 非空
    let top = &results[0];
    assert!(top.relevance > 0.3, "relevance = {}", top.relevance);
    assert!(top.retention > 0.0);
    assert!(top.final_score > 0.0);
    assert!(!top.feeling.is_empty());
    assert!(top.memory.access_count >= 1);

    // 强化持久化：access_count +1、stability 非减（新记忆 retention≈1）
    {
        let guard = conn.lock();
        let all = repository::load_all_active(&guard).expect("load failed");
        let m = all
            .iter()
            .find(|m| m.content == CLUSTER_TEXTS[0])
            .expect("cluster memory missing from DB");
        assert_eq!(m.access_count, 1, "reinforce should persist access_count");
        // 初始 stability = 1.0 + arousal*2.0 = 1.6（无高唤醒词）
        assert!(m.stability >= 1.6, "stability = {}", m.stability);
    }

    // 相邻结果之间写入 0.1 联想边
    {
        let guard = conn.lock();
        let neighbors =
            repository::neighbors(&guard, &results[0].memory.id).expect("neighbors failed");
        assert!(!neighbors.is_empty(), "adjacent recall should create edges");
    }
}

/// 回归（2026-09-21）：一次 recall 扇出命中 N 条记忆时，mood_log **整批只写 1 条末态记录**。
///
/// 背景：`ts` 是毫秒墙钟主键，原实现逐条 INSERT，同一毫秒内第 2..N 次会撞主键
/// 被静默丢弃（实测 09-18 当日 84 次试写丢 14 条 ≈ 16.7%）。修复后逐条 perturb 仍
/// 逐条生效（心境演化曲线不变），落库收敛为批次末态一条。
#[tokio::test]
async fn test_e2e_recall_mood_log_is_batched_single_row() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    for t in &CLUSTER_TEXTS[..3] {
        remember(&handle, t).await;
    }
    let before = {
        let guard = conn.lock();
        count_rows(&guard, "anima_mood_log")
    };
    assert_eq!(before, 3, "3 次 remember（单次 perturb）→ 3 条日志");

    let results = anima_recall(
        handle.clone(),
        CLUSTER_QUERY.to_string(),
        Some(5),
        None,
        None,
    )
    .await
    .expect("recall failed");
    assert!(
        results.len() >= 2,
        "本用例需一次命中 ≥2 条才算覆盖扇出，got {}",
        results.len()
    );

    let mood = anima_get_mood(handle.clone()).await.expect("mood failed");
    let guard = conn.lock();
    // 断言 1：整批只新增 1 条。修复前是 N 条尝试、第 2..N 条被主键拒绝。
    assert_eq!(
        count_rows(&guard, "anima_mood_log"),
        before + 1,
        "一次 recall 扇出应只写 1 条 mood_log"
    );
    // 断言 2：落库的是批次**末态**（而非首条中间态），须与内存心境一致。
    let (v, a): (f32, f32) = guard
        .query_row(
            "SELECT valence, arousal FROM anima_mood_log ORDER BY ts DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("last mood_log row");
    assert!(
        (v - mood.valence).abs() < 1e-6 && (a - mood.arousal).abs() < 1e-6,
        "落库应为末态：db=({v}, {a}) mood=({}, {})",
        mood.valence,
        mood.arousal
    );
}

// ── ③ mood: 负面偏差（负面 alpha 0.25 > 正面 0.15）─────────────────

/// 在独立 app 中施加单次显式情绪冲击，返回基线到冲击后的 valence 位移
async fn single_shock(valence: f32) -> f32 {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    let before = anima_get_mood(handle.clone()).await.expect("mood failed");
    remember_full(
        &handle,
        "shock",
        Some(MemoryType::Episodic),
        Some(valence),
        Some(0.5),
        None,
        None,
    )
    .await;
    let after = anima_get_mood(handle.clone()).await.expect("mood failed");

    // 每次 remember 写一条 mood_log
    {
        let guard = conn.lock();
        assert_eq!(count_rows(&guard, "anima_mood_log"), 1);
    }

    (before.valence - after.valence).abs()
}

#[tokio::test]
async fn test_e2e_mood_negative_bias() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let handle = build_app(state);

    let base = anima_get_mood(handle.clone()).await.expect("mood failed");
    assert_eq!(base.valence, 0.1);
    assert_eq!(base.arousal, 0.3);

    // 正/负冲击各自从基线独立测量，避免顺序依赖的残留影响
    let up = single_shock(0.8).await;
    let down = single_shock(-0.8).await;

    assert!(up > 0.0, "positive event should raise mood, up = {up}");
    assert!(
        down > 0.0,
        "negative event should lower mood, down = {down}"
    );
    // 坏事件冲击强度显著大于好事（0.25 > 0.15）
    assert!(
        down > up * 1.5,
        "negative bias violated: down {down} vs up {up}"
    );
}

// ── ④ wander: 沿联想网络游走 ───────────────────────────────────────

#[tokio::test]
async fn test_e2e_wander_follows_association_network() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    let m1 = remember(&handle, CLUSTER_TEXTS[0]).await;
    let m2 = remember(&handle, CLUSTER_TEXTS[1]).await;
    let m3 = remember(&handle, CLUSTER_TEXTS[2]).await;
    let isolated = remember(&handle, UNRELATED_TEXT).await;

    // 相似记忆之间已建立联想边
    {
        let guard = conn.lock();
        let neighbors = repository::neighbors(&guard, &m1.id).expect("neighbors failed");
        assert!(neighbors.len() >= 2, "m1 neighbors = {neighbors:?}");
        let neighbor_ids: Vec<&str> = neighbors.iter().map(|(id, _)| id.as_str()).collect();
        assert!(neighbor_ids.contains(&m2.id.as_str()));
        assert!(neighbor_ids.contains(&m3.id.as_str()));
    }

    // 沿联想网络游走：路径上的每条记忆都属于相似簇
    let path = anima_wander(handle.clone(), m1.id.clone(), Some(4))
        .await
        .expect("wander failed");
    assert!(!path.is_empty(), "wander from clustered memory should move");
    for hop in &path {
        assert!(
            CLUSTER_TEXTS[..3].contains(&hop.content.as_str()),
            "wander hopped to unrelated: {}",
            hop.content
        );
    }

    // 孤立记忆无联想边 → 原地不动
    let path_isolated = anima_wander(handle.clone(), isolated.id.clone(), Some(4))
        .await
        .expect("wander failed");
    assert!(path_isolated.is_empty());
}

// ── ⑤ reflect: 自我反思文本生成（不再持久化） ───────────────────────

#[tokio::test]
async fn test_e2e_reflect_persona_persistence() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let handle = build_app(state);

    // 空库 → 白纸
    let blank = anima_reflect(handle.clone()).await.expect("reflect failed");
    assert_eq!(blank, "我还没有任何记忆，我是一张白纸。");

    remember(&handle, CLUSTER_TEXTS[0]).await;
    remember_full(
        &handle,
        "学会了配置数据库索引",
        None,
        None,
        None,
        Some(0.9),
        Some(vec!["技术".to_string()]),
    )
    .await;

    let identity = anima_reflect(handle.clone()).await.expect("reflect failed");
    assert!(identity.contains("2 段记忆"), "identity: {identity}");
    assert!(identity.contains("我承载着"), "identity: {identity}");
    assert!(identity.contains("心境"), "identity: {identity}");

    // 反思文本不再写入 anima_persona（该表已由迁移 v22 DROP）：再反思一次仍应给出最新统计
    let identity2 = anima_reflect(handle.clone()).await.expect("reflect failed");
    assert!(identity2.contains("2 段记忆"), "identity2: {identity2}");
}

// ── ⑥ stats: 数值统计 ──────────────────────────────────────────────

#[tokio::test]
async fn test_e2e_stats_counts() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    let stats0 = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats0.active_count, 0);
    assert_eq!(stats0.subconscious_count, 0);
    assert_eq!(stats0.dream_insights, 0);
    assert_eq!(stats0.avg_retention, 0.0);
    assert_eq!(stats0.mood.valence, 0.1);

    remember(&handle, CLUSTER_TEXTS[0]).await;
    remember(&handle, UNRELATED_TEXT).await;

    let stats1 = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats1.active_count, 2);
    assert!(
        stats1.avg_retention > 0.9,
        "avg_retention = {}",
        stats1.avg_retention
    );

    // 构造一条已归档记忆 → subconscious_count 计数
    {
        let guard = conn.lock();
        insert_archived_memory(&guard, "被遗忘的旧事", "arch-1", 300);
    }
    let stats2 = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats2.active_count, 2);
    assert_eq!(stats2.subconscious_count, 1);
    assert_eq!(stats2.dream_insights, 0);
}

// ── ⑧ delete_memory ────────────────────────────────────────────────

#[tokio::test]
async fn test_e2e_delete_memory() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let handle = build_app(state);

    let m1 = remember(&handle, CLUSTER_TEXTS[0]).await;
    remember(&handle, UNRELATED_TEXT).await;

    let stats1 = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats1.active_count, 2);

    anima_delete_memory(handle.clone(), m1.id.clone())
        .await
        .expect("delete failed");
    let stats2 = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats2.active_count, 1);

    let results = anima_recall(handle.clone(), "公园".to_string(), Some(5), None, None)
        .await
        .expect("recall failed");
    assert!(
        !results.iter().any(|r| r.memory.id == m1.id),
        "deleted memory should not be recalled"
    );

    // 删除不存在的 id 不报错（幂等）
    anima_delete_memory(handle.clone(), "no-such-id".to_string())
        .await
        .expect("delete non-existent should be ok");
}

// ── ⑨ export: 真实 JSONL 文件导出 ──────────────────────────────────

#[tokio::test]
async fn test_e2e_export_real_file() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let handle = build_app(state);

    remember(&handle, CLUSTER_TEXTS[0]).await;
    remember_full(
        &handle,
        UNRELATED_TEXT,
        Some(MemoryType::Semantic),
        None,
        None,
        Some(0.8),
        Some(vec!["技术".to_string()]),
    )
    .await;

    let path = dir.path().join("memories.jsonl");
    let count = anima_export(handle.clone(), path.to_str().expect("path").to_string())
        .await
        .expect("export failed");
    assert_eq!(count, 2);

    let content = std::fs::read_to_string(&path).expect("read export failed");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 2);
    for line in &lines {
        let mem: Memory = serde_json::from_str(line).expect("bad JSONL line");
        assert!(
            mem.content == CLUSTER_TEXTS[0] || mem.content == UNRELATED_TEXT,
            "unexpected exported content: {}",
            mem.content
        );
    }
}

// ── ⑩ clear_all: 清库 + mood 重置 ──────────────────────────────────

#[tokio::test]
async fn test_e2e_clear_all_resets_everything() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    for t in CLUSTER_TEXTS {
        remember(&handle, t).await;
    }
    anima_recall(
        handle.clone(),
        CLUSTER_QUERY.to_string(),
        Some(5),
        None,
        None,
    )
    .await
    .expect("recall failed");
    anima_reflect(handle.clone()).await.expect("reflect failed");

    // 三表均非空
    {
        let guard = conn.lock();
        assert_eq!(count_rows(&guard, "anima_memories"), 4);
        assert!(count_rows(&guard, "anima_associations") > 0);
        assert!(count_rows(&guard, "anima_mood_log") > 0);
    }

    anima_clear_all(handle.clone()).await.expect("clear failed");

    let stats = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats.active_count, 0);
    assert_eq!(stats.subconscious_count, 0);
    assert_eq!(stats.dream_insights, 0);

    // 心境重置回基线
    let mood = anima_get_mood(handle.clone()).await.expect("mood failed");
    assert_eq!(mood.valence, 0.1);
    assert_eq!(mood.arousal, 0.3);

    // 三表全部清空
    {
        let guard = conn.lock();
        assert_eq!(count_rows(&guard, "anima_memories"), 0);
        assert_eq!(count_rows(&guard, "anima_associations"), 0);
        assert_eq!(count_rows(&guard, "anima_mood_log"), 0);
    }

    // 清库后再反思 → 白纸
    let blank = anima_reflect(handle.clone()).await.expect("reflect failed");
    assert_eq!(blank, "我还没有任何记忆，我是一张白纸。");
}

// ── ⑪ 全生命周期综合 ──────────────────────────────────────────────

#[tokio::test]
async fn test_e2e_full_lifecycle() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    // 初始状态
    let stats0 = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats0.active_count, 0);
    assert_eq!(stats0.subconscious_count, 0);
    assert_eq!(stats0.dream_insights, 0);
    assert_eq!(stats0.avg_retention, 0.0);

    // remember → recall → mood → reflect
    let mem = remember(&handle, CLUSTER_TEXTS[0]).await;
    let results = anima_recall(handle.clone(), "公园".to_string(), Some(5), None, None)
        .await
        .expect("recall failed");
    assert!(!results.is_empty());
    assert!(results[0].relevance > 0.0);
    assert!(!results[0].feeling.is_empty());

    let mood = anima_get_mood(handle.clone()).await.expect("mood failed");
    assert!(mood.valence > 0.1 - 1e-6, "valence = {}", mood.valence);
    assert!(!mood.description.is_empty());

    let identity = anima_reflect(handle.clone()).await.expect("reflect failed");
    assert!(identity.contains("1 段记忆"), "identity: {identity}");

    let stats1 = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats1.active_count, 1);
    assert!(stats1.avg_retention > 0.9);

    // 导出真实文件
    let export_path = dir.path().join("lifecycle.jsonl");
    let n = anima_export(
        handle.clone(),
        export_path.to_str().expect("path").to_string(),
    )
    .await
    .expect("export failed");
    assert_eq!(n, 1);

    // 删除
    anima_delete_memory(handle.clone(), mem.id.clone())
        .await
        .expect("delete failed");
    let stats2 = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats2.active_count, 0);

    // 清空 → 一切归零
    anima_clear_all(handle.clone()).await.expect("clear failed");
    let stats3 = anima_stats(handle.clone()).await.expect("stats failed");
    assert_eq!(stats3.active_count, 0);
    assert_eq!(stats3.subconscious_count, 0);
    let mood_reset = anima_get_mood(handle.clone()).await.expect("mood failed");
    assert_eq!(mood_reset.valence, 0.1);
    assert_eq!(mood_reset.arousal, 0.3);
    {
        let guard = conn.lock();
        assert_eq!(count_rows(&guard, "anima_memories"), 0);
        assert_eq!(count_rows(&guard, "anima_associations"), 0);
        assert_eq!(count_rows(&guard, "anima_mood_log"), 0);
    }
}

// ── ⑫ 未初始化 state → 错误载荷 ────────────────────────────────────

#[tokio::test]
async fn test_e2e_uninitialized_state_error() {
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle();

    let err = anima_get_mood(handle.clone())
        .await
        .expect_err("should fail without managed state");
    assert_eq!(err.code, "ANIMA_ERROR");
    // R2.2.3: 具体细节只进日志，message 复用 AppError::to_payload 通用文案
    assert!(
        err.message.contains("内部处理错误"),
        "message: {}",
        err.message
    );
    assert!(!err.retryable);
}

// ── ⑬ 重嵌入：50 行 hash → 512 维目标模型，进度/幂等 ──────────────

/// 假 512 维 embedder：确定性向量（同一文本恒同向量，与内容相关）
struct FakeBge512;

impl Embedder for FakeBge512 {
    fn embed(&self, text: &str) -> Vec<f32> {
        let mut v = vec![0.0f32; 512];
        for (i, b) in text.bytes().enumerate() {
            v[i % 512] += (b as f32) * 0.01;
        }
        v[0] += 1.0;
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for x in v.iter_mut() {
                *x /= norm;
            }
        }
        v
    }
    fn dimension(&self) -> usize {
        512
    }
    fn kind(&self) -> EmbedderKind {
        EmbedderKind::BgeSmallZh
    }
}

fn insert_active_mem(conn: &Connection, id: &str, content: &str, age_secs: i64) {
    let now = now_secs();
    let mem = Memory {
        id: id.to_string(),
        embedding: HashEmbedder.embed(content),
        content: content.to_string(),
        memory_type: MemoryType::Episodic,
        embedding_dim: 256,
        embedding_model: "hash".into(),
        valence: 0.0,
        arousal: 0.3,
        stability: 0.5,
        importance: 0.1,
        access_count: 0,
        created_at: now - age_secs,
        last_accessed: now,
        source: "test".into(),
        tags: vec![],
        is_archived: false,
        base_stability: Some(0.5),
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
    repository::insert(conn, &mem).expect("insert failed");
}

#[tokio::test]
async fn test_e2e_reembed_rewrites_all_rows() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    // 50 行 hash 记忆（created_at 依次递减，保证稳定的批次顺序）
    {
        let guard = conn.lock();
        for i in 0..50 {
            insert_active_mem(
                &guard,
                &format!("reembed-{i}"),
                &format!("重嵌入测试记忆 {i}"),
                50 - i as i64,
            );
        }
        assert_eq!(count_rows(&guard, "anima_memories"), 50);
    }

    // 换成假 512 维 embedder（kind = BgeSmallZh）
    {
        let st = handle.state::<AnimaState>();
        let mut emb = st.embedder.write();
        *emb = ResolvedEmbedder {
            kind: EmbedderKind::BgeSmallZh,
            inner: Arc::new(FakeBge512),
            degraded: false,
            reason: None,
        };
    }

    // 启动重嵌入 → 立即为 reembedding
    let resp = anima_start_reembed(handle.clone())
        .await
        .expect("start reembed failed");
    assert_eq!(resp.status, "reembedding");

    // 轮询至 Ready，processed 应恰好 50
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let st = handle.state::<AnimaState>();
        let s = st.embed_status.read().to_response();
        if s.status == "ready" {
            assert_eq!(s.processed, 50, "processed = {}", s.processed);
            assert_eq!(s.pending, 0);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "reembed timeout, status = {:?}",
            s.status
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // 全部 50 行已切成 512 维 + bge-small-zh-v1.5
    {
        let guard = conn.lock();
        let target = EmbedderKind::BgeSmallZh.as_str();
        let rows = repository::load_all_active_model(&guard, target).expect("load failed");
        assert_eq!(rows.len(), 50);
        for m in &rows {
            assert_eq!(m.embedding_dim, 512, "row {}", m.id);
            assert_eq!(m.embedding_model, target, "row {}", m.id);
            assert_eq!(m.embedding.len(), 512, "row {}", m.id);
        }
        assert_eq!(
            repository::count_stale(&guard, target).expect("count failed"),
            0,
            "no stale rows should remain"
        );
    }

    // 二次启动：幂等断点 —— 无 stale → 立即 Ready + pending=0
    let resp2 = anima_start_reembed(handle.clone())
        .await
        .expect("second start failed");
    let deadline2 = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let st = handle.state::<AnimaState>();
        let s = st.embed_status.read().to_response();
        if s.status == "ready" {
            assert_eq!(s.pending, 0, "pending = {}", s.pending);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline2,
            "second reembed timeout, status = {:?}",
            s.status
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let _ = resp2;
}

// ── ⑭ 重嵌入取消：stop 在 ≤1 批内生效 ───────────────────────────

#[tokio::test]
async fn test_e2e_reembed_cancel_stops() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    // 200 行 hash（> REEMBED_BATCH=64，保证多批才有足够窗口取消）
    {
        let guard = conn.lock();
        for i in 0..200 {
            insert_active_mem(
                &guard,
                &format!("cancel-{i}"),
                &format!("取消测试记忆 {i}"),
                200 - i as i64,
            );
        }
        assert_eq!(count_rows(&guard, "anima_memories"), 200);
    }

    // 换假 512 维 embedder
    {
        let st = handle.state::<AnimaState>();
        let mut emb = st.embedder.write();
        *emb = ResolvedEmbedder {
            kind: EmbedderKind::BgeSmallZh,
            inner: Arc::new(FakeBge512),
            degraded: false,
            reason: None,
        };
    }

    // 启动后立即取消（任务可能还没开始 → converted 可以是 0，语义合法）
    let resp = anima_start_reembed(handle.clone())
        .await
        .expect("start reembed failed");
    assert_eq!(resp.status, "reembedding");

    let stopped = anima_stop_reembed(handle.clone()).expect("stop reembed failed");
    assert!(stopped, "stop should return true while running");

    // 等 reembed_running 归位 false
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let st = handle.state::<AnimaState>();
        if !st.reembed_running.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cancel not effective in time"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // 只处理了部分行（<200），未处理行仍在
    let guard = conn.lock();
    let target = EmbedderKind::BgeSmallZh.as_str();
    let converted = repository::load_all_active_model(&guard, target)
        .expect("load failed")
        .len();
    let remaining = repository::count_stale(&guard, target).expect("count failed");
    drop(guard);
    assert!(
        converted < 200,
        "cancel too late: {converted}/200 converted"
    );
    assert_eq!(converted + remaining as usize, 200);
}

// ── ⑭b autoReembed 启动接线：spawn_auto_reembed_if_stale 自动迁移 ──
// 模拟 lib.rs setup 路径：resolve_embedder 后调用，有 stale 存量 → 自动重嵌入完成；
// 无存量时再调用 → 不闪 Reembedding 状态（CAS 归还，状态机不动）。

#[tokio::test]
async fn test_e2e_auto_reembed_triggers_on_startup() {
    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let conn = Arc::clone(&state.conn);
    let handle = build_app(state);

    // 30 行 hash 记忆（mock runtime 未 manage ConfigManager → autoReembed 缺省 true）
    {
        let guard = conn.lock();
        for i in 0..30 {
            insert_active_mem(
                &guard,
                &format!("auto-{i}"),
                &format!("自动重嵌入记忆 {i}"),
                30 - i as i64,
            );
        }
        assert_eq!(count_rows(&guard, "anima_memories"), 30);
    }

    // 切到假 512 维 embedder（kind = BgeSmallZh）——等价于「启动前换模型」
    {
        let st = handle.state::<AnimaState>();
        let mut emb = st.embedder.write();
        *emb = ResolvedEmbedder {
            kind: EmbedderKind::BgeSmallZh,
            inner: Arc::new(FakeBge512),
            degraded: false,
            reason: None,
        };
    }

    // lib.rs setup 侧自动触发（同步函数，内部 spawn 后台任务）
    spawn_auto_reembed_if_stale(handle.clone());

    // 轮询至 Ready，processed 应恰好 30
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let st = handle.state::<AnimaState>();
        let s = st.embed_status.read().to_response();
        if s.status == "ready" {
            assert_eq!(s.processed, 30, "processed = {}", s.processed);
            assert_eq!(s.pending, 0);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "auto reembed timeout, status = {:?}",
            s.status
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // 全部行已切成 512 维 + 无 stale 残留
    {
        let guard = conn.lock();
        let target = EmbedderKind::BgeSmallZh.as_str();
        assert_eq!(
            repository::count_stale(&guard, target).expect("count failed"),
            0
        );
        let rows = repository::load_all_active_model(&guard, target).expect("load failed");
        assert_eq!(rows.len(), 30);
        for m in &rows {
            assert_eq!(m.embedding_dim, 512, "row {}", m.id);
        }
    }

    // 无存量再触发：CAS 归还退出，状态机不得闪 Reembedding
    spawn_auto_reembed_if_stale(handle.clone());
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let st = handle.state::<AnimaState>();
    let s = st.embed_status.read().to_response();
    assert_eq!(s.status, "ready", "no-stale call must not flip status");
    assert!(!st.reembed_running.load(std::sync::atomic::Ordering::SeqCst));
}

// ── ⑮ 星图事件钩子 e2e：activation / changed ──────────────────────
// 数据流：anima_recall / anima_wander → graph::emit_graph_activation
//        anima_remember / anima_delete_memory / anima_clear_all → graph::emit_graph_changed

/// 监听指定事件并返回第一批 payload（3s 超时）
async fn recv_event_payload(rx: &std::sync::mpsc::Receiver<String>) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match rx.try_recv() {
            Ok(p) => return p,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "等待事件超时（channel 无数据）"
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => panic!("listener 已断开"),
        }
    }
}

#[tokio::test]
async fn test_e2e_graph_activation_after_recall() {
    use tauri::Listener;

    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let handle = build_app(state);

    // 3 条可被 recall 命中的相似记忆
    for t in CLUSTER_TEXTS[..3].iter() {
        remember(&handle, t).await;
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let _guard = handle.listen(crate::events::EVENT_ANIMA_GRAPH_ACTIVATION, move |ev| {
        let _ = tx.send(ev.payload().to_string());
    });

    let recalled = anima_recall(
        handle.clone(),
        CLUSTER_QUERY.to_string(),
        Some(3),
        None,
        None,
    )
    .await
    .expect("recall failed");
    assert!(!recalled.is_empty(), "recall 应有命中");

    let payload = recv_event_payload(&rx).await;
    let parsed: serde_json::Value = serde_json::from_str(&payload).expect("payload 非 JSON");
    assert_eq!(
        parsed["kind"], "recall",
        "kind 应为 camelCase 序列化 'recall'"
    );
    let ids = parsed["sourceIds"].as_array().expect("sourceIds 数组缺失");
    assert_eq!(
        ids.len(),
        recalled.len(),
        "sourceIds 必须与 recall 结果一一对应"
    );
    // 每个 id 都应存在于库中
    for v in ids {
        let id = v.as_str().expect("id 非字符串");
        let n: i64 = conn_count(&handle, id);
        assert_eq!(n, 1, "activation id {id} 必须存在于库中");
    }
}

#[tokio::test]
async fn test_e2e_graph_changed_after_remember_and_delete() {
    use tauri::Listener;

    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let handle = build_app(state);

    let (tx, rx) = std::sync::mpsc::channel();
    let _guard = handle.listen(crate::events::EVENT_ANIMA_GRAPH_CHANGED, move |ev| {
        let _ = tx.send(ev.payload().to_string());
    });

    // remember → changed
    let mem = remember(&handle, "今天在公园散步很开心").await;
    let payload1 = recv_event_payload(&rx).await;
    let parsed1: serde_json::Value = serde_json::from_str(&payload1).expect("payload 非 JSON");
    assert!(parsed1["changedAt"].is_number(), "changedAt 缺失");

    // delete_memory → changed
    anima_delete_memory(handle.clone(), mem.id.clone())
        .await
        .expect("delete failed");
    let payload2 = recv_event_payload(&rx).await;
    let parsed2: serde_json::Value = serde_json::from_str(&payload2).expect("payload 非 JSON");
    assert!(parsed2["changedAt"].is_number(), "changedAt 缺失");

    // 库中确认删除生效
    let n: i64 = conn_count(&handle, &mem.id);
    assert_eq!(n, 0, "删除后记忆不应存在");
}

#[tokio::test]
async fn test_e2e_graph_changed_after_clear_all() {
    use tauri::Listener;

    let dir = tempfile::tempdir().expect("tempdir failed");
    let state = build_state(&dir);
    let handle = build_app(state);

    for t in CLUSTER_TEXTS[..3].iter() {
        remember(&handle, t).await;
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let _guard = handle.listen(crate::events::EVENT_ANIMA_GRAPH_CHANGED, move |ev| {
        let _ = tx.send(ev.payload().to_string());
    });

    anima_clear_all(handle.clone())
        .await
        .expect("clear_all failed");
    let payload = recv_event_payload(&rx).await;
    let parsed: serde_json::Value = serde_json::from_str(&payload).expect("payload 非 JSON");
    assert!(parsed["changedAt"].is_number(), "changedAt 缺失");
}

fn conn_count(handle: &AppHandle<tauri::test::MockRuntime>, id: &str) -> i64 {
    let st = handle.state::<AnimaState>();
    let guard = st.conn.lock();
    guard
        .query_row(
            "SELECT COUNT(*) FROM anima_memories WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .expect("count failed")
}

// ─── 批 2 门禁：召回路径一致性（2026-09-23）──────────────────────

/// 固定时间戳：让两次独立建库的种子数据**逐位相同**。若用当前时间，两次建库的
/// `created_at` 相差毫秒 → 五维打分里的近因 / 保持率项随之微差 → 分数接近的排序可能翻转。
const CONSISTENCY_NOW: i64 = 1_700_000_000;

/// 构造一条固定字段的种子记忆（供测试直接插库）。
/// ⚠️ 刻意**不走** `anima_remember` —— 那条路会用当前时间戳并施加节律折扣，
/// 破坏"两次建库完全一致"与"时间戳可控"这两个前提。
fn make_seed_mem(id: &str, content: &str, importance: f32, ts: i64) -> Memory {
    Memory {
        id: id.to_string(),
        content: content.to_string(),
        memory_type: MemoryType::Episodic,
        embedding: HashEmbedder.embed(content),
        embedding_dim: 256,
        embedding_model: "hash".into(),
        valence: 0.0,
        arousal: 0.3,
        stability: 1.0,
        importance,
        access_count: 0,
        created_at: ts,
        last_accessed: ts,
        source: "test".into(),
        tags: vec![],
        is_archived: false,
        base_stability: Some(1.0),
        fatigue_at_write: 0.0,
        fact_kind: "experienced".into(),
        confidence: 0.9,
        provenance: "[]".into(),
        supersedes_id: None,
        revision: 1,
        is_revoked: false,
        subject: "owner".into(),
        relation_id: None,
        expires_at: None,
    }
}

/// 一致性测试的固定种子（5 条，时间戳统一为 `CONSISTENCY_NOW`）。
fn seed_fixed_memories(state: &AnimaState) {
    let seed: [(&str, &str, f32); 5] = [
        ("c-coffee", "用户喜欢喝美式咖啡，不加糖", 0.8),
        ("c-cat", "用户养了一只叫团子的橘猫", 0.7),
        ("c-work", "用户在做一个 Tauri 桌面项目", 0.6),
        ("c-rust", "用户最近在学习 Rust 编程语言", 0.55),
        ("c-noise", "昨天路过一家新开的书店", 0.3),
    ];
    let guard = state.conn.lock();
    for (id, content, importance) in seed {
        let mem = make_seed_mem(id, content, importance, CONSISTENCY_NOW);
        repository::insert(&guard, &mem).expect("seed insert failed");
    }
}

/// 路径 A：`anima_recall` 命令（界面主动查询）。
async fn ids_via_ui_command(query: &str) -> Vec<String> {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let state = build_state(&dir);
    seed_fixed_memories(&state);
    let app = build_app(state);
    let recalled = anima_recall(app, query.to_string(), Some(5), None, None)
        .await
        .expect("anima_recall failed");
    recalled.iter().map(|r| r.memory.id.clone()).collect()
}

/// 路径 C：`memory` 工具（LLM 主动回忆）。
async fn ids_via_agent_tool(query: &str) -> Vec<String> {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let state = build_state(&dir);
    seed_fixed_memories(&state);
    let app = build_app(state);
    let args = format!(r#"{{"query":"{}","limit":5}}"#, query);
    let out = crate::runtime::agent_loop::execute_anima_memory_tool(&app, &args, "")
        .await
        .expect("memory tool failed");
    let v: serde_json::Value = serde_json::from_str(&out).expect("tool output must be json");
    v["results"]
        .as_array()
        .expect("results array")
        .iter()
        .map(|r| r["id"].as_str().expect("id").to_string())
        .collect()
}

/// ★ 批 2 核心门禁：**两条真实调用链在相同参数下必须返回逐位相同的 id 序列**。
///
/// 修复前二者分叉（命令走 ann 四路并集、工具走 `last_accessed DESC LIMIT 200` 窗口），
/// 同一句话在"界面主动查"与"LLM 主动回忆"下会得到不同结果。
/// 本测试的意义是：**任何人以后只改一条路径的候选集，它立刻变红。**
///
/// ⚠️ 必须**两次独立建库**：召回自带副作用（reinforce 改写 last_accessed、建联想边、
/// 落 mood_log），同库连跑两次，第二次的输入已被第一次污染 → 会假红。
/// ⚠️ 时间戳固定为 `CONSISTENCY_NOW`（见上）。
#[tokio::test]
async fn test_two_recall_paths_agree_on_same_params() {
    const QUERY: &str = "我喜欢喝什么咖啡";
    let ids_a = ids_via_ui_command(QUERY).await;
    let ids_c = ids_via_agent_tool(QUERY).await;
    assert!(
        !ids_a.is_empty(),
        "种子库应至少召回一条，否则本断言失去意义"
    );
    assert_eq!(
        ids_a, ids_c,
        "界面命令与 memory 工具在相同参数下必须返回相同 id 序列\n命令: {ids_a:?}\n工具: {ids_c:?}"
    );
}

/// ★ P1 回归（批 2 真正要修的东西）：**语义相关但久未访问的冷记忆必须仍能被召回**。
///
/// 修复前回合自动召回按 `last_accessed DESC LIMIT 200` 取候选。而 `last_accessed` 只被
/// "被召回"这件事更新（`soul::reinforce`）→ 从未被召回过的记忆一旦跌出前 200 就永久沉底
/// （rich-get-richer），无论它多相关。四路并集里的"余弦 top-N"分支让它重新可见。
///
/// 场景：1 条 90 天前的过敏记忆 + 250 条 `last_accessed` 都更新的语义无关记忆
/// → 冷记忆在时间窗口里排第 251 位（修复前必然召回不到）。
///
/// 注：HashEmbedder 下"语义相关"退化为"字面 n-gram 重叠"，故 query 与冷记忆共享词面。
#[tokio::test]
async fn test_cold_memory_beyond_window_is_recallable() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let state = build_state(&dir);
    {
        let guard = state.conn.lock();
        // 冷记忆：90 天前写入，此后从未被召回
        let cold = make_seed_mem(
            "cold-peanut",
            "用户对花生严重过敏，绝对不能吃花生",
            0.9,
            CONSISTENCY_NOW - 90 * 86_400,
        );
        repository::insert(&guard, &cold).expect("insert cold failed");
        // 250 条"最近被访问"的语义无关记忆 → 把冷记忆挤出 200 条时间窗口
        for i in 0..250 {
            let noise = make_seed_mem(
                &format!("noise-{i}"),
                "一些无关紧要的日常琐事记录",
                0.3,
                CONSISTENCY_NOW + i as i64,
            );
            repository::insert(&guard, &noise).expect("insert noise failed");
        }
    }
    let app = build_app(state);
    let st = app.state::<AnimaState>();
    let ctx = super::retrieval::RecallCtx {
        conn: st.conn.clone(),
        embedder: st.embedder.clone(),
        mood: st.mood.clone(),
        ann: st.ann.clone(),
    };
    drop(st);

    let outcome = super::retrieval::retrieve(
        &app,
        ctx,
        // 走回合自动召回的参数（top_k=3 / 含归档 / 不计疲劳）——正是修复前会沉底的那条路
        super::retrieval::RecallQuery::for_turn_auto(
            "花生".to_string(),
            "owner".to_string(),
            &super::retrieval::RecallConfig::default(),
        ),
    )
    .expect("retrieve failed");

    let ids: Vec<&str> = outcome.items.iter().map(|r| r.memory.id.as_str()).collect();
    assert!(
        ids.contains(&"cold-peanut"),
        "语义相关的冷记忆必须能越过 last_accessed 窗口被召回（P1 回归）：{ids:?}"
    );
}

// ─── 批 3 门禁：归档语义三路统一（2026-09-23）──────────────────────

/// ★ 批 3 契约之一：归档（潜意识）记忆在**三条路径下都可见**。
///
/// 修复前只有回合自动召回含归档，界面查询与 memory 工具都把它排除在外——
/// 直接导致"界面里查不到的记忆，对话里她却可能突然提起"这种预期破坏。
#[tokio::test]
async fn test_all_entry_points_see_archived_memory() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let state = build_state(&dir);
    {
        let guard = state.conn.lock();
        // ⚠️ 种子文本必须与 query 共享较长字面片段：HashEmbedder 没有真语义，
        // 而 query 侧会注入 20 字 BGE 前缀（embedder.rs::test_embed_query_uses_bge_prefix
        // 明文锚定"Hash 也注前缀"），前缀在 n-gram 空间是纯噪声、会稀释余弦，
        // 故只能靠字面重叠越过 recall.rs 的 `relevance > 0.05` 门槛。
        let mut arch = make_seed_mem("arch-x", "用户喜欢喝美式咖啡", 0.8, CONSISTENCY_NOW);
        arch.is_archived = true;
        repository::insert(&guard, &arch).expect("insert archived failed");
    }
    let app = build_app(state);

    // 三路各跑一次（每路独立 clone ctx —— retrieve 会消耗 RecallCtx）
    let seen_by = |q: super::retrieval::RecallQuery| -> Vec<String> {
        let st = app.state::<AnimaState>();
        let ctx = super::retrieval::RecallCtx {
            conn: st.conn.clone(),
            embedder: st.embedder.clone(),
            mood: st.mood.clone(),
            ann: st.ann.clone(),
        };
        drop(st);
        super::retrieval::retrieve(&app, ctx, q)
            .expect("retrieve failed")
            .items
            .iter()
            .map(|r| r.memory.id.clone())
            .collect()
    };

    const Q: &str = "美式咖啡";
    let cfg = super::retrieval::RecallConfig::default();
    let via_ui = seen_by(super::retrieval::RecallQuery::for_ui_command(
        Q.to_string(),
        "owner".to_string(),
        Some(UI_DEFAULT_TOP_K),
        None,
        &cfg,
    ));
    assert!(
        via_ui.contains(&"arch-x".to_string()),
        "界面查询必须能看到归档记忆: {via_ui:?}"
    );

    let via_auto = seen_by(super::retrieval::RecallQuery::for_turn_auto(
        Q.to_string(),
        "owner".to_string(),
        &cfg,
    ));
    assert!(
        via_auto.contains(&"arch-x".to_string()),
        "回合自动召回必须能看到归档记忆: {via_auto:?}"
    );

    let via_tool = seen_by(super::retrieval::RecallQuery::for_agent_tool(
        Q.to_string(),
        "owner".to_string(),
        Some(UI_DEFAULT_TOP_K),
        &cfg,
    ));
    assert!(
        via_tool.contains(&"arch-x".to_string()),
        "memory 工具必须能看到归档记忆: {via_tool:?}"
    );
}

/// ★ 批 3 契约之二：归档记忆**只参与排序**——降权生效，且召回不产生任何持久副作用。
///
/// 归档语义（docs/记忆系统.md §第8步）：坠入潜意识、可被回忆打捞，但**不因被想起而变强**。
/// 持久化强化 / ann 索引回写 / 联想边 / mood 记录都必须跳过归档行；
/// 同时活跃行必须照常被强化——否则"没变化"可能只是副作用整体没跑。
///
/// 2026-09-23（D1/A-2）：补上**联想边**这一项的计数断言——修复前 Hebbian 建边循环
/// 是四处副作用里唯一漏掉归档跳过的，本用例名一直在断言一件它没断言的事；
/// 同时为让该断言非空洞，多插一条活跃记忆（见下方种子说明）。
#[tokio::test]
async fn test_archived_recall_is_downweighted_and_side_effect_free() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let state = build_state(&dir);
    {
        let guard = state.conn.lock();
        // ⚠️ 三条内容**逐字完全相同**：余弦、心境一致性、近因项因此全部相同 →
        // 分数差异只能来自归档降权（importance ×0.5 是唯一还能拉开差距的项），
        // "降权生效"才被真正证明。若内容不同，分数差可能只是语义相关性差，断言会假通过。
        // （id 不同故互不覆盖；MMR 在候选数 ≤ top_k 时早退，不会剔除重复内容。）
        repository::insert(
            &guard,
            &make_seed_mem("live-1", "用户喜欢喝美式咖啡", 0.8, CONSISTENCY_NOW),
        )
        .expect("insert live failed");
        // 第二条活跃记忆（内容同样逐字相同）：D1 断言需要"活跃行之间确实建了边"
        // 才能同时证明建边循环在跑——只有两条命中且其一归档时，正解与"循环根本没跑"
        // 都得到 0 条边，断言会假绿（本项目因"否定式断言假绿"出过真实事故）。
        repository::insert(
            &guard,
            &make_seed_mem("live-2", "用户喜欢喝美式咖啡", 0.8, CONSISTENCY_NOW),
        )
        .expect("insert live-2 failed");
        let mut arch = make_seed_mem("arch-1", "用户喜欢喝美式咖啡", 0.8, CONSISTENCY_NOW);
        arch.is_archived = true;
        repository::insert(&guard, &arch).expect("insert archived failed");
    }
    let app = build_app(state);

    let snapshot = |id: &str| -> (f32, i64, i64) {
        let st = app.state::<AnimaState>();
        let guard = st.conn.lock();
        guard
            .query_row(
                "SELECT stability, last_accessed, access_count FROM anima_memories WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, f32>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .expect("snapshot row")
    };

    let before_arch = snapshot("arch-1");
    let before_live = snapshot("live-1");

    let st = app.state::<AnimaState>();
    let ctx = super::retrieval::RecallCtx {
        conn: st.conn.clone(),
        embedder: st.embedder.clone(),
        mood: st.mood.clone(),
        ann: st.ann.clone(),
    };
    drop(st);
    let outcome = super::retrieval::retrieve(
        &app,
        ctx,
        super::retrieval::RecallQuery::for_ui_command(
            "美式咖啡".to_string(),
            "owner".to_string(),
            Some(UI_DEFAULT_TOP_K),
            None,
            &super::retrieval::RecallConfig::default(),
        ),
    )
    .expect("retrieve failed");

    let recalled_ids: Vec<&str> = outcome.items.iter().map(|r| r.memory.id.as_str()).collect();
    let score_of = |id: &str| {
        outcome
            .items
            .iter()
            .find(|r| r.memory.id == id)
            .map(|r| r.final_score)
            .unwrap_or(f32::NAN)
    };
    assert!(
        recalled_ids.contains(&"arch-1"),
        "归档记忆应参与本次召回: {recalled_ids:?}"
    );
    // 候选数（3）≤ top_k（UI_DEFAULT_TOP_K=5）⇒ MMR 早退、relevance 门槛皆过门，
    // 三条必须全部命中——否则下面的"相邻建边"对数不成立（断言前提，不是结论）。
    assert_eq!(
        recalled_ids.len(),
        3,
        "本例应恰命中 3 条（live-1 / live-2 / arch-1）: {recalled_ids:?}"
    );
    assert!(
        score_of("live-1") > score_of("arch-1"),
        "活跃记忆分数必须高于同等条件的归档记忆（降权生效）: live={} arch={}",
        score_of("live-1"),
        score_of("arch-1")
    );

    // 副作用对照：归档行**完全不变**，活跃行**被强化**
    let after_arch = snapshot("arch-1");
    let after_live = snapshot("live-1");
    assert_eq!(
        before_arch, after_arch,
        "归档行不得因被召回而改变（stability / last_accessed / access_count）"
    );
    assert!(
        after_live.2 > before_live.2,
        "活跃行应被强化（access_count 增长）——证明副作用确实在跑，不是整体没生效"
    );

    // ── 联想边豁免（D1/A-2）：建边循环必须整对跳过含归档的一对 ──
    // 命中序列按分数降序 = [live-1, live-2, arch-1]（三条内容逐字相同，归档行
    // 经 importance ×0.5 降权后分数严格最低）⇒ 相邻两对是 (live, live) 与 (live, arch)。
    // 正解：第 1 对建 1 条边、第 2 对整对跳过；修复前（漏跳过）会多出 1 条 touching arch-1。
    let assoc_edges = || -> Vec<(String, String)> {
        let st = app.state::<AnimaState>();
        let guard = st.conn.lock();
        let mut stmt = guard
            .prepare("SELECT from_id, to_id FROM anima_associations")
            .expect("prepare associations");
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .expect("query associations")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect associations");
        rows
    };
    let edges = assoc_edges();
    assert!(
        edges.iter().all(|(a, b)| a != "arch-1" && b != "arch-1"),
        "归档行不得因被召回而建联想边（含它的那一对必须整对跳过）: {edges:?}"
    );
    assert_eq!(
        edges.len(),
        1,
        "两条活跃记忆之间应建 1 条边（证明建边循环确实在跑，不是整体没生效）: {edges:?}"
    );
}
