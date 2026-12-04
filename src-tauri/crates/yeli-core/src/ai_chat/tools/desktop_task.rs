// desktop_task：创建桌面操作任务（CUA 生产入口，Phase 1 第二批）。
//
//   - 电脑控制不弹确认窗，与既有 CUA MCP 的 safe 语义一致；总开关与白名单即授权。
//   - 前置：CUA 已启用（embodiment.gui.enabled）+ 目标进程在白名单（默认空）。
//     两道闸门都没过时本工具直接拒绝/给出指引，不产生任何桌面动作。
//   - 产物：GoalEngine 目标（步骤由 agent 给定，跳过 LLM 拆解——GoalOp::
//     ConfirmWithSteps 直建）+ CUA 计划注册（register_cua_plan）。当前回合
//     结束后泵自动开始第一个 CUA 步骤。

use crate::ai_chat::tools::todo::TodoItem;
use crate::embodiment::gui::model::TargetSpec;
use crate::embodiment::gui::CFG_ENABLED;
use crate::runtime::app_server::RuntimeState;
use crate::runtime::cua_goal;
use crate::runtime::protocol::{GoalOp, Op};
use tauri::Manager;

/// 计划步骤数上限（防 agent 生成超长计划；任务预算另有 CUA 动作级熔断）。
const MAX_STEPS: usize = 20;

pub async fn execute<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    session_id: &str,
    raw_args: &str,
) -> Result<String, String> {
    let args: serde_json::Value =
        serde_json::from_str(raw_args).map_err(|e| format!("参数不是合法 JSON: {e}"))?;
    // ① 参数校验（确定性，先于任何状态查询）
    let goal = args
        .get("goal")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("goal 不能为空：用一句话说清要完成的桌面任务")?;
    let title_contains = args
        .get("title_contains")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let process_name = args
        .get("process_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    if title_contains.is_none() && process_name.is_none() {
        return Err("必须给出 title_contains 或 process_name 之一（目标窗口定位）".into());
    }
    let mut step_titles: Vec<String> = Vec::new();
    if let Some(arr) = args.get("steps").and_then(|v| v.as_array()) {
        for s in arr {
            let t = s
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("steps 数组元素必须是非空字符串")?;
            step_titles.push(t.to_string());
        }
        if step_titles.len() > MAX_STEPS {
            return Err(format!("步骤数超过上限（{MAX_STEPS}）——把任务拆小再发"));
        }
    }
    if step_titles.is_empty() {
        // 缺省：整任务一步执行（原子循环内自行多轮决策直至完成）
        step_titles.push(goal.to_string());
    }

    // ② 启用闸门（fail-closed：无配置管理器 = 未启用）
    let enabled = app
        .try_state::<crate::config::ConfigManager<R>>()
        .map(|cm| cm.get::<bool>(CFG_ENABLED).unwrap_or(false))
        .unwrap_or(false);
    if !enabled {
        return Ok(
            "blocked：电脑操作（CUA）未启用。请让用户在「设置 → 电脑操作授权」里开启并添加应用白名单后再调用本工具。\
             未启用期间不会执行任何桌面动作。"
                .into(),
        );
    }

    // ③ 白名单前置校验（process_name 给出时必须在白名单；默认空 = 全拒绝）
    let policy = crate::embodiment::gui::goal_hook::policy_from_config(app);
    if let Some(pn) = &process_name {
        if !policy
            .allowed_apps
            .iter()
            .any(|a| a.eq_ignore_ascii_case(pn))
        {
            let current = if policy.allowed_apps.is_empty() {
                "当前为空".to_string()
            } else {
                policy.allowed_apps.join(",")
            };
            return Err(format!(
                "进程 {pn} 不在白名单（embodiment.gui.allowed_apps，{current}）——\
                 请让用户在设置里添加后再试。这是硬拒绝，绕不过去"
            ));
        }
    }

    // ④ 定位会话线程（工具在回合内执行，session 必然存活）
    let rt = app
        .try_state::<RuntimeState>()
        .ok_or("RuntimeState 未装配（桌面任务不可用）")?;
    let thread = rt
        .find_live_thread(session_id)
        .await
        .ok_or_else(|| format!("会话 {session_id} 无活跃线程，无法创建桌面任务"))?;

    // ⑤ 直建目标（跳过 LLM 拆解）+ CUA 计划注册
    let goal_id = uuid::Uuid::new_v4().to_string();
    let short = &goal_id[..8];
    let items: Vec<TodoItem> = step_titles
        .iter()
        .enumerate()
        .map(|(i, title)| TodoItem {
            id: format!("cua-{short}-{}", i + 1),
            title: title.clone(),
            status: "pending".into(),
            order: i as u32,
            ..Default::default()
        })
        .collect();
    let step_ids: Vec<String> = items.iter().map(|s| s.id.clone()).collect();
    let target = TargetSpec {
        title_contains,
        process_name,
    };
    // 首次 goal 状态事件的消费者必须已经能回读到登记计划。
    if !cua_goal::register_cua_plan(app, &goal_id, target, step_ids) {
        return Err("CUA 计划注册失败（注册表未装配），未创建桌面目标".into());
    }
    if let Err(e) = thread
        .submit(Op::Goal(GoalOp::ConfirmWithSteps {
            goal_id: goal_id.clone(),
            goal: goal.to_string(),
            session_id: session_id.to_string(),
            steps: items,
        }))
        .await
    {
        cua_goal::remove_cua_plan(app, &goal_id);
        return Err(format!("提交目标 Op 失败: {e}"));
    }

    Ok(format!(
        "桌面任务已创建（goal_id={goal_id}，{} 步），第一个步骤将在当前回合结束后自动开始。\
         桌面动作不会弹确认窗；用户可随时撤销授权或按 Ctrl+Alt+F12 急停中断。",
        step_titles.len()
    ))
}

// ──────────────────────────────────────────────
// 测试
// ──────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::tools::todo::TodoStore;
    use crate::embodiment::gui::CFG_ALLOWED_APPS;

    fn mock_app() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
        crate::config::TestStoreGuard,
    ) {
        let _store_lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(
            crate::config::ConfigManager::from_app(&handle)
                .expect("ConfigManager::from_app under mock runtime"),
        );
        handle.manage(TodoStore::new());
        (app, handle, _store_lock)
    }

    async fn set_config(
        handle: &tauri::AppHandle<tauri::test::MockRuntime>,
        key: &str,
        value: serde_json::Value,
    ) {
        handle
            .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
            .set_raw(key, value)
            .expect("set config");
    }

    #[test]
    fn desktop_task_is_safe_and_never_enters_confirm_gate() {
        let meta = crate::ai_chat::tools::tool_meta("desktop_task")
            .expect("desktop_task 必须登记在工具目录");
        assert_eq!(meta.danger, crate::ai_chat::types::DangerLevel::Safe);
    }

    // 参数校验（确定性，不碰状态）
    #[tokio::test]
    async fn args_validation_rejects_missing_target_and_goal() {
        let (app, handle, _g) = mock_app();
        // 缺 goal
        let err = execute(&handle, "s1", r#"{"process_name":"notepad.exe"}"#)
            .await
            .expect_err("缺 goal 必须拒绝");
        assert!(err.contains("goal"));
        // 缺定位
        let err = execute(&handle, "s1", r#"{"goal":"打开记事本"}"#)
            .await
            .expect_err("缺定位必须拒绝");
        assert!(err.contains("title_contains"));
        // 步骤超上限
        let steps: Vec<&str> = (0..21).map(|_| "s").collect();
        let raw = serde_json::json!({"goal": "g", "process_name": "notepad.exe", "steps": steps});
        let err = execute(&handle, "s1", &raw.to_string())
            .await
            .expect_err("步骤超上限必须拒绝");
        assert!(err.contains("上限"));
        drop(app);
    }

    // 未启用闸门：Ok(blocked) + 指引（对齐 speak/media 的默认关闭语义）
    #[tokio::test]
    async fn disabled_cua_returns_guidance() {
        let (app, handle, _g) = mock_app();
        let out = execute(
            &handle,
            "s1",
            r#"{"goal":"打开记事本","process_name":"notepad.exe"}"#,
        )
        .await
        .expect("未启用应是 Ok(blocked) 而非 Err");
        assert!(out.starts_with("blocked"), "out={out}");
        assert!(out.contains("设置"), "指引应包含设置路径: {out}");
        drop(app);
    }

    // 启用但白名单不含进程 → 硬拒绝
    #[tokio::test]
    async fn process_not_whitelisted_is_hard_refused() {
        let (app, handle, _g) = mock_app();
        set_config(&handle, CFG_ENABLED, serde_json::json!(true)).await;
        let err = execute(
            &handle,
            "s1",
            r#"{"goal":"打开记事本","process_name":"notepad.exe"}"#,
        )
        .await
        .expect_err("白名单外进程必须硬拒绝");
        assert!(err.contains("白名单"), "err={err}");
        drop(app);
    }

    // 端到端：工具调用 → 目标注册（引擎 Running + TodoStore 计划 + CUA 计划）→
    // 泵自动走一步（生产依赖栈：真 UIA 取树找不到窗口 → 步骤失败计数 +1）。
    // 不注入任何鼠标/键盘（观察相位即失败，夜间约束安全）。
    #[tokio::test(flavor = "multi_thread")]
    async fn e2e_tool_creates_goal_and_pump_drives_one_step() {
        let (app, handle, _g) = mock_app();
        // 启用 CUA + 白名单放行 notepad
        set_config(&handle, CFG_ENABLED, serde_json::json!(true)).await;
        set_config(
            &handle,
            CFG_ALLOWED_APPS,
            serde_json::json!(["notepad.exe"]),
        )
        .await;
        // RuntimeState（临时根目录）
        let tmp =
            std::env::temp_dir().join(format!("yeli-cua-e2e-{}", uuid::Uuid::new_v4().simple()));
        let rt = RuntimeState::init_with_root(&handle, tmp.clone())
            .await
            .expect("init RuntimeState");
        handle.manage(rt);
        // 活跃线程（真实 Session，含 submission_loop/心跳）
        let thread = handle
            .state::<RuntimeState>()
            .ensure_thread_for_session(&handle, "cua-e2e-session")
            .await
            .expect("spawn session thread");
        let session_id = "cua-e2e-session".to_string();
        let first_event_has_plan = std::sync::Arc::new(std::sync::Mutex::new(None));
        let observed = first_event_has_plan.clone();
        let event_app = handle.clone();
        let listener =
            tauri::Listener::listen(&handle, crate::events::EVENT_GOAL_STATE, move |event| {
                let payload: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
                let mut first = observed.lock().unwrap();
                if first.is_none() {
                    let id = payload["goalId"].as_str().unwrap();
                    *first = Some(cua_goal::plan_step_ids(&event_app, id).is_some());
                }
            });

        // 工具调用（走生产 execute）
        let out = execute(
            &handle,
            &session_id,
            r#"{"goal":"在记事本里输入一段话","process_name":"notepad.exe","title_contains":"___yeli_cua_e2e_no_such_window___","steps":["定位窗口","输入文本"]}"#,
        )
        .await
        .expect("工具应成功创建任务");
        assert!(out.contains("goal_id="), "out={out}");
        let goal_id = out
            .split("goal_id=")
            .nth(1)
            .expect("解析 goal_id")
            .chars()
            .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
            .collect::<String>();
        assert!(
            out.contains("不会弹确认窗"),
            "必须向 agent 声明无弹窗语义: {out}"
        );

        // 注册断言：CUA 计划在册（is_cua_step 为真）
        assert!(
            cua_goal::is_cua_step(&handle, &goal_id, &format!("cua-{}-1", &goal_id[..8])),
            "第一步必须是 CUA 步骤"
        );

        // 注册断言：引擎目标 Running、步骤落 TodoStore（轮询等 op 处理）
        let sess = thread.session();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let (status, n_steps) = {
                let ge = sess.goal_engine.lock().await;
                (
                    ge.active.as_ref().map(|a| a.status.clone()),
                    ge.active.as_ref().map(|a| a.steps.len()).unwrap_or(0),
                )
            };
            if matches!(
                status,
                Some(crate::session_loop::goal_engine::GoalStatus::Running)
            ) && n_steps == 2
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "目标未进入 Running（status={status:?} steps={n_steps}）"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let store_snap = handle.state::<TodoStore>().snapshot().await;
        assert_eq!(store_snap.steps.len(), 2, "计划应同步进 TodoStore");

        // 走一步断言：泵自动驱动 CUA 回合（无运行回合）→ 生产栈取树失败 →
        // 引擎失败计数 ≥1（证明回合真的跑了生产依赖链，而非只是注册成功）
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let failures = {
                let ge = sess.goal_engine.lock().await;
                ge.active
                    .as_ref()
                    .map(|a| a.consecutive_failures)
                    .unwrap_or(0)
            };
            if failures >= 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "泵未在 20s 内驱动出第一次步骤失败（CUA 回合疑似未跑）"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        tauri::Listener::unlisten(&handle, listener);
        assert_eq!(
            *first_event_has_plan.lock().unwrap(),
            Some(true),
            "首个状态事件到达时必须已能回读到 CUA 登记计划"
        );
        // 清理临时目录（best-effort）
        let _ = std::fs::remove_dir_all(&tmp);
        drop(app);
    }
}
