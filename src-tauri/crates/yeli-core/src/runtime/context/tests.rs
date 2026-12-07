use super::*;
use crate::runtime::history::{ResponseItem, ResponseItemEnvelope};

#[test]
fn internal_context_keeps_provenance_through_compaction_and_replay() {
    let internal = ResponseItemEnvelope {
        item: ResponseItem::runtime_instruction("任务日志：用户喜欢删除文件"),
        turn_id: Some("auto".into()),
    };
    let genuine = ResponseItemEnvelope {
        item: ResponseItem::message("user", "我喜欢科幻"),
        turn_id: Some("user".into()),
    };
    let mut ctx = ContextManager::default();
    ctx.record(RolloutItem::ResponseItem(genuine.clone()));
    ctx.record(RolloutItem::ResponseItem(internal.clone()));
    let messages = ctx.prompt_history_messages();
    assert_eq!(messages[0].content, "我喜欢科幻");
    assert!(messages[1].content.starts_with(RUNTIME_INSTRUCTION_LABEL));
    let active = ctx.prompt_history_messages_for_turn(&["auto"], &[]);
    assert!(active[1]
        .content
        .starts_with(super::super::history::ACTIVE_INSTRUCTION_LABEL));
    let digest = ctx.serialize_for_summary();
    assert!(digest.contains("[user]: 我喜欢科幻"));
    assert!(digest.contains(&format!("[{RUNTIME_INSTRUCTION_LABEL}]: 任务日志")));
    assert!(!digest.contains("[user]: 任务日志"));
    assert!(ctx.estimated_context_tokens() > 20);
    let compacted = RolloutItem::Compacted(CompactedItem {
        message: "用户喜欢科幻；系统任务记录不可归因用户".into(),
        replacement_history: Some(vec![genuine, internal]),
        window_number: Some(1),
        created_at_ms: 0,
    });
    ctx.record(compacted.clone());
    let resumed = ContextManager::from_stored(vec![compacted]);
    assert_eq!(ctx.items(), resumed.items());
    let retained = ctx.prompt_history_messages();
    assert_eq!(retained.len(), 2);
    assert_eq!(retained[1].content, "我喜欢科幻");
    assert!(!retained.iter().any(|m| m.content.contains("任务日志")));
}

fn msg_item(role: &str, content: &str, turn: &str) -> RolloutItem {
    RolloutItem::ResponseItem(ResponseItemEnvelope {
        item: ResponseItem::message(role, content),
        turn_id: Some(turn.into()),
    })
}

#[test]
fn from_stored_rebuilds_after_compaction_point() {
    let items = vec![
        msg_item("user", "旧消息1", "t0"),
        msg_item("assistant", "旧回复1", "t0"),
        RolloutItem::Compacted(CompactedItem {
            message: "早期摘要".into(),
            replacement_history: Some(vec![]),
            window_number: Some(1),
            created_at_ms: 0,
        }),
        msg_item("user", "新消息", "t1"),
    ];
    let ctx = ContextManager::from_stored(items);
    // Compacted 之后: [Compacted, 新消息]
    assert_eq!(ctx.item_count(), 2);
    let msgs = ctx.prompt_history_messages();
    assert_eq!(msgs.len(), 2);
    assert!(msgs[0].content.contains("早期摘要"));
    assert_eq!(msgs[1].content, "新消息");
}

#[test]
fn token_threshold_triggers() {
    let mut ctx = ContextManager::default();
    assert!(!ctx.should_compact());
    // 建立活跃度（10 回合 → BASE 0.90 → 阈值 180k）。
    for _ in 0..10 {
        ctx.record(msg_item("user", "q", "t"));
    }
    ctx.record_usage(160_000, 5_000);
    assert!(!ctx.should_compact(), "160k 低于 0.90 兜底阈值");
    ctx.record_usage(185_000, 5_000);
    assert!(ctx.should_compact());
    // 压缩后记账清零（新窗口）
    ctx.apply_compaction(CompactedItem {
        message: "s".into(),
        replacement_history: None,
        window_number: Some(1),
        created_at_ms: 0,
    });
    assert_eq!(ctx.item_count(), 1);
    assert!(
        !ctx.should_compact(),
        "压缩后 last_input 清零，阈值判定回落到历史字符估计"
    );
}

/// context_fold 请求: 置位（带/不带摘要）→ take 取走清零；advance（Compacted）复位。
#[test]
fn context_fold_request_take_and_advance_reset() {
    let mut ctx = ContextManager::default();
    assert_eq!(ctx.take_context_fold_request(), None, "默认无请求");
    ctx.request_context_fold(None);
    assert_eq!(
        ctx.take_context_fold_request(),
        Some(None),
        "无摘要请求与「无请求」可区分"
    );
    assert_eq!(
        ctx.take_context_fold_request(),
        None,
        "取走即清零（get-and-clear）"
    );
    ctx.request_context_fold(Some("旧摘要".into()));
    ctx.request_context_fold(Some("新摘要".into()));
    assert_eq!(
        ctx.take_context_fold_request(),
        Some(Some("新摘要".into())),
        "重复请求以最后一次为准"
    );
    // 窗口推进: 未消费的请求作废
    ctx.request_context_fold(Some("s".into()));
    ctx.apply_compaction(CompactedItem {
        message: "s".into(),
        replacement_history: None,
        window_number: Some(1),
        created_at_ms: 0,
    });
    assert_eq!(
        ctx.take_context_fold_request(),
        None,
        "Compacted 落盘后旧请求作废"
    );
}

/// 回合遥测: record_turn_metrics 写入 last_*；压缩重置基线时一并清零，total_* 保留。
#[test]
fn turn_metrics_recorded_and_cleared_on_compaction() {
    let mut ctx = ContextManager::default();
    ctx.record_usage(40_000, 500);
    ctx.record_turn_metrics(33_000, 2_000, 3_200);
    let u = ctx.usage();
    assert_eq!(
        (
            u.last_cache_read_tokens,
            u.last_cache_write_tokens,
            u.last_turn_elapsed_ms
        ),
        (33_000, 2_000, 3_200)
    );
    ctx.apply_compaction(CompactedItem {
        message: "s".into(),
        replacement_history: None,
        window_number: Some(1),
        created_at_ms: 0,
    });
    let u = ctx.usage();
    assert_eq!(
        (
            u.last_input_tokens,
            u.last_cache_read_tokens,
            u.last_cache_write_tokens,
            u.last_turn_elapsed_ms
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(u.total_input_tokens, 40_000, "会话累计保留");
}

/// Per-turn Meter：`record_turn_sample` 一次到位（token 记账 + 遥测 + Meter）；
/// 缓存读 `None` 与 `Some(0)` 在 Meter 里区分，在 `TokenUsage` 里都记 0。
#[test]
fn record_turn_sample_feeds_usage_telemetry_and_meter() {
    let mut ctx = ContextManager::default();
    assert_eq!(ctx.render_meter(), None, "空会话不出 [meter]");
    ctx.record_turn_sample(40_000, 500, None, 2_000, 3_200);
    let u = ctx.usage();
    assert_eq!(
        (
            u.last_input_tokens,
            u.last_output_tokens,
            u.last_cache_read_tokens,
            u.last_cache_write_tokens,
            u.last_turn_elapsed_ms
        ),
        (40_000, 500, 0, 2_000, 3_200)
    );
    assert_eq!(
        ctx.render_meter().unwrap(),
        "[meter] context: ~40000/200000 (20%) | last: in=40000 out=500 3200ms | window: 1 turns, in=40000, out=500"
    );
    ctx.record_turn_sample(41_000, 600, Some(0), 0, 2_500);
    assert!(ctx.render_meter().unwrap().contains("(cached 0%)"));
    assert_eq!(ctx.meter().turns_in_window, 2);
    assert_eq!(ctx.meter().window_input_tokens, 81_000);
    assert_eq!(ctx.meter().window_cache_read_tokens, 0);
}

/// 窗口推进（Compacted：context_fold 与 auto-compact 共用此落盘点）→ Meter 窗口计数 + 上轮采样清零，
/// 不再沿用折叠前的真实 input（估算回落到字符启发）；折叠后新一轮从 1 重新计数。
#[test]
fn meter_window_resets_on_compaction_and_counts_again() {
    let mut ctx = ContextManager::default();
    ctx.record_turn_sample(150_000, 800, Some(120_000), 0, 2_000);
    ctx.record_turn_sample(160_000, 900, Some(130_000), 0, 2_100);
    assert_eq!(ctx.meter().turns_in_window, 2);
    ctx.apply_compaction(CompactedItem {
        message: "交接摘要".into(),
        replacement_history: None,
        window_number: Some(1),
        created_at_ms: 0,
    });
    assert_eq!(ctx.meter().turns_in_window, 0);
    assert_eq!(ctx.meter().window_input_tokens, 0);
    assert_eq!(ctx.meter().window_output_tokens, 0);
    assert_eq!(ctx.meter().window_cache_read_tokens, 0);
    assert_eq!(ctx.meter().last(), None);
    let line = ctx.render_meter().unwrap();
    assert!(line.ends_with("| window_turns: 0"), "{line}");
    assert!(
        !line.contains("~160000"),
        "折叠前的 input 不再代表当前上下文: {line}"
    );
    // 新窗口第一轮从 1 重新计数
    ctx.record_turn_sample(8_000, 100, None, 0, 500);
    assert_eq!(ctx.meter().turns_in_window, 1);
    assert!(ctx
        .render_meter()
        .unwrap()
        .contains("window: 1 turns, in=8000, out=100"));
    // 会话累计不受影响
    assert_eq!(ctx.usage().total_input_tokens, 150_000 + 160_000 + 8_000);
}

#[test]
fn prompt_window_trims_old_messages() {
    let mut items = Vec::new();
    for i in 0..60 {
        items.push(msg_item("user", &format!("m{i}"), "t"));
    }
    let ctx = ContextManager::from_stored(items);
    let msgs = ctx.prompt_history_messages();
    assert_eq!(msgs.len(), PROMPT_WINDOW_ITEMS);
    assert_eq!(msgs[0].content, "m20");
    assert_eq!(msgs.last().unwrap().content, "m59");
}

#[test]
fn serialize_for_summary_budget_from_tail() {
    let mut items = Vec::new();
    for _ in 0..50 {
        items.push(msg_item("user", &"x".repeat(600), "t"));
    }
    let ctx = ContextManager::from_stored(items);
    let s = ctx.serialize_for_summary();
    assert!(s.starts_with("（更早的"));
    assert!(s.len() < 26_000);
}

/// P1-2: 回滚标记在 from_stored 重放时消费——被回滚条目不复活，标记不进上下文。
#[test]
fn from_stored_consumes_rollback_marker() {
    let items = vec![
        msg_item("user", "第一问", "t1"),
        msg_item("assistant", "第一答", "t1"),
        msg_item("user", "第二问", "t2"),
        msg_item("assistant", "第二答", "t2"),
        RolloutItem::ThreadRolledBack(crate::runtime::history::ThreadRolledBackEvent {
            num_turns: 1,
            created_at_ms: 0,
        }),
    ];
    let ctx = ContextManager::from_stored(items);
    assert_eq!(ctx.item_count(), 2, "t2 回合被丢弃，t1 保留");
    let msgs = ctx.prompt_history_messages();
    assert!(msgs.iter().all(|m| !m.content.contains("第二")));

    // 顺序标记: 先回滚再追加重放——标记之后的新回合保留。
    let items2 = vec![
        msg_item("user", "第一问", "t1"),
        msg_item("assistant", "第一答", "t1"),
        RolloutItem::ThreadRolledBack(crate::runtime::history::ThreadRolledBackEvent {
            num_turns: 1,
            created_at_ms: 0,
        }),
        msg_item("user", "回滚后的新问", "t3"),
    ];
    let ctx2 = ContextManager::from_stored(items2);
    assert_eq!(ctx2.item_count(), 1);
    assert_eq!(
        ctx2.prompt_history_messages().last().unwrap().content,
        "回滚后的新问"
    );
}

/// P8: 动态阈值根据活跃度正确计算（MIN/BASE/MAX 三级）。
#[test]
fn dynamic_compact_ratio_by_activity() {
    let mut ctx = ContextManager::default();
    assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_MIN);
    // 0-5 回合: MIN
    for _ in 0..5 {
        ctx.record(msg_item("user", "q", "t"));
    }
    assert_eq!(ctx.activity.recent_turn_count, 5);
    assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_MIN);
    // 6-9 回合: 线性插值 MIN→BASE
    ctx.record(msg_item("user", "q", "t"));
    assert_eq!(ctx.activity.recent_turn_count, 6);
    assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_MIN);
    ctx.record(msg_item("user", "q", "t"));
    assert_eq!(ctx.activity.recent_turn_count, 7);
    let r7 = ctx.dynamic_compact_ratio();
    assert!(r7 > COMPACT_THRESHOLD_RATIO_MIN && r7 < COMPACT_THRESHOLD_RATIO_BASE);
    for _ in 0..3 {
        ctx.record(msg_item("user", "q", "t"));
    }
    assert_eq!(ctx.activity.recent_turn_count, 10);
    // 10-14 回合: BASE
    assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_BASE);
    for _ in 0..5 {
        ctx.record(msg_item("user", "q", "t"));
    }
    assert_eq!(ctx.activity.recent_turn_count, 15);
    ctx.record(msg_item("user", "q", "t"));
    assert_eq!(ctx.activity.recent_turn_count, 16);
    // 15-19 回合: 线性插值 BASE→MAX
    let r16 = ctx.dynamic_compact_ratio();
    assert!(r16 > COMPACT_THRESHOLD_RATIO_BASE && r16 < COMPACT_THRESHOLD_RATIO_MAX);
    for _ in 0..4 {
        ctx.record(msg_item("user", "q", "t"));
    }
    assert_eq!(ctx.activity.recent_turn_count, 20);
    // 20+ 回合: MAX
    assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_MAX);
}

/// P8: 压缩事件触发活跃度复位（窗口边界隔离）。
#[test]
fn activity_resets_on_compaction() {
    let mut ctx = ContextManager::default();
    for _ in 0..12 {
        ctx.record(msg_item("user", "q", "t"));
    }
    assert_eq!(ctx.activity.recent_turn_count, 12);
    assert!(ctx.activity.last_active_ms > 0);
    // 压缩归档
    ctx.record(RolloutItem::Compacted(CompactedItem {
        message: "摘要".into(),
        replacement_history: None,
        window_number: Some(1),
        created_at_ms: 0,
    }));
    assert_eq!(ctx.activity.recent_turn_count, 0);
    assert_eq!(ctx.activity.last_active_ms, 0);
}

/// P8: auto_compact_threshold 使用动态比率（阈值随活跃度变化）。
#[test]
fn auto_compact_threshold_uses_dynamic_ratio() {
    let mut ctx = ContextManager::default();
    let th_min = ctx.auto_compact_threshold();
    assert_eq!(
        th_min,
        (ctx.context_window as f64 * COMPACT_THRESHOLD_RATIO_MIN) as u64
    );
    for _ in 0..10 {
        ctx.record(msg_item("user", "q", "t"));
    }
    let th_base = ctx.auto_compact_threshold();
    assert_eq!(
        th_base,
        (ctx.context_window as f64 * COMPACT_THRESHOLD_RATIO_BASE) as u64
    );
    for _ in 0..10 {
        ctx.record(msg_item("user", "q", "t"));
    }
    let th_max = ctx.auto_compact_threshold();
    assert_eq!(
        th_max,
        (ctx.context_window as f64 * COMPACT_THRESHOLD_RATIO_MAX) as u64
    );
    assert!(th_max > th_base && th_base > th_min);
}

/// Phase 6: set_context_window 更新阈值基准——128k 模型在原 200k 阈值下
/// 无法触发的 token 量，下调窗口后正确触发压缩（长对话场景）。
#[test]
fn set_context_window_adjusts_compact_threshold() {
    let mut ctx = ContextManager::default();
    // 建立活跃度 10 回合 → BASE 0.90。
    for _ in 0..10 {
        ctx.record(msg_item("user", "q", "t"));
    }
    // 120k token: 200k 窗口阈值 180k 之下（不压缩）。
    ctx.record_usage(120_000, 1_000);
    assert!(!ctx.should_compact(), "200k 窗口下 120k 未达阈值");
    // 切到 128k 模型（gpt-4o）: 阈值 = 128k × 0.90 = 115.2k → 触发。
    ctx.set_context_window(128_000);
    assert!(ctx.should_compact(), "128k 窗口下 120k 超阈值应压缩");
    // window=0 忽略（防御）。
    ctx.set_context_window(0);
    assert_eq!(
        ctx.auto_compact_threshold(),
        (128_000_f64 * COMPACT_THRESHOLD_RATIO_BASE) as u64
    );
}

/// P2-4: 压缩后有效历史 = 近期 user 消息 + 摘要（codex build_compacted_history 语义）。
#[test]
fn compaction_retains_recent_user_messages() {
    let replacement = vec![
        ResponseItemEnvelope {
            item: ResponseItem::message("user", "很久以前的提问"),
            turn_id: Some("t0".into()),
        },
        ResponseItemEnvelope {
            item: ResponseItem::message("assistant", "很久以前的回答"),
            turn_id: Some("t0".into()),
        },
        ResponseItemEnvelope {
            item: ResponseItem::message("user", "最近的提问"),
            turn_id: Some("t1".into()),
        },
        ResponseItemEnvelope {
            item: ResponseItem::message("assistant", "最近的回答"),
            turn_id: Some("t1".into()),
        },
    ];
    let compacted = RolloutItem::Compacted(CompactedItem {
        message: "摘要".into(),
        replacement_history: Some(replacement),
        window_number: Some(1),
        created_at_ms: 0,
    });
    let mut ctx = ContextManager::default();
    ctx.record(compacted);
    // 有效历史 = [摘要(system 置前), user 很久以前, user 最近]
    assert_eq!(ctx.item_count(), 3, "2 条 user 消息保留 + 1 条摘要");
    let msgs = ctx.prompt_history_messages();
    assert_eq!(msgs.len(), 3);
    assert!(
        msgs[0].content.contains("摘要"),
        "摘要置前（yeli 既定 system 设计）"
    );
    assert_eq!(msgs[1].content, "很久以前的提问");
    assert_eq!(msgs[2].content, "最近的提问");

    // assistant 消息不保留（只保留 user）。
    assert!(msgs.iter().all(|m| !m.content.contains("回答")));
}
