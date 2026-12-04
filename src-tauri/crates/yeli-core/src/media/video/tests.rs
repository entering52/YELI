use super::*;
use crate::media::types::MediaCapability;

#[tokio::test]
async fn terminal_keeps_captured_origin_after_background_handoff() {
    use crate::orchestrator::task_origin;
    use tauri::Listener;
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let listener = app.listen(crate::events::EVENT_TASK_STATUS, move |event| {
        tx.send(serde_json::from_str::<serde_json::Value>(event.payload()).unwrap())
            .unwrap();
    });
    let mut task = MediaTask::new(
        "video-test",
        MediaCapability::TextToVideo,
        "model",
        "spec",
        "A",
        "test",
        0,
    );
    task.status = TaskStatus::Done;
    let origin = task_origin::scope("A", "original-thread", async {
        task_origin::current_thread_id("A")
    })
    .await;
    task_origin::scope(
        "A",
        "unrelated-thread",
        notify_terminal(app.handle(), &task, 1, None, origin),
    )
    .await;
    let event = rx.try_recv().unwrap();
    assert_eq!(event["origin_thread_id"], "original-thread");
    assert_eq!(event["status"], "completed");
    assert!(rx.try_recv().is_err());
    app.unlisten(listener);
}

#[test]
fn cancel_flags_are_independent_per_task() {
    let a = format!("t-a-{}", uuid::Uuid::new_v4());
    let b = format!("t-b-{}", uuid::Uuid::new_v4());
    assert!(!is_cancelled(&a));
    mark_cancelled(&a);
    assert!(is_cancelled(&a));
    assert!(!is_cancelled(&b), "取消一个任务不得波及另一个");
    clear_cancel(&a);
    assert!(!is_cancelled(&a));
}

#[test]
fn sleep_returns_early_once_cancelled() {
    let id = format!("t-sleep-{}", uuid::Uuid::new_v4());
    mark_cancelled(&id);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let t0 = std::time::Instant::now();
    rt.block_on(sleep_cancellable(&id, Duration::from_secs(30)));
    assert!(t0.elapsed() < Duration::from_secs(5), "取消后必须立刻返回");
    clear_cancel(&id);
}

#[test]
fn poll_backoff_uses_the_declared_band() {
    assert_eq!(POLL_BASE_SECS, 3);
    assert!(POLL_CAP_SECS >= POLL_BASE_SECS);
    assert!(POLL_BASE_SECS * 2 <= POLL_CAP_SECS + POLL_BASE_SECS);
    // 预算必须显著低于 120s 那道墙（R13）
    assert!(FOREGROUND_BUDGET_SECS + 30 <= 120);
}

#[test]
fn summary_lines_cover_every_terminal_outcome_in_chinese() {
    let mut t = MediaTask::new(
        "t1",
        MediaCapability::TextToVideo,
        "agnes-video-2.5-flash",
        "agnes",
        "s1",
        "一只猫",
        0,
    );
    t.asset_ids = vec![format!("sha256:{}", "f".repeat(64))];
    for (status, want) in [
        (TaskStatus::Done, "视频生成完成"),
        (TaskStatus::Cancelled, "取消"),
        (TaskStatus::Failed, "未成功"),
        (TaskStatus::Expired, "未成功"),
    ] {
        t.status = status;
        let line = summary_line(&t, 2, Some("队列满载"));
        assert!(
            line.contains(want),
            "{status:?} 的 summary 要能看出「{want}」: {line}"
        );
    }
    // 失败原因必须被带进去，否则回注的回合无从解释
    t.status = TaskStatus::Failed;
    assert!(summary_line(&t, 0, Some("safety blocked")).contains("safety blocked"));
    assert!(summary_line(&t, 0, None).contains("未给出原因"));
}

#[test]
fn drainer_status_strings_are_the_only_ones_that_produce_a_turn() {
    // 与 task.rs 的同名测试成对：这里再钉一次，因为**投错字符串是静默失效**
    for s in [
        TaskStatus::Done,
        TaskStatus::Failed,
        TaskStatus::Expired,
        TaskStatus::Cancelled,
    ] {
        assert!(matches!(
            s.drainer_status(),
            "completed" | "failed" | "cancelled" | "timeout"
        ));
    }
    // 用户取消：cancel_source 必须是 "user"，否则 should_notify 不会过滤
    let mut t = MediaTask::new("t", MediaCapability::TextToVideo, "m", "agnes", "s", "p", 0);
    assert!(t.cancel(None, 1));
    assert_eq!(t.status.drainer_status(), "cancelled");
}

// ── 轮询核：C2 / C2b / C3 / C4 的可判定形态（无需 Tauri 上下文）──

use crate::media::config::{MediaGroup, MediaGroupConfig};
use crate::media::mock::{MockApi, MockResponse, QUEUE_FULL};
use crate::media::spec::OPENAI_COMPAT;

fn ep(base: &str) -> ResolvedEndpoint {
    MediaGroupConfig {
        base_url: base.into(),
        model: Some("sora-2".into()),
        ..Default::default()
    }
    .resolve(None, MediaGroup::Image, Some("k"))
    .unwrap()
}

fn vtask(id: &str) -> MediaTask {
    MediaTask::new(
        id,
        MediaCapability::TextToVideo,
        "sora-2",
        "openai_compat",
        "s",
        "p",
        now_secs(),
    )
}

/// C2b：预算内完成 → 当轮就出终态，不产生后台任务。
#[tokio::test]
async fn settles_within_the_foreground_budget_when_the_vendor_is_fast() {
    let tmp = tempfile::tempdir().unwrap();
    store::init_root(tmp.path());
    let api = MockApi::start(&[(
        "/v1/videos/t_fast",
        vec![
            MockResponse::json(r#"{"status":"in_progress","progress":40}"#).repeat(2),
            MockResponse::json(r#"{"status":"completed","data":[{"url":"{ORIGIN}/clip.mp4"}]}"#),
        ],
    )])
    .await;
    let mut seen = Vec::new();
    let out = drive_with_hook(
        &ep(&api.base_url),
        vtask("t_fast"),
        Duration::from_secs(20),
        &mut |t| seen.push((t.status, t.progress)),
    )
    .await;
    match out {
        DriveResult::Settled(t) => {
            assert_eq!(t.status, TaskStatus::Done);
            assert_eq!(t.progress, Some(100));
        }
        DriveResult::Handoff(_) => panic!("预算内完成的任务不该转后台"),
    }
    assert!(
        seen.iter().any(|(s, _)| *s == TaskStatus::Running),
        "进度要广播过"
    );
}

/// C2：任务比预算慢 → 真的转后台，且**对面任务没被我们取消**。
#[tokio::test]
async fn hands_off_to_the_background_when_the_budget_runs_out() {
    let api = MockApi::start(&[(
        "/v1/videos/t_slow",
        vec![MockResponse::json(r#"{"status":"in_progress","progress":10}"#).repeat(usize::MAX)],
    )])
    .await;
    let before = api.hits("/v1/videos/t_slow");
    let out = drive_with_hook(
        &ep(&api.base_url),
        vtask("t_slow"),
        Duration::from_millis(900),
        &mut |_| {},
    )
    .await;
    match out {
        DriveResult::Handoff(t) => {
            assert!(!t.status.is_terminal(), "交接时任务必须仍未终结");
            assert_eq!(t.progress, Some(10));
        }
        DriveResult::Settled(t) => panic!("预算 900ms 内不该终结，实为 {:?}", t.status),
    }
    assert!(
        api.hits("/v1/videos/t_slow") > before,
        "至少轮询过一次才谈得上交接"
    );
}

/// C4：取消后**不再有轮询请求**（用 hits 计数断言，这是唯一能证伪的写法）。
#[tokio::test]
async fn cancel_stops_polling_entirely() {
    let api = MockApi::start(&[(
        "/v1/videos/t_cancel",
        vec![MockResponse::json(r#"{"status":"in_progress","progress":5}"#).repeat(usize::MAX)],
    )])
    .await;
    let id = "t_cancel";
    let endpoint = ep(&api.base_url);
    let killer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        mark_cancelled(id);
    });
    let out = drive_with_hook(&endpoint, vtask(id), Duration::from_secs(30), &mut |_| {}).await;
    killer.await.unwrap();
    match out {
        DriveResult::Settled(t) => assert_eq!(t.status, TaskStatus::Cancelled),
        DriveResult::Handoff(_) => panic!("取消必须立刻终结，而不是交接下去"),
    }
    let after = api.hits("/v1/videos/t_cancel");
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(
        api.hits("/v1/videos/t_cancel"),
        after,
        "取消之后不得再有任何轮询请求"
    );
}

/// C3：队列满载/限流要**退避**，而不是对着满载的队列狂发。
///
/// 这里刻意不断言「最终 Failed」——6 次上限要 3+6+12+15+15≈51s 的真实退避，
/// 比任何合理的前台预算都长，所以「耗尽后降级 Failed」由 task.rs 的纯逻辑测试
/// `transport_errors_back_off_then_give_up_at_the_cap` 判定（不依赖真实时间）。
/// 本测试判的是前台窗口内该发生的事：退避生效、请求量被压住、超时后干净交接。
#[tokio::test]
async fn capacity_errors_back_off_and_hand_off_instead_of_spamming() {
    let api = MockApi::start(&[(
        "/v1/videos/t_busy",
        vec![MockResponse::json(QUEUE_FULL)
            .status(503)
            .repeat(usize::MAX)],
    )])
    .await;
    let out = drive_with_hook(
        &ep(&api.base_url),
        vtask("t_busy"),
        Duration::from_secs(10),
        &mut |_| {},
    )
    .await;
    let t = match out {
        DriveResult::Handoff(t) => t,
        DriveResult::Settled(t) => panic!("10s 内不该耗尽 6 次重试上限，实为 {:?}", t.status),
    };
    assert!(
        t.transport_failures >= 2,
        "退避期间应至少累积两次失败，实为 {}",
        t.transport_failures
    );
    assert!(!t.status.is_terminal(), "交接时任务仍未终结");
    // 关键判据：10s 窗口内如果按 1s 硬轮询会有 ~10 次请求；退避后必须明显更少
    assert!(
        api.hits("/v1/videos/t_busy") <= 5,
        "退避必须压住对满载队列的请求量，实发 {}",
        api.hits("/v1/videos/t_busy")
    );
}

#[test]
fn the_openai_compat_spec_is_what_these_poll_paths_assume() {
    // 上面的轮询用例都靠 `{base}/videos/{id}` 这条路径；spec 改了就要一起改
    assert_eq!(
        OPENAI_COMPAT
            .poll_url("https://x.test/v1", "t1", "m")
            .as_deref(),
        Some("https://x.test/v1/videos/t1")
    );
}

/// 台账清理只碰**超期的终态**行。用真表（跑完整 migration 的内存库），不在测试里
/// 复制一份 DDL——复制的那份不会跟着迁移走，测过了也是假的。
#[test]
fn prune_removes_only_stale_terminal_rows() {
    let c = Connection::open_in_memory().unwrap();
    crate::anima::db::init_tables(&c).unwrap();
    // 2026-12-02：media_tasks 的建表语句已搬迁到独立的 media::db 总线，跳过这一步该表就不存在。
    crate::media::db::init_media_tables(&c).unwrap();
    let now = 1_800_000_000_i64;
    let day = 86_400_i64;
    let at_cutoff = now - TASKS_RETENTION_DAYS * day;
    let stale = at_cutoff - 1;
    let insert = |id: &str, status: &str, at: i64| {
        c.execute(
            "INSERT INTO media_tasks (
                task_id, capability, model, spec_id, session_id, prompt,
                status, created_at, updated_at
             ) VALUES (?1,'text_to_video','m','agnes','s','p',?2,?3,?3)",
            params![id, status, at],
        )
        .unwrap();
    };
    insert("done-stale", "done", stale);
    insert("cancelled-stale", "cancelled", stale);
    insert("failed-at-cutoff", "failed", at_cutoff);
    // 在跑的行再老也不许动（删了它 = 冷启动不再恢复 = 用户永远等不到回报）
    insert("running-ancient", "running", stale - 99 * day);
    insert("queued-stale", "queued", stale);
    insert("done-fresh", "done", now);

    assert_eq!(
        prune_terminal_before(&c, at_cutoff - 10 * day),
        0,
        "窗口未到：一条都不该动"
    );
    assert_eq!(prune_terminal_before(&c, at_cutoff), 2, "只删超期的终态行");
    let mut left: Vec<String> = c
        .prepare("SELECT task_id FROM media_tasks ORDER BY task_id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            "done-fresh",
            "failed-at-cutoff",
            "queued-stale",
            "running-ancient"
        ],
        "留下的必须恰好是「非终态 + 未超期 + 恰好到期」三类"
    );
    // 窗口再往前推：剩下的两个终态行该删，两个非终态行永远留着
    let later = at_cutoff + 2 * TASKS_RETENTION_DAYS * day;
    assert_eq!(
        prune_terminal_before(&c, later),
        2,
        "第二轮删掉剩下的两个终态行"
    );
    assert_eq!(
        prune_terminal_before(&c, later),
        0,
        "同一参数再跑一次 = 无事可做（幂等）"
    );
    let live: Vec<String> = c
        .prepare("SELECT task_id FROM media_tasks ORDER BY task_id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(
        live,
        ["queued-stale", "running-ancient"],
        "非终态行永远留在表里"
    );
}

/// 上面那条清理之所以不需要阈值决策，靠的是这个前提：**行不存在时，两个读点给出的
/// 答复与「已是终态」逐字一致**（`cancel` → false、`is_terminal` → true）。
/// 测试进程不会设 `DB_PATH`（只有 app setup 会）⇒ `conn()` 为 None，
/// 等价于"这一行不在台账里"，于是可以直接测这两个函数。
#[test]
fn missing_ledger_rows_answer_like_terminal_ones() {
    assert!(is_terminal("mt-not-in-the-ledger"), "缺失行必须按终态处理");
    assert!(
        !cancel("mt-not-in-the-ledger", Some("用户从任务卡取消")),
        "对缺失行取消必须返回 false（幂等），且不得 panic"
    );
}
