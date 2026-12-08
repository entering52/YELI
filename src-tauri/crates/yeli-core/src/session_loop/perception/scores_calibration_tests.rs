// `focus_streak` 评分校准（感知重构 Step 3）— 钉住「高价值专注场景可达 CareLlmQueue」的契约。
//
// 背景：旧值 `focus_streak = 0.60` + 特判 `SteadySameContext(0.3)` 下，45–60 分钟的编程专注
// 连深夜、时长饱和的上界都只有 ≈0.68，**结构性**进不了 0.70 档。校准后（基权 0.75 +
// `RULE_HIT_RELEVANCE = SessionBoundary`）按 snapshot 的真实输入口径（疲劳恒 0、白天 U=0.30、
// 深夜 U=0.50）读数如下（Programming/Working，首次入选，N=1）：
//
//   深夜 45min ≈ 0.759 ✓   深夜 60min ≈ 0.776 ✓   白天 45min ≈ 0.686 ✗（仍静默落记忆候选）
//   （白天要到 ≈60min 才勉强越线 ≈0.7003；而 focus_streak 只在跨越 45min 的那一刻触发，实际走不到）
//   Media/Other 深夜 ≈ 0.617 ✗   10min 深夜 ≈ 0.621 ✗   已投递 1/8 次 → ×0.9 ≈ 0.683 ✗
//
// 这些数值是**设计读数**：改权重/阈值请连同本文件与 wiki/fn/12-perception-care.md 一起改。

use super::*;

/// 以 snapshot 的真实口径评分一次 `focus_streak`（疲劳恒 0，关联度取 `RULE_HIT_RELEVANCE`）。
fn focus(
    category: AppCategory,
    secs: f64,
    night: bool,
    delivered_today: u32,
    novelty_hits: u64,
) -> Scores {
    score(&ScoreInput {
        rule_id: "focus_streak",
        category,
        context: ContextKind::Programming,
        duration_secs: secs,
        relevance: RULE_HIT_RELEVANCE,
        novelty_hit_count: novelty_hits,
        novelty_total_count: 100,
        fatigue: 0.0,
        night,
        delivered_today,
        max_proactive_per_day: 8,
    })
}

fn queued(s: &Scores) -> bool {
    route(s.care, DEFAULT_THRESHOLDS) == Route::CareLlmQueue
}

#[test]
fn invariants_and_ordering_are_preserved() {
    assert!((WEIGHTS.sum() - 1.0).abs() < 1e-6, "Σw 必须仍为 1");
    assert_eq!(EPS, 0.05);
    assert_eq!(RULE_HIT_RELEVANCE, Relevance::SessionBoundary);
    let (f, l, n, a) = (
        rule_base_weight("focus_streak"),
        rule_base_weight("long_session_end"),
        rule_base_weight("late_night"),
        rule_base_weight("away_return"),
    );
    assert!(
        a < f && f < n && n < l,
        "focus_streak 须在 away_return 之上、late_night 之下"
    );
}

/// 高价值场景（Programming / Working）深夜持续专注 45–60 分钟 → 进 CareLlmQueue。
#[test]
fn night_focus_in_high_value_context_reaches_the_llm_queue() {
    for cat in [AppCategory::Programming, AppCategory::Working] {
        for secs in [2_700.0, 2_800.0, 3_600.0] {
            let s = focus(cat, secs, true, 0, 0);
            assert!(
                queued(&s),
                "{cat:?}/{secs}s 深夜应进 LLM 档，实得 care={}",
                s.care
            );
        }
    }
    // 读数锚：深夜 45min ≈ 0.759
    let s = focus(AppCategory::Programming, 2_700.0, true, 0, 0);
    assert!((s.care - 0.759).abs() < 0.01, "{}", s.care);
}

/// 新奇度：不常发生（命中率 5%）仍进档；天天发生（20%）压回 0.70 以下——「常态不值得开口」。
#[test]
fn novelty_gates_the_night_focus_route() {
    let rare = focus(AppCategory::Programming, 2_700.0, true, 0, 5);
    assert!(queued(&rare), "p̂=5% 应仍进档：{}", rare.care);
    let daily = focus(AppCategory::Programming, 2_700.0, true, 0, 20);
    assert!(!queued(&daily), "p̂=20% 不得进档：{}", daily.care);
}

/// 白天跨越瞬间（45–55min）仍低于 0.70（`U=0.30` 的白天不主动动用 LLM 预算），但不被压到 Ignore。
/// 注：白天时长走到 ≈60min 才会勉强越线（≈0.7003），而 focus_streak 只在跨越 45min 的上升沿触发。
#[test]
fn daytime_focus_stays_below_the_llm_threshold() {
    for secs in [2_700.0, 2_800.0, 3_300.0] {
        let s = focus(AppCategory::Programming, secs, false, 0, 0);
        assert!(s.care < 0.70, "{secs}s 白天不得进档：{}", s.care);
        assert_eq!(route(s.care, DEFAULT_THRESHOLDS), Route::MemoryCandidate);
    }
}

/// Media / Other / Browsing / Communicating 即使深夜也维持在 0.70 以下（类别调制起作用）。
#[test]
fn low_value_categories_never_reach_the_queue_even_at_night() {
    for cat in [
        AppCategory::Media,
        AppCategory::Other,
        AppCategory::Browsing,
        AppCategory::Communicating,
    ] {
        for secs in [2_700.0, 3_600.0] {
            let s = focus(cat, secs, true, 0, 0);
            assert!(s.care < 0.70, "{cat:?}/{secs}s 不得进档：{}", s.care);
        }
    }
}

/// 短时长（D 被指数饱和压低）与高饱和度（当日已说过）都把分压回 0.70 以下。
#[test]
fn short_duration_and_high_satiety_stay_below_the_queue() {
    for secs in [60.0, 600.0, 1_200.0] {
        let s = focus(AppCategory::Programming, secs, true, 0, 0);
        assert!(!queued(&s), "{secs}s 太短不得进档：{}", s.care);
    }
    // 已投递 1/8 次：×(1−0.8×0.125)=0.9，深夜 45min 即跌破 0.70——「一天第一次」才开口
    for delivered in [1_u32, 4, 8] {
        let s = focus(AppCategory::Programming, 2_700.0, true, delivered, 0);
        assert!(!queued(&s), "已投递 {delivered} 次不得进档：{}", s.care);
    }
    // 额度未知（max=0）→ 满饱和 → 不进档（fail-closed 方向不变）
    let s = score(&ScoreInput {
        max_proactive_per_day: 0,
        ..ScoreInput {
            rule_id: "focus_streak",
            category: AppCategory::Programming,
            context: ContextKind::Programming,
            duration_secs: 2_700.0,
            relevance: RULE_HIT_RELEVANCE,
            novelty_hit_count: 0,
            novelty_total_count: 100,
            fatigue: 0.0,
            night: true,
            delivered_today: 0,
            max_proactive_per_day: 8,
        }
    });
    assert!(!queued(&s), "{}", s.care);
}

/// 回归锚：旧口径（稳态关联度）下同一事件进不了档——证明是关联度映射而不只是基权在起作用。
#[test]
fn steady_relevance_would_not_reach_the_queue() {
    let s = score(&ScoreInput {
        rule_id: "focus_streak",
        category: AppCategory::Programming,
        context: ContextKind::Programming,
        duration_secs: 3_600.0,
        relevance: Relevance::SteadySameContext,
        novelty_hit_count: 0,
        novelty_total_count: 100,
        fatigue: 0.0,
        night: true,
        delivered_today: 0,
        max_proactive_per_day: 8,
    });
    assert!(!queued(&s), "稳态关联度下深夜 60min 也不该进档：{}", s.care);
}
