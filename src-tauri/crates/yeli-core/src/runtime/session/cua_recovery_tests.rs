use super::cua_recovery::cua_plan_unavailable;
use super::*;

fn restart_checkpoint(cua: bool) -> GoalCheckpoint {
    let mut ge = GoalEngine::new();
    ge.confirm_goal("restart-goal", "restart-session", "目标", "描述", vec![]);
    ge.confirm_steps(
        "restart-goal",
        Some(vec![TodoItem {
            id: "custom-step".into(),
            title: "步骤".into(),
            status: "pending".into(),
            ..Default::default()
        }]),
        true,
    )
    .unwrap();
    ge.active.as_mut().unwrap().consecutive_failures = 2;
    let mut cp =
        GoalCheckpoint::from_goal_state(ge.active.as_ref().unwrap(), "restart-thread").unwrap();
    cp.cua_step_ids = cua.then(|| vec!["custom-step".into()]);
    cp
}

// 真正走 save/load + Session::spawn 恢复，再关掉 actor；之后直接测试处理器，
// 不依赖时间轮询，也不产生真实桌面动作或网络回合。
async fn checkpoint_session(
    app: &AppHandle<tauri::test::MockRuntime>,
    cp: &GoalCheckpoint,
) -> (Arc<Session>, tempfile::TempDir) {
    crate::session_loop::goal_checkpoint::save_checkpoint(app, cp).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let store = LocalThreadStore::new(tmp.path().to_path_buf()).unwrap();
    let params = CreateThreadParams {
        thread_id: cp.thread_id.clone(),
        session_id: cp.session_id.clone(),
        title: "checkpoint test".into(),
        originator: "test".into(),
        forked_from: None,
        parent_thread: None,
        rollout_id: None,
        history_base: None,
        interrupted_turn: None,
    };
    store.create_thread(params.clone()).await.unwrap();
    let (sess, tx, mut events) = Session::spawn(app, store, params, vec![]).await.unwrap();
    tx.send(Op::Shutdown).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(
                events.recv().await.unwrap(),
                ThreadEvent::ThreadClosed { .. }
            ) {
                break;
            }
        }
    })
    .await
    .unwrap();
    (sess, tmp)
}

#[tokio::test]
async fn cua_checkpoint_restart_stays_blocked_after_resave_and_resume() {
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let handle = app.handle();
    let mut cp = restart_checkpoint(true);
    // 两次完整重启，且 ID 无 legacy 前缀：必须依靠保留下来的 v2 归属。
    for _ in 0..2 {
        let (sess, _tmp) = checkpoint_session(handle, &cp).await;
        let mut running = None;
        for op in [
            GoalOp::Resume {
                goal_id: cp.goal_id.clone(),
            },
            GoalOp::Control {
                action: GoalControlAction::Resume,
                goal_id: cp.goal_id.clone(),
                step_id: None,
                reason: None,
            },
            GoalOp::Control {
                action: GoalControlAction::SkipStep,
                goal_id: cp.goal_id.clone(),
                step_id: None,
                reason: None,
            },
            GoalOp::ConfirmSteps {
                goal_id: cp.goal_id.clone(),
                steps: Some(cp.steps.clone()),
                auto_start: true,
            },
        ] {
            handle_goal_op(&sess, handle, &mut running, op).await;
            let ge = sess.goal_engine.lock().await;
            let goal = ge.active.as_ref().unwrap();
            assert_eq!(goal.status, GoalStatus::Paused);
            assert_eq!(goal.steps.len(), 1);
            assert_eq!(goal.consecutive_failures, 2);
            assert_eq!(goal.pause_message.as_deref(), Some(CUA_PLAN_UNAVAILABLE));
        }
        // 即便绕过 resume 直接置 Running + Repair，调度入口也不得启动普通 LLM。
        {
            let mut ge = sess.goal_engine.lock().await;
            let goal = ge.active.as_mut().unwrap();
            goal.status = GoalStatus::Running;
            goal.pending_repair = Some("修复".into());
        }
        let (done_tx, mut done_rx) = mpsc::channel(4);
        assert!(!maybe_continue_goal(&sess, handle, &done_tx, &mut running).await);
        assert!(running.is_none());
        assert!(sess.turn_tokens.lock().await.is_empty());
        assert!(done_rx.try_recv().is_err());
        assert_eq!(
            sess.goal_engine
                .lock()
                .await
                .active
                .as_ref()
                .unwrap()
                .status,
            GoalStatus::Paused
        );
        // emit_goal_state 已保存；步骤边界再保存也不能把归属洗掉。
        let emitted =
            crate::session_loop::goal_checkpoint::load_checkpoint(handle, &cp.thread_id).unwrap();
        assert_eq!(emitted.cua_step_ids, cp.cua_step_ids);
        save_goal_checkpoint(&sess, handle).await;
        cp = crate::session_loop::goal_checkpoint::load_checkpoint(handle, &cp.thread_id).unwrap();
        assert_eq!(cp.cua_step_ids, Some(vec!["custom-step".into()]));
        assert_eq!(cp.consecutive_failures, 2);
    }
    let (sess, _tmp) = checkpoint_session(handle, &cp).await;
    crate::runtime::cua_goal::install(handle, false);
    assert!(crate::runtime::cua_goal::register_cua_plan(
        handle,
        &cp.goal_id,
        crate::embodiment::gui::model::TargetSpec {
            title_contains: None,
            process_name: Some("notepad.exe".into())
        },
        vec!["custom-step".into()],
    ));
    // 再注册不得解除重启闩锁；取消仍允许，并清除检查点/注册表。
    handle_goal_resume(&sess, handle, &cp.goal_id, None).await;
    assert_eq!(
        sess.goal_engine
            .lock()
            .await
            .active
            .as_ref()
            .unwrap()
            .status,
        GoalStatus::Paused
    );
    let removed_before_event = Arc::new(AtomicBool::new(false));
    let observed = removed_before_event.clone();
    let event_app = handle.clone();
    let event_goal = cp.goal_id.clone();
    let listener = tauri::Listener::listen(handle, EVENT_GOAL_STATE, move |event| {
        let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        if payload["goalId"] == event_goal && payload["status"] == "Cancelled" {
            observed.store(
                crate::runtime::cua_goal::plan_step_ids(&event_app, &event_goal).is_none(),
                Ordering::SeqCst,
            );
        }
    });
    handle_goal_cancel(&sess, handle, &mut None, &cp.goal_id).await;
    tauri::Listener::unlisten(handle, listener);
    assert!(removed_before_event.load(Ordering::SeqCst));
    handle_goal_resume(&sess, handle, &cp.goal_id, None).await;
    assert_eq!(
        sess.goal_engine
            .lock()
            .await
            .active
            .as_ref()
            .unwrap()
            .status,
        GoalStatus::Cancelled
    );
    assert!(crate::session_loop::goal_checkpoint::load_checkpoint(handle, &cp.thread_id).is_none());
    assert!(crate::runtime::cua_goal::plan_step_ids(handle, &cp.goal_id).is_none());
}

#[tokio::test]
async fn cua_checkpoint_first_emit_and_normal_goal_resume() {
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let handle = app.handle();
    let cp = restart_checkpoint(false);
    let (sess, _tmp) = checkpoint_session(handle, &cp).await;
    handle_goal_resume(&sess, handle, &cp.goal_id, None).await;
    assert_eq!(
        sess.goal_engine
            .lock()
            .await
            .active
            .as_ref()
            .unwrap()
            .status,
        GoalStatus::Running
    );
    let goal_id = "12345678-1234-4234-8234-123456789abc";
    // 未经计划注册的专用步骤也必须保留恢复归属。
    handle_goal_op(
        &sess,
        handle,
        &mut None,
        GoalOp::ConfirmWithSteps {
            goal_id: goal_id.into(),
            goal: "桌面任务".into(),
            session_id: cp.session_id.clone(),
            steps: vec![TodoItem {
                id: "cua-12345678-1".into(),
                title: "桌面步骤".into(),
                status: "pending".into(),
                ..Default::default()
            }],
        },
    )
    .await;
    let first =
        crate::session_loop::goal_checkpoint::load_checkpoint(handle, &cp.thread_id).unwrap();
    assert_eq!(first.cua_step_ids, Some(vec!["cua-12345678-1".into()]));
    assert!(pause_unavailable_cua_goal(&sess, handle, goal_id).await);
    crate::runtime::cua_goal::install(handle, false);
    assert!(crate::runtime::cua_goal::register_cua_plan(
        handle,
        goal_id,
        crate::embodiment::gui::model::TargetSpec {
            title_contains: None,
            process_name: Some("notepad.exe".into())
        },
        vec!["cua-12345678-1".into()],
    ));
    handle_goal_resume(&sess, handle, goal_id, None).await;
    {
        let ge = sess.goal_engine.lock().await;
        let goal = ge.active.as_ref().unwrap();
        assert_eq!(goal.status, GoalStatus::Running);
        assert!(!cua_plan_unavailable(&sess, handle, goal));
        assert!(crate::runtime::cua_goal::is_cua_step(
            handle,
            goal_id,
            "cua-12345678-1"
        ));
    }
    // 最后一步完成但终态通知尚未来得及发：恢复应收尾，不再暂停或执行。
    let mut terminal = first;
    terminal.steps[0].status = "completed".into();
    let (restored, _tmp2) = checkpoint_session(handle, &terminal).await;
    handle_goal_resume(&restored, handle, goal_id, None).await;
    assert_eq!(
        restored
            .goal_engine
            .lock()
            .await
            .active
            .as_ref()
            .unwrap()
            .status,
        GoalStatus::Completed
    );
    assert!(crate::session_loop::goal_checkpoint::load_checkpoint(handle, &cp.thread_id).is_none());
}
