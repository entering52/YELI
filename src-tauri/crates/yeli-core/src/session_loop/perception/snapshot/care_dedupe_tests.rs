// 关怀队列去重（感知重构 Step 3）— `score_and_submit` 的「是否入队」返回值 + 规则轻气泡抑制。
//
// 背景：同一条 `RuleHit` 先走 `score_and_submit`（够格则进关怀 LLM 队列），紧接着走 `dispatch_hit`
// （直接弹 `float_notice`）。一旦命中已入队，两条链路会对同一件事各弹一次窗。修复：入队成功 → 抑制该命中的
// 轻气泡（心境扰动与观察笔记保留）。本文件钉住三件事：
//   ① `score_and_submit` 只在**真入队**时返回 true（低分档 / care 关 / 没有句柄都是 false）；
//   ② `suppress_notice_if_queued` 只拿掉 `float_notice`；
//   ③ 端到端：被抑制的命中不弹窗，未入队的照弹，且同在 180s 全局冷却之内。

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::test::MockRuntime;
use tauri::{Listener, Manager};

use super::*;
use crate::session_loop::perception::activity::ContextState;
use crate::session_loop::perception::scores::RULE_HIT_RELEVANCE;

fn rule_hit(notice: Option<&str>) -> RuleHit {
    RuleHit {
        rule_id: "focus_streak",
        observation_template: Some("观察".into()),
        float_notice: notice.map(Into::into),
        mood: Some((-0.1, 0.1)),
    }
}

/// 只带轻气泡的命中（端到端用：不带观察模板与心境，免得去碰没挂载的 RuntimeState）。
fn bubble_only(notice: &str) -> RuleHit {
    RuleHit {
        observation_template: None,
        mood: None,
        ..rule_hit(Some(notice))
    }
}

/// ② 只拿掉 `float_notice`：心境扰动与观察笔记不依赖弹窗，照常保留。
#[test]
fn suppress_notice_if_queued_only_drops_the_float_notice() {
    let kept = suppress_notice_if_queued(rule_hit(Some("提醒")), false);
    assert_eq!(
        kept.float_notice.as_deref(),
        Some("提醒"),
        "没入队 → 原样保留"
    );

    let s = suppress_notice_if_queued(rule_hit(Some("提醒")), true);
    assert!(s.float_notice.is_none(), "入队 → 轻气泡文案被抓掉");
    assert_eq!(s.observation_template.as_deref(), Some("观察"));
    assert_eq!(s.mood, Some((-0.1, 0.1)));
    assert_eq!(s.rule_id, "focus_streak");
}

/// 起一个全新的 mock app，对一次 `focus_streak`（2800s）跑 `score_and_submit`，
/// 返回（是否入队, 队列深度）。关怀 run_loop 在 `anima_running=false` 下立即退出，不会真的去消费/调 LLM。
async fn queue_scenario(
    app_name: &str,
    night: bool,
    care_enabled: Option<bool>,
    with_handle: bool,
) -> (bool, i64) {
    let app = crate::companion_smoke::smoke_app();
    let h = app.handle().clone();
    if let Some(v) = care_enabled {
        h.state::<crate::config::ConfigManager<MockRuntime>>()
            .set("perception.care.enabled", v)
            .unwrap();
    }
    let anima = h.state::<crate::anima::commands::AnimaState>();
    anima.anima_running.store(false, Ordering::Relaxed);
    let conn = anima.conn.clone();
    let care = care_runner::spawn(&h).expect("AnimaState 就绪时应启动");
    let now = store::now_epoch();
    let ctx = ContextState {
        kind: ContextKind::Programming,
        since: now - 2_800,
        previous: None,
        last_changed_at: now - 2_800,
        confidence: 0.9,
    };
    let queued = score_and_submit(
        &h,
        with_handle.then_some(&care),
        &conn,
        Some(app_name),
        "focus_streak",
        2_800.0,
        RULE_HIT_RELEVANCE,
        now,
        night,
        &ctx,
        blockers::HardState::default(),
        Vec::new(),
        Some(5),
        Some(false),
        false,
    );
    (queued, care.depth())
}

/// ① 只有真入队才返回 true。
#[tokio::test]
async fn score_and_submit_reports_true_only_when_really_queued() {
    let _store_lock = crate::config::test_store_lock();
    // 编程现场 + 深夜 + 45min：校准后 ≈0.759 ≥ 0.70 → 入队
    assert_eq!(
        queue_scenario("Code.exe", true, None, true).await,
        (true, 1)
    );
    // 白天 ≈0.686 < 0.70 → 记忆候选档，不入队
    assert_eq!(
        queue_scenario("Code.exe", false, None, true).await,
        (false, 0)
    );
    // 影音现场（类别调制 ×0.5）深夜也够不到
    assert_eq!(
        queue_scenario("vlc.exe", true, None, true).await,
        (false, 0)
    );
    // 评分够格但 care 总开关关 → 不入队（统计照记，由 score_and_submit 内部保证）
    assert_eq!(
        queue_scenario("Code.exe", true, Some(false), true).await,
        (false, 0)
    );
    // 没有关怀句柄 → 无处可入
    assert!(!queue_scenario("Code.exe", true, None, false).await.0);
}

/// ③ 端到端：被抑制的命中不弹窗；未入队的照弹；紧接着的第二个轻气泡被 180s 全局冷却拦下。
#[tokio::test]
async fn queued_hit_pops_nothing_while_unqueued_hit_pops_once_under_the_cooldown() {
    use crate::ai_chat::tools::float_window::reset_float_state_for_test;
    use crate::events::EVENT_FLOAT_SHOW;
    let _store_lock = crate::config::test_store_lock();
    let _live = blockers::pin_detect_live(blockers::HardState::default);
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app");
    let h = app.handle().clone();
    let shows: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let sink = shows.clone();
    h.listen_any(EVENT_FLOAT_SHOW, move |e| {
        if let Ok(v) = serde_json::from_str(e.payload()) {
            sink.lock().unwrap().push(v);
        }
    });
    let settle = || tokio::time::sleep(Duration::from_millis(300));
    reset_float_state_for_test();

    // 已入队 → 轻气泡被抑制 → 不弹窗
    dispatch_hit(
        &h,
        suppress_notice_if_queued(bubble_only("提醒"), true),
        false,
    );
    settle().await;
    assert!(
        shows.lock().unwrap().is_empty(),
        "已入关怀队列的命中不得再弹轻气泡"
    );

    // 未入队 → 照弹，且带规范情绪配图
    dispatch_hit(
        &h,
        suppress_notice_if_queued(bubble_only("提醒"), false),
        false,
    );
    settle().await;
    {
        let got = shows.lock().unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0]["style"], "notice");
        assert_eq!(got[0]["content"], "提醒");
        assert!(
            got[0]["image"].is_string(),
            "规则气泡应带情绪配图：{:?}",
            got[0]
        );
    }

    // 180s 全局冷却内再来一个（清浮窗状态，排除干扰）→ 被拦下
    reset_float_state_for_test();
    dispatch_hit(
        &h,
        suppress_notice_if_queued(bubble_only("再提醒"), false),
        false,
    );
    settle().await;
    assert_eq!(shows.lock().unwrap().len(), 1, "冷却内不得再弹");
    reset_float_state_for_test();
}
