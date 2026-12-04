/// 展示层（缺陷 G 展示层，realtest4）：cua-bc89-1 / cua-bc89-2 的 8 位截断都是
/// "cua-bc89"——AI 连续两轮把列表误读成「步骤共用 id」→ step complete 报
/// 「找不到唯一目标」。task_list 必须能区分步骤：完整 id 展示。
#[test]
fn test_format_todo_list_distinguishes_cua_step_ids() {
    let s = TodoState {
        plan_title: Some("演示".into()),
        plan_goal: None,
        steps: vec![
            TodoItem {
                id: "cua-bc89-1".into(),
                title: "打开记事本".into(),
                status: "completed".into(),
                order: 0,
                remind_at: None,
                reminded_at: None,
                exec_task_id: None,
                output: None,
            },
            TodoItem {
                id: "cua-bc89-2".into(),
                title: "输入文字".into(),
                status: "in_progress".into(),
                order: 1,
                remind_at: None,
                reminded_at: None,
                exec_task_id: None,
                output: None,
            },
        ],
        todos: vec![],
    };
    let out = format_todo_list(&s);
    assert!(out.contains("id:cua-bc89-1"), "步骤 1 完整 id 必须可见: {out}");
    assert!(out.contains("id:cua-bc89-2"), "步骤 2 完整 id 必须可见: {out}");
    // 反证旧 bug：8 位截断会输出裸 "id:cua-bc89"（后面直接换行）——两行不可区分
    assert!(
        !out.contains("id:cua-bc89\n") && !out.ends_with("id:cua-bc89"),
        "不得输出截断 id（旧 bug 两步骤都显示 id:cua-bc89）: {out}"
    );
}

/// 状态集合的单一真相源锚：取值、校验、错误文案三者必须自洽。
#[test]
fn test_todo_status_source_of_truth_is_coherent() {
    assert_eq!(
        TODO_STATUSES,
        ["pending", "in_progress", "completed", "failed", "cancelled"]
    );
    for s in TODO_STATUSES {
        assert!(validate_todo_status(s).is_ok(), "{s} 应当合法");
    }
    assert_eq!(todo_status_hint(), TODO_STATUSES.join("/"));
    assert_eq!(
        todo_status_enum().as_array().map(|a| a.len()),
        Some(TODO_STATUSES.len()),
        "schema enum 必须由同一份常量派生"
    );
    // 下面这些值在别处都真实存在（协议 DelegationStatus 的 timeout、任务树 6 态的
    // retrying/open/blocked、以及大小写变体），但都不是 TodoItem.status 的合法值。
    // 「同一业务对象三套状态词汇」正是靠这条断言不互相串味。
    for bad in ["timeout", "retrying", "open", "blocked", "", "PENDING", "in progress"] {
        let err = validate_todo_status(bad).expect_err("{bad} 不该被接受");
        assert!(err.contains(&todo_status_hint()), "错误文案要列出合法值: {err}");
    }
}

#[test]
fn test_todo_state_persist_roundtrip() {
    let s = TodoState {
        plan_title: Some("跨重启计划".into()),
        plan_goal: Some("验证持久化".into()),
        steps: vec![TodoItem {
            id: "s1".into(),
            title: "步骤".into(),
            status: "in_progress".into(),
            order: 0,
            exec_task_id: Some("pm-9".into()),
            output: Some("运行中".into()),
            remind_at: None,
            reminded_at: None,
        }],
        todos: vec![TodoItem {
            id: "t1".into(),
            title: "待办".into(),
            status: "pending".into(),
            order: 0,
            exec_task_id: None,
            output: None,
            remind_at: None,
            reminded_at: None,
        }],
    };
    let json = serde_json::to_string(&s).unwrap();
    let back: TodoState = serde_json::from_str(&json).unwrap();
    assert_eq!(back.plan_title, s.plan_title);
    assert_eq!(back.plan_goal, s.plan_goal);
    assert_eq!(back.steps.len(), 1);
    assert_eq!(back.steps[0].exec_task_id.as_deref(), Some("pm-9"));
    assert_eq!(back.todos[0].status, "pending");
    let mut restored = back;
    assert!(mark_interrupted_delegations(&mut restored));
    assert_eq!(restored.steps[0].status, "failed");
    assert!(restored.steps[0].output.as_ref().unwrap().contains("旧进程状态与执行结果未确认"));
    assert_eq!(restored.todos[0].status, "pending");
    assert!(!mark_interrupted_delegations(&mut restored));
}

/// 新字段 serde 向后兼容：旧 wire（缺 exec_task_id/output）反序列化为 None；
/// 序列化方向 None 字段跳过（skip_serializing_if），不污染前端旧 payload。
#[test]
fn test_todo_item_new_fields_serde_default() {
    // 旧 wire（无新字段）→ 反序列化为 None，向后兼容
    let old: TodoItem = serde_json::from_value(serde_json::json!({
        "id": "t1", "title": "任务", "status": "pending", "order": 0
    }))
    .unwrap();
    assert_eq!(old.exec_task_id, None);
    assert_eq!(old.output, None);

    // 新字段 roundtrip
    let item = TodoItem {
        id: "t1".into(),
        title: "任务".into(),
        status: "in_progress".into(),
        order: 0,
        exec_task_id: Some("pm-1".into()),
        output: Some("ok".into()),
        remind_at: None,
        reminded_at: None,
    };
    let json = serde_json::to_value(&item).unwrap();
    let back: TodoItem = serde_json::from_value(json).unwrap();
    assert_eq!(back.exec_task_id.as_deref(), Some("pm-1"));
    assert_eq!(back.output.as_deref(), Some("ok"));

    // 序列化方向：None 字段跳过
    let item_none = TodoItem {
        exec_task_id: None,
        output: None,
        remind_at: None,
        reminded_at: None,
        ..item
    };
    let json = serde_json::to_value(&item_none).unwrap();
    assert!(json.get("exec_task_id").is_none());
    assert!(json.get("output").is_none());
}

#[tokio::test]
async fn test_todo_add_list() {
    let store = TodoStore::new();
    let res = apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"任务A"},{"title":"任务B"}]}"#,
    )
    .await;
    assert!(res.is_ok());
    let snap = store.snapshot().await;
    assert_eq!(snap.todos.len(), 2);
    assert_eq!(snap.todos[0].title, "任务A");
    assert_eq!(snap.todos[0].status, "pending");
}

/// 同一回合模型重复调用 todo add（e2e 实测「买牛奶/洗衣服」添加两次 → todos=4）：
/// 未完成的同标题去重；已完成/取消的旧条目允许重建。
#[tokio::test]
async fn test_todo_add_dedup_same_title() {
    let store = TodoStore::new();
    let out = apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"买牛奶"},{"title":"洗衣服"}]}"#,
    )
    .await
    .unwrap();
    assert!(out.contains("已添加 2 个待办"), "out={out}");
    // 重复添加 → 去重跳过
    let out = apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"买牛奶"},{"title":"洗衣服"}]}"#,
    )
    .await
    .unwrap();
    assert!(out.contains("跳过 2 个重复标题"), "out={out}");
    assert_eq!(store.snapshot().await.todos.len(), 2, "重复添加应被去重");
    // 已完成旧条目允许重建（去重只针对 pending/in_progress）
    {
        let mut state = store.inner.lock().await;
        state.todos[0].status = "completed".to_string();
    }
    let out = apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"买牛奶"}]}"#,
    )
    .await
    .unwrap();
    assert!(
        out.contains("已添加 1 个待办"),
        "completed 旧条目应允许重建: {out}"
    );
    assert_eq!(store.snapshot().await.todos.len(), 3);
}

#[tokio::test]
async fn test_todo_add_empty_title_skipped() {
    let store = TodoStore::new();
    let out = apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"  "},{"title":"有效任务"}]}"#,
    )
    .await
    .unwrap();
    assert!(out.contains("已添加 1 个待办"), "空标题应跳过: {out}");
    assert_eq!(store.snapshot().await.todos.len(), 1);
}

#[tokio::test]
async fn test_todo_complete_updates_status() {
    let store = TodoStore::new();
    apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"A"}]}"#,
    )
    .await
    .unwrap();
    let snap = store.snapshot().await;
    let id = snap.todos[0].id.clone();
    let res = apply_action(
        &store,
        "todo",
        &format!(r#"{{"action":"complete","items":[{{"id":"{}"}}]}}"#, id),
    )
    .await;
    assert!(res.is_ok());
    assert_eq!(store.snapshot().await.todos[0].status, "completed");
}

#[tokio::test]
async fn test_plan_create() {
    let store = TodoStore::new();
    let res = apply_action(&store, "plan", r#"{"action":"create","plan":{"title":"重构","goal":"改进架构","steps":[{"title":"分析"},{"title":"实现"}]}}"#).await;
    assert!(res.is_ok());
    let snap = store.snapshot().await;
    assert_eq!(snap.plan_title.as_deref(), Some("重构"));
    assert_eq!(snap.steps.len(), 2);
}

#[tokio::test]
async fn test_todo_update_and_plan_complete() {
    let store = TodoStore::new();
    apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"A"}]}"#,
    )
    .await
    .unwrap();
    let snap = store.snapshot().await;
    let id = snap.todos[0].id.clone();
    let res = apply_action(&store, "todo", &format!(r#"{{"action":"update","items":[{{"id":"{}","title":"A改","status":"in_progress"}}]}}"#, id)).await;
    assert!(res.is_ok());
    let snap = store.snapshot().await;
    assert_eq!(snap.todos[0].title, "A改");
    assert_eq!(snap.todos[0].status, "in_progress");

    apply_action(
        &store,
        "plan",
        r#"{"action":"create","plan":{"title":"计划","steps":[{"title":"步1"}]}}"#,
    )
    .await
    .unwrap();
    let snap = store.snapshot().await;
    let step_id = snap.steps[0].id.clone();
    let res = apply_action(
        &store,
        "plan",
        &format!(r#"{{"action":"complete","plan":{{"id":"{}"}}}}"#, step_id),
    )
    .await;
    assert!(res.is_ok());
    assert_eq!(store.snapshot().await.steps[0].status, "completed");
}

/// P0-1 ①：todo update 同步支持计划步骤（与 task_update 同为 agent 回合内
/// 标记步骤成败的 TodoStore 反向信号通道）。
#[tokio::test]
async fn test_todo_update_updates_steps() {
    let store = TodoStore::new();
    apply_action(&store, "plan", r#"{"action":"create","plan":{"title":"计划","steps":[{"title":"步1"},{"title":"步2"}]}}"#).await.unwrap();
    let snap = store.snapshot().await;
    let step_id = snap.steps[0].id.clone();
    let res = apply_action(
        &store,
        "todo",
        &format!(
            r#"{{"action":"update","items":[{{"id":"{}","status":"failed"}}]}}"#,
            step_id
        ),
    )
    .await;
    assert!(res.is_ok());
    assert_eq!(
        store.snapshot().await.steps[0].status,
        "failed",
        "todo update 应更新计划步骤"
    );
}

/// format_todo_list 五态标记：completed→[x]、failed→[!]、cancelled→[-]、其余→[ ]
/// （steps 与 todos 两处循环都覆盖）
#[test]
fn test_format_todo_list_five_status_markers() {
    let s = TodoState {
        plan_title: Some("计划".into()),
        plan_goal: Some("目标".into()),
        steps: vec![
            TodoItem {
                id: "s1".into(),
                title: "已完成步".into(),
                status: "completed".into(),
                order: 0,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            },
            TodoItem {
                id: "s2".into(),
                title: "失败步".into(),
                status: "failed".into(),
                order: 1,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            },
            TodoItem {
                id: "s3".into(),
                title: "取消步".into(),
                status: "cancelled".into(),
                order: 2,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            },
            TodoItem {
                id: "s4".into(),
                title: "待办步".into(),
                status: "pending".into(),
                order: 3,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            },
        ],
        todos: vec![
            TodoItem {
                id: "t1".into(),
                title: "完成项".into(),
                status: "completed".into(),
                order: 0,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            },
            TodoItem {
                id: "t2".into(),
                title: "失败项".into(),
                status: "failed".into(),
                order: 1,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            },
            TodoItem {
                id: "t3".into(),
                title: "取消项".into(),
                status: "cancelled".into(),
                order: 2,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            },
            TodoItem {
                id: "t4".into(),
                title: "进行中".into(),
                status: "in_progress".into(),
                order: 3,
                exec_task_id: None,
                output: None,
                remind_at: None,
                reminded_at: None,
            },
        ],
    };
    let out = format_todo_list(&s);
    // 汇总行图例「（[x] 已完成 / [!] 失败 / [-] 取消 / [ ] 未完成）」本身含
    // 四种标记各 1 次——数据 2 次 + 图例 1 次 = 3。
    assert_eq!(
        out.matches("[x]").count(),
        3,
        "completed 标记 [x] 数量错误: {}",
        out
    );
    assert_eq!(
        out.matches("[!]").count(),
        3,
        "failed 标记 [!] 数量错误: {}",
        out
    );
    assert_eq!(
        out.matches("[-]").count(),
        3,
        "cancelled 标记 [-] 数量错误: {}",
        out
    );
    assert_eq!(
        out.matches("[ ]").count(),
        3,
        "pending/in_progress 标记 [ ] 数量错误: {}",
        out
    );
}

/// update 分支校验 status 白名单，failed 作为任务工具终态值在白名单内可直接写入
#[tokio::test]
async fn test_todo_update_accepts_failed() {
    let store = TodoStore::new();
    apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"A"}]}"#,
    )
    .await
    .unwrap();
    let id = store.snapshot().await.todos[0].id.clone();
    let res = apply_action(
        &store,
        "todo",
        &format!(
            r#"{{"action":"update","items":[{{"id":"{}","status":"failed"}}]}}"#,
            id
        ),
    )
    .await;
    assert!(res.is_ok());
    assert_eq!(store.snapshot().await.todos[0].status, "failed");
}

/// e2e 实测 bug 回归：模型传编造 id → 旧实现静默成功（报「已完成 1 项」但状态未变）
#[tokio::test]
async fn test_todo_complete_unknown_id_is_error() {
    let store = TodoStore::new();
    apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"买一本 Rust 入门书"}]}"#,
    )
    .await
    .unwrap();
    let res = apply_action(
        &store,
        "todo",
        r#"{"action":"complete","items":[{"id":"fabricated-id"}]}"#,
    )
    .await;
    assert!(res.is_err(), "编造 id 应报错而非静默成功");
    assert_eq!(
        store.snapshot().await.todos[0].status,
        "pending",
        "状态不应被误标"
    );
}

/// complete 支持 title 匹配（LLM 难持有 uuid，用户话术通常是标题）
#[tokio::test]
async fn test_todo_complete_by_title() {
    let store = TodoStore::new();
    apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"买一本 Rust 入门书"}]}"#,
    )
    .await
    .unwrap();
    let out = apply_action(
        &store,
        "todo",
        r#"{"action":"complete","items":[{"title":" 买一本 Rust 入门书 "}]}"#,
    )
    .await
    .unwrap();
    assert!(out.contains("已完成 1 项"), "out={out}");
    assert_eq!(store.snapshot().await.todos[0].status, "completed");
}

/// plan complete 同样：title 匹配 + 0 匹配报错
#[tokio::test]
async fn test_plan_complete_by_title_and_unknown() {
    let store = TodoStore::new();
    apply_action(&store, "plan", r#"{"action":"create","plan":{"title":"计划","steps":[{"title":"步1"},{"title":"步1"}]}}"#).await.unwrap();
    // 同名两步按标题一次性完成
    let out = apply_action(
        &store,
        "plan",
        r#"{"action":"complete","plan":{"title":"步1"}}"#,
    )
    .await
    .unwrap();
    assert_eq!(out, "计划步骤已完成");
    let snap = store.snapshot().await;
    assert!(
        snap.steps.iter().all(|s| s.status == "completed"),
        "同名步骤应全部完成"
    );
    // 未知标题 → 报错
    let res = apply_action(
        &store,
        "plan",
        r#"{"action":"complete","plan":{"title":"不存在"}}"#,
    )
    .await;
    assert!(res.is_err());
}

/// e2e 实测（2026-08-15 12:03 会话）：format_todo_list 步骤行只显示「序号. 标题」，
/// 模型拿不到 uuid 自然回传序号 → 旧逻辑 0 匹配报错。现为序号匹配。
#[tokio::test]
async fn test_plan_complete_by_ordinal() {
    let store = TodoStore::new();
    apply_action(&store, "plan", r#"{"action":"create","plan":{"title":"测试计划","steps":[{"title":"测试条目1"},{"title":"测试条目2"}]}}"#).await.unwrap();
    let out = apply_action(&store, "plan", r#"{"action":"complete","plan":{"id":"1"}}"#)
        .await
        .unwrap();
    assert_eq!(out, "计划步骤已完成");
    let snap = store.snapshot().await;
    assert_eq!(snap.steps[0].status, "completed", "序号 1 应命中第一步");
    assert_eq!(snap.steps[1].status, "pending", "序号 1 不应误中第二步");
}

/// 1~3 位非数字短 id 不再做 uuid 前缀匹配（撞 hex 前缀会误中随机步骤）；
/// 但同请求带 title 时仍按 title 兜底命中。
#[tokio::test]
async fn test_plan_complete_short_id_no_false_positive_but_title_fallback() {
    let store = TodoStore::new();
    apply_action(&store, "plan", r#"{"action":"create","plan":{"title":"计划","steps":[{"title":"A"},{"title":"B"},{"title":"C"},{"title":"D"},{"title":"E"},{"title":"F"},{"title":"G"},{"title":"H"}]}}"#).await.unwrap();
    // 3 位短 id（非数字）→ 不做前缀匹配，无 title → 报错而非误中
    let res = apply_action(
        &store,
        "plan",
        r#"{"action":"complete","plan":{"id":"abc"}}"#,
    )
    .await;
    assert!(res.is_err(), "3 位短 id 不应走 uuid 前缀匹配");
    // 错 id + 正确 title → title 兜底命中
    let out = apply_action(
        &store,
        "plan",
        r#"{"action":"complete","plan":{"id":"不存在的id","title":"E"}}"#,
    )
    .await
    .unwrap();
    assert_eq!(out, "计划步骤已完成");
    let snap = store.snapshot().await;
    assert_eq!(
        snap.steps[4].status, "completed",
        "title 兜底应命中第五步 E"
    );
}

/// todo complete：短 id（≥4 位）前缀匹配仍工作；1 位数字 id 不误中
#[tokio::test]
async fn test_todo_complete_prefix_guard() {
    let store = TodoStore::new();
    apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"A"},{"title":"B"}]}"#,
    )
    .await
    .unwrap();
    let snap = store.snapshot().await;
    let short = snap.todos[0].id.chars().take(8).collect::<String>();
    // 8 位短 id → 前缀命中
    let out = apply_action(
        &store,
        "todo",
        &format!(r#"{{"action":"complete","items":[{{"id":"{}"}}]}}"#, short),
    )
    .await
    .unwrap();
    assert!(out.contains("已完成 1 项"), "out={out}");
    assert_eq!(store.snapshot().await.todos[0].status, "completed");
    // 1 位数字 → 不做前缀匹配（无 title）→ 报错，且不误中未完成项
    let res = apply_action(
        &store,
        "todo",
        r#"{"action":"complete","items":[{"id":"2"}]}"#,
    )
    .await;
    assert!(res.is_err(), "1 位 id 不应误中");
    assert_eq!(store.snapshot().await.todos[1].status, "pending");
}

// ─────────────────────────────────────────────────────────────────────
// 定时提醒（2026-11-02 信任短板修复）：解析 → 过滤 → 写入 → 重新武装 → 调度投递
// ─────────────────────────────────────────────────────────────────────

/// 测试用 TodoItem 构造辅助（跨文件：goal_engine 等模块的测试也用）。
/// TodoItem 字段增长时只改这一处——既免各测试文件字面量跟涨（有的顶在
/// 行数棘轮上零余量），也免「某处构造漏新字段」的编译碎账。
pub(crate) fn test_todo_item(id: String, title: String, order: u32) -> TodoItem {
    TodoItem {
        id,
        title,
        status: "pending".into(),
        order,
        exec_task_id: None,
        output: None,
        remind_at: None,
        reminded_at: None,
    }
}

/// parse_remind_at 入参协议：Null/空白 = 未设置；RFC3339 / 本地无时区格式 /
/// epoch 秒可解析；解析失败报错文案带格式要求（模型可据此重试）。
#[test]
fn test_parse_remind_at_formats() {
    use chrono::TimeZone;
    // 未设置语义
    assert_eq!(parse_remind_at(&serde_json::Value::Null).unwrap(), None);
    assert_eq!(parse_remind_at(&serde_json::json!("")).unwrap(), None);
    assert_eq!(parse_remind_at(&serde_json::json!("  ")).unwrap(), None);
    // RFC3339（带时区偏移，与测试机本地时区无关——固定期望值）
    assert_eq!(
        parse_remind_at(&serde_json::json!("2026-11-02T09:30:00+08:00")).unwrap(),
        Some(1793583000)
    );
    // epoch 秒整数
    assert_eq!(
        parse_remind_at(&serde_json::json!(1793583000i64)).unwrap(),
        Some(1793583000)
    );
    // 本地无时区格式：本地时区语义（往返回本地可读串应还原输入，不依赖测试机时区）
    let t = parse_remind_at(&serde_json::json!("2026-11-02 09:30"))
        .unwrap()
        .expect("本地格式应可解析");
    let back = chrono::Local
        .timestamp_opt(t, 0)
        .single()
        .expect("epoch 应可还原为本地时刻");
    assert_eq!(
        back.format("%Y-%m-%d %H:%M").to_string(),
        "2026-11-02 09:30"
    );
    // 解析失败族：非时间串（文案带格式要求）/ 浮点 / 布尔
    let err = parse_remind_at(&serde_json::json!("明天下午三点")).expect_err("非时间串应报错");
    assert!(
        err.contains("无法解析") && err.contains("YYYY-MM-DD"),
        "文案应带格式要求: {err}"
    );
    assert!(parse_remind_at(&serde_json::json!(3.5)).is_err(), "浮点应报错");
    assert!(parse_remind_at(&serde_json::json!(true)).is_err(), "布尔应报错");
}

/// collect_due 过滤口径：未完结（pending/in_progress）× remind_at 到期 × 未提醒。
/// 完成/取消/失败即自然撤销；无 remind_at 的普通待办不参与。
#[test]
fn test_collect_due_filters() {
    let mk = |id: &str, status: &str, remind_at: Option<i64>, reminded_at: Option<i64>| TodoItem {
        id: id.into(),
        title: format!("条目{id}"),
        status: status.into(),
        order: 0,
        exec_task_id: None,
        output: None,
        remind_at,
        reminded_at,
    };
    let s = TodoState {
        todos: vec![
            mk("due", "pending", Some(999), None),               // 到期未提醒 → 收
            mk("future", "pending", Some(1001), None),           // 未到点 → 不收
            mk("reminded", "in_progress", Some(500), Some(600)), // 已提醒 → 不收
            mk("done", "completed", Some(500), None),            // 已完结 → 不收（撤销语义）
            mk("plain", "pending", None, None),                  // 普通待办 → 不收
        ],
        steps: vec![mk("step", "in_progress", Some(900), None)], // 步骤防御性同扫
        ..Default::default()
    };
    let due = collect_due(&s, 1000);
    assert_eq!(due.len(), 2, "只收到期未提醒的未完结条目: {due:?}");
    assert!(due.iter().any(|(id, _, _)| id == "due"));
    assert!(due.iter().any(|(id, _, _)| id == "step"));
    // 边界：remind_at 恰等于 now 也算到期（<=）
    let s2 = TodoState {
        todos: vec![mk("edge", "pending", Some(1000), None)],
        ..Default::default()
    };
    assert_eq!(collect_due(&s2, 1000).len(), 1);
}

/// add 带 remind_at：合法时间解析写入；非法时间**整批报错**且不留半批
///（2026-11-02 原子性修复：报错语义必须与实际状态一致，否则模型与用户被误导）。
#[tokio::test]
async fn test_todo_add_with_remind_at_atomic() {
    let store = TodoStore::new();
    let out = apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"下午开会","remind_at":"2026-11-02 15:00"},{"title":"普通"}]}"#,
    )
    .await
    .unwrap();
    assert!(out.contains("已添加 2 个待办"), "out={out}");
    let snap = store.snapshot().await;
    assert!(snap.todos[0].remind_at.is_some(), "合法 remind_at 应写入");
    assert_eq!(snap.todos[0].reminded_at, None, "新添加必未提醒");
    assert_eq!(snap.todos[1].remind_at, None, "未带 remind_at 的条目不受影响");
    // 非法时间：第一条合法、第二条非法 → 整批报错，合法那条也不落库
    let err = apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"好时间","remind_at":"2026-11-02 16:00"},{"title":"坏时间","remind_at":"明天下午"}]}"#,
    )
    .await
    .expect_err("非法 remind_at 应报错");
    assert!(err.contains("remind_at"), "错误应指向 remind_at: {err}");
    assert_eq!(store.snapshot().await.todos.len(), 2, "报错批次不应留半批");
}

/// update 对提醒字段的语义：重设 remind_at = 重新武装（清 reminded_at）；
/// 显式 null = 撤销；不携带 = 不动。
#[tokio::test]
async fn test_todo_update_rearm_and_cancel_reminder() {
    let store = TodoStore::new();
    apply_action(
        &store,
        "todo",
        r#"{"action":"add","items":[{"title":"开会","remind_at":"2026-11-02 15:00"}]}"#,
    )
    .await
    .unwrap();
    // 模拟调度器已投递过一次（跨重启恢复的旧状态同样长这样）
    {
        let mut state = store.inner.lock().await;
        state.todos[0].reminded_at = Some(1);
    }
    let id = store.snapshot().await.todos[0].id.clone();
    // 重设 → 重新武装
    apply_action(
        &store,
        "todo",
        &format!(
            r#"{{"action":"update","items":[{{"id":"{}","remind_at":"2026-11-03 09:00"}}]}}"#,
            id
        ),
    )
    .await
    .unwrap();
    let t = store.snapshot().await.todos[0].clone();
    assert_eq!(t.reminded_at, None, "重设提醒应清掉已提醒标记（重新武装）");
    assert!(t.remind_at.is_some());
    // 不带 remind_at 的更新 → 提醒字段原样保留
    apply_action(
        &store,
        "todo",
        &format!(
            r#"{{"action":"update","items":[{{"id":"{}","title":"改名"}}]}}"#,
            id
        ),
    )
    .await
    .unwrap();
    let t = store.snapshot().await.todos[0].clone();
    assert!(
        t.remind_at.is_some() && t.reminded_at.is_none(),
        "不携带 remind_at 不应动提醒字段"
    );
    // 显式 null → 撤销提醒
    apply_action(
        &store,
        "todo",
        &format!(
            r#"{{"action":"update","items":[{{"id":"{}","remind_at":null}}]}}"#,
            id
        ),
    )
    .await
    .unwrap();
    assert_eq!(store.snapshot().await.todos[0].remind_at, None, "null 应撤销提醒");
}

/// remind_at/reminded_at 的 serde 向后兼容：旧快照（无这两个字段）恢复为 None；
/// None 序列化时跳过（不污染旧前端 payload）；有值时正常往返（跨重启恢复路径）。
#[test]
fn test_reminder_fields_serde_compat() {
    let old: TodoItem = serde_json::from_value(serde_json::json!({
        "id": "t9", "title": "旧快照", "status": "pending", "order": 0
    }))
    .unwrap();
    assert_eq!((old.remind_at, old.reminded_at), (None, None));
    let item = TodoItem {
        remind_at: None,
        reminded_at: None,
        ..old
    };
    let json = serde_json::to_value(&item).unwrap();
    assert!(json.get("remind_at").is_none() && json.get("reminded_at").is_none());
    let item = TodoItem {
        remind_at: Some(1793583000),
        reminded_at: Some(1793583001),
        ..item
    };
    let back: TodoItem = serde_json::from_value(serde_json::to_value(&item).unwrap()).unwrap();
    assert_eq!(
        (back.remind_at, back.reminded_at),
        (Some(1793583000), Some(1793583001))
    );
}

/// 集成（MockRuntime）：add（刚到期）→ reminder_tick 投递。弹出成功 → 标
/// reminded_at 并移出节流表；被环境拦下（测试机全屏/锁屏等）→ 不标记、记入
/// attempts 节流（用户回来补弹）——两种结果都是契约内行为，按实际结果分支收紧。
#[tokio::test]
async fn test_reminder_tick_deliver_or_defer() {
    use crate::ai_chat::tools::tool_sweep::{cleanup, sweep_app};
    let (_app, app) = sweep_app("com.yeli.reminder.tick");
    let store = app.state::<TodoStore>();
    let past = chrono::Utc::now().timestamp() - 10; // 刚到期
    apply_action(
        &store,
        "todo",
        &format!(
            r#"{{"action":"add","items":[{{"title":"集成提醒","remind_at":{past}}}]}}"#
        ),
    )
    .await
    .unwrap();
    crate::ai_chat::tools::float_window::reset_rate_limit_for_test();
    let mut attempts = std::collections::HashMap::new();
    let marked = reminder_tick(&app, &mut attempts).await;
    let t = store.snapshot().await.todos[0].clone();
    if marked == 1 {
        assert!(t.reminded_at.is_some(), "报了标记却没写 reminded_at");
        assert!(!attempts.contains_key(&t.id), "成功后应移出节流表");
    } else {
        assert_eq!(marked, 0, "单条目只可能 0 或 1");
        assert_eq!(t.reminded_at, None, "未投出就不该标已提醒（等待补弹）");
        assert!(attempts.contains_key(&t.id), "被拦应记入节流表（RETRY_GAP 内不重试）");
    }
    // 完成即撤销：完结条目不再扫、不投递
    apply_action(
        &store,
        "todo",
        r#"{"action":"complete","items":[{"title":"集成提醒"}]}"#,
    )
    .await
    .unwrap();
    let mut attempts2 = std::collections::HashMap::new();
    assert_eq!(reminder_tick(&app, &mut attempts2).await, 0, "完结条目不应再投递");
    assert!(attempts2.is_empty());
    cleanup(&app);
}

