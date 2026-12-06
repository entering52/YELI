use super::*;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::anima::commands::AnimaState;
use crate::anima::embedder::{EmbedderKind, HashEmbedder, ResolvedEmbedder};
use crate::anima::model::{EmbedderStatusKind, EmbeddingStatus};
use crate::anima::soul::MoodState;

type Handle = tauri::AppHandle<tauri::test::MockRuntime>;

const SESSION: &str = "recall-test-session";
const CLUSTER: [&str; 3] = [
    "今天在公园散步很开心",
    "今天在公园散步很开心呀",
    "今天在公园散步很开心呢",
];

fn bare_app() -> tauri::App<tauri::test::MockRuntime> {
    tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed")
}

/// 带真实 AnimaState（临时 SQLite + HashEmbedder）的 mock app。
fn app_with_anima() -> (
    tauri::App<tauri::test::MockRuntime>,
    Handle,
    tempfile::TempDir,
) {
    let app = bare_app();
    let handle = app.handle().clone();
    let dir = tempfile::TempDir::new().expect("tempdir");
    let conn = rusqlite::Connection::open(dir.path().join("anima.db")).expect("open db");
    conn.execute_batch("PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;")
        .expect("pragma");
    crate::anima::db::init_tables(&conn).expect("init_tables");
    let resolved = ResolvedEmbedder {
        kind: EmbedderKind::Hash,
        inner: Arc::new(HashEmbedder),
        degraded: false,
        reason: None,
    };
    handle.manage(AnimaState {
        conn: Arc::new(parking_lot::Mutex::new(conn)),
        embedder: Arc::new(parking_lot::RwLock::new(resolved)),
        mood: Arc::new(MoodState::new()),
        anima_running: Arc::new(AtomicBool::new(false)),
        mood_loop_active: Arc::new(AtomicBool::new(false)),
        reembed_running: Arc::new(AtomicBool::new(false)),
        reembed_cancel: Arc::new(AtomicBool::new(false)),
        embed_status: Arc::new(parking_lot::RwLock::new(EmbeddingStatus {
            kind: "hash".into(),
            dim: 256,
            status: EmbedderStatusKind::Hash,
            degraded: false,
            reason: None,
            pending: 0,
            processed: 0,
        })),
        ann: Arc::new(parking_lot::RwLock::new(crate::anima::ann::AnnIndex::new(
            "hash", 256,
        ))),
    });
    (app, handle, dir)
}

/// 往本 app 的 `chat_history` 里写原文（走真实 app_data_dir 里的库，与工具读取的是同一个）。
fn seed_chat(handle: &Handle, rows: &[(&str, &str, &str)]) {
    let dir = handle.path().app_data_dir().expect("app_data_dir");
    std::fs::create_dir_all(dir.join("data")).expect("data dir");
    let conn = rusqlite::Connection::open(dir.join("data").join("yeli.db")).expect("open db");
    crate::chat_history::ensure_chat_history_schema(&conn).expect("schema");
    crate::chat_index::ensure_chat_index(&conn, false).expect("index");
    for (role, content, sid) in rows {
        conn.execute(
            "INSERT INTO chat_history (role, content, session_id, source) VALUES (?1, ?2, ?3, 'local')",
            rusqlite::params![role, content, sid],
        )
        .expect("seed");
    }
}

async fn remember(handle: &Handle, text: &str) {
    crate::anima::commands::anima_remember(
        handle.clone(),
        crate::anima::model::RememberInput {
            content: text.into(),
            ..Default::default()
        },
    )
    .await
    .expect("remember");
}

async fn call(handle: &Handle, args: Value) -> Result<Value, String> {
    execute_recall_tool(handle, &args.to_string(), "", SESSION)
        .await
        .map(|s| serde_json::from_str(&s).expect("工具输出必须是 JSON"))
}

fn is_abs_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 10
        && b[4] == b'-'
        && b[7] == b'-'
        && s[..4].chars().all(|c| c.is_ascii_digit())
        && s[5..7].chars().all(|c| c.is_ascii_digit())
        && s[8..10].chars().all(|c| c.is_ascii_digit())
}

// ── 纯函数：定义 / 融合策略 / 时间换算 ──────────────────────────────

/// 模型只会看到**一个**回忆工具，且参数面覆盖原 history 的全部能力。
#[test]
fn definition_is_a_single_memory_tool_covering_history_params() {
    let defs = definitions();
    assert_eq!(defs.len(), 1, "回忆入口必须唯一");
    let d = &defs[0];
    assert_eq!(d.name, "memory");
    assert_eq!(d.danger_level, DangerLevel::Safe);
    let props = d.input_schema["properties"].as_object().unwrap();
    for k in ["query", "limit", "exact", "session", "role", "around"] {
        assert!(props.contains_key(k), "缺参数 {k}");
    }
    assert_eq!(d.input_schema["required"], json!(["query"]));
    assert_eq!(props["exact"]["type"], "boolean");
    assert_eq!(props["role"]["enum"], json!(["user", "assistant"]));
    // 描述里必须把「怎么选」说清楚，且不再让模型去找另一个工具
    for needle in ["exact:true", "绝对日期", "source=memory", "source=history"] {
        assert!(d.description.contains(needle), "描述缺 {needle}");
    }
    assert!(
        !d.description.contains("history 工具"),
        "不得再指向另一个工具"
    );
    assert_eq!(
        props["limit"]["default"].as_u64().unwrap() as usize,
        crate::anima::retrieval::TOOL_DEFAULT_TOP_K,
        "schema 缺省值必须等于执行器真值"
    );
}

#[test]
fn fuse_policy_default_is_semantic_only_when_enough_hits() {
    let v = json!({"query": "x"});
    assert_eq!(fuse_reason(&v, 5, 5, false), None);
    assert_eq!(fuse_reason(&v, FUSE_MIN_HITS, 5, false), None);
    // 命中不足
    assert_eq!(
        fuse_reason(&v, FUSE_MIN_HITS - 1, 5, false),
        Some("few_hits")
    );
    assert_eq!(fuse_reason(&v, 0, 5, false), Some("few_hits"));
    // limit 小于阈值时，拿满 limit 就算够（limit=1 拿到 1 条不该硬并入原文）
    assert_eq!(fuse_reason(&v, 1, 1, false), None);
    assert_eq!(fuse_reason(&v, 0, 1, false), Some("few_hits"));
    // 记忆库不可用
    assert_eq!(fuse_reason(&v, 0, 5, true), Some("memory_unavailable"));
}

#[test]
fn fuse_policy_explicit_raw_intent_always_fuses() {
    for (v, why) in [
        (json!({"query":"x","exact":true}), "exact"),
        (json!({"query":"x","exact":"true"}), "exact"),
        (json!({"query":"x","exact":"TRUE"}), "exact"),
        (json!({"query":"x","session":"current"}), "scoped"),
        (json!({"query":"x","session":"all"}), "scoped"),
        (json!({"query":"x","role":"user"}), "scoped"),
        (json!({"query":"x","around":2}), "scoped"),
    ] {
        // 即使语义这一路已经拿满，也并入
        assert_eq!(fuse_reason(&v, 99, 5, false), Some(why), "{v}");
        assert!(wants_transcript(&v), "{v}");
    }
    for v in [
        json!({"query":"x"}),
        json!({"query":"x","exact":false}),
        json!({"query":"x","exact":"no"}),
        json!({"query":"x","session":"  "}),
        json!({"query":"x","around":0}),
    ] {
        assert!(!wants_transcript(&v), "{v}");
    }
}

#[test]
fn utc_text_is_converted_to_local_absolute_time() {
    use chrono::TimeZone;
    let out = utc_text_to_local("2026-11-28 02:30:00");
    let expect = chrono::Utc
        .with_ymd_and_hms(2026, 11, 28, 2, 30, 0)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string();
    assert_eq!(out, expect);
    assert!(is_abs_date(&out) && out.len() == 16, "{out}");
    // 解析不了就原样返回，不吞信息
    assert_eq!(utc_text_to_local("昨天"), "昨天");
}

// ── 端到端：语义 + 原文融合 ───────────────────────────────────────────

#[tokio::test]
async fn empty_query_is_rejected() {
    let (_app, h, _d) = app_with_anima();
    for args in [
        json!({}),
        json!({"query": "  "}),
        json!({"query": "", "exact": true}),
    ] {
        let err = call(&h, args).await.unwrap_err();
        assert!(err.contains("query 不能为空"), "{err}");
    }
}

/// 语义命中充足 → 只返回蒸馏记忆（不白白多查一路原文），且每条带来源与绝对日期。
#[tokio::test]
async fn enough_semantic_hits_means_no_transcript_and_items_are_stamped() {
    let _lock = crate::config::test_store_lock();
    let (_app, h, _d) = app_with_anima();
    seed_chat(&h, &[("user", "今天在公园散步很开心的原文", SESSION)]);
    for t in CLUSTER {
        remember(&h, t).await;
    }
    let v = call(&h, json!({"query": "今天在公园散步"})).await.unwrap();
    let n = v["count"].as_u64().unwrap() as usize;
    assert!(
        n >= FUSE_MIN_HITS,
        "种子库应至少召回 {FUSE_MIN_HITS} 条，实际 {n}: {v}"
    );
    assert_eq!(v["fused"], false, "{v}");
    assert!(v.get("transcript").is_none(), "不该并入原文: {v}");
    let today = v["today"].as_str().unwrap();
    assert!(is_abs_date(today), "{today}");
    for it in v["results"].as_array().unwrap() {
        assert_eq!(it["source"], "memory");
        assert_eq!(
            it["date"].as_str().unwrap(),
            today,
            "刚写入的记忆日期应为今天"
        );
        assert!(it["id"].as_str().is_some() && it["content"].as_str().is_some());
    }
}

/// `exact:true`：即便语义命中充足也并入原文；原文带绝对日期、来源、会话标注。
#[tokio::test]
async fn exact_true_fuses_transcript_with_dates_and_sources() {
    let _lock = crate::config::test_store_lock();
    let (_app, h, _d) = app_with_anima();
    seed_chat(
        &h,
        &[
            ("user", "我今天在公园散步很开心", SESSION),
            ("assistant", "听起来今天在公园散步很开心呀", SESSION),
            ("user", "上次也在公园散步很开心", "other-session"),
        ],
    );
    for t in CLUSTER {
        remember(&h, t).await;
    }
    let v = call(&h, json!({"query": "公园散步很开心", "exact": true}))
        .await
        .unwrap();
    assert_eq!(v["fused"], true);
    assert_eq!(v["fused_because"], "exact");
    assert!(v["count"].as_u64().unwrap() >= 1, "语义一路照常返回: {v}");
    let tr = v["transcript"].as_array().unwrap();
    assert_eq!(v["transcript_count"].as_u64().unwrap() as usize, tr.len());
    assert_eq!(tr.len(), 3, "{v}");
    for it in tr {
        assert_eq!(it["source"], "history");
        let d = it["date"].as_str().unwrap();
        assert!(is_abs_date(d) && d.len() == 16, "绝对日期 + 时刻: {d}");
        assert!(it["snippet"].as_str().unwrap().contains("公园"));
    }
    let mine = tr.iter().filter(|i| i["this_session"] == true).count();
    assert_eq!(mine, 2, "本会话两条应被标注");
    assert!(tr.iter().all(|i| i["session"].as_str().is_some()));
}

/// 语义命中不足（库里什么都没有）→ 自动并入原文，而不是返回空手而归。
#[tokio::test]
async fn few_semantic_hits_auto_fuses_transcript() {
    let _lock = crate::config::test_store_lock();
    let (_app, h, _d) = app_with_anima();
    seed_chat(&h, &[("user", "我原话说的是别在周末给我打电话", SESSION)]);
    let v = call(&h, json!({"query": "周末给我打电话"})).await.unwrap();
    assert_eq!(v["count"], 0);
    assert_eq!(v["fused"], true);
    assert_eq!(v["fused_because"], "few_hits");
    let tr = v["transcript"].as_array().unwrap();
    assert_eq!(tr.len(), 1, "{v}");
    assert!(tr[0]["snippet"].as_str().unwrap().contains("周末"));
}

/// session / role / around 只对原文有意义：传了就并入，并正确限定范围。
#[tokio::test]
async fn session_role_and_around_scope_the_transcript() {
    let _lock = crate::config::test_store_lock();
    let (_app, h, _d) = app_with_anima();
    seed_chat(
        &h,
        &[
            ("user", "美式咖啡我只喝不加糖的", SESSION),
            ("assistant", "记住了不加糖的美式咖啡", SESSION),
            ("user", "别的会话也聊到美式咖啡", "other-session"),
        ],
    );
    let all = call(&h, json!({"query": "美式咖啡", "session": "all"}))
        .await
        .unwrap();
    assert_eq!(all["fused_because"], "scoped");
    assert_eq!(all["transcript_count"], 3, "{all}");

    let cur = call(&h, json!({"query": "美式咖啡", "session": "current"}))
        .await
        .unwrap();
    assert_eq!(cur["transcript_count"], 2, "{cur}");
    assert!(cur["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["this_session"] == true));

    let only_user = call(&h, json!({"query": "美式咖啡", "role": "user"}))
        .await
        .unwrap();
    assert_eq!(only_user["transcript_count"], 2, "{only_user}");
    assert!(only_user["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["role"] == "user"));

    let around = call(
        &h,
        json!({"query": "记住了不加糖", "session": "current", "around": 1}),
    )
    .await
    .unwrap();
    let hit = &around["transcript"][0];
    let ctx = hit["context"].as_array().unwrap();
    assert!(!ctx.is_empty(), "around=1 应带上下文: {around}");
    assert!(ctx[0]["content"].as_str().unwrap().contains("美式咖啡"));
}

/// 收窄范围却 0 命中：提示全量里还有，引导放宽（保留原 history 工具的引导）。
#[tokio::test]
async fn narrowed_scope_with_no_hits_hints_at_broader_search() {
    let _lock = crate::config::test_store_lock();
    let (_app, h, _d) = app_with_anima();
    seed_chat(
        &h,
        &[("user", "只在另一个会话里聊过的荔枝话题", "other-session")],
    );
    let v = call(&h, json!({"query": "荔枝话题", "session": "current"}))
        .await
        .unwrap();
    assert_eq!(v["transcript_count"], 0);
    let note = v["note"].as_str().expect("应给放宽范围的提示");
    assert!(note.contains("1 条") && note.contains("session"), "{note}");
}

/// 记忆库不可用（AnimaState 未装配）：原文这一路仍然可用；两路都空才报错。
#[tokio::test]
async fn memory_unavailable_falls_back_to_transcript() {
    let _lock = crate::config::test_store_lock();
    let app = bare_app();
    let h = app.handle().clone();
    seed_chat(&h, &[("user", "记忆库没起来的时候也要能翻原文", SESSION)]);
    let v = call(&h, json!({"query": "翻原文"})).await.unwrap();
    assert_eq!(v["fused_because"], "memory_unavailable");
    assert_eq!(v["transcript_count"], 1, "{v}");
    assert!(v["memory_error"]
        .as_str()
        .unwrap()
        .contains("记忆系统未初始化"));

    let err = call(&h, json!({"query": "完全不存在的词语组合"}))
        .await
        .unwrap_err();
    assert!(
        err.contains("记忆系统未初始化"),
        "两路都空要如实报错: {err}"
    );
}

/// 参数宽松：非 JSON 的纯文本参数当作 query；`limit` 显式给定时不被并入逻辑改写。
#[tokio::test]
async fn plain_text_args_are_treated_as_query() {
    let _lock = crate::config::test_store_lock();
    let (_app, h, _d) = app_with_anima();
    seed_chat(&h, &[("user", "纯文本参数也要能查到这句话", SESSION)]);
    let out = execute_recall_tool(&h, "纯文本参数", "", SESSION)
        .await
        .expect("纯文本 args 应按 query 处理");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["transcript_count"], 1, "{v}");
}

/// 兼容别名：`history` 仍可分发执行，但不在模型可见的任何工具集里。
#[test]
fn history_is_a_hidden_compat_alias() {
    use crate::ai_chat::tools::{builtin_tool_definitions, minimal_tool_definitions, tool_meta};
    let visible: Vec<String> = definitions()
        .into_iter()
        .chain(minimal_tool_definitions())
        .chain(builtin_tool_definitions())
        .map(|d| d.name)
        .collect();
    assert!(
        !visible.iter().any(|n| n == "history"),
        "history 不得再注入给模型: {visible:?}"
    );
    assert!(visible.iter().any(|n| n == "memory"));
    let m = tool_meta("history").expect("兼容别名仍在目录里（danger/并行分类/汇报放行）");
    assert!(!m.minimal && !m.builtin);
    assert_eq!(m.danger, DangerLevel::Safe);
}
