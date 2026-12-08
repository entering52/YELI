//! 陪伴与身体 — mock-app 冒烟（续）：身体工具分发 + 默认值下的触发链路（2026-10-14）。
//!
//! 与 `companion_smoke.rs` 的关系：基建（mock app / 事件采集 / 假 LLM / 关怀链驱动）都在那边，
//! 本文件只放「工具链」与「触发条件」两组用例。拆分的唯一原因是 file-size 棘轮（单文件 ≤800 行，
//! 新文件一破线就必须当场拆）。
//!
//! ⚠️ 同样是 **mock-app 冒烟，不是视觉验收**：只断言「发出了什么事件」，不渲染、不出声。

use std::time::Duration;

use tauri::test::MockRuntime;
use tauri::{AppHandle, Manager};

use crate::ai_chat::tools::execute_builtin_tool;
use crate::ai_chat::tools::float_window::reset_rate_limit_for_test;
use crate::ai_chat::types::TurnKind;
use crate::companion_smoke::{
    collect, llm_decision, run_care_pipeline_with, smoke_app, snapshot, CARE_REASON,
};
use crate::events::{EVENT_BODY_ACT, EVENT_FLOAT_SHOW};
use crate::session_loop::perception::activity::ContextState;
use crate::session_loop::perception::blockers::HardState;
use crate::session_loop::perception::care_runner::{self, score_rule_hit, CareEvent};
use crate::session_loop::perception::scores::Route;
use crate::session_loop::perception::store;
use crate::session_loop::perception::types::{AppCategory, ContextKind};

// ── 3. 工具链（mock-app 冒烟）：execute_builtin_tool → 前端事件 ──────────────

async fn call(app: &AppHandle<MockRuntime>, name: &str, args: &str) -> Result<String, String> {
    execute_builtin_tool(
        app,
        name,
        args,
        "companion-smoke-session",
        "",
        true, // 视作 Confirm 门已批准（与 tool_sweep 同口径）
        &crate::ai_chat::tools::path_gate::PathGrant::none(),
        &TurnKind::Normal,
        None,
    )
    .await
}

/// live2d_act / speak / send_sticker 经真实工具分发，各自下发契约内的前端事件。
#[tokio::test]
async fn smoke_mock_body_tools_dispatch_emit_frontend_events() {
    let _store_lock = crate::config::test_store_lock();
    // speak 与 send_sticker(float) 末端都读真机沉浸态：pin 成非全屏（拆 §7.296 引信）
    let _live = crate::session_loop::perception::blockers::pin_detect_live(
        crate::session_loop::perception::blockers::HardState::default,
    );
    let app = smoke_app();
    let h = app.handle().clone();
    let body_ev = collect(&h, EVENT_BODY_ACT);
    let float_ev = collect(&h, EVENT_FLOAT_SHOW);
    reset_rate_limit_for_test();
    let settle = || tokio::time::sleep(Duration::from_millis(100));

    // live2d_act：emotion（别名「开心」→ canonical happy）/ motion / expression 三种 kind
    let r = call(&h, "live2d_act", r#"{"action":"emotion","emotion":"开心"}"#)
        .await
        .expect("emotion");
    assert!(r.starts_with("sent"), "{r}");
    let r = call(
        &h,
        "live2d_act",
        r#"{"action":"motion","group":"Tap","index":2}"#,
    )
    .await
    .expect("motion");
    assert!(r.starts_with("sent"), "{r}");
    let r = call(
        &h,
        "live2d_act",
        r#"{"action":"expression","name":"smile"}"#,
    )
    .await
    .expect("expression");
    assert!(r.starts_with("sent"), "{r}");
    settle().await;
    assert_eq!(
        snapshot(&body_ev),
        vec![
            serde_json::json!({"kind": "emotion", "emotion": "happy"}),
            serde_json::json!({"kind": "motion", "group": "Tap", "index": 2}),
            serde_json::json!({"kind": "expression", "name": "smile"}),
        ],
        "live2d_act 三种动作各下发一次 body-act"
    );

    // speak：语音关闭（默认）→ blocked 且不下发；开启后 → queued 且下发 kind=speak
    body_ev.lock().unwrap().clear();
    let r = call(&h, "speak", r#"{"text":"晚安"}"#)
        .await
        .expect("speak muted");
    assert!(r.starts_with("blocked") && r.contains("语音已关闭"), "{r}");
    settle().await;
    assert!(snapshot(&body_ev).is_empty(), "静音时不得下发朗读事件");

    h.state::<crate::config::ConfigManager<MockRuntime>>()
        .set("tts.enabled", true)
        .unwrap();
    let r = call(&h, "speak", r#"{"text":"晚安","emotion":"sleepy"}"#)
        .await
        .expect("speak");
    assert!(r.starts_with("queued"), "{r}");
    settle().await;
    let evs = snapshot(&body_ev);
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert_eq!(evs[0]["kind"], "speak");
    assert_eq!(evs[0]["text"], "晚安");

    // send_sticker：float 通道 → float://show，style=sticker + 同源静态路径；
    // chat 通道 → 落库 + sticker://chat（本用例只钉"不再返回 markdown、不发 float 事件"）
    let r = call(&h, "send_sticker", r#"{"id":"s17","channel":"float"}"#)
        .await
        .expect("sticker float");
    assert!(r.starts_with("shown"), "{r}");
    settle().await;
    let fl = snapshot(&float_ev);
    assert_eq!(fl.len(), 1, "{fl:?}");
    assert_eq!(fl[0]["style"], "sticker");
    assert_eq!(fl[0]["image"], "/stickers/s17.png");
    let r = call(&h, "send_sticker", r#"{"id":"s17","channel":"chat"}"#)
        .await
        .expect("sticker chat");
    assert!(
        r.contains("s17") && !r.contains("!["),
        "chat 为落库+事件注入，不返回 markdown: {r}"
    );
    settle().await;
    assert_eq!(snapshot(&float_ev).len(), 1, "chat 通道不得再发 float 事件");
}

/// 一次「真评分 + 真默认配置」的关怀事件（形态 = worker 提交的那一份）。
/// `kind`/`cat`：事件发生**那一刻** worker 会读到的上下文与类别（不是历史那段投入的）。
fn real_event(
    app: &AppHandle<MockRuntime>,
    rule: &str,
    kind: ContextKind,
    cat: AppCategory,
    duration_secs: u64,
    now: i64,
) -> CareEvent {
    let conn = app
        .state::<crate::anima::commands::AnimaState>()
        .conn
        .clone();
    let (sc, route) = {
        let guard = conn.lock();
        score_rule_hit(
            &guard,
            rule,
            cat,
            kind,
            duration_secs as f64,
            crate::session_loop::perception::scores::RULE_HIT_RELEVANCE,
            0.6,
            false,
            8,
            now,
        )
        .expect("评分")
    };
    assert!(
        care_runner::should_route_to_llm(route),
        "{rule} 在默认值下必须进关怀 LLM 档，实得 {route:?}（care={}）",
        sc.care
    );
    CareEvent {
        now,
        rule: rule.to_string(),
        scores: sc,
        summary: "用户结束了一段较长时间的投入".to_string(),
        context: ContextState {
            kind,
            since: now - duration_secs as i64,
            previous: None,
            last_changed_at: now - duration_secs as i64,
            confidence: 0.9,
        },
        hard: HardState::default(),
        recent: Vec::new(),
        fatigue: 0.6,
        night: false,
        idle_secs: Some(0),
        on_battery: Some(false),
        expires_fast: care_runner::expires_fast_rule(rule),
        quiet_hours: false,
    }
}

// ── 4. 默认值下触发条件真的能走通（端到端冒烟）────────────────────────────

/// 默认配置（**什么都不写**）下的两条触发条件，按它们**各自真实的投递路径**验证：
///
/// ① `long_session_end`（长会话结束）：真 `ActivityTracker` 里同一应用连续 ≥1h 后切走 → `Finished`
///    （再过 snapshot worker 的两条筛选：时长 ≥3600s ∧ 结束原因 ≠ Idle）→ 真 `score_rule_hit`
///    进 `CareLlmQueue` → 喂进真关怀链（队列 → run_loop → 门 → 四通道）→ 真的弹出。
///
/// ② `focus_streak`（45 分钟专注跨越）：真 `ProactiveEngine` 命中 → 轻气泡文案（`RuleHit::float_notice`）真的能弹出；
///    评分档位按 Step 3 校准后的真实口径断言（基权0.75 + `RULE_HIT_RELEVANCE`）：
///    - **深夜**的编程现场跨越 45 分钟 → `CareLlmQueue`（care≈0.76），由关怀链（NEVA）决定轻提醒/延迟，
///      同一命中的轻气泡在 `dispatch_hit` 前被抓掉，不会双弹（见 `snapshot/care_dedupe_tests.rs`）；
///    - **白天**仍落 `MemoryCandidate`（care≈0.69），轻气泡照常弹。
///    轻气泡走 `delivery::show_rule_notice`（带规范情绪 + 180s 跨通道全局冷却）。
///    ⚙️ 这组读数由 `scores_calibration_tests.rs` 与本用例共同钉住，改权重/阈值请同步改。
///
/// ⚠️ mock-app 冒烟，非视觉验收。进程名是合成的（用例不读真实桌面）——真机上由 worker 采样；
/// 除此之外每一步都是生产代码。
#[tokio::test]
async fn smoke_mock_default_config_care_triggers_reach_their_delivery_paths() {
    use crate::session_loop::perception::activity::{
        ActivityConfig, ActivityTracker, ActivityTransition, Observation,
    };
    use crate::session_loop::perception::app_categories;
    use crate::session_loop::perception::snapshot::{
        read_config as read_perception, EnvSnapshot, ProactiveEngine,
    };
    use crate::session_loop::perception::types::{AppCategory, ContextKind, EndReason};
    // 本用例会 `reset_rate_limit_for_test()` 并让真实关怀链往全局 5s 浮窗节流历史里写入——
    // 与同模块其它浮窗用例共享这份进程级静态状态，必须与它们一样持串行锁，否则并行时
    // 互相清空 / 互相占满水位（本用例曾因没持锁，让 `smoke_mock_body_tools_dispatch_emit_frontend_events`
    // 等邻居偶发 blocked: 触发频率限制，自己也偶发拿不到「应弹出一次」）。
    let _store_lock = crate::config::test_store_lock();
    // ② 的 show_float_best_effort 与 ③ 关怀链末端都读真机沉浸态：pin 成非全屏（拆 §7.296 引信）
    let _live = crate::session_loop::perception::blockers::pin_detect_live(
        crate::session_loop::perception::blockers::HardState::default,
    );

    const APP: &str = "Code.exe";
    let now = store::now_epoch();
    let probe = smoke_app();
    let h = probe.handle().clone();
    // 真默认配置：阈值与 worker 的 `activity_config` 同源（键都没写）
    let cfg = read_perception(&h);
    assert!(
        cfg.enabled && cfg.proactive && cfg.fg_enabled,
        "本用例前提：感知 / 主动观察 / 前台应用三项默认开"
    );

    let obs = |now: i64, app: Option<&str>| Observation {
        now,
        app: app.map(str::to_string),
        hwnd: 1,
        category: app.map_or(AppCategory::Other, |a| app_categories::lookup(a).0),
        category_confidence: 0.9,
        idle_secs: Some(0),
        locked: Some(false),
        fullscreen_ratio: 0.0,
        destroyed_hwnd: None,
        wake: 0,
    };

    // ① 长会话结束：真 tracker（阈值 = worker 的 `activity_config` 同源）
    let mut tracker = ActivityTracker::new(ActivityConfig {
        min_session_secs: cfg.activity_min_session_secs,
        min_switch_secs: cfg.activity_min_switch_secs,
        idle_pause_secs: cfg.activity_idle_pause_secs,
        ..Default::default()
    });
    tracker.observe(&obs(now, Some(APP))); // 冷启动候选
    tracker.observe(&obs(now + 10, Some(APP))); // 站满抖动窗 ⇒ 会话成立
                                                // 观测间隔必须 < sleep_window_secs（默认 1800）：隔太久会被判成"证据中断"，
                                                // 候选作废并重开——那就不是"一段连续投入"了。
    for t in [600_i64, 1_200, 1_800, 2_400, 3_000, 3_600] {
        tracker.observe(&obs(now + t, Some(APP)));
    }
    tracker.observe(&obs(now + 3_601, Some("explorer.exe"))); // 切走（进入待定）
    let transitions = tracker.observe(&obs(now + 3_612, Some("explorer.exe")));
    let done = transitions
        .iter()
        .find_map(|t| match t {
            ActivityTransition::Finished(d) => Some(d.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("同一应用 ≥1h 后切走必须产出 Finished，实得 {transitions:?}"));
    // worker 的两条筛选（snapshot.rs：`duration_secs >= LONG_SESSION_SECS && end_reason != Idle`）
    assert!(
        done.duration_secs >= 3_600,
        "时长应 ≥1h：{}",
        done.duration_secs
    );
    assert_ne!(
        done.end_reason,
        EndReason::Idle,
        "切走结束不得被判成闲置结束"
    );
    assert_eq!(done.category, AppCategory::Programming);
    // worker 在事件时刻读的是**此刻**的上下文：长会话结束意味着用户已经切走了，
    // 切到"可中断"场景（浏览器/沟通，ECA=0.50）才说得出口。深工作现场（ECA=0.90）
    // 按 NEVA 会被降级成延迟素材——那是设计行为，下面单独用纯函数钉一条。
    let long_event = real_event(
        &h,
        "long_session_end",
        ContextKind::Browsing,
        AppCategory::Browsing,
        done.duration_secs,
        now,
    );
    // 同一条事件若发生在深工作现场 ⇒ 不投递（转延迟素材），不是缺陷
    let deep_event = real_event(
        &h,
        "long_session_end",
        ContextKind::Programming,
        AppCategory::Programming,
        done.duration_secs,
        now,
    );
    let deep_ctx = care_runner::CareGateContext {
        channel_enabled: true,
        user_chatting: false,
        cooldown_secs: 600,
        last_delivery_at: None,
        delivered_today: 0,
        daily_limit: 8,
        global_daily_limit: 8,
    };
    let deep_out = care_runner::decide_after_llm(
        &llm_decision(),
        std::slice::from_ref(&deep_event),
        &deep_ctx,
        now,
    )
    .expect("决策应可解析");
    assert_ne!(
        deep_out.action,
        care_runner::CareAction::Deliver,
        "深工作现场（ECA=0.90）应被 NEVA 降级为延迟素材，实得 {:?}",
        deep_out.action
    );

    // ② 45 分钟专注跨越：真规则引擎 → 真投递载荷（轻气泡）+ 真实评分档位
    let mut engine = ProactiveEngine::new();
    let snap = |fg_secs: u64| EnvSnapshot {
        idle_secs: Some(5),
        fg_app: Some(APP.to_string()),
        fg_secs: Some(fg_secs),
        category: Some(AppCategory::Programming),
        sampled_at: now,
        ..Default::default()
    };
    assert!(
        engine.evaluate(&snap(2_600), now, false, false).is_empty(),
        "首 tick 只建基线"
    );
    let hits = engine.evaluate(&snap(2_800), now + 60, false, false);
    let hit = hits
        .iter()
        .find(|hit| hit.rule_id == "focus_streak")
        .unwrap_or_else(|| {
            panic!(
                "跨过 45 分钟必须命中 focus_streak，实得 {} 条：{:?}",
                hits.len(),
                hits.iter().map(|h| h.rule_id).collect::<Vec<_>>()
            )
        });
    let notice = hit
        .float_notice
        .clone()
        .expect("focus_streak 必须带轻气泡文案（这就是它的投递载荷）");
    assert!(notice.contains("Code"), "轻提醒应含应用名：{notice}");
    // 这条轻气泡真的能弹出来（与 `dispatch_hit` 同一条函数：规范情绪 + 全局冷却）
    let bubble_app = smoke_app();
    let hb = bubble_app.handle().clone();
    let float_ev = collect(&hb, EVENT_FLOAT_SHOW);
    reset_rate_limit_for_test();
    assert!(
        crate::session_loop::perception::delivery::show_rule_notice(&hb, hit.rule_id, &notice)
            .await,
        "focus_streak 的轻气泡必须真的弹出"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    let evs = snapshot(&float_ev);
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert_eq!(evs[0]["style"], "notice");
    assert_eq!(evs[0]["content"], serde_json::Value::String(notice));
    // 规范情绪：focus_streak 无定制 → DEFAULT_CARE_EMOTION（happy），配图情绪与之一致
    let image = evs[0]["image"].as_str().expect("轻气泡应带表情配图");
    let file = image.strip_prefix("/stickers/").expect("内置表情路径");
    let sticker_emotion = crate::ai_chat::tools::sticker::catalog()
        .iter()
        .find(|s| s.file == file)
        .map(|s| s.emotion.clone())
        .expect("配图应在内置目录里");
    assert_eq!(
        sticker_emotion,
        crate::session_loop::perception::delivery::DEFAULT_CARE_EMOTION
    );
    // 评分档位（Step 3 校准后）：同一事件深夜进 LLM 档、白天落记忆候选。口径与 worker 一致：
    // 疲劳恒 0、关联度 = `RULE_HIT_RELEVANCE`。
    let focus_route = |night: bool| {
        let conn = h.state::<crate::anima::commands::AnimaState>().conn.clone();
        let guard = conn.lock();
        score_rule_hit(
            &guard,
            "focus_streak",
            AppCategory::Programming,
            ContextKind::Programming,
            2_800.0,
            crate::session_loop::perception::scores::RULE_HIT_RELEVANCE,
            0.0,
            night,
            8,
            now,
        )
        .expect("评分")
        .1
    };
    assert_eq!(
        focus_route(true),
        Route::CareLlmQueue,
        "深夜编程现场跨越 45 分钟应进关怀 LLM 档（改权重/阈值请同步改本条与 wiki）"
    );
    assert_eq!(
        focus_route(false),
        Route::MemoryCandidate,
        "白天仍落记忆候选档（轻气泡照弹）"
    );

    // ③ 长会话结束喂进真关怀链（默认值；不写任何开关）
    let run = run_care_pipeline_with(None, |_| long_event).await;
    assert_eq!(run.llm_hits, 1, "默认值下长会话结束应真的调一次 LLM");
    assert_eq!(run.gates, vec![Some("allow".to_string())], "门应放行");
    assert_eq!(
        run.float_shows.len(),
        1,
        "应弹出一次：{:?}",
        run.float_shows
    );
    assert_eq!(run.float_shows[0]["style"], "conversation");
    assert_eq!(run.float_shows[0]["content"], CARE_REASON);
}
