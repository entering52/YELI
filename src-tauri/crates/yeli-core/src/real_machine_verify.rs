//! 真机验证（2026-08-16）— 2026-08-16 架构升级的端到端验收
//!
//! 覆盖四条关键用户路径（真实 SQLite 文件 + tauri mock runtime + 真实函数调用链）：
//! 1. 本地互动 → `anima_relations` 出现 `local:owner` 行，亲密度随互动演化
//! 2. `<world>` 块注入：亲密度/距上次互动 → 行为语义提示（语气指引）
//! 3. TodoStore 持久化 → 「重启」恢复（persist → 全新内存 store → restore 一致）
//! 4. 反讽消息（「呵呵真是太好笑了」）不再推高亲密度

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use rusqlite::Connection;
use tauri::{AppHandle, Listener, Manager};

use crate::ai_chat::tools::todo::{TodoItem, TodoStore};
use crate::ai_chat::types::{ChatMessage, ChatRequest, ProviderConfig, TurnKind};
use crate::anima::ann;
use crate::anima::commands::AnimaState;
use crate::anima::embedder::{EmbedderKind, HashEmbedder, ResolvedEmbedder};
use crate::anima::model::{EmbedderStatusKind, EmbeddingStatus};
use crate::anima::soul::MoodState;
use crate::anima::{db, relations};
use crate::runtime::history::now_secs;

/// 真实 SQLite 文件（tempfile）+ 完整 anima_* 表结构 + 手构 AnimaState
/// （与 anima/e2e.rs build_state 同一模式）
fn build_anima_state(dir: &tempfile::TempDir) -> AnimaState {
    let db_path = dir.path().join("yeli.db");
    let conn = Connection::open(&db_path).expect("open db failed");
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;",
    )
    .expect("pragma failed");
    db::init_tables(&conn).expect("init_tables failed");
    AnimaState {
        conn: Arc::new(Mutex::new(conn)),
        embedder: Arc::new(RwLock::new(ResolvedEmbedder {
            kind: EmbedderKind::Hash,
            inner: Arc::new(HashEmbedder),
            degraded: false,
            reason: None,
        })),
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

/// 带 identifier 的 mock app —— 用于需要**固定** app_data 目录的持久化/重启断言
/// （`isolated_mock_context` 每次给随机目录，无法跨两次 build 复用）。
/// 手动构造 Context（镜像 tauri::test::mock_context，仅覆盖 identifier）后，
/// todo 持久化走与生产相同的 %APPDATA%\<id>\data\yeli.db 路径。
///
/// ⚠️ 2026-09-23 更正：本函数此前的注释称「`mock_context` 默认 identifier 为空串 →
/// `app_data_dir()` 会 Err」，**与实测不符**。tauri 的 `app_data_dir()` 是
/// `dirs::data_dir().join(&identifier)`，identifier 为空串时解析为 **Roaming 根目录本身**
/// （不报错）——于是 todo persist 的 `Roaming\data\yeli.db`、ConfigManager 的
/// `Roaming\yeli_rust.json` 会直接写进用户 profile。`build_app`（上方）因此由
/// `isolated_mock_context()` 接管；凡是走 `app_data_dir()` 的测试都必须带 identifier。
fn build_app_with_identifier(
    state: AnimaState,
    identifier: &str,
) -> AppHandle<tauri::test::MockRuntime> {
    let ctx = tauri::Context::new(
        tauri::Config {
            schema: None,
            product_name: Default::default(),
            main_binary_name: Default::default(),
            version: Default::default(),
            identifier: identifier.to_string(),
            app: tauri::utils::config::AppConfig {
                with_global_tauri: false,
                windows: Vec::new(),
                security: Default::default(),
                tray_icon: None,
                macos_private_api: false,
                enable_gtk_app_id: false,
            },
            bundle: Default::default(),
            build: Default::default(),
            plugins: Default::default(),
        },
        Box::new(tauri::test::noop_assets()),
        None,
        None,
        tauri::PackageInfo {
            name: "rm-verify".into(),
            version: "0.1.0".parse().unwrap(),
            authors: "yeli",
            description: "real machine verify",
            crate_name: "yeli",
        },
        tauri::Pattern::Brownfield,
        tauri::ipc::RuntimeAuthority::new(
            Default::default(),
            tauri::utils::acl::resolved::Resolved::default(),
        ),
        None,
    );
    let app = tauri::test::mock_builder()
        .build(ctx)
        .expect("mock app build failed");
    let handle = app.handle();
    handle.manage(state);
    handle.clone()
}

/// 清理 mock identifier 对应的数据目录（测试幂等：上次运行留下的 yeli.db 会干扰重启断言）
fn cleanup_app_data(handle: &AppHandle<tauri::test::MockRuntime>) -> std::path::PathBuf {
    let data_dir = handle.path().app_data_dir().expect("app_data_dir 应可解析");
    let data_sub = data_dir.join("data");
    let db = data_sub.join("yeli.db");
    for f in [
        db.clone(),
        data_sub.join("yeli.db-wal"),
        data_sub.join("yeli.db-shm"),
    ] {
        let _ = std::fs::remove_file(&f);
    }
    // mock app 不跑 setup —— data 目录需手动创建（生产由启动装配创建），
    // 否则 persist 的 Connection::open 因目录缺失而静默失败
    std::fs::create_dir_all(&data_sub).expect("create data dir");
    db
}

/// 模拟一条前端发来的本地用户消息（evolve_local_relation 的输入形态）
fn chat_request_with_user(content: &str) -> ChatRequest {
    ChatRequest {
        session_id: "session_verify".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: content.into(),
        }],
        system_prompt: String::new(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "p1".into(),
            provider: "openai".into(),
            base_url: "http://127.0.0.1:1".into(),
            model_name: "m".into(),
            api_key: String::new(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: String::new(),
        temperature: None,
        round: 0,
        request_id: "verify-turn".into(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    }
}

/// 查询 local:owner 关系行：Option<(intimacy, trust, interaction_count)>
fn local_owner_row(conn: &Connection) -> Option<(f32, f32, i64)> {
    conn.query_row(
        "SELECT intimacy, trust, interaction_count FROM anima_relations WHERE subject = 'local:owner'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .ok()
}

// ── 验证点 1 + 4：local:owner 落行、亲密度演化、反讽不推高 ──────────

#[tokio::test]
async fn verify_local_owner_relation_evolution_and_sarcasm() {
    let dir = tempfile::tempdir().unwrap();
    let state = build_anima_state(&dir);
    let conn = state.conn.clone();
    let handle = build_app(state);

    // 首次互动前：无 local:owner 行
    assert!(
        local_owner_row(&conn.lock()).is_none(),
        "初始不应有 local:owner 行"
    );

    // 三次正向本地互动（走真实 evolve_local_relation 路径）
    for msg in ["今天和你聊天真的很开心", "喜欢你陪我说话", "这个下午真美好"]
    {
        let req = chat_request_with_user(msg);
        crate::ai_chat::turn_persist::evolve_local_relation(&handle, &req).await;
    }

    let (intimacy, trust, count) =
        local_owner_row(&conn.lock()).expect("三次互动后应存在 local:owner 行");
    assert_eq!(
        count, 3,
        "interaction_count 应为 3: ({intimacy},{trust},{count})"
    );
    assert!(intimacy > 0.5, "正向互动应推高亲密度 (>0.5): {intimacy}");
    assert!(trust > 0.5, "回合成功 trust 应累积: {trust}");

    // 验证点 4：反讽消息「呵呵真是太好笑了」不得推高亲密度
    // （旧 bug：'好笑'类正词 + '呵呵' 未入负词典 → valence 为正 → 亲密度被推高）
    let req = chat_request_with_user("呵呵真是太好笑了");
    crate::ai_chat::turn_persist::evolve_local_relation(&handle, &req).await;

    let (after_intimacy, _, after_count) = local_owner_row(&conn.lock()).unwrap();
    assert_eq!(after_count, 4);
    assert!(
        after_intimacy < intimacy,
        "反讽消息不得推高亲密度: {intimacy} → {after_intimacy}"
    );
}

// ── 验证点 2：<world> 块含关系快照与行为语义提示 ──────────

#[tokio::test]
async fn verify_world_block_behavior_hints() {
    let dir = tempfile::tempdir().unwrap();
    let state = build_anima_state(&dir);
    let conn = state.conn.clone();
    let handle = build_app(state);

    // 造 local:owner 关系行：亲密度 0.8、上次互动 4 天前
    let now = now_secs();
    {
        let conn = conn.lock();
        let rel_id = relations::ensure_relation(&conn, "local", "owner", "主人", now).unwrap();
        conn.execute(
            "UPDATE anima_relations SET intimacy = 0.8, last_interaction_at = ?1 WHERE id = ?2",
            rusqlite::params![now - 4 * 86400, rel_id],
        )
        .unwrap();
    }

    // TodoStore：1 条未完成待办（world 块的待办行来源）——必须 manage 进 app
    // （build_world_block 经 app.try_state::<TodoStore> 读取）
    let store = TodoStore::new();
    handle.manage(store);
    handle
        .state::<TodoStore>()
        .apply(&handle, |s| {
            s.todos.push(TodoItem {
                id: "t1".into(),
                title: "整理周报".into(),
                status: "pending".into(),
                order: 0,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            });
        })
        .await;

    let block = crate::session_loop::world_state::build_world_block(&handle, None).await;

    assert!(block.starts_with("<world>\n"), "world 块格式: {block}");
    assert!(block.contains("与用户关系: 亲密度0.80"), "{block}");
    assert!(block.contains("累计互动0次"), "{block}");
    assert!(block.contains("上次互动4天前"), "{block}");
    assert!(block.contains("行为提示"), "{block}");
    assert!(block.contains("相处较为熟悉"), "{block}");
    assert!(block.contains("称呼沿用人设与用户偏好"), "{block}");
    assert!(block.contains("想念"), "{block}");
    // 待办注入
    assert!(block.contains("待办: 1 项未完成"), "{block}");

    {
        let conn = conn.lock();
        conn.execute(
            "UPDATE anima_relations SET intimacy = 0.2, last_interaction_at = ?1
             WHERE subject = 'local:owner'",
            rusqlite::params![now],
        )
        .unwrap();
    }
    let block2 = crate::session_loop::world_state::build_world_block(&handle, None).await;
    assert!(block2.contains("亲密度0.20"), "{block2}");
    assert!(block2.contains("共同经历尚少"), "{block2}");
    assert!(block2.contains("亲近感仍沿用人设"), "{block2}");
    assert!(!block2.contains("想念"), "刚互动过不得提想念: {block2}");
    assert!(!block2.contains("相处较为熟悉"), "{block2}");
}

// ── 验证点 3：TodoStore 持久化 → 重启恢复 ──────────

/// unmanage 已 deprecated（悬垂引用风险）——测试内先 drop 全部 State 引用再替换，
/// 此处受控使用
#[allow(deprecated)]
fn swap_todo_store(handle: &AppHandle<tauri::test::MockRuntime>) {
    handle.unmanage::<TodoStore>();
    handle.manage(TodoStore::new());
}

#[tokio::test]
async fn verify_todo_state_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let state = build_anima_state(&dir);
    // 真实 identifier → persist/restore 走生产同款 app_data_dir 路径
    let handle = build_app_with_identifier(state, "com.fg.yeli.rm-verify");
    cleanup_app_data(&handle);
    handle.manage(TodoStore::new());

    // 运行期写入：计划 + 2 条待办（1 pending 1 completed）→ apply 自动持久化
    handle
        .state::<TodoStore>()
        .apply(&handle, |s| {
            s.plan_title = Some("真机验证计划".into());
            s.plan_goal = Some("验证重启恢复".into());
            s.todos.push(TodoItem {
                id: "t1".into(),
                title: "第一步".into(),
                status: "pending".into(),
                order: 0,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            });
            s.todos.push(TodoItem {
                id: "t2".into(),
                title: "第二步".into(),
                status: "completed".into(),
                order: 1,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            });
        })
        .await;

    // 模拟重启：内存态清零（unmanage → 全新 store），数据目录不变
    swap_todo_store(&handle);
    assert!(
        handle
            .state::<TodoStore>()
            .snapshot()
            .await
            .todos
            .is_empty(),
        "重启后恢复前应为空"
    );

    // 启动恢复（lib.rs setup 同款调用）
    crate::ai_chat::tools::todo::restore_todo_state(&handle).await;

    let restored = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(
        restored.plan_title.as_deref(),
        Some("真机验证计划"),
        "plan_title 应恢复: {:?}",
        restored.plan_title
    );
    assert_eq!(restored.todos.len(), 2, "todos 应全部恢复");
    assert_eq!(restored.todos[0].title, "第一步");
    assert_eq!(restored.todos[1].status, "completed");

    // todo://changed 事件在恢复时广播（前端 TodoCard 刷新）
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(4);
    let tx2 = tx.clone();
    let _l = handle.listen(crate::events::EVENT_TODO_CHANGED, move |ev| {
        let _ = tx2.try_send(ev.payload().to_string());
    });
    // 再触发一次恢复路径（幂等）验证事件广播
    swap_todo_store(&handle);
    crate::ai_chat::tools::todo::restore_todo_state(&handle).await;
    let payload = rx.try_recv().expect("恢复应广播 todo://changed");
    assert!(payload.contains("真机验证计划"), "{payload}");

    // 清理 mock 数据目录（不留 %APPDATA%\com.fg.yeli.rm-verify 残留）
    if let Ok(data_dir) = handle.path().app_data_dir() {
        let _ = std::fs::remove_dir_all(data_dir);
    }
}
