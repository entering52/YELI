// 私有终态提交 → SessionListeners 路由 → drainer/Pump/TodoStore；公开事件仅展示。
// 共用同一套 Session 夹具，附带 Per-turn Meter（`[meter]`）与 context_fold 折叠落盘的会话级测试。
// 不调用 LLM、ConfigManager 或桌面，发布返回即为回填屏障。
use super::listeners::SessionListeners;
use super::*;
use crate::ai_chat::types::{StreamEventEnvelope, YeliStreamEvent};
use crate::events::{EVENT_BROADCAST_LOG, EVENT_STREAM, EVENT_TASK_STATUS, EVENT_TODO_CHANGED};
use crate::orchestrator::worker::TaskStatusEvent;
use crate::session_loop::notification_drainer::publish_task_status;
use tauri::test::MockRuntime;
use tauri::Listener;

type MockHandle = AppHandle<MockRuntime>;

fn mock_app() -> tauri::App<MockRuntime> {
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    std::fs::create_dir_all(app.path().app_data_dir().unwrap().join("data")).unwrap();
    app.manage(TodoStore::new());
    app
}

struct TestSession {
    sess: Arc<Session>,
    guard: SessionListeners<MockRuntime>,
    rx: mpsc::Receiver<Op>,
    _dir: tempfile::TempDir,
}

async fn session(app: &MockHandle, session_id: &str) -> TestSession {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalThreadStore::new(dir.path().to_path_buf()).unwrap();
    let thread_id = uuid::Uuid::new_v4().to_string();
    store
        .create_thread(CreateThreadParams {
            thread_id: thread_id.clone(),
            session_id: session_id.into(),
            title: "listener test".into(),
            originator: "test".into(),
            forked_from: None,
            parent_thread: None,
            rollout_id: None,
            history_base: None,
            interrupted_turn: None,
        })
        .await
        .unwrap();
    let (op_tx, rx) = mpsc::channel(256);
    let (events, _) = broadcast::channel(128);
    let sess = Arc::new(Session {
        thread_id,
        session_id: session_id.into(),
        store,
        context: AsyncMutex::new(ContextManager::from_stored(vec![])),
        pending_input: AsyncMutex::new(vec![]),
        input_queue: AsyncMutex::new(InputQueue::default()),
        events,
        goal_engine: AsyncMutex::new(GoalEngine::new()),
        restored_cua_goal: None,
        drainer: NotificationDrainer::new(),
        turn_tokens: AsyncMutex::new(HashMap::new()),
        unclaimed_turns: StdMutex::new(HashMap::new()),
        active_turn: StdMutex::new(None),
        ends_mid_turn: false,
        running: Arc::new(AtomicBool::new(true)),
        op_tx,
        parent_thread: None,
        compacting: Arc::new(AtomicBool::new(false)),
    });
    let guard = SessionListeners::register(&sess, app);
    TestSession {
        sess,
        guard,
        rx,
        _dir: dir,
    }
}

fn terminal(session_id: &str, task: &str, status: &str, cancel: Option<&str>) -> TaskStatusEvent {
    TaskStatusEvent {
        task_id: task.into(),
        adapter_name: "test".into(),
        session_id: session_id.into(),
        origin_thread_id: None,
        status: status.into(),
        summary: Some("terminal result".into()),
        result: None,
        cancel_source: cancel.map(str::to_string),
    }
}

fn terminal_for(sess: &Session, task: &str, status: &str, cancel: Option<&str>) -> TaskStatusEvent {
    TaskStatusEvent {
        origin_thread_id: Some(sess.thread_id.clone()),
        ..terminal(&sess.session_id, task, status, cancel)
    }
}

fn watch(
    app: &MockHandle,
    name: &str,
) -> (tauri::EventId, mpsc::UnboundedReceiver<serde_json::Value>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let id = app.listen(name.to_string(), move |event| {
        tx.send(serde_json::from_str(event.payload()).unwrap())
            .unwrap();
    });
    (id, rx)
}

async fn seed(app: &MockHandle, task: &str, status: &str) {
    app.state::<TodoStore>()
        .apply(app, |s| {
            s.todos.push(TodoItem {
                id: task.into(),
                title: task.into(),
                status: status.into(),
                exec_task_id: Some(task.into()),
                ..TodoItem::default()
            })
        })
        .await;
}

fn stream(app: &MockHandle, request_id: &str, text: &str) {
    app.emit(
        EVENT_STREAM,
        StreamEventEnvelope {
            request_id: request_id.into(),
            event: YeliStreamEvent::TextDelta {
                content: text.into(),
            },
        },
    )
    .unwrap();
}

fn partial(sess: &Session) -> String {
    sess.unclaimed_turns
        .lock()
        .unwrap()
        .get("turn")
        .unwrap()
        .partial_text
        .clone()
}

#[tokio::test]
async fn same_session_reports_only_to_origin_thread() {
    let app = mock_app();
    let app = app.handle();
    let mut a = session(app, "default").await;
    let mut b = session(app, "default").await;
    seed(app, "from-a", "in_progress").await;
    seed(app, "from-b", "in_progress").await;
    let (todo_id, mut updates) = watch(app, EVENT_TODO_CHANGED);
    let (status_id, mut statuses) = watch(app, EVENT_TASK_STATUS);
    publish_task_status(app, terminal_for(&a.sess, "from-a", "completed", None)).await;
    assert_eq!(a.sess.drainer.len(), 1);
    assert!(b.sess.drainer.is_empty());
    assert!(matches!(a.rx.try_recv(), Ok(Op::Pump)));
    assert!(b.rx.try_recv().is_err());
    assert!(updates.try_recv().is_ok());
    assert!(updates.try_recv().is_err());
    assert_eq!(
        statuses.try_recv().unwrap()["origin_thread_id"],
        a.sess.thread_id
    );
    publish_task_status(app, terminal_for(&b.sess, "from-b", "failed", None)).await;
    assert_eq!(a.sess.drainer.len(), 1);
    assert_eq!(b.sess.drainer.len(), 1);
    assert!(a.rx.try_recv().is_err());
    assert!(matches!(b.rx.try_recv(), Ok(Op::Pump)));
    assert_eq!(
        app.state::<TodoStore>().snapshot().await.todos[1].status,
        "failed"
    );
    app.unlisten(todo_id);
    app.unlisten(status_id);
}

#[tokio::test]
async fn missing_or_wrong_origin_never_falls_back_to_single_subscriber() {
    let app = mock_app();
    let app = app.handle();
    let mut a = session(app, "A").await;
    let b = session(app, "B").await;
    let mut wrong_session = terminal_for(&b.sess, "wrong-session", "completed", None);
    wrong_session.session_id = "A".into();
    for event in [terminal("A", "unbound", "completed", None), wrong_session] {
        seed(app, &event.task_id, "in_progress").await;
        publish_task_status(app, event).await;
        assert!(a.sess.drainer.is_empty());
        assert!(a.rx.try_recv().is_err());
        assert!(b.sess.drainer.is_empty());
    }
    assert!(app
        .state::<TodoStore>()
        .snapshot()
        .await
        .todos
        .iter()
        .all(|t| t.status == "completed"));
}

#[tokio::test]
async fn closed_origin_does_not_transfer_to_replacement_but_still_backfills() {
    let app = mock_app();
    let app = app.handle();
    let old = session(app, "default").await;
    let event = terminal_for(&old.sess, "old-task", "completed", None);
    seed(app, "old-task", "in_progress").await;
    drop(old.guard);
    let mut replacement = session(app, "default").await;
    publish_task_status(app, event).await;
    assert!(replacement.sess.drainer.is_empty());
    assert!(replacement.rx.try_recv().is_err());
    assert_eq!(
        app.state::<TodoStore>().snapshot().await.todos[0].status,
        "completed"
    );
}

#[tokio::test]
async fn terminal_backfills_without_any_session_and_user_cancel_stays_silent() {
    let app = mock_app();
    let app = app.handle();
    seed(app, "finished", "in_progress").await;
    seed(app, "cancelled", "in_progress").await;
    publish_task_status(app, terminal("A", "finished", "completed", None)).await;
    let (log_id, mut logs) = watch(app, EVENT_BROADCAST_LOG);
    publish_task_status(app, terminal("A", "cancelled", "cancelled", Some("user"))).await;
    let snap = app.state::<TodoStore>().snapshot().await;
    assert_eq!(snap.todos[0].status, "completed");
    assert_eq!(snap.todos[1].status, "cancelled");
    let db = rusqlite::Connection::open(app.path().app_data_dir().unwrap().join("data/yeli.db"))
        .unwrap();
    let json: String = db
        .query_row("SELECT json FROM todo_state WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    let stored: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(stored["todos"][0]["status"], "completed");
    assert_eq!(stored["todos"][1]["status"], "cancelled");
    assert!(logs.try_recv().is_err());
    app.unlisten(log_id);
}

#[tokio::test]
async fn public_status_event_cannot_inject_reports_or_mutate_todos() {
    let app = mock_app();
    let app = app.handle();
    let mut a = session(app, "A").await;
    seed(app, "forged", "in_progress").await;
    app.emit(
        EVENT_TASK_STATUS,
        terminal_for(&a.sess, "forged", "completed", None),
    )
    .unwrap();
    assert!(a.sess.drainer.is_empty());
    assert!(a.rx.try_recv().is_err());
    assert_eq!(
        app.state::<TodoStore>().snapshot().await.todos[0].status,
        "in_progress"
    );
}

#[tokio::test]
async fn duplicate_origin_registration_fails_closed() {
    let app = mock_app();
    let app = app.handle();
    let mut a = session(app, "A").await;
    let duplicate = SessionListeners::register(&a.sess, app);
    publish_task_status(app, terminal_for(&a.sess, "duplicate", "completed", None)).await;
    assert!(a.sess.drainer.is_empty());
    assert!(a.rx.try_recv().is_err());
    drop(duplicate);
}

#[tokio::test]
async fn events_isolate_sessions_and_pump_once() {
    let app = mock_app();
    let app = app.handle();
    let mut a = session(app, "A").await;
    let mut b = session(app, "B").await;
    publish_task_status(app, terminal_for(&a.sess, "task-A", "completed", None)).await;
    assert_eq!(a.sess.drainer.len(), 1);
    let turn = a.sess.drainer.next().unwrap();
    assert_eq!(turn.session_id, "A");
    assert!(matches!(turn.source, TurnSource::Notification(ref id) if id == "task-A"));
    assert!(matches!(a.rx.try_recv(), Ok(Op::Pump)));
    assert!(a.rx.try_recv().is_err(), "只唤醒一次");
    assert!(b.sess.drainer.is_empty());
    assert!(b.rx.try_recv().is_err(), "跨 session 不入队、不唤醒");
}

#[tokio::test]
async fn shared_session_fails_closed_but_backfills_once() {
    let app = mock_app();
    let app = app.handle();
    let mut a = session(app, "default").await;
    let mut b = session(app, "default").await;
    seed(app, "shared-task", "in_progress").await;
    let (log_id, mut logs) = watch(app, EVENT_BROADCAST_LOG);
    let (todo_id, mut updates) = watch(app, EVENT_TODO_CHANGED);
    publish_task_status(app, terminal("default", "shared-task", "completed", None)).await;
    assert!(a.sess.drainer.is_empty() && b.sess.drainer.is_empty());
    assert!(a.rx.try_recv().is_err() && b.rx.try_recv().is_err());
    let mut diagnostics = vec![];
    while let Ok(log) = logs.try_recv() {
        if log["message"]
            .as_str()
            .unwrap()
            .contains("task still observable")
        {
            diagnostics.push(log);
        }
    }
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["level"], "warn");
    assert!(diagnostics[0]["message"]
        .as_str()
        .unwrap()
        .contains("shared-task"));
    assert_eq!(
        updates.try_recv().unwrap()["state"]["todos"][0]["status"],
        "completed"
    );
    assert!(
        updates.try_recv().is_err(),
        "歧义不能令每个 listener 重复回填"
    );
    assert_eq!(
        app.state::<TodoStore>().snapshot().await.todos[0].status,
        "completed"
    );
    app.unlisten(log_id);
    app.unlisten(todo_id);
}

#[tokio::test]
async fn user_cancel_is_silent_but_backfills_even_when_ambiguous() {
    let app = mock_app();
    let app = app.handle();
    let mut a = session(app, "default").await;
    let mut b = session(app, "default").await;
    seed(app, "cancelled-task", "in_progress").await;
    // 另一个用户已手工取消的任务，不可被迟到 completed 翻回成功。
    seed(app, "manual-cancel", "cancelled").await;
    let (id, mut updates) = watch(app, EVENT_TODO_CHANGED);
    publish_task_status(
        app,
        terminal("default", "cancelled-task", "cancelled", Some("user")),
    )
    .await;
    assert!(a.sess.drainer.is_empty() && b.sess.drainer.is_empty());
    assert!(a.rx.try_recv().is_err() && b.rx.try_recv().is_err());
    assert_eq!(
        updates.try_recv().unwrap()["state"]["todos"][0]["status"],
        "cancelled"
    );
    assert!(updates.try_recv().is_err());
    publish_task_status(app, terminal("default", "manual-cancel", "completed", None)).await;
    assert_eq!(
        app.state::<TodoStore>().snapshot().await.todos[1].status,
        "cancelled"
    );
    app.unlisten(id);

    // 无歧义时仍由原 D8 过滤，而不是仅靠 fail-closed 碰巧没有汇报。
    drop(b.guard);
    drop(a.guard);
    let mut fresh = session(app, "default").await;
    publish_task_status(
        app,
        terminal_for(&fresh.sess, "cancelled-task", "cancelled", Some("user")),
    )
    .await;
    assert!(fresh.sess.drainer.is_empty());
    assert!(fresh.rx.try_recv().is_err());
}

#[tokio::test]
async fn system_cancel_and_timeout_keep_reports_and_terminal_todos() {
    let app = mock_app();
    let app = app.handle();
    let mut a = session(app, "A").await;
    for (task, status, cancel, todo_status, text) in [
        (
            "system",
            "cancelled",
            Some("system"),
            "cancelled",
            "已被系统取消",
        ),
        (
            "shutdown",
            "cancelled",
            Some("shutdown"),
            "cancelled",
            "已被系统取消",
        ),
        ("timeout", "timeout", None, "failed", "超时未完成"),
    ] {
        seed(app, task, "in_progress").await;
        publish_task_status(app, terminal_for(&a.sess, task, status, cancel)).await;
        let turn = a.sess.drainer.next().unwrap();
        assert!(turn.system_prompt_override.unwrap().contains(text));
        assert!(matches!(a.rx.try_recv(), Ok(Op::Pump)));
        assert!(a.rx.try_recv().is_err());
        let snap = app.state::<TodoStore>().snapshot().await;
        assert_eq!(
            snap.todos.iter().find(|t| t.id == task).unwrap().status,
            todo_status
        );
    }
}

#[tokio::test]
async fn shutdown_unregisters_before_async_cleanup_and_releases_session() {
    let app = mock_app();
    let app = app.handle();
    let TestSession {
        sess,
        guard,
        rx,
        _dir,
    } = session(app, "A").await;
    let weak = Arc::downgrade(&sess);
    sess.register_unclaimed_turn("turn", "A", None);
    stream(app, "turn", "before");
    assert_eq!(partial(&sess), "before");
    // 确保关机在 cancel_all_turns 的 await 处停住，检查守卫是否已经清理。
    let token_lock = sess.turn_tokens.lock().await;
    let tx = sess.op_sender();
    let task = tokio::spawn(submission_loop(sess.clone(), app.clone(), rx, guard));
    tx.send(Op::Shutdown).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), tx.closed())
        .await
        .unwrap();
    assert!(!sess.running.load(Ordering::SeqCst));
    let (id, mut logs) = watch(app, EVENT_BROADCAST_LOG);
    // 仅测试中复位旧标志：同时证明真的 unlisten，而非只被 !running 短路。
    sess.running.store(true, Ordering::SeqCst);
    stream(app, "turn", "late");
    app.emit(EVENT_STREAM, "malformed").unwrap();
    app.emit(EVENT_TASK_STATUS, "malformed").unwrap();
    app.emit(EVENT_TASK_STATUS, terminal("A", "late", "completed", None))
        .unwrap();
    assert_eq!(partial(&sess), "before");
    assert!(sess.drainer.is_empty());
    assert!(logs.try_recv().is_err(), "公开事件不得再回调");
    publish_task_status(app, terminal_for(&sess, "late-private", "completed", None)).await;
    assert!(
        sess.drainer.is_empty(),
        "已注销的私有路由不得因 running 复位而复活"
    );
    assert!(logs.try_recv().unwrap()["message"]
        .as_str()
        .unwrap()
        .contains("汇报已抑制"));
    sess.running.store(false, Ordering::SeqCst);
    app.unlisten(id);
    drop(token_lock);
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    drop(sess);
    assert!(weak.upgrade().is_none());
}

#[tokio::test]
async fn stream_listener_holds_only_weak_session() {
    let app = mock_app();
    let app = app.handle();
    let TestSession {
        sess,
        guard,
        rx: _rx,
        _dir,
    } = session(app, "A").await;
    let weak = Arc::downgrade(&sess);
    drop(sess);
    assert!(
        weak.upgrade().is_none(),
        "guard 仍 live 时 listener 也不能强持 Session"
    );
    let (id, mut logs) = watch(app, EVENT_BROADCAST_LOG);
    app.emit(EVENT_STREAM, "malformed").unwrap();
    assert!(logs.try_recv().is_err(), "Weak upgrade 失败应在解析前早退");
    app.unlisten(id);
    drop(guard);
}

#[tokio::test]
async fn overlapping_scope_stays_ambiguous_after_other_thread_closes() {
    let app = mock_app();
    let app = app.handle();
    let mut a = session(app, "default").await;
    let b = session(app, "default").await;
    seed(app, "late-task", "in_progress").await;
    drop(b.guard);
    let (log_id, mut logs) = watch(app, EVENT_BROADCAST_LOG);
    publish_task_status(app, terminal("default", "late-task", "completed", None)).await;
    assert!(a.sess.drainer.is_empty(), "剩下的线程不一定是任务发起方");
    assert!(a.rx.try_recv().is_err());
    assert_eq!(
        app.state::<TodoStore>().snapshot().await.todos[0].status,
        "completed"
    );
    assert!(logs.try_recv().unwrap()["message"]
        .as_str()
        .unwrap()
        .contains("缺少原始线程"));
    app.unlisten(log_id);
}

#[tokio::test]
async fn old_guard_drop_keeps_new_registration() {
    let app = mock_app();
    let app = app.handle();
    let mut old = session(app, "default").await;
    old.guard.shutdown();
    let mut new = session(app, "default").await;
    drop(old.guard); // 旧 guard 的幂等 Drop 不能 remove(session_id) 误删新 token。
    old.sess.running.store(true, Ordering::SeqCst); // 揭露未移除的旧路由 token。
    publish_task_status(app, terminal_for(&new.sess, "new-task", "completed", None)).await;
    assert!(old.sess.drainer.is_empty());
    assert!(old.rx.try_recv().is_err());
    assert_eq!(new.sess.drainer.len(), 1);
    assert!(matches!(new.rx.try_recv(), Ok(Op::Pump)));
    assert!(new.rx.try_recv().is_err());
}

#[tokio::test]
async fn unpolled_loop_drop_unregisters_both_listeners() {
    let app = mock_app();
    let app = app.handle();
    let TestSession {
        sess,
        guard,
        rx,
        _dir,
    } = session(app, "default").await;
    let weak = Arc::downgrade(&sess);
    let running = sess.running.clone();
    let future = submission_loop(sess, app.clone(), rx, guard);
    drop(future); // 不 poll：守卫必须在注册点生效，而非循环第一行才创建。
    assert!(!running.load(Ordering::SeqCst));
    assert!(weak.upgrade().is_none());
    running.store(true, Ordering::SeqCst);
    let (id, mut logs) = watch(app, EVENT_BROADCAST_LOG);
    app.emit(EVENT_STREAM, "malformed").unwrap();
    app.emit(EVENT_TASK_STATUS, "malformed").unwrap();
    assert!(logs.try_recv().is_err());
    app.unlisten(id);
    let mut new = session(app, "default").await;
    publish_task_status(
        app,
        terminal_for(&new.sess, "replacement", "completed", None),
    )
    .await;
    assert_eq!(new.sess.drainer.len(), 1, "旧 token 必须已移除");
    assert!(matches!(new.rx.try_recv(), Ok(Op::Pump)));
}

#[tokio::test]
async fn aborted_loop_drops_listener_guard() {
    let app = mock_app();
    let app = app.handle();
    let TestSession {
        sess,
        guard,
        rx,
        _dir,
    } = session(app, "A").await;
    let weak = Arc::downgrade(&sess);
    let running = sess.running.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let app_for_loop = app.clone();
    let task = tokio::spawn(async move {
        started_tx.send(()).unwrap();
        submission_loop(sess, app_for_loop, rx, guard).await;
    });
    started_rx.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(!running.load(Ordering::SeqCst));
    assert!(weak.upgrade().is_none());
    running.store(true, Ordering::SeqCst);
    let (id, mut logs) = watch(app, EVENT_BROADCAST_LOG);
    app.emit(EVENT_STREAM, "malformed").unwrap();
    app.emit(EVENT_TASK_STATUS, "malformed").unwrap();
    assert!(logs.try_recv().is_err());
    app.unlisten(id);
}

#[tokio::test]
async fn world_block_only_shows_delegations_bound_to_this_thread() {
    use crate::orchestrator::process_manager::ProcessManager;
    use crate::session_loop::world_state::build_world_core;

    let app = mock_app();
    let app = app.handle();
    app.manage(ProcessManager::new());
    let mine = session(app, "A").await;
    let sibling = session(app, "A").await;
    let pm = app.state::<ProcessManager>();
    pm.seed_for_test("mine", "A", Some(&mine.sess.thread_id), "running")
        .await;
    pm.seed_for_test("sibling", "A", Some(&sibling.sess.thread_id), "running")
        .await;
    pm.seed_for_test("unbound", "A", None, "running").await;

    let block = build_world_core(app, Some(&mine.sess)).await;
    assert!(
        block.contains("委托任务「objective of mine」(test): 执行中"),
        "{block}"
    );
    assert!(!block.contains("objective of sibling"), "{block}");
    assert!(!block.contains("objective of unbound"), "{block}");
    assert!(block.contains("不等于产物已验收"), "{block}");

    let empty = session(app, "B").await;
    let block = build_world_core(app, Some(&empty.sess)).await;
    assert!(
        !block.contains("委托任务"),
        "无本线程任务时不出现任务行：{block}"
    );
    assert!(!block.contains("不等于产物已验收"), "{block}");
}

/// Per-turn Meter：空会话不出；回合记账后出 `[meter]` 行；`[meter]` 不在 `<world>` 核心块里
/// （不影响 WorldState 落盘 hash）。缓存读缺失等格式边界见 `runtime::meter` / `context` 单测。
#[tokio::test]
async fn meter_line_only_after_consumption() {
    use crate::session_loop::world_state::build_world_core;

    let app = mock_app();
    let app = app.handle();
    let fresh = session(app, "M").await;
    assert_eq!(
        fresh.sess.context().lock().await.render_meter(),
        None,
        "空会话（无上下文、无采样）不出 [meter]"
    );

    fresh
        .sess
        .context()
        .lock()
        .await
        .record_turn_sample(42_100, 500, Some(35_400), 0, 3_200);
    assert_eq!(
        fresh.sess.context().lock().await.render_meter().as_deref(),
        Some(
            "[meter] context: ~42100/200000 (21%) | last: in=42100 (cached 84%) out=500 3200ms \
             | window: 1 turns, in=42100, out=500"
        )
    );
    assert_eq!(
        build_world_core(app, Some(&fresh.sess)).await,
        "",
        "[meter] 不进 world 核心块（不影响 WorldState 落盘 hash）"
    );
}

/// context_fold 折叠的两条落盘路径（经 pre-sampling 消费）。
/// 测试环境没有配置 provider：如果折叠走了 LLM 摘要调用必然失败，因此「折叠成功」本身即零 LLM 证据。
async fn seed_history(sess: &Session) {
    use crate::runtime::history::{ResponseItem, ResponseItemEnvelope, RolloutItem};
    let mut ctx = sess.context().lock().await;
    for (role, text, turn) in [
        ("user", "请把导出模块重构一下", "t1"),
        ("assistant", "已改 src/export.rs，测试通过", "t1"),
        ("user", "再补一个 CSV 导出", "t2"),
    ] {
        ctx.record(RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::message(role, text),
            turn_id: Some(turn.into()),
        }));
    }
}

#[tokio::test]
async fn context_fold_with_summary_lands_model_summary_without_llm() {
    use crate::runtime::history::RolloutItem;
    use crate::runtime::thread_store::{LoadThreadHistoryParams, ThreadStore};

    let app = mock_app();
    let app = app.handle();
    let t = session(app, "F1").await;
    seed_history(&t.sess).await;
    // 折叠前已有采样：窗口计数 > 0
    t.sess
        .context()
        .lock()
        .await
        .record_turn_sample(150_000, 800, Some(120_000), 0, 2_000);
    assert_eq!(t.sess.context().lock().await.meter().turns_in_window, 1);

    t.sess
        .request_context_fold(Some("交接：已改 src/export.rs；待决：CSV 编码".into()))
        .await;
    crate::runtime::compact::run_pre_sampling_compact(&t.sess, app).await;

    // 折叠落盘推进窗口 → Meter 窗口计数 + 上轮采样清零，回到「无上轮」格式
    {
        let ctx = t.sess.context().lock().await;
        assert_eq!(ctx.meter().turns_in_window, 0);
        assert_eq!(ctx.meter().last(), None);
        let line = ctx.render_meter().unwrap();
        assert!(line.ends_with("| window_turns: 0"), "{line}");
        assert!(!line.contains("last:"), "{line}");
    }

    assert_eq!(
        t.sess.take_context_fold_request().await,
        None,
        "pre-sampling 已消费请求"
    );
    // 模型写的摘要进入有效历史（置为 system 「历史摘要」块）
    let msgs = t.sess.context().lock().await.prompt_history_messages();
    let summary_msg = msgs
        .iter()
        .find(|m| {
            m.role == "system"
                && m.content
                    .contains("交接：已改 src/export.rs；待决：CSV 编码")
        })
        .unwrap_or_else(|| panic!("摘要未进入有效历史: {msgs:?}"));
    assert!(summary_msg.content.starts_with("<历史摘要>"));
    // 旧的 assistant 输出被折叠掉（只保留近期 user 意图 + 摘要）
    assert!(
        !msgs.iter().any(|m| m.content.contains("测试通过")),
        "{msgs:?}"
    );
    // 落盘到 rollout：Compacted 携带摘要 + 原始条目归档
    let history = t
        .sess
        .store
        .load_history(LoadThreadHistoryParams {
            thread_id: t.sess.thread_id.clone(),
            include_archived: true,
        })
        .await
        .unwrap();
    let compacted = history
        .items
        .iter()
        .find_map(|i| match i {
            RolloutItem::Compacted(c) => Some(c),
            _ => None,
        })
        .expect("rollout 应有 Compacted 条目");
    assert!(compacted.message.contains("待决：CSV 编码"));
    assert_eq!(
        compacted.replacement_history.as_ref().map(Vec::len),
        Some(3)
    );
}

#[tokio::test]
async fn context_fold_without_summary_resets_to_clean_window() {
    let app = mock_app();
    let app = app.handle();
    let t = session(app, "F2").await;
    seed_history(&t.sess).await;

    t.sess.request_context_fold(None).await;
    crate::runtime::compact::run_pre_sampling_compact(&t.sess, app).await;

    let msgs = t.sess.context().lock().await.prompt_history_messages();
    assert!(
        msgs.iter()
            .any(|m| m.role == "system" && m.content.contains("未生成摘要")),
        "无摘要重置只留归档指引: {msgs:?}"
    );
    assert!(
        !msgs.iter().any(|m| m.content.contains("测试通过")),
        "{msgs:?}"
    );
    assert_eq!(t.sess.take_context_fold_request().await, None);
    // 带空白摘要等同无摘要重置
    t.sess.request_context_fold(Some("  ".into())).await;
    crate::runtime::compact::run_pre_sampling_compact(&t.sess, app).await;
    let msgs = t.sess.context().lock().await.prompt_history_messages();
    assert!(
        msgs.iter().any(|m| m.content.contains("未生成摘要")),
        "{msgs:?}"
    );
}
