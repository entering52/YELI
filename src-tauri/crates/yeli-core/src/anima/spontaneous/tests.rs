// anima/spontaneous.rs 的单测（2026-11-26 从内联 mod tests 整块迁出：源文件在 file-size 棘轮上，加功能先搬测试）。
use super::store::save_state;
use super::*;

/// 测试本地包装（2026-09-22）：`too_redundant` 新增阈值参数后，用同名 4 参包装承接
/// 既有调用点——阈值取默认表（`thresholds_for`）⇒ 与改造前行为逐位一致。
fn too_redundant(
    embedder: &dyn Embedder,
    candidate: &str,
    recent: &[(i64, String, String)],
    last_message: &str,
) -> bool {
    super::too_redundant(
        embedder,
        candidate,
        recent,
        last_message,
        crate::anima::embedder::thresholds_for(embedder.kind().as_str()).dedup,
    )
}

#[test]
fn lambda_prior_and_clamp() {
    let st = SpontState::default();
    assert!((st.lambda_base() - 1.0).abs() < 1e-9, "先验均值应为 1/天");
    // 正反馈失控防护：大量积极证据 → 钳在 3/天
    let mut hot = SpontState {
        alpha: 100.0,
        beta: 2.0,
        ..Default::default()
    };
    assert_eq!(hot.lambda_base(), LAMBDA_MAX_PER_DAY);
    // 冷落防清零：大量消极证据 → 下限 0.2/天
    let cold = SpontState {
        alpha: 1.0,
        beta: 500.0,
        ..Default::default()
    };
    assert_eq!(cold.lambda_base(), LAMBDA_MIN_PER_DAY);
    // 反馈方向
    hot.apply_feedback(true);
    assert!(hot.alpha > 100.0);
    hot.apply_feedback(false);
    assert!(hot.beta > 2.0);
}

#[test]
fn poisson_tick_probability_bounds() {
    // λ=0 → p=0（勿扰绝不触发）
    assert_eq!(tick_probability(0.0, TICK_SECS), 0.0);
    // λ=1/天 → p = 1 - e^(-60/86400) ≈ 6.94e-4
    let p = tick_probability(1.0, 60);
    assert!((p - (-(-60.0 / 86400.0f64).exp_m1())).abs() < 1e-15);
    assert!(p > 6.9e-4 && p < 7.0e-4);
    // 大 λ 也不越界
    assert!(tick_probability(100.0, 60) < 1.0);
}

#[test]
fn recency_factor_shape() {
    assert_eq!(recency_factor(None), 0.0, "无历史不触发");
    assert_eq!(recency_factor(Some(60)), 0.1, "刚聊完压低");
    let mid = recency_factor(Some(10800));
    assert!(mid > 0.1 && mid < 1.0, "3h 处于爬升段: {mid}");
    assert_eq!(recency_factor(Some(21600)), 1.0, "6h 想念高峰");
    assert_eq!(recency_factor(Some(86400)), 1.0);
    let day2 = recency_factor(Some(3 * 86400));
    assert!((0.2..1.0).contains(&day2), "两天后衰减但有底: {day2}");
}

#[test]
fn phase_factor_night_is_low_but_quiet_window_does_the_hard_suppression() {
    // 2026-12-04：深夜不再压零（改由用户勾扰窗硬抑制，见 clock::is_quiet_now）
    assert!(phase_factor(DayPhase::Night) > 0.0);
    assert!(phase_factor(DayPhase::Night) < phase_factor(DayPhase::Day));
    assert!(phase_factor(DayPhase::Evening) > phase_factor(DayPhase::Day));
}

#[test]
fn intimacy_factor_monotonic() {
    assert!(intimacy_factor(0.0) < intimacy_factor(0.5));
    assert!(intimacy_factor(0.5) < intimacy_factor(1.0));
    assert!((intimacy_factor(0.5) - 1.0).abs() < 1e-9);
}

#[test]
fn mood_factor_clamped() {
    assert_eq!(mood_factor(-1.0), 0.6);
    assert_eq!(mood_factor(1.0), 1.2);
    assert!((mood_factor(0.0) - 0.8).abs() < 1e-9);
}

#[test]
fn route_decision_matrix() {
    use SpontRoute::*;
    // 锁屏 → IM（即便 idle 未知）
    assert_eq!(decide_route(Some(true), None, true), Im);
    // 离开 ≥10min → IM
    assert_eq!(decide_route(Some(false), Some(600), false), Im);
    assert_eq!(decide_route(None, Some(3600), true), Im);
    // 在电脑前：聚焦 → 会话注入；未聚焦 → 气泡
    assert_eq!(decide_route(Some(false), Some(30), true), HubInject);
    assert_eq!(decide_route(Some(false), Some(30), false), Float);
    // 感知缺失（idle None）→ 按「在电脑前」处理（本地错发代价最低）
    assert_eq!(decide_route(None, None, true), HubInject);
    // 短暂离开但未达阈值 → 本地
    assert_eq!(decide_route(Some(false), Some(300), false), Float);
}

#[test]
fn hub_focus_by_process_name() {
    assert!(is_hub_focused(Some("yeli.exe"), "yeli.exe"));
    assert!(is_hub_focused(Some("YELI.EXE"), "yeli.exe"));
    assert!(!is_hub_focused(Some("Code.exe"), "yeli.exe"));
    assert!(!is_hub_focused(None, "yeli.exe"));
}

#[test]
fn channel_extraction() {
    assert_eq!(channel_from_session("im-qq-abc123"), Some("qq"));
    assert_eq!(channel_from_session("im-wechat-u1"), Some("wechat"));
    assert_eq!(channel_from_session("local"), None);
    assert_eq!(channel_from_session("spontaneous-x"), None);
    // 统一会话不带渠道：不得把 "owner" 当渠道名交给 im_send
    assert_eq!(channel_from_session(IM_OWNER_SESSION), None);
}

/// 回应观察的三个条件各钉一格：之后 / 同会话 / 窗内；旧状态（无会话）不限会话。
#[test]
fn response_requires_same_session_after_row_and_inside_window() {
    let conn = Connection::open_in_memory().unwrap();
    // 用生产建表入口（不手写 DDL：schema-inventory 会把测试文件里的 CREATE 当成第二份表形状）
    crate::chat_history::ensure_chat_history_schema(&conn).unwrap();
    let fired = 1_800_000_000_i64;
    let add = |role: &str, sid: &str, at: i64| -> i64 {
        conn.execute(
            "INSERT INTO chat_history (role, content, created_at, session_id)
             VALUES (?1, 'x', datetime(?2, 'unixepoch'), ?3)",
            rusqlite::params![role, at, sid],
        )
        .unwrap();
        conn.last_insert_rowid()
    };
    add("user", "s1", fired - 60); // 发出前的话不算
    let pid = add("assistant", "s1", fired);
    assert!(!has_user_response(&conn, pid, Some("s1"), fired));
    add("user", "s2", fired + 60); // 别的会话不算
    assert!(!has_user_response(&conn, pid, Some("s1"), fired));
    assert!(has_user_response(&conn, pid, None, fired), "旧状态不限会话");
    add("user", "s1", fired + RESPONSE_WINDOW_SECS + 1); // 窗外不算
    assert!(!has_user_response(&conn, pid, Some("s1"), fired));
    add("user", "s1", fired + RESPONSE_WINDOW_SECS); // 窗内（含边界）算
    assert!(has_user_response(&conn, pid, Some("s1"), fired));
}

#[test]
fn settle_pending_books_evidence_and_clears_all_three() {
    let mut st = SpontState {
        pending_history_id: Some(7),
        pending_session_id: Some("s1".into()),
        pending_fired_at: Some(1),
        ..SpontState::default()
    };
    st.settle_pending(false);
    assert_eq!(st.beta, PRIOR_BETA + 1.0);
    assert_eq!(
        (
            st.pending_history_id,
            st.pending_session_id.clone(),
            st.pending_fired_at
        ),
        (None, None, None)
    );
}

#[test]
fn daily_counter_rollover() {
    let mut st = SpontState::default();
    // M8：day 为本地自然日键（YYYYMMDD），期望值用 local_day 计算；
    // +86400s 在任何时区偏移变化（≤1h DST）下必然跨本地日。
    let base = 1_800_000_000_i64;
    st.bump_daily(base);
    st.bump_daily(base + 10); // 同日累计
    assert_eq!(
        (st.day, st.day_count),
        (crate::runtime::history::local_day(base), 2)
    );
    st.bump_daily(base + 86400); // 跨天重置
    assert_eq!(st.day_count, 1);
    assert_eq!(st.day, crate::runtime::history::local_day(base + 86400));
}

#[test]
fn state_json_roundtrip() {
    let st = SpontState {
        alpha: 2.5,
        beta: 1.75,
        last_fired_at: 123456,
        last_message: "突然想到你".into(),
        day: 100,
        day_count: 1,
        pending_history_id: Some(42),
        pending_session_id: Some("im-owner".into()),
        pending_fired_at: Some(123456),
    };
    let json = serde_json::to_string(&st).unwrap();
    let back: SpontState = serde_json::from_str(&json).unwrap();
    assert_eq!(back.alpha, 2.5);
    assert_eq!(back.last_message, "突然想到你");
    assert_eq!(back.pending_history_id, Some(42));
    assert_eq!(back.pending_session_id.as_deref(), Some("im-owner"));
    // 旧状态（没有 pendingSessionId 键）仍能读，且视为不限会话
    let old = json.replace(",\"pendingSessionId\":\"im-owner\"", "");
    assert!(!old.contains("pendingSessionId"), "夹具没删掉这个键：{old}");
    let back: SpontState = serde_json::from_str(&old).unwrap();
    assert_eq!(back.pending_session_id, None);
}

#[test]
fn redundancy_threshold_semantics() {
    // Hash embedder：完全相同文本必冗余；不同文本不冗余
    let emb = crate::anima::embedder::create_embedder(crate::anima::embedder::EmbedderKind::Hash);
    let recent = vec![(1, "user".into(), "今天天气真好呀".into())];
    assert!(too_redundant(emb.as_ref(), "今天天气真好呀", &recent, ""));
    assert!(!too_redundant(emb.as_ref(), "晚上想吃火锅吗", &recent, ""));
    // 上次自发消息参与对照
    assert!(too_redundant(emb.as_ref(), "想你啦", &recent, "想你啦"));
}

#[test]
fn generation_prompt_contains_context_and_grounding() {
    let recent = vec![
        (1, "user".into(), "在忙吗".into()),
        (2, "assistant".into(), "在的，刚写完一段代码".into()),
    ];
    let p = build_generation_prompt(&recent, "<environment>\n前台应用: Code.exe\n</environment>");
    assert!(p.contains("[主人] 在忙吗"));
    assert!(p.contains("[你] 在的，刚写完一段代码"));
    assert!(p.contains("前台应用"));
    assert!(p.contains("50 字以内"));
    // 无 grounding 不出现块
    let p2 = build_generation_prompt(&recent, "");
    assert!(!p2.contains("前台应用"));
    // 无历史只剩指令
    let p3 = build_generation_prompt(&[], "");
    assert!(p3.contains(GEN_INSTRUCTION) && !p3.contains("最近你们"));
}

#[test]
fn truncate_utf8_safe() {
    assert_eq!(truncate_chars("你好世界", 2), "你好");
    assert_eq!(truncate_chars("abc", 10), "abc");
}

// ── 空态 ≠ 故障（首发日志误报回归）──────────────────────────────
// 原实现把 QueryReturnedNoRows 一并格式化成「查询失败」，使首次运行（表内尚无
// 状态行）被记成 WARN「状态加载失败」，把排查引向错误方向。空态必须是 Ok(None)。
#[test]
fn load_state_empty_table_is_none_not_error() {
    let conn = Connection::open_in_memory().unwrap();
    ensure_schema(&conn).unwrap();
    match load_state(&conn) {
        Ok(None) => {}
        other => panic!("空表应为 Ok(None)（正常空态），实际 {other:?}"),
    }
}

#[test]
fn load_state_roundtrips_and_separates_real_errors() {
    let conn = Connection::open_in_memory().unwrap();
    ensure_schema(&conn).unwrap();

    let st = SpontState {
        last_fired_at: 12345,
        ..Default::default()
    };
    save_state(&conn, &st);
    let loaded = load_state(&conn)
        .expect("已写入 → 读取不应失败")
        .expect("已写入 → 应为 Some");
    assert_eq!(loaded.last_fired_at, 12345);

    // 真损坏值 → Err：必须与「空态」区分开，否则又会退回静默回退
    conn.execute(
        "UPDATE spontaneous_state SET value = 'not json' WHERE key = 'state'",
        [],
    )
    .unwrap();
    assert!(
        load_state(&conn).is_err(),
        "损坏 JSON 应报错而非静默回退默认值"
    );
}

/// 2026-12-03：「清除全部」之后，持有旧代际的内存状态绝不能 UPSERT 回库（否则已删除的行会复活）。
#[test]
fn stale_state_snapshot_is_not_written_back_after_clear() {
    let conn = Connection::open_in_memory().unwrap();
    crate::anima::db::init_tables(&conn).unwrap();
    ensure_schema(&conn).unwrap();
    let epoch_at_start = crate::anima::lifecycle::clear_epoch(&conn);
    let st = SpontState {
        last_fired_at: 4242,
        ..Default::default()
    };

    // 代际未变 → 正常保存（代际存在库自身，并行测试不会串扰）
    assert!(save_state_if_current(&conn, &st, epoch_at_start));
    assert!(load_state(&conn).unwrap().is_some());

    // 清除（同一把连接，模拟持锁清除）→ 表被清空、代际推进
    crate::anima::repository::clear_all(&conn).unwrap();
    assert!(load_state(&conn).unwrap().is_none());

    // 持有清除前代际的旧快照保存必须被丢弃，不得把行写回
    assert!(!save_state_if_current(&conn, &st, epoch_at_start));
    assert!(
        load_state(&conn).unwrap().is_none(),
        "清除后旧快照不得复活 spontaneous_state"
    );
}

/// 清除后的重置态：回到先验 + 不应期起点=现在（抑制首窗口），不继承旧 pending/日限。
#[test]
fn reset_state_after_clear_returns_prior_and_suppresses_first_window() {
    let st = reset_state_after_clear(9_999);
    assert_eq!(st.last_fired_at, 9_999);
    assert_eq!(st.alpha, PRIOR_ALPHA);
    assert_eq!(st.beta, PRIOR_BETA);
    assert_eq!(st.day_count, 0);
    assert!(st.pending_history_id.is_none());
    assert!(st.last_message.is_empty());
}
