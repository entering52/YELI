//! agent_loop 测试 · dispatch_gates（自原 `agent_loop.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

/// 路由①：delegate_to_* → 直连 task action=create（TodoStore 登记 + ProcessManager spawn）。
/// P0（2026-08-22）：ID 断裂修复后 delegate 与 task action=create 同一代码路径。
/// 单测环境 workspace 为空（make_request workspace_path=""，mock store 无全局配置）
/// → spawn 前置校验失败（validate_cwd 拒绝空 cwd）→ Err「委托任务启动失败」
/// （LLM 可感知失败，不再是假 ack）+ TodoStore 登记 failed 任务 + 不发 DelegateRequest。
/// 成功路径（ack task_id = TaskStatusEvent task_id = TodoStore id）由 E2E smoke 覆盖。
#[tokio::test]
async fn test_dispatch_tool_delegate_route() {
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_STREAM, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let request = make_request(vec![tool_def("delegate_to_opencode", DangerLevel::Safe)]);
    let result = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "delegate_to_opencode",
        r#"{"goal":"say hello"}"#,
        "c1",
    )
    .await;

    // 空 workspace → task action=create spawn 失败 → Err
    let err = result.expect_err("空 workspace 应 spawn 失败");
    assert!(err.contains("委托任务启动失败"), "err={err}");

    // 失败也登记 TodoStore（failed 状态；task action=get 可查，不再凭空消失）
    let store = handle.state::<crate::ai_chat::tools::todo::TodoStore>();
    let snap = store.snapshot().await;
    assert_eq!(snap.todos.len(), 1, "应登记 1 条委托任务");
    assert_eq!(snap.todos[0].status, "failed", "失败任务应有状态");
    assert_eq!(snap.todos[0].title, "say hello");

    // 失败路径不发 DelegateRequest 事件（无假派发）
    assert!(rx.try_recv().is_err(), "失败路径不应发 DelegateRequest");
}

/// 路由①补充：delegate_to_* 缺 goal 参数 → 明确 Err（工具 schema 要求 goal）
#[tokio::test]
async fn test_dispatch_tool_delegate_missing_goal() {
    let (_app, handle, _store_lock) = mock_app();
    let request = make_request(vec![tool_def("delegate_to_opencode", DangerLevel::Safe)]);
    let result = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "delegate_to_opencode",
        r#"{"task":"no goal field"}"#,
        "c1",
    )
    .await;
    let err = result.expect_err("缺 goal 应报错");
    assert!(err.contains("缺少 goal"), "err={err}");
}

/// 路由②：Forbidden 等级 → 拒绝执行
#[tokio::test]
async fn test_dispatch_tool_forbidden_route() {
    let (_app, handle, _store_lock) = mock_app();
    let request = make_request(vec![tool_def("evil_tool", DangerLevel::Forbidden)]);
    let result =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "evil_tool", "{}", "c1").await;
    let err = result.expect_err("Forbidden 工具必须被拒绝");
    assert!(err.contains("禁止执行"), "错误文案错误: {err}");
}

/// 路由③：Confirm 等级 + tools.confirmWrites=true + 无会话 grant →
/// request_user_approval 确认门；用户拒绝后不执行（fail-closed）
#[tokio::test]
async fn test_dispatch_tool_confirm_rejected() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let request = make_request(vec![tool_def("risky_tool", DangerLevel::Confirm)]);
    let runner = tokio::spawn({
        let handle = handle.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "risky_tool", "{}", "c1")
                .await
        }
    });

    // 等待前端收到确认请求 → 模拟用户拒绝
    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("应收到 ToolConfirmRequired 事件")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    // 普通 Confirm 工具仍可用「会话始终允许」（策略经 payload 下发，前端不硬编码）
    assert_eq!(
        parsed["sessionGrantable"].as_bool(),
        Some(true),
        "普通 Confirm 工具应可会话级 grant: {payload}"
    );
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("应含 tool_call_id")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tool_call_id, false)
        .await;

    let result = runner.await.expect("dispatch_tool task panicked");
    let err = result.expect_err("用户拒绝后必须返回 Err");
    assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
}

// ── 越界访问门（2026-09-18，第三层 1.6 判决 A）────────────────────────────
// 参照实现：Codex `require_escalated` 申报＋审批 / opencode `external_directory`（默认 ask）。
// 三家共同点：越界是**可批准**的，不是死路。

/// 越界门**不误伤区内访问**：确认模式下读工作区内文件仍**不弹窗**。
/// （`read` 是 Safe 级、历史上从不过确认门；本门只对越界生效——这是这条的回归锚。）
#[tokio::test]
async fn test_path_gate_in_workspace_no_popup() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.txt"), "hello").unwrap();
    let mut request = make_request(vec![tool_def("read", DangerLevel::Safe)]);
    request.workspace_path = tmp.path().to_string_lossy().to_string();

    let out = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "read",
        r#"{"path":"a.txt"}"#,
        "c1",
    )
    .await
    .expect("区内读取应成功");
    assert_eq!(out, "hello");
    assert!(
        rx.try_recv().is_err(),
        "区内路径不应触发越界门弹窗（门只对越界生效）"
    );
}

/// auto 模式（默认）：越界**直执行** + 留痕、不弹窗——「auto = 授权自主执行」。
/// 注意这是**有意的行为变化**（此前越界在 auto 下也是硬拒）：能力上并未新增
/// （bash/shell 本就可越界且无门），消掉的是「确认模式 = 死路」这一不一致。
#[tokio::test]
async fn test_path_gate_auto_mode_allows_outside_read() {
    let (_app, handle, _store_lock) = mock_app();
    // 刻意不 enable_confirm_writes → auto
    let ws = tempfile::tempdir().expect("ws");
    let outside = tempfile::tempdir().expect("outside");
    let f = outside.path().join("o.txt");
    std::fs::write(&f, "outside-content").unwrap();

    let mut request = make_request(vec![tool_def("read", DangerLevel::Safe)]);
    request.workspace_path = ws.path().to_string_lossy().to_string();
    let args = serde_json::json!({ "path": f.to_string_lossy() }).to_string();

    let out = dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "read", &args, "c1")
        .await
        .expect("auto 模式越界读取应放行");
    assert_eq!(out, "outside-content");
}

/// 确认模式 + 越界读：弹**一次**窗；批准 → 读取成功；
/// `sessionGrantable=false`（本门的批准只活到本次调用，弹窗不得给出死授权按钮）。
#[tokio::test]
async fn test_path_gate_confirm_approved_read() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let ws = tempfile::tempdir().expect("ws");
    let outside = tempfile::tempdir().expect("outside");
    let f = outside.path().join("o.txt");
    std::fs::write(&f, "outside-content").unwrap();

    let mut request = make_request(vec![tool_def("read", DangerLevel::Safe)]);
    request.workspace_path = ws.path().to_string_lossy().to_string();
    let args = serde_json::json!({ "path": f.to_string_lossy() }).to_string();

    let runner = tokio::spawn({
        let handle = handle.clone();
        let request = request.clone();
        let args = args.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "read", &args, "c1").await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("越界读取应弹确认窗")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    assert_eq!(
        parsed["toolCallId"].as_str().map(|_| true),
        Some(true),
        "payload 应含 toolCallId: {payload}"
    );
    assert_eq!(
        parsed["sessionGrantable"].as_bool(),
        Some(false),
        "越界门不得给出「会话始终允许」（死授权）: {payload}"
    );
    // 弹窗展示的是真实的工具名与参数（用户据此才可能同意）
    assert_eq!(parsed["name"].as_str(), Some("read"));
    let tcid = parsed["toolCallId"].as_str().unwrap().to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tcid, true)
        .await;

    let out = runner
        .await
        .expect("dispatch_tool task panicked")
        .expect("批准后应读取成功");
    assert_eq!(out, "outside-content");
}

/// 确认模式 + 越界写：拒绝 → Err，且**文件未被创建**（fail-closed）。
#[tokio::test]
async fn test_path_gate_confirm_denied_write_creates_nothing() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let ws = tempfile::tempdir().expect("ws");
    let outside = tempfile::tempdir().expect("outside");
    let f = outside.path().join("evil.txt");

    let mut request = make_request(vec![tool_def("write", DangerLevel::Confirm)]);
    request.workspace_path = ws.path().to_string_lossy().to_string();
    let args = serde_json::json!({ "path": f.to_string_lossy(), "content": "nope" }).to_string();

    let runner = tokio::spawn({
        let handle = handle.clone();
        let request = request.clone();
        let args = args.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "write", &args, "c1").await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("越界写应弹确认窗")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    let tcid = parsed["toolCallId"].as_str().unwrap().to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tcid, false)
        .await;

    let err = runner
        .await
        .expect("dispatch_tool task panicked")
        .expect_err("拒绝后必须返回 Err");
    assert!(
        err.contains("工作区之外"),
        "错误文案应说明越界被拒（且不含路径）: {err}"
    );
    assert!(
        !err.contains(&*f.to_string_lossy()),
        "错误不得泄漏路径: {err}"
    );
    assert!(!f.exists(), "拒绝后不得创建文件（fail-closed）");
}

/// 一次调用**只弹一次**：Confirm 级工具（`write`）越界时，越界门与工具自身的
/// 确认门**共用同一次弹窗**（`pre_approved` 抑制第二次）——批准一次即写成功。
#[tokio::test]
async fn test_path_gate_shares_single_popup_with_confirm_gate() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let ws = tempfile::tempdir().expect("ws");
    let outside = tempfile::tempdir().expect("outside");
    let f = outside.path().join("ok.txt");

    let mut request = make_request(vec![tool_def("write", DangerLevel::Confirm)]);
    request.workspace_path = ws.path().to_string_lossy().to_string();
    let args = serde_json::json!({ "path": f.to_string_lossy(), "content": "hi" }).to_string();

    let runner = tokio::spawn({
        let handle = handle.clone();
        let request = request.clone();
        let args = args.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "write", &args, "c1").await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("应弹确认窗")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    let tcid = parsed["toolCallId"].as_str().unwrap().to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tcid, true)
        .await;

    let out = runner
        .await
        .expect("dispatch_tool task panicked")
        .expect("批准一次即应写入成功");
    assert!(out.contains("写入成功"), "应报告写入成功: {out}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "hi");
    assert!(
        rx.try_recv().is_err(),
        "同一调用不得出现第二次弹窗（越界门与确认门共用一次批准）"
    );
}

/// 语义收敛（2026-09-12）：bash 的会话级 grant **不再**绕过确认门。
/// 会话级 grant 放行的是该会话内*任意* bash 命令（比用户点那一刻宽得多），
/// 命令类工具的唯一「不再询问」入口是逐条白名单「始终允许此命令」。
#[tokio::test]
async fn test_dispatch_bash_session_grant_does_not_bypass_confirm_gate() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);
    // 即便已存在覆盖 bash 的会话级 grant（"s-1" = make_request 的 session_id）
    handle
        .state::<crate::ai_chat::types::SessionGrants>()
        .add_grant("s-1", "bash")
        .await;

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
    let args = serde_json::json!({
        "command": "yeli-gate-probe --grant",
        "cwd": tmp.path(),
    })
    .to_string();
    let runner = tokio::spawn({
        let handle = handle.clone();
        let args = args.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("bash 有会话 grant 也必须弹窗（会话级 grant 对 bash 无效）")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    assert_eq!(
        parsed["sessionGrantable"].as_bool(),
        Some(false),
        "bash 不得声明可会话级 grant（弹窗也不渲染该按钮）: {payload}"
    );
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("含 toolCallId")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tool_call_id, false)
        .await;
    let err = runner
        .await
        .expect("dispatch_tool task panicked")
        .expect_err("拒绝后必须 Err");
    assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
}

/// 路由③'：auto 模式默认（tools.confirmWrites 未配置 → false）——
/// Confirm 级内置工具（bash，默认 Git Bash 后端；单程序白名单命令）不经确认门直接执行
#[tokio::test]
async fn test_dispatch_tool_confirm_auto_mode_direct_execute() {
    let (app, handle, _store_lock) = mock_app();
    let _ = app; // 无需监听确认事件
    handle.manage(std::sync::Arc::new(crate::exec_runtime::ExecRuntime::new()));

    let tmp = tempfile::tempdir().expect("tempdir created");
    let mut request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
    request.workspace_path = tmp.path().to_string_lossy().into_owned();
    let args = serde_json::json!({ "command": "node --version" }).to_string();
    let result =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
    let out = result.expect("auto 模式应直接执行 bash");
    assert!(out.contains('v'), "node --version 应输出版本, got: {out}");
}

/// 路由④：未注册工具（无 MCP 配置）→ 明确报错，不静默
#[tokio::test]
async fn test_dispatch_tool_unregistered_route() {
    let (_app, handle, _store_lock) = mock_app();
    let request = make_request(vec![tool_def("unknown_tool", DangerLevel::Safe)]);
    let result =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "unknown_tool", "{}", "c1")
            .await;
    let err = result.expect_err("未注册工具应报错");
    assert!(err.contains("找不到"), "错误文案错误: {err}");
}

// ---------- A3（L1-1b）：汇报型回合 dispatch_tool 收窄 ----------

/// 汇报型回合（HiddenReport/GoalCompletionReport）只放行 Safe 清单——
/// 禁用矩阵：todo（写操作无确认）、ask（幽灵弹窗）、delegate_to_*（递归委托）、
/// bash/write/edit/webfetch、mcp/vision/media_image、task 的写 action（create/update/stop）、
/// config 的 set、skill 的 install/remove、MCP 工具。
#[tokio::test]
async fn test_dispatch_tool_report_turn_rejects_unsafe_tools() {
    let (_app, handle, _store_lock) = mock_app();
    let blocked = [
        "todo",
        "ask",
        "im_send",
        "bash",
        "write",
        "edit",
        "webfetch",
        "mcp",
        "vision",
        "media_image",
        "delegate_to_opencode",
        "mcp:server:some_tool", // MCP 工具同样不放行
    ];
    for kind in [TurnKind::HiddenReport, TurnKind::GoalCompletionReport] {
        let mut request = make_request(vec![]);
        request.turn_kind = kind.clone();
        for tool in blocked {
            let result =
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, tool, "{}", "c1")
                    .await;
            let err = result.expect_err(&format!("{kind:?} + {tool} 必须被收窄拒绝"));
            assert!(
                err.contains("禁用"),
                "{kind:?} + {tool} 错误文案应含「禁用」: {err}"
            );
        }
    }
}

/// 汇报型回合按 action 收窄合并工具：写 action（task create/update/stop、config set、
/// skill install/remove）与缺省 action 被拒，错误文案点明可用的只读 action。
#[tokio::test]
async fn test_dispatch_tool_report_turn_narrows_merged_tools_by_action() {
    let (_app, handle, _store_lock) = mock_app();
    let blocked = [
        ("task", r#"{"action":"create","title":"x","exec":false}"#),
        (
            "task",
            r#"{"action":"update","task_id":"x","status":"completed"}"#,
        ),
        ("task", r#"{"action":"stop","task_id":"x"}"#),
        ("task", r#"{"action":"view","task_id":"x"}"#),
        ("task", "{}"),
        ("config", r#"{"action":"set","key":"theme","value":"x"}"#),
        ("skill", r#"{"action":"install","name":"x","content":"y"}"#),
        ("skill", r#"{"action":"remove","name":"x"}"#),
    ];
    for kind in [TurnKind::HiddenReport, TurnKind::GoalCompletionReport] {
        let mut request = make_request(vec![]);
        request.turn_kind = kind.clone();
        for (tool, args) in blocked {
            let err =
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, tool, args, "c1")
                    .await
                    .expect_err(&format!("{kind:?} + {tool} {args} 必须被收窄拒绝"));
            assert!(err.contains("禁用") && err.contains("只读 action"), "{err}");
        }
    }
}

/// 汇报型回合放行 Safe 工具：task action=list（只读、Safe）正常执行返回清单。
#[tokio::test]
async fn test_dispatch_tool_report_turn_allows_safe_tools() {
    let (_app, handle, _store_lock) = mock_app();
    for kind in [TurnKind::HiddenReport, TurnKind::GoalCompletionReport] {
        let mut request = make_request(vec![]);
        request.turn_kind = kind.clone();
        let result = dispatch_tool::<tauri::test::MockRuntime>(
            &handle,
            &request,
            "task",
            r#"{"action":"list"}"#,
            "c1",
        )
        .await;
        let out = result.unwrap_or_else(|e| panic!("{kind:?} 应放行只读 task list: {e}"));
        assert!(!out.is_empty(), "{kind:?} task list 输出不应为空: {out}");
        assert!(
            !out.contains("禁用"),
            "{kind:?} task list 不应被收窄: {out}"
        );
    }
}

/// Normal 回合不受收窄影响：todo list（Safe）照常执行；gate 对 Normal 不生效。
#[tokio::test]
async fn test_dispatch_tool_normal_turn_not_narrowed() {
    let (_app, handle, _store_lock) = mock_app();
    let request = make_request(vec![]);
    assert!(
        !is_report_turn_kind(&request.turn_kind),
        "make_request 默认 Normal"
    );
    let result = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "todo",
        r#"{"action":"list"}"#,
        "c1",
    )
    .await;
    let out = result.expect("Normal 回合 todo list 应正常执行");
    assert!(!out.is_empty(), "Normal 回合 todo list 输出不应为空: {out}");
}
