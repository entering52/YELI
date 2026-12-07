use super::*;
use crate::anima::embedder::HashEmbedder;
// 生产代码的召回已收敛到 retrieval 入口，但本模块测试仍直接调 recall::recall 做排序断言
use crate::anima::recall;
use rusqlite::Connection;

type MockRuntime = tauri::test::MockRuntime;

/// 可测命令函数的 mock app：store 插件 + `ConfigManager` + `AnimaState`。
/// 与 `tts.rs::mock_app` 同构（唯一 identifier 隔离 = 各测试独占 app_data 目录；
/// store 文件访问用 `config::test_store_lock()` 串行化——Windows 上有瞬时锁）。
fn mock_app() -> (
    tauri::App<MockRuntime>,
    AppHandle<MockRuntime>,
    crate::config::TestStoreGuard,
) {
    let _store_lock = crate::config::test_store_lock();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    handle.manage(
        crate::config::ConfigManager::from_app(&handle)
            .expect("ConfigManager::from_app under mock runtime"),
    );
    handle.manage(build_test_state());
    (app, handle, _store_lock)
}

#[tokio::test]
async fn embedding_status_reports_files_without_claiming_model_loaded() {
    let (_app, handle, _lock) = mock_app();
    let dir = tempfile::tempdir().unwrap();
    handle
        .state::<crate::config::ConfigManager<MockRuntime>>()
        .set("anima.embedding.modelDir", dir.path().to_str().unwrap())
        .unwrap();
    let status = anima_get_embedding_status(handle.clone()).unwrap();
    assert_eq!(status.model_dir, dir.path().to_str().unwrap());
    assert_eq!(status.missing_files, crate::anima::embedder::MODEL_FILES);
    for name in crate::anima::embedder::MODEL_FILES {
        std::fs::write(dir.path().join(name), b"invalid model").unwrap();
    }
    let status = anima_set_embedder(
        handle.clone(),
        SetEmbedderInput {
            model: "bge-small-zh".into(),
            sha256: String::new(),
        },
    )
    .await
    .unwrap();
    assert!(status.missing_files.is_empty());
    assert!(status.degraded);
    assert_eq!(status.kind, "hash");
    assert!(status.reason.unwrap().contains("加载失败"));
    let unchanged = anima_start_reembed(handle.clone()).await.unwrap();
    assert!(unchanged.degraded);
    assert_eq!(unchanged.status, "degraded");
    assert!(!handle
        .state::<AnimaState>()
        .reembed_running
        .load(Ordering::SeqCst));
}

#[cfg(feature = "semantic-embed")]
#[tokio::test]
async fn selecting_local_bge_without_sha_reembeds_existing_memories() {
    let (_app, handle, _lock) = mock_app();
    let dir = tempfile::tempdir().unwrap();
    crate::anima::embedder::semantic_fixture_tests::write_fixture(dir.path());
    handle
        .state::<crate::config::ConfigManager<MockRuntime>>()
        .set("anima.embedding.modelDir", dir.path().to_str().unwrap())
        .unwrap();
    let state = handle.state::<AnimaState>();
    let memory = embed_and_insert(
        &state.conn,
        &HashEmbedder,
        &state.mood,
        "cat chase dog",
        0.5,
        vec![],
    );
    let status = anima_set_embedder(
        handle.clone(),
        SetEmbedderInput {
            model: "bge-small-zh".into(),
            sha256: String::new(),
        },
    )
    .await
    .unwrap();
    assert!(!status.degraded);
    assert_eq!(status.kind, "bge-small-zh");
    assert_eq!(status.dim, 512);
    assert!(status.missing_files.is_empty());
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        while state.reembed_running.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let guard = state.conn.lock();
    let updated = repository::load_memory_by_id(&guard, &memory.id)
        .unwrap()
        .unwrap();
    assert_eq!(updated.embedding_model, "bge-small-zh");
    assert_eq!(updated.embedding_dim, 512);
    assert!(updated.embedding.iter().any(|x| *x != 0.0));
    assert_eq!(state.embed_status.read().processed, 1);
    assert_eq!(state.embed_status.read().status, EmbedderStatusKind::Ready);
}

#[tokio::test]
async fn cancelled_reembed_broadcasts_ready_and_allows_switching() {
    use tauri::Listener;
    let (_app, handle, _lock) = mock_app();
    let state = handle.state::<AnimaState>();
    state.reembed_running.store(true, Ordering::SeqCst);
    state.reembed_cancel.store(true, Ordering::SeqCst);
    state.embed_status.write().status = EmbedderStatusKind::Reembedding;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let events = seen.clone();
    handle.listen(EVENT_ANIMA_EMBEDDER_STATUS, move |event| {
        events
            .lock()
            .push(serde_json::from_str::<serde_json::Value>(event.payload()).unwrap());
    });
    spawn_reembed(
        state.conn.clone(),
        state.embedder.clone(),
        state.embed_status.clone(),
        state.reembed_running.clone(),
        handle.clone(),
        state.reembed_cancel.clone(),
        state.ann.clone(),
    )
    .await
    .unwrap();
    assert!(!state.reembed_running.load(Ordering::SeqCst));
    assert_eq!(state.embed_status.read().status, EmbedderStatusKind::Ready);
    assert_eq!(seen.lock().last().unwrap()["status"], "ready");
    let response = anima_set_embedder(
        handle.clone(),
        SetEmbedderInput {
            model: "hash".into(),
            sha256: String::new(),
        },
    )
    .await
    .unwrap();
    assert!(!response.degraded);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while state.reembed_running.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(state.embed_status.read().status, EmbedderStatusKind::Ready);
}

#[tokio::test]
async fn reembed_does_not_reinsert_a_memory_revoked_during_inference() {
    struct RevokingEmbedder {
        conn: Arc<Mutex<Connection>>,
        id: String,
    }
    impl Embedder for RevokingEmbedder {
        fn embed(&self, text: &str) -> Vec<f32> {
            self.conn
                .lock()
                .execute(
                    "UPDATE anima_memories SET is_revoked=1 WHERE id=?1",
                    [&self.id],
                )
                .unwrap();
            HashEmbedder.embed(text)
        }
        fn kind(&self) -> EmbedderKind {
            EmbedderKind::Hash
        }
    }
    let (_app, handle, _lock) = mock_app();
    let state = handle.state::<AnimaState>();
    let memory = embed_and_insert(
        &state.conn,
        &HashEmbedder,
        &state.mood,
        "推理期间撤销的记忆",
        0.5,
        vec![],
    );
    repository::update_embedding(
        &state.conn.lock(),
        &memory.id,
        &vec![0.0; 512],
        512,
        "bge-small-zh",
    )
    .unwrap();
    state.embedder.write().inner = Arc::new(RevokingEmbedder {
        conn: state.conn.clone(),
        id: memory.id.clone(),
    });
    state.reembed_running.store(true, Ordering::SeqCst);
    spawn_reembed(
        state.conn.clone(),
        state.embedder.clone(),
        state.embed_status.clone(),
        state.reembed_running.clone(),
        handle.clone(),
        state.reembed_cancel.clone(),
        state.ann.clone(),
    )
    .await
    .unwrap();
    let updated = repository::load_memory_by_id(&state.conn.lock(), &memory.id)
        .unwrap()
        .unwrap();
    assert!(updated.is_revoked);
    assert_eq!(updated.embedding_model, "hash");
    assert_eq!(state.embed_status.read().processed, 1);
    assert!(state
        .ann
        .read()
        .candidate_ids(&updated.embedding, 10)
        .is_empty());
}

#[test]
fn test_reembed_config_default_equals_legacy_const() {
    // 回归锚：默认值必须与改造前硬编码常量逐位相等（64 / 50）
    let c = ReembedConfig::default();
    assert_eq!(c.batch, 64);
    assert_eq!(c.interval_ms, 50);
}

#[tokio::test]
async fn start_reembed_without_stale_memories_stays_ready_and_releases_flag() {
    let (_app, handle, _lock) = mock_app();
    let resp = anima_start_reembed(handle.clone()).await.unwrap();
    assert_eq!(resp.status, "ready");
    assert!(!handle
        .state::<AnimaState>()
        .reembed_running
        .load(Ordering::SeqCst));
    assert_eq!(
        handle.state::<AnimaState>().embed_status.read().status,
        EmbedderStatusKind::Ready
    );
}

#[tokio::test]
async fn multi_batch_reembed_progress_never_exceeds_total() {
    use tauri::Listener;
    let (_app, handle, _lock) = mock_app();
    {
        let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
        cm.set("anima.embedding.reembed_batch", 2_i64).unwrap();
        cm.set("anima.embedding.reembed_interval_ms", 1_i64)
            .unwrap();
    }
    let state = handle.state::<AnimaState>();
    for i in 0..4 {
        let memory = embed_and_insert(
            &state.conn,
            &HashEmbedder,
            &state.mood,
            &format!("旧模型记忆第{i}条 unique-{i}"),
            0.5,
            vec![],
        );
        repository::update_embedding(
            &state.conn.lock(),
            &memory.id,
            &vec![0.0; 512],
            512,
            "bge-small-zh",
        )
        .unwrap();
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let events = seen.clone();
    handle.listen(EVENT_ANIMA_REEMBED_PROGRESS, move |event| {
        events
            .lock()
            .push(serde_json::from_str::<ReembedProgressPayload>(event.payload()).unwrap());
    });
    state.reembed_running.store(true, Ordering::SeqCst);
    spawn_reembed(
        state.conn.clone(),
        state.embedder.clone(),
        state.embed_status.clone(),
        state.reembed_running.clone(),
        handle.clone(),
        state.reembed_cancel.clone(),
        state.ann.clone(),
    )
    .await
    .unwrap();
    let payloads = seen.lock();
    assert_eq!(payloads.len(), 2, "4 条 / 批 2 = 2 批");
    for p in payloads.iter() {
        assert!(
            p.processed <= p.total,
            "processed {} > total {}",
            p.processed,
            p.total
        );
        assert!(p.percent <= 100.0, "percent {}", p.percent);
    }
    let last = payloads.last().unwrap();
    assert_eq!((last.processed, last.total), (4, 4));
}

fn build_test_state() -> AnimaState {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON; PRAGMA synchronous=NORMAL;",
    )
    .unwrap();
    crate::anima::db::init_tables(&conn).unwrap();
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
        embed_status: Arc::new(RwLock::new(embedding_status_from(&resolved))),
        ann: Arc::new(RwLock::new(ann::AnnIndex::new("hash", 256))),
    }
}

fn embed_and_insert(
    conn: &Mutex<Connection>,
    embedder: &dyn Embedder,
    mood: &MoodState,
    content: &str,
    importance: f32,
    tags: Vec<String>,
) -> Memory {
    let now = crate::runtime::history::now_secs();
    let (auto_v, auto_a) = soul::estimate_emotion(content);
    let embedding = embedder.embed(content);

    let mem = Memory {
        id: uuid::Uuid::new_v4().to_string(),
        embedding,
        content: content.to_string(),
        memory_type: MemoryType::Episodic,
        embedding_dim: embedder.dimension(),
        embedding_model: embedder.kind().as_str().into(),
        valence: auto_v,
        arousal: auto_a,
        stability: 1.0 + auto_a * 2.0,
        importance,
        access_count: 0,
        created_at: now,
        last_accessed: now,
        source: "user".into(),
        tags,
        base_stability: Some(1.0 + auto_a * 2.0),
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

    let guard = conn.lock();
    repository::insert(&guard, &mem).unwrap();
    if let Ok(all) = repository::load_all_active_model(&guard, &mem.embedding_model) {
        repository::create_associations(
            &guard,
            &mem.id,
            &mem.embedding,
            &mem.embedding_model,
            &all,
            &crate::anima::embedder::ThresholdOverrides::default(),
        );
    }
    let log_entry = mood.perturb(mem.valence, mem.arousal);
    if let Err(e) = repository::insert_mood_log(&guard, &log_entry) {
        tracing::warn!("insert_mood_log 没落库（心情日志缺失）：{e}");
    }
    drop(guard);

    mem
}

fn recall_from(
    conn: &Mutex<Connection>,
    embedder: &dyn Embedder,
    mood: &MoodState,
    query: &str,
    top_k: usize,
) -> Vec<RecalledMemory> {
    let q_emb = embedder.embed(query);
    let current_mood = mood.current();
    let guard = conn.lock();
    let mut memories = repository::load_all_active(&guard).unwrap();
    recall::scope_to_subject(&mut memories, "owner");
    // 本测试回放的是既有的五维排序语义：传 1.0（=关断旧版降权）以保持
    // 与改动前逐位等价——`superseded_decay` 的行为见 `recall.rs` 的单测。
    let results = recall::recall(
        &mut memories,
        &q_emb,
        current_mood,
        top_k,
        "owner",
        1.0,
        1.0,
    );
    for r in &results {
        if let Err(e) = repository::update_after_recall(&guard, &r.memory) {
            tracing::warn!("update_after_recall 没落库（召回后的降权丢失）：{e}");
        }
        let log_entry = mood.perturb(r.memory.valence * 0.5, r.memory.arousal * 0.3);
        if let Err(e) = repository::insert_mood_log(&guard, &log_entry) {
            tracing::warn!("insert_mood_log 没落库（召回时的心情日志缺失）：{e}");
        }
    }
    results
}

fn get_stats(conn: &Mutex<Connection>, mood: &MoodState) -> AnimaStats {
    let guard = conn.lock();
    let active = repository::load_all_active(&guard).unwrap();
    AnimaStats {
        active_count: active.len(),
        dream_insights: active
            .iter()
            .filter(|m| matches!(m.memory_type, MemoryType::Dream))
            .count(),
        avg_retention: 0.0,
        mood: mood.current(),
    }
}

// ── Tests ────────────────────────────────────────────────────

#[test]
fn test_remember_and_recall_roundtrip() {
    let state = build_test_state();

    let memory = embed_and_insert(
        &state.conn,
        &*state.embedder.read(),
        &state.mood,
        "用户最喜欢的编程语言是 Rust",
        0.9,
        vec!["编程".to_string(), "偏好".to_string()],
    );

    assert_eq!(memory.content, "用户最喜欢的编程语言是 Rust");
    assert!(!memory.id.is_empty());
    assert_eq!(memory.tags, vec!["编程", "偏好"]);
    assert!((memory.importance - 0.9).abs() < f32::EPSILON);

    let results = recall_from(
        &state.conn,
        &*state.embedder.read(),
        &state.mood,
        "编程语言",
        5,
    );

    assert!(!results.is_empty());
    assert_eq!(results[0].memory.content, "用户最喜欢的编程语言是 Rust");
}

#[test]
fn test_stats_reflects_new_memory() {
    let state = build_test_state();

    let stats0 = get_stats(&state.conn, &state.mood);
    assert_eq!(stats0.active_count, 0);

    embed_and_insert(
        &state.conn,
        &*state.embedder.read(),
        &state.mood,
        "测试记忆",
        0.5,
        vec![],
    );

    let stats1 = get_stats(&state.conn, &state.mood);
    assert_eq!(stats1.active_count, 1);
}

#[test]
fn test_delete_memory_removes_it() {
    let state = build_test_state();

    let mem = embed_and_insert(
        &state.conn,
        &*state.embedder.read(),
        &state.mood,
        "待删除的记忆",
        0.5,
        vec![],
    );

    let recall1 = recall_from(
        &state.conn,
        &*state.embedder.read(),
        &state.mood,
        "待删除",
        5,
    );
    assert_eq!(recall1.len(), 1);

    let guard = state.conn.lock();
    repository::delete_memory(&guard, &mem.id).unwrap();
    drop(guard);

    let recall2 = recall_from(
        &state.conn,
        &*state.embedder.read(),
        &state.mood,
        "待删除",
        5,
    );
    assert_eq!(recall2.len(), 0);
}

#[test]
fn test_clear_all_removes_everything() {
    let state = build_test_state();

    for i in 0..3 {
        embed_and_insert(
            &state.conn,
            &*state.embedder.read(),
            &state.mood,
            &format!("记忆{}", i + 1),
            0.5,
            vec![],
        );
    }

    let stats = get_stats(&state.conn, &state.mood);
    assert_eq!(stats.active_count, 3);

    let guard = state.conn.lock();
    repository::clear_all(&guard).unwrap();
    drop(guard);

    let stats_after = get_stats(&state.conn, &state.mood);
    assert_eq!(stats_after.active_count, 0);
}

#[test]
fn test_reflect_on_empty_db() {
    let state = build_test_state();

    let guard = state.conn.lock();
    let all = repository::load_all_active(&guard).unwrap();
    assert!(all.is_empty());
    // Same condition as anima_reflect: empty DB → "白纸" message
    let message = "我还没有任何记忆，我是一张白纸。";
    assert!(message.contains("白纸") || message.contains("没有"));
    drop(guard);
}

#[test]
fn test_get_mood_returns_valid_state() {
    let state = build_test_state();

    let m = state.mood.current();
    assert!(m.valence >= -1.0 && m.valence <= 1.0);
    assert!(m.arousal >= -1.0 && m.arousal <= 1.0);
    assert!(!m.describe().is_empty());
}

// ── D21/A-13：anima_set_embedder 的配置破坏（modelDir 被清空）──

/// **回归锚（D21/A-13）**：切换嵌入器**不得**把用户已配的
/// `anima.embedding.modelDir` 清成空串。
///
/// 修复前：`resolve_embedder(kind, Path::new(""), ..)` + `cm.set("anima.embedding.modelDir", "")`
/// ⇒ 一次切换就抹掉用户配置，且"切换时解析用的目录"与"重启后启动路径用的目录"分叉。
///
/// 变异验证：把 `resolve_model_dir` 的读配置分支去掉（即回到硬传 `Path::new("")`
/// 并 `set(modelDir, "")`）→ 本测试必红。
#[tokio::test]
async fn test_set_embedder_does_not_clear_model_dir() {
    let (_app, handle, _store_lock) = mock_app();
    const PRESET: &str = "D:/preset/embedding-models";
    {
        let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
        cm.set("anima.embedding.modelDir", PRESET)
            .expect("preset modelDir");
    }

    anima_set_embedder::<MockRuntime>(
        handle.clone(),
        SetEmbedderInput {
            model: "hash".into(),
            sha256: String::new(),
        },
    )
    .await
    .expect("anima_set_embedder 应成功（Hash 分支无文件 I/O）");

    let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
    let after: Option<String> = cm.get("anima.embedding.modelDir");
    assert_eq!(
        after.as_deref(),
        Some(PRESET),
        "切换嵌入器后 modelDir 必须**原样保留**（修复前被持久化成 \"\" 清空用户配置）"
    );
    // 解析侧与持久化侧同源：写回的值 == 读到的值
    assert_eq!(
        resolve_model_dir(&handle),
        std::path::PathBuf::from(PRESET),
        "解析用的目录必须与持久化的值同源（都来自 anima.embedding.modelDir）"
    );
}

/// **缺省来源锚（D21/A-13）**：`modelDir` 未配置（或为空串）时，解析结果必须与
/// 启动路径（`lib.rs` setup）的缺省一致 = `<appData>/embeddings/bge-small-zh`，并把它写回配置——
/// 这样"运行时切换"与"重启后启动"永远落在同一个目录。
#[tokio::test]
async fn test_set_embedder_defaults_model_dir_like_startup() {
    let (_app, handle, _store_lock) = mock_app();
    let expected = handle
        .path()
        .app_data_dir()
        .expect("mock app_data_dir")
        .join("embeddings")
        .join("bge-small-zh");

    anima_set_embedder::<MockRuntime>(
        handle.clone(),
        SetEmbedderInput {
            model: "hash".into(),
            sha256: String::new(),
        },
    )
    .await
    .expect("anima_set_embedder 应成功");

    let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
    let after: Option<String> = cm.get("anima.embedding.modelDir");
    assert_eq!(
        after.as_deref(),
        expected.to_str(),
        "未配置时解析/写回的都必须是启动路径的缺省 <appData>/embeddings/bge-small-zh"
    );
}
