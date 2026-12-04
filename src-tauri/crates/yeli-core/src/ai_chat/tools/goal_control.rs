// L3 Agent 核心 — goal_control 工具（L2 GoalEngine）
// 职责: 控制目标的执行状态（恢复/暂停/跳过步骤/取消）——暂停恢复主通道，不依赖文本隐式判断
// 规则: R3.2.3 限制#34/#35（Safe 级：目标级操作，非破坏性，有用户意图背书）, R8.6.4 限制#73
// 设计见 docs/SESSIONLOOP_L2_GOALENGINE_DESIGN.md §5 goal_control。
//
// 放行矩阵（stream.rs filter_builtin_tools_for_turn + tool_loop dispatch 收窄）：
// - Normal / GoalStep 放行；HiddenReport / GoalCompletionReport 禁用（goal_control 不在
//   TOOL_CATALOG 的 report_safe 清单 → dispatch_tool 层自动拦截）。
// - self-控制防护（§5 硬规则）：GoalStep 回合内禁自行 pause/cancel/skip 当前目标——
//   自我暂停/取消打断推进，自我 skip 让后续步骤基于不完整前置结果运行，三者均禁止
//   （跳过仅限用户显式指示）。pause/cancel 时 reason 必填（记录与汇报用）。
//
// 2026-08-27 大爆炸重构: SessionLoopState 全局 goal 引擎 → 线程会话引擎；
// 工具侧仅解析参数 + 提交 RuntimeState::try_goal_control（self-控制防护在
// RuntimeState 内按持有线程的引擎判定）。

use serde_json::Value;
use tauri::Manager;

use crate::ai_chat::types::TurnKind;
use crate::runtime::app_server::RuntimeState;
use crate::session_loop::commands::try_goal_control;
use crate::session_loop::goal_engine::{GoalControlAction, GoalControlRequest};

/// goal_control 工具执行入口（execute_builtin_tool 路由；Safe 级）。
/// `turn_kind` = 当前回合类型（self-控制防护判定）。
pub(crate) async fn execute_goal_control<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    session_id: &str,
    turn_kind: &TurnKind,
) -> Result<String, String> {
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
    let action_str = v
        .get("action")
        .and_then(|a| a.as_str())
        .ok_or_else(|| "缺少 action 参数".to_string())?;
    let action = GoalControlAction::parse(action_str).ok_or_else(|| {
        format!("无效 action: {action_str}（允许 resume/pause/skip_step/cancel）")
    })?;
    let goal_id = v
        .get("goal_id")
        .and_then(|g| g.as_str())
        .ok_or_else(|| "缺少 goal_id 参数".to_string())?
        .to_string();
    let step_id = v.get("step_id").and_then(|s| s.as_str()).map(String::from);
    let reason = v.get("reason").and_then(|s| s.as_str()).map(String::from);

    // 目标操作是状态变更——经 Op::Goal(Control) 提交线程 submission_loop 串行处理
    // （self-控制防护在 RuntimeState::try_goal_control 内按持有线程引擎判定）。
    let state = app
        .try_state::<RuntimeState>()
        .ok_or_else(|| "RuntimeState 未初始化".to_string())?;
    let req = GoalControlRequest {
        session_id: session_id.to_string(),
        turn_kind: turn_kind.clone(),
        action,
        goal_id,
        step_id,
        reason,
    };
    try_goal_control(state.inner(), app, req).await?;

    let ack = match action {
        GoalControlAction::Resume => "已提交目标恢复请求",
        GoalControlAction::Pause => "已提交目标暂停请求",
        GoalControlAction::SkipStep => "已提交跳过当前步骤请求",
        GoalControlAction::Cancel => "已提交目标取消请求",
    };
    Ok(ack.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::Manager;

    use crate::runtime::app_server::RuntimeState;
    use crate::session_loop::goal_engine::GoalStatus;

    fn step_item() -> crate::ai_chat::tools::todo::TodoItem {
        // 委托 todo 模块的测试构造辅助：TodoItem 加字段不在各测试文件跟涨字面量
        crate::ai_chat::tools::todo::test_todo_item(
            uuid::Uuid::new_v4().to_string(),
            "步骤".into(),
            0,
        )
    }

    /// 目标持有线程的 RuntimeState + 运行中目标（MockRuntime + tempdir store）。
    /// 返回 (app, handle)。目标经线程内 goal_engine 直建（g1/Running）——
    /// 对齐旧 actor 侧测试的确定性: goal_confirm Op 路径会触发非流式拆解，
    /// 无 LLM 环境下 DecompositionFailed 回传与 confirm_steps 存在通道次序
    /// 竞态（目标可能被作废），直建绕开该竞态。
    async fn mock_runtime_with_running_goal() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
    ) {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        let dir = std::env::temp_dir().join(format!("yeli-goalctl-{}", uuid::Uuid::new_v4()));
        let rt = RuntimeState::init_with_root(&handle, dir)
            .await
            .expect("runtime init");
        handle.manage(rt);
        let thread = handle
            .state::<RuntimeState>()
            .inner()
            .ensure_thread_for_session(&handle, "s1")
            .await
            .expect("thread");
        {
            let mut ge = thread.session().goal_engine.lock().await;
            ge.confirm_goal("g1", "s1", "目标", "描述", vec![]);
            ge.confirm_steps("g1", Some(vec![step_item()]), true)
                .expect("confirm");
            assert_eq!(ge.active.as_ref().unwrap().status, GoalStatus::Running);
        }
        (app, handle)
    }

    /// self-控制防护：GoalStep 回合内禁自行 pause/cancel/skip 当前目标。
    #[tokio::test]
    async fn test_goal_control_self_pause_blocked_in_goal_step() {
        let (_app, handle) = mock_runtime_with_running_goal().await;
        let err = execute_goal_control::<tauri::test::MockRuntime>(
            &handle,
            r#"{"action":"pause","goal_id":"g1"}"#,
            "s1",
            &TurnKind::GoalStep,
        )
        .await
        .unwrap_err();
        assert!(err.contains("self-控制"), "err={err}");
    }

    /// 无效 action 拒绝（参数层，无需线程）。
    #[tokio::test]
    async fn test_goal_control_invalid_action_rejected() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        let err = execute_goal_control::<tauri::test::MockRuntime>(
            &handle,
            r#"{"action":"explode","goal_id":"g1"}"#,
            "s1",
            &TurnKind::Normal,
        )
        .await
        .unwrap_err();
        assert!(err.contains("无效 action"), "err={err}");
    }

    /// RuntimeState 未管理 → 明确错误（不 panic）。
    #[tokio::test]
    async fn test_goal_control_missing_runtime_state() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        let err = execute_goal_control::<tauri::test::MockRuntime>(
            &handle,
            r#"{"action":"pause","goal_id":"g1"}"#,
            "s1",
            &TurnKind::Normal,
        )
        .await
        .unwrap_err();
        assert!(err.contains("RuntimeState"), "err={err}");
    }
}
