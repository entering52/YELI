//! show_float 的配图（emotion / sticker / 默认表情）、空闲预热与「就绪才直接 emit」时序测试。
//! 从 float_window.rs 拆出（file-size 棘轮：该文件不许破 800 行）。
//!
//! 共享进程级静态（PENDING_FLOAT / FLOAT_READY / LAST_FLOAT_SIZE）：
//! 所有用例持 `test_store_lock` 串行，并在开头 `reset_float_state_for_test()`。

use super::*;
use std::sync::Arc;
use tauri::test::MockRuntime;
use tauri::{AppHandle, Listener};

fn builtin() -> &'static [Sticker] {
    sticker::catalog()
}

/// `/stickers/<file>.png`（webview 同源静态路径；float-overlay 前端只认这一形态的内置表情）
fn is_builtin_png(p: &str) -> bool {
    p.strip_prefix("/stickers/")
        .and_then(|f| f.strip_suffix(".png"))
        .is_some_and(|stem| {
            !stem.is_empty()
                && stem
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        })
}

// ── 纯函数：几何 / resize 判定 / 配图裁决 ─────────────────────────────

#[test]
fn geometry_only_widens_notice_with_image() {
    assert_eq!(style_geometry("notice", false).0, (380.0, 112.0));
    assert_eq!(style_geometry("notice", true).0, (420.0, 124.0));
    for s in ["conversation", "workspace", "presence", "sticker"] {
        assert_eq!(
            style_geometry(s, true),
            style_geometry(s, false),
            "{s} 的尺寸不随配图变化"
        );
    }
}

#[test]
fn resize_only_when_size_changed_or_unknown() {
    assert!(needs_resize(None, (420.0, 124.0)), "从未记录 → 需要");
    assert!(
        !needs_resize(Some((420.0, 124.0)), (420.0, 124.0)),
        "同尺寸 → 不 resize"
    );
    assert!(
        needs_resize(Some((420.0, 124.0)), (500.0, 300.0)),
        "尺寸变了 → 需要"
    );
}

#[test]
fn notice_and_conversation_default_to_gentle_builtin_sticker() {
    for style in ["notice", "conversation"] {
        for rot in 0..6 {
            let st = pick_float_sticker(builtin(), style, None, None, rot)
                .unwrap_or_else(|| panic!("{style} 不传图也必须默认配图 (rot={rot})"));
            assert!(
                ["neutral", "happy"].contains(&st.emotion.as_str()),
                "默认配图只取温和/日常向：{} 是 {}",
                st.id,
                st.emotion
            );
            assert!(
                is_builtin_png(&format!("/stickers/{}", st.file)),
                "{}",
                st.file
            );
        }
    }
}

#[test]
fn default_emotion_alternates_between_neutral_and_happy() {
    let emo = |rot| {
        pick_float_sticker(builtin(), "notice", None, None, rot)
            .unwrap()
            .emotion
            .clone()
    };
    assert_eq!(emo(0), "neutral");
    assert_eq!(emo(1), "happy");
    assert_eq!(emo(2), "neutral");
}

#[test]
fn workspace_and_presence_get_no_image_by_default() {
    for style in ["workspace", "presence"] {
        assert!(
            pick_float_sticker(builtin(), style, None, None, 0).is_none(),
            "{style}"
        );
    }
}

#[test]
fn explicit_emotion_picks_that_emotion_for_every_style() {
    for style in ["notice", "conversation", "workspace", "presence"] {
        let st = pick_float_sticker(builtin(), style, Some("sad"), None, 0)
            .unwrap_or_else(|| panic!("{style} 显式 emotion 必须配图"));
        assert_eq!(st.emotion, "sad", "{style}");
    }
    // 大小写/空白宽容；非法 emotion 在裁决里等同未传（上游已 fail-closed）
    assert_eq!(
        pick_float_sticker(builtin(), "notice", Some(" Shy "), None, 0)
            .unwrap()
            .emotion,
        "shy"
    );
    assert!(pick_float_sticker(builtin(), "workspace", Some("nope"), None, 0).is_none());
}

#[test]
fn explicit_sticker_resolves_by_id_number_and_keyword() {
    let first = &builtin()[0];
    assert_eq!(
        pick_float_sticker(builtin(), "notice", None, Some(&first.id), 0)
            .unwrap()
            .id,
        first.id
    );
    // 纯数字按 `s<number>` 解析（与 send_sticker 同规则）；显式 sticker 对 workspace/presence 同样生效
    let num = first.id.trim_start_matches('s');
    assert_eq!(
        pick_float_sticker(builtin(), "presence", None, Some(num), 0)
            .unwrap()
            .id,
        first.id
    );
    // 关键词：用清单里的真实标签，必须能命中
    let by_label = pick_float_sticker(builtin(), "conversation", None, Some(&first.label), 0);
    assert!(by_label.is_some(), "按标签「{}」应命中", first.label);
}

#[test]
fn unknown_sticker_falls_back_instead_of_dropping_the_notice() {
    // notice：回退到默认温和表情；workspace：本来就不默认配图 → None
    let st = pick_float_sticker(builtin(), "notice", None, Some("不存在的表情zzz"), 0).unwrap();
    assert!(["neutral", "happy"].contains(&st.emotion.as_str()));
    assert!(pick_float_sticker(builtin(), "workspace", None, Some("不存在的表情zzz"), 0).is_none());
    // 有 emotion 时回退到 emotion
    let st = pick_float_sticker(
        builtin(),
        "notice",
        Some("angry"),
        Some("不存在的表情zzz"),
        0,
    )
    .unwrap();
    assert_eq!(st.emotion, "angry");
}

#[test]
fn empty_catalog_degrades_to_text_only() {
    assert!(pick_float_sticker(&[], "notice", None, None, 0).is_none());
}

// ── mock-app 集成：载荷 / 预热 / 就绪时序 ────────────────────────────────

type Events = Arc<Mutex<Vec<serde_json::Value>>>;

fn float_app() -> tauri::App<MockRuntime> {
    tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed")
}

fn collect_float(app: &AppHandle<MockRuntime>) -> Events {
    let got: Events = Arc::default();
    let g = got.clone();
    app.listen(EVENT_FLOAT_SHOW, move |e| {
        if let Ok(v) = serde_json::from_str(e.payload()) {
            g.lock().unwrap().push(v);
        }
    });
    got
}

async fn settle() {
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}

fn last_size() -> Option<(f64, f64)> {
    *LAST_FLOAT_SIZE.lock().unwrap()
}

fn pending_is_some() -> bool {
    PENDING_FLOAT.lock().unwrap().is_some()
}

#[tokio::test]
async fn show_float_attaches_default_sticker_and_widens_notice() {
    let _store_lock = crate::config::test_store_lock();
    let _live = crate::session_loop::perception::blockers::pin_detect_live(
        crate::session_loop::perception::blockers::HardState::default,
    );
    reset_float_state_for_test();
    let app = float_app();
    let h = app.handle().clone();
    let evs = collect_float(&h);

    // notice 不传图 → 默认带出内置 png，窗口放宽到 420×124
    let r = execute_show_float_tool(&h, r#"{"content":"喝口水吧"}"#)
        .await
        .unwrap();
    assert!(r.starts_with("shown"), "{r}");
    assert!(r.contains("配图"), "结果应说明配了哪张图: {r}");
    assert_eq!(last_size(), Some((420.0, 124.0)));

    // conversation 同样默认带图，尺寸不随图变化
    execute_show_float_tool(&h, r#"{"content":"聊聊","style":"conversation"}"#)
        .await
        .unwrap();
    assert_eq!(last_size(), Some((500.0, 300.0)));

    // 显式 emotion：解析到该情绪的表情
    execute_show_float_tool(&h, r#"{"content":"别难过","emotion":"sad"}"#)
        .await
        .unwrap();

    // 显式 sticker id
    let id = builtin()[0].id.clone();
    execute_show_float_tool(&h, &format!(r#"{{"content":"看","sticker":"{id}"}}"#))
        .await
        .unwrap();

    // presence / workspace 默认不带图（presence 也不放宽，保持 72×72）
    execute_show_float_tool(&h, r#"{"content":"在","style":"presence"}"#)
        .await
        .unwrap();
    assert_eq!(last_size(), Some((72.0, 72.0)));
    execute_show_float_tool(&h, r#"{"content":"$ ls","style":"workspace"}"#)
        .await
        .unwrap();
    // 显式 emotion 才给 workspace 配图
    execute_show_float_tool(
        &h,
        r#"{"content":"$ ls","style":"workspace","emotion":"thinking"}"#,
    )
    .await
    .unwrap();
    settle().await;

    let evs = evs.lock().unwrap().clone();
    assert_eq!(evs.len(), 7, "{evs:?}");
    let img = |i: usize| evs[i]["image"].as_str().map(str::to_string);
    for i in [0, 1, 2, 3] {
        let p = img(i).unwrap_or_else(|| panic!("第 {i} 条应带图: {:?}", evs[i]));
        assert!(is_builtin_png(&p), "{p}");
    }
    let emotion_of = |path: &str| {
        let file = path.trim_start_matches("/stickers/");
        builtin()
            .iter()
            .find(|s| s.file == file)
            .unwrap()
            .emotion
            .clone()
    };
    assert_eq!(emotion_of(&img(2).unwrap()), "sad");
    assert_eq!(img(3).unwrap(), format!("/stickers/{}", builtin()[0].file));
    assert!(
        evs[4].get("image").is_none(),
        "presence 默认不带图: {:?}",
        evs[4]
    );
    assert!(
        evs[5].get("image").is_none(),
        "workspace 默认不带图: {:?}",
        evs[5]
    );
    assert_eq!(emotion_of(&img(6).unwrap()), "thinking");

    // 非法 emotion fail-closed
    assert!(
        execute_show_float_tool(&h, r#"{"content":"x","emotion":"furious"}"#)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn send_sticker_image_is_passed_through_untouched() {
    let _store_lock = crate::config::test_store_lock();
    let _live = crate::session_loop::perception::blockers::pin_detect_live(
        crate::session_loop::perception::blockers::HardState::default,
    );
    reset_float_state_for_test();
    let app = float_app();
    let h = app.handle().clone();
    let evs = collect_float(&h);
    let args = r#"{"content":"晚安","style":"sticker","position":"auto"}"#;
    execute_show_float_inner(&h, args, Some("/stickers/s17.png".into()))
        .await
        .unwrap();
    settle().await;
    let evs = evs.lock().unwrap().clone();
    assert_eq!(evs[0]["style"], "sticker");
    assert_eq!(evs[0]["image"], "/stickers/s17.png");
    assert_eq!(last_size(), Some((240.0, 240.0)));
}

#[tokio::test]
async fn prewarm_creates_hidden_window_without_side_effects() {
    let _store_lock = crate::config::test_store_lock();
    reset_float_state_for_test();
    let app = float_app();
    let h = app.handle().clone();
    let evs = collect_float(&h);

    assert!(h.get_webview_window(FLOAT_WINDOW_LABEL).is_none());
    let shows_before = RUST_SHOWS.load(Ordering::SeqCst);
    assert!(prewarm_float_window(h.clone()).await.unwrap(), "首次应新建");
    assert!(
        h.get_webview_window(FLOAT_WINDOW_LABEL).is_some(),
        "预热应建出窗口"
    );
    assert_eq!(
        RUST_SHOWS.load(Ordering::SeqCst),
        shows_before,
        "预热绝不 show()（窗口以 visible(false) 创建）"
    );
    assert!(!pending_is_some(), "预热不写 PENDING_FLOAT");
    assert!(
        !FLOAT_READY.load(Ordering::SeqCst),
        "握手要等前端挂载后才算"
    );
    assert_eq!(last_size(), Some((420.0, 124.0)));
    settle().await;
    assert!(evs.lock().unwrap().is_empty(), "预热不发 float://show");

    // 幂等：窗口已存在 → 什么都不做
    assert!(!prewarm_float_window(h.clone()).await.unwrap());
}

#[tokio::test]
async fn ready_window_is_shown_by_frontend_not_by_rust() {
    let _store_lock = crate::config::test_store_lock();
    let _live = crate::session_loop::perception::blockers::pin_detect_live(
        crate::session_loop::perception::blockers::HardState::default,
    );
    reset_float_state_for_test();
    let app = float_app();
    let h = app.handle().clone();
    let evs = collect_float(&h);

    // 预热过但前端还没握手 → 走暂存兜底：载荷落 PENDING，窗口照旧由 Rust 拉起
    prewarm_float_window(h.clone()).await.unwrap();
    let shows0 = RUST_SHOWS.load(Ordering::SeqCst);
    execute_show_float_tool(&h, r#"{"content":"第一条"}"#)
        .await
        .unwrap();
    assert!(pending_is_some(), "未就绪必须暂存载荷");
    assert_eq!(
        RUST_SHOWS.load(Ordering::SeqCst),
        shows0 + 1,
        "未就绪路径照旧由 Rust show()"
    );

    // 前端挂载握手：取走暂存载荷并标记就绪（暂存路径上的 show() 也在这里发生）
    let pending = get_pending_float(h.clone()).await;
    assert_eq!(pending.expect("应取到暂存载荷").content, "第一条");
    assert!(FLOAT_READY.load(Ordering::SeqCst));
    assert!(!pending_is_some());

    // 就绪后：Rust 只发事件、不 show、不再暂存；同尺寸不再 resize
    let shows1 = RUST_SHOWS.load(Ordering::SeqCst);
    execute_show_float_tool(&h, r#"{"content":"第二条"}"#)
        .await
        .unwrap();
    settle().await;
    assert_eq!(
        RUST_SHOWS.load(Ordering::SeqCst),
        shows1,
        "就绪路径由前端提交新卡片后自己 show()，Rust 不再先露出旧内容"
    );
    assert!(!pending_is_some(), "就绪路径不写 PENDING_FLOAT");
    assert_eq!(evs.lock().unwrap().len(), 2, "两次都发了 float://show");
    assert_eq!(last_size(), Some((420.0, 124.0)));
}

// ── 近期浮窗记录（供下一回合对话注入上下文） ─────────────────────────────

#[tokio::test]
async fn shown_float_is_recorded_and_queryable_with_limit_and_expiry() {
    let _store_lock = crate::config::test_store_lock();
    let _live = crate::session_loop::perception::blockers::pin_detect_live(
        crate::session_loop::perception::blockers::HardState::default,
    );
    reset_float_state_for_test();
    let app = float_app();
    let h = app.handle().clone();
    execute_show_float_tool(&h, r#"{"content":"第一条"}"#)
        .await
        .unwrap();
    execute_show_float_tool(&h, r#"{"content":"第二条","style":"presence"}"#)
        .await
        .unwrap();
    // sticker 纯表情不进记录
    execute_show_float_inner(
        &h,
        r#"{"content":"表情","style":"sticker"}"#,
        Some("/stickers/s17.png".into()),
    )
    .await
    .unwrap();

    let now = chrono::Utc::now().timestamp();
    let all = recent_shown_floats(now + 1, 5);
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[0].content, "第一条");
    assert_eq!(all[0].style, "notice");
    assert_eq!(all[1].content, "第二条");
    assert_eq!(all[1].style, "presence");
    for f in &all {
        assert_eq!(f.time_hhmm.len(), 5);
        assert_eq!(f.time_hhmm.as_bytes()[2], b':');
    }
    let latest = recent_shown_floats(now + 1, 1);
    assert_eq!(latest.len(), 1);
    assert_eq!(latest[0].content, "第二条");
    assert!(recent_shown_floats(now + 1 + RECENT_FLOAT_TTL_SECS + 1, 5).is_empty());
    reset_float_state_for_test();
}

#[test]
fn recent_float_queue_is_bounded_and_evicts_expired() {
    let _store_lock = crate::config::test_store_lock();
    reset_float_state_for_test();
    for i in 0..12 {
        record_shown_float(1000 + i, format!("00:{i:02}"), "notice", &format!("c{i}"));
    }
    let all = recent_shown_floats(1020, 50);
    assert_eq!(all.len(), RECENT_FLOAT_LIMIT);
    assert_eq!(all.first().unwrap().content, "c2");
    assert_eq!(all.last().unwrap().content, "c11");
    let expiry = 1020 + RECENT_FLOAT_TTL_SECS + 1;
    record_shown_float(expiry, "01:00".into(), "notice", "new");
    let after = recent_shown_floats(expiry, 50);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].content, "new");
    reset_float_state_for_test();
}
