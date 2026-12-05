//! agent_loop 测试 · sliding_window（自原 `agent_loop.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

fn event_at(events: &[(usize, tokio::time::Instant)], idx: usize) -> tokio::time::Instant {
    events
        .iter()
        .find(|(i, _)| *i == idx)
        .unwrap_or_else(|| panic!("事件 {idx} 应已记录"))
        .1
}

/// 乱序完成 → 按模型序提交：durations=[120,10,30]，完成序 1,2,0。
/// 提交序必须仍是 0,1,2，且 1/2 的提交不早于 0 的完成时刻——
/// pending 暂存补洞，commitReady 只沿连续前缀推进（dsh commitReady 语义）。
#[tokio::test(start_paused = true)]
async fn test_sliding_window_out_of_order_commits_in_model_order() {
    let cancel = CancelToken::new();
    let trace = std::sync::Arc::new(std::sync::Mutex::new(SchedTrace::default()));
    let durations = [120u64, 10, 30];
    let dispatch = |idx: usize| {
        trace
            .lock()
            .unwrap()
            .starts
            .push((idx, tokio::time::Instant::now()));
        let dur = durations[idx];
        let tr = trace.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(dur)).await;
            tr.lock()
                .unwrap()
                .completes
                .push((idx, tokio::time::Instant::now()));
            Ok(format!("r{}", idx))
        }
    };
    let mut commits: Vec<(usize, ToolOutcome, tokio::time::Instant)> = Vec::new();
    let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
        commits.push((idx, outcome, tokio::time::Instant::now()));
        false
    };
    let reached = run_sliding_window_group(
        3,
        3,
        &cancel,
        &dispatch,
        &|_i: usize| 1000u64,
        &|_i: usize| false,
        &mut on_outcome,
    )
    .await;
    assert!(!reached, "全成功不应命中 Y13b");

    let t = trace.lock().unwrap();
    assert_eq!(
        idx_seq(&t.starts),
        vec![0, 1, 2],
        "满配并行：全部立即按模型序启动"
    );
    assert_eq!(
        idx_seq(&t.completes),
        vec![1, 2, 0],
        "完成乱序（10/30/120ms）"
    );
    assert_eq!(
        commits.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(),
        vec![0, 1, 2],
        "乱序完成不乱序提交"
    );
    // 暂存语义：1/2 早已完成（10/30ms），但提交被 0 的洞挡到 0 完成（120ms）之后
    let c0 = event_at(&t.completes, 0);
    for (i, at) in commits.iter().map(|(i, _, at)| (*i, *at)) {
        if i > 0 {
            assert!(
                at >= c0,
                "提交 {i} 不应早于 0 的完成时刻（pending 暂存补洞）"
            );
        }
    }
    // 结果按模型序对应
    assert_eq!(commits[0].1, Ok("r0".to_string()));
    assert_eq!(commits[1].1, Ok("r1".to_string()));
    assert_eq!(commits[2].1, Ok("r2".to_string()));
}

/// 滚动补位（滑动窗口 vs 分块 join_all 的判别性断言）：max_parallel=2、
/// durations=[120,20,20,20]——idx1 完成释放槽位后 idx2 立即补位启动，
/// 而慢调用 idx0 仍在飞：start[2] < complete[0]。
/// 分块 join_all 中 idx2 必须等整块（含 idx0）完成才能启动——本断言防调度回退。
#[tokio::test(start_paused = true)]
async fn test_sliding_window_rolling_replenishment() {
    let cancel = CancelToken::new();
    let trace = std::sync::Arc::new(std::sync::Mutex::new(SchedTrace::default()));
    let durations = [120u64, 20, 20, 20];
    let dispatch = |idx: usize| {
        trace
            .lock()
            .unwrap()
            .starts
            .push((idx, tokio::time::Instant::now()));
        let dur = durations[idx];
        let tr = trace.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(dur)).await;
            tr.lock()
                .unwrap()
                .completes
                .push((idx, tokio::time::Instant::now()));
            Ok(format!("r{}", idx))
        }
    };
    let mut commits: Vec<(usize, ToolOutcome, tokio::time::Instant)> = Vec::new();
    let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
        commits.push((idx, outcome, tokio::time::Instant::now()));
        false
    };
    let reached = run_sliding_window_group(
        4,
        2,
        &cancel,
        &dispatch,
        &|_i: usize| 1000u64,
        &|_i: usize| false,
        &mut on_outcome,
    )
    .await;
    assert!(!reached);

    let t = trace.lock().unwrap();
    assert_eq!(idx_seq(&t.starts), vec![0, 1, 2, 3], "启动按模型序");
    assert_eq!(
        idx_seq(&t.completes),
        vec![1, 2, 3, 0],
        "1/2/3 流水完成，慢调用 0 垫底"
    );
    assert_eq!(
        commits.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(),
        vec![0, 1, 2, 3],
        "提交按模型序"
    );
    // 补位：idx2 在 idx1 释放槽位后启动，且此时慢调用 idx0 仍在飞
    assert!(
        event_at(&t.starts, 2) >= event_at(&t.completes, 1),
        "idx2 只能在 idx1 释放槽位后启动"
    );
    assert!(
        event_at(&t.starts, 2) < event_at(&t.completes, 0),
        "idx2 应在慢调用 idx0 完成前补位启动（队头阻塞已消除）"
    );
    assert!(
        event_at(&t.starts, 3) >= event_at(&t.completes, 2),
        "idx3 只能在 idx2 释放槽位后启动"
    );
    assert!(
        event_at(&t.starts, 3) < event_at(&t.completes, 0),
        "idx3 应在慢调用 idx0 完成前补位启动"
    );
}

/// Y13b 停止语义：on_outcome 对 idx0 返回 true（模拟连败阈值命中）——
/// 停止补位（idx2/3 不启动），在飞 idx1 drain 并提交；组返回 true，
/// 且后续 on_outcome 返回 false 不会复位（reached 用 |= 累积）。
#[tokio::test(start_paused = true)]
async fn test_sliding_window_y13b_stops_fill_and_drains() {
    let cancel = CancelToken::new();
    let trace = std::sync::Arc::new(std::sync::Mutex::new(SchedTrace::default()));
    let durations = [10u64, 60, 10, 10];
    let dispatch = |idx: usize| {
        trace
            .lock()
            .unwrap()
            .starts
            .push((idx, tokio::time::Instant::now()));
        let dur = durations[idx];
        let tr = trace.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(dur)).await;
            tr.lock()
                .unwrap()
                .completes
                .push((idx, tokio::time::Instant::now()));
            Ok(format!("r{}", idx))
        }
    };
    let mut commits: Vec<(usize, ToolOutcome, tokio::time::Instant)> = Vec::new();
    let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
        commits.push((idx, outcome, tokio::time::Instant::now()));
        idx == 0 // 模拟 idx0 命中阈值；idx1 返回 false（不应复位）
    };
    let reached = run_sliding_window_group(
        4,
        2,
        &cancel,
        &dispatch,
        &|_i: usize| 1000u64,
        &|_i: usize| false,
        &mut on_outcome,
    )
    .await;
    assert!(reached, "组返回 Y13b 命中（|= 累积，不被后续 false 复位）");

    let t = trace.lock().unwrap();
    assert_eq!(idx_seq(&t.starts), vec![0, 1], "阈值命中后停止补位");
    assert_eq!(
        commits.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(),
        vec![0, 1],
        "在飞调用 drain 后按序提交"
    );
}

/// max_parallel=1 退化为严格串行：下一个启动不早于上一个完成；
/// 空组零 dispatch、零提交，直接返回 false。
#[tokio::test(start_paused = true)]
async fn test_sliding_window_serial_cap_and_empty_group() {
    let cancel = CancelToken::new();
    let trace = std::sync::Arc::new(std::sync::Mutex::new(SchedTrace::default()));
    let durations = [20u64, 20, 20];
    let dispatch = |idx: usize| {
        trace
            .lock()
            .unwrap()
            .starts
            .push((idx, tokio::time::Instant::now()));
        let dur = durations[idx];
        let tr = trace.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(dur)).await;
            tr.lock()
                .unwrap()
                .completes
                .push((idx, tokio::time::Instant::now()));
            Ok(format!("r{}", idx))
        }
    };
    let mut commits: Vec<(usize, ToolOutcome, tokio::time::Instant)> = Vec::new();
    let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
        commits.push((idx, outcome, tokio::time::Instant::now()));
        false
    };
    let reached = run_sliding_window_group(
        3,
        1,
        &cancel,
        &dispatch,
        &|_i: usize| 1000u64,
        &|_i: usize| false,
        &mut on_outcome,
    )
    .await;
    assert!(!reached);

    let t = trace.lock().unwrap();
    assert_eq!(idx_seq(&t.starts), vec![0, 1, 2]);
    for w in 0..2 {
        assert!(
            event_at(&t.starts, w + 1) >= event_at(&t.completes, w),
            "cap=1：idx{} 必须等 idx{} 完成才能启动",
            w + 1,
            w
        );
    }
    drop(t);
    assert_eq!(
        commits.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );

    // 空组：不 dispatch、不提交
    let never = |_idx: usize| async { Err(ToolError::execution("空组不应 dispatch")) };
    let mut on_never = |idx: usize, _outcome: ToolOutcome| {
        panic!("空组不应提交任何结果：idx={idx}");
    };
    assert!(
        !run_sliding_window_group(
            0,
            10,
            &cancel,
            &never,
            &|_i: usize| 1000u64,
            &|_i: usize| false,
            &mut on_never
        )
        .await
    );
}

/// P1-B 兜底：组内单调用硬超时——dispatch 挂死（sleep 1000s 远超 120s 上限）时，
/// 调度器中止该 future 并以 Err 提交（drain 不再无限等待）。
/// start_paused 虚拟时钟：1000s sleep 与 120s 超时都在虚拟时间推进，测试瞬间完成。
#[tokio::test(start_paused = true)]
async fn test_sliding_window_call_timeout_aborts_hung_dispatch() {
    let cancel = CancelToken::new();
    // 挂死的 dispatch：永不主动完成（模拟无内部超时的慢滴流 body）
    let dispatch = |_idx: usize| async {
        tokio::time::sleep(std::time::Duration::from_secs(1000)).await;
        Ok("不应到达".to_string())
    };
    let mut commits: Vec<(usize, ToolOutcome)> = Vec::new();
    let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
        commits.push((idx, outcome));
        false
    };
    let reached = run_sliding_window_group(
        1,
        1,
        &cancel,
        &dispatch,
        &|_i: usize| 120u64,
        &|_i: usize| false,
        &mut on_outcome,
    )
    .await;
    assert!(
        !reached,
        "超时 Err 不命中 Y13b 成功语义（由计数逻辑另行判定）"
    );

    assert_eq!(commits.len(), 1, "挂死调用以超时 Err 提交，组正常结束");
    let (_, outcome) = &commits[0];
    let err = outcome.as_ref().expect_err("挂死调用必须是 Err");
    assert_eq!(err.kind, ToolErrorKind::Timeout);
    assert!(
        err.message.contains("超时"),
        "错误文案应指明超时中止：{err}"
    );
    assert!(
        !err.message.contains("重试"),
        "非重试类工具文案不应带重试字样：{err}"
    );
}

/// P1-B 兜底（混合场景）：组内 1 个挂死 + 1 个正常——正常结果按序提交，
/// 挂死者超时 Err 提交，组最终收敛退出（不死锁）。
#[tokio::test(start_paused = true)]
async fn test_sliding_window_timeout_mixed_with_healthy_call() {
    let cancel = CancelToken::new();
    // idx0 挂死 1000s；idx1 正常 10s 完成（乱序先完成，暂存 pending 等 idx0 洞）
    let dispatch = |idx: usize| async move {
        match idx {
            0 => {
                tokio::time::sleep(std::time::Duration::from_secs(1000)).await;
                Ok("不应到达".to_string())
            }
            _ => Ok(format!("r{idx}")),
        }
    };
    let mut commits: Vec<(usize, ToolOutcome)> = Vec::new();
    let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
        commits.push((idx, outcome));
        false
    };
    let reached = run_sliding_window_group(
        2,
        2,
        &cancel,
        &dispatch,
        &|_i: usize| 120u64,
        &|_i: usize| false,
        &mut on_outcome,
    )
    .await;
    assert!(!reached);

    // 提交仍按模型序：idx0（超时 Err）在前，idx1（正常）在后
    assert_eq!(
        commits.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        vec![0, 1]
    );
    assert!(commits[0].1.is_err(), "挂死的 idx0 按超时 Err 提交");
    assert_eq!(
        commits[1].1,
        Ok("r1".to_string()),
        "正常的 idx1 结果如实回传"
    );
}

/// 只读超时重试（2026-08-25）：retry_on_timeout=true 的调用首次超时后自动
/// 重试一次——第二次成功 → Ok 提交；且 dispatch 恰好被调用 2 次。
#[tokio::test(start_paused = true)]
async fn test_sliding_window_retry_on_timeout_recovers_second_attempt() {
    let cancel = CancelToken::new();
    // 首次 dispatch 挂死 100s（预算 50s）；重试立即成功
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counter = attempts.clone();
    let dispatch = move |_idx: usize| {
        let counter = counter.clone();
        async move {
            let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if n == 1 {
                tokio::time::sleep(std::time::Duration::from_secs(100)).await;
            }
            Ok(format!("r-尝试{n}"))
        }
    };
    let mut commits: Vec<(usize, ToolOutcome)> = Vec::new();
    let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
        commits.push((idx, outcome));
        false
    };
    let reached = run_sliding_window_group(
        1,
        1,
        &cancel,
        &dispatch,
        &|_i: usize| 50u64,
        &|_i: usize| true,
        &mut on_outcome,
    )
    .await;
    assert!(!reached);

    assert_eq!(
        attempts.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首次超时后应恰好重试一次"
    );
    assert_eq!(commits.len(), 1);
    assert_eq!(
        commits[0].1,
        Ok("r-尝试2".to_string()),
        "重试成功的结果正常提交"
    );
}

/// 只读超时重试耗尽：两次都挂死 → 超时 Err 提交，错误文案带「重试 1 次后仍超时」；
/// retry=false 的调用一次超时即 Err（无重试）。
#[tokio::test(start_paused = true)]
async fn test_sliding_window_retry_exhausted_and_no_retry_flag() {
    let cancel = CancelToken::new();
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let a0 = attempts.clone();
    let dispatch = move |_idx: usize| {
        let a0 = a0.clone();
        async move {
            a0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_secs(100)).await;
            Ok("不应到达".to_string())
        }
    };
    let mut commits: Vec<(usize, ToolOutcome)> = Vec::new();
    let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
        commits.push((idx, outcome));
        false
    };
    // idx0 允许重试（2 次尝试）；idx1 不重试（1 次尝试）
    let reached = run_sliding_window_group(
        2,
        2,
        &cancel,
        &dispatch,
        &|_i: usize| 50u64,
        &|i: usize| i == 0,
        &mut on_outcome,
    )
    .await;
    assert!(!reached);

    assert_eq!(
        attempts.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "idx0 重试共 2 次 + idx1 只 1 次 = 3 次 dispatch"
    );
    let err0 = commits[0].1.as_ref().expect_err("idx0 重试耗尽必须是 Err");
    assert!(
        err0.message.contains("重试 1 次后仍超时"),
        "重试耗尽文案应指明重试次数：{err0}"
    );
    let err1 = commits[1].1.as_ref().expect_err("idx1 一次超时必须是 Err");
    assert!(
        !err1.message.contains("重试"),
        "非重试类工具文案不应带重试字样：{err1}"
    );
}
