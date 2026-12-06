//! 聊天式全工具巡检（2026-08-28）— 模拟 agent 在聊天回合中调用全部内置工具。
//!
//! 设计：不经过真实 LLM（非确定、慢、花钱），而是走聊天工具分发的**同一入口**
//! `execute_builtin_tool`（tool_loop::dispatch_tool 调用的就是这个函数），
//! pre_approved=true 模拟「用户已确认」，TurnKind::Normal 模拟普通聊天回合。
//! 每个 TOOL_CATALOG 内置工具至少被一组真实参数驱动一次并断言结果——
//! 新增工具若未进巡检会被 `sweep_covers_full_catalog` 锚定测试拦下。
//!
//! 环境依赖分级：
//! - 本地确定性（默认跑）：fs/bash/shell/todo/task/config/mcp/skill/vision/多模态/降级路径
//! - 真实网络（#[ignore]，`cargo test -- --ignored` 或 runner 脚本 opt-in）：websearch/webfetch
//! - 回忆工具（memory）走专属执行通道（非 builtin 分发），不在本巡检范围。
//!
//! 复用 feature_verify.rs 的带 identifier mock app 模式（app_data_dir 隔离 + 自动清理）。

use tauri::test::MockRuntime;
use tauri::{AppHandle, Manager};

use super::execute_builtin_tool;
use crate::ai_chat::types::TurnKind;

const SESSION: &str = "sweep_test_session";

/// 带 identifier + 全套生产 state 的 mock app（镜像 lib.rs 装配，仅含工具所需子集）
pub(super) fn sweep_app(identifier: &str) -> (tauri::App<MockRuntime>, AppHandle<MockRuntime>) {
    let ctx = tauri::Context::new(
        tauri::Config {
            schema: None,
            product_name: Default::default(),
            main_binary_name: Default::default(),
            version: Default::default(),
            identifier: identifier.to_string(),
            app: tauri::utils::config::AppConfig {
                with_global_tauri: false,
                windows: Vec::new(),
                security: Default::default(),
                tray_icon: None,
                macos_private_api: false,
                enable_gtk_app_id: false,
            },
            bundle: Default::default(),
            build: Default::default(),
            plugins: Default::default(),
        },
        Box::new(tauri::test::noop_assets()),
        None,
        None,
        tauri::PackageInfo {
            name: "tool-sweep".into(),
            version: "0.1.0".parse().unwrap(),
            authors: "yeli",
            description: "tool sweep",
            crate_name: "yeli",
        },
        tauri::Pattern::Brownfield,
        tauri::ipc::RuntimeAuthority::new(
            Default::default(),
            tauri::utils::acl::resolved::Resolved::default(),
        ),
        None,
    );
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(ctx)
        .expect("mock app build failed");
    let handle = app.handle().clone();
    // mock app 不跑 setup —— 数据目录需手动创建（生产由启动装配创建）
    if let Ok(dir) = handle.path().app_data_dir() {
        let _ = std::fs::create_dir_all(&dir);
    }
    // ── 镜像 lib.rs 的 state 装配（工具分发路径实际消费的子集）──
    handle.manage(crate::config::ConfigManager::from_app(&handle).expect("ConfigManager 构建失败"));
    handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
    handle.manage(crate::orchestrator::process_manager::ProcessManager::new());
    handle.manage(crate::ai_chat::types::DelegationWaiters::new());
    handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
    handle.manage(crate::ai_chat::types::ImSendWaiters::new());
    handle.manage(crate::ai_chat::types::SessionGrants::new());
    handle.manage(crate::ai_chat::types::ToolResultCache::new());
    handle.manage(crate::config::McpToolCache::new());
    handle.manage(std::sync::Arc::new(crate::exec_runtime::ExecRuntime::new()));
    handle.manage(crate::session_loop::types::TurnTimerRegistry::default());
    handle.manage(crate::session_loop::types::TurnCancelRegistry::default());
    (app, handle)
}

/// 清理测试数据目录（幂等）
pub(super) fn cleanup(handle: &AppHandle<MockRuntime>) {
    if let Ok(dir) = handle.path().app_data_dir() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 模拟聊天回合中的工具调用：与 tool_loop::dispatch_tool 同一入口、
/// pre_approved=true（Confirm 门视为已批准）、Normal 回合类型。
pub(super) async fn call(
    app: &AppHandle<MockRuntime>,
    name: &str,
    args: &str,
    workspace: &str,
) -> Result<String, String> {
    execute_builtin_tool(
        app,
        name,
        args,
        SESSION,
        workspace,
        true,
        &crate::ai_chat::tools::path_gate::PathGrant::none(),
        &TurnKind::Normal,
        None,
    )
    .await
}

// ── 1. 文件系统组：write → read → edit → grep → glob ─────────────────────────

#[tokio::test]
async fn sweep_fs_tools_roundtrip() {
    let (_app, app) = sweep_app("com.yeli.sweep.fs");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    // write：相对路径落在 workspace
    let r = call(
        &app,
        "write",
        r#"{"path":"a.txt","content":"hello sweep\nsweep line2"}"#,
        &ws_path,
    )
    .await
    .expect("write 应成功");
    assert!(r.contains("写入"), "write 返回应说明写入: {r}");

    // read：读回内容
    let r = call(&app, "read", r#"{"path":"a.txt"}"#, &ws_path)
        .await
        .expect("read 应成功");
    assert!(r.contains("hello sweep"), "read 应含写入内容: {r}");

    // edit：唯一替换
    let r = call(
        &app,
        "edit",
        r#"{"path":"a.txt","old_string":"hello sweep","new_string":"hello edited"}"#,
        &ws_path,
    )
    .await
    .expect("edit 应成功");
    assert!(r.contains("edited") || r.contains("替换"), "edit 返回: {r}");
    let r = call(&app, "read", r#"{"path":"a.txt"}"#, &ws_path)
        .await
        .unwrap();
    assert!(r.contains("hello edited"), "edit 后内容应更新: {r}");

    // grep：正则命中
    let r = call(&app, "grep", r#"{"pattern":"edited","path":"."}"#, &ws_path)
        .await
        .expect("grep 应成功");
    assert!(r.contains("a.txt"), "grep 应命中 a.txt: {r}");

    // glob：文件名匹配
    let r = call(&app, "glob", r#"{"pattern":"*.txt"}"#, &ws_path)
        .await
        .expect("glob 应成功");
    assert!(r.contains("a.txt"), "glob 应匹配 a.txt: {r}");

    cleanup(&app);
}

// ── 2. 命令行工具组：bash(Git Bash) / shell(PowerShell) 互斥 + exec_job ──────────

/// 把巡检 app 的命令行后端切到指定值（`exec.backend` 配置键，设置页同源）。
fn set_exec_backend(app: &AppHandle<MockRuntime>, value: &str) {
    app.state::<crate::config::ConfigManager<MockRuntime>>()
        .set("exec.backend", value)
        .expect("写 exec.backend");
}

#[tokio::test]
async fn sweep_exec_tools_family() {
    let (_app, app) = sweep_app("com.yeli.sweep.shell");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    // 默认后端 git-bash → bash：完整 Git Bash 语法（管道 / && / 重定向）
    let r = call(
        &app,
        "bash",
        r#"{"command":"echo sweep_ok | tr a-z A-Z && git --version"}"#,
        &ws_path,
    )
    .await
    .expect("bash 管道 + git --version 应成功");
    assert!(
        r.contains("SWEEP_OK") && r.contains("git version"),
        "bash 输出: {r}"
    );
    assert!(r.contains("exit_code: 0"), "{r}");

    // 互斥：git-bash 后端下调用 shell → 明确提示改用 bash（不错跑）
    let e = call(&app, "shell", r#"{"command":"echo hi"}"#, &ws_path)
        .await
        .expect_err("git-bash 后端下 shell 不可用");
    assert!(e.contains("`bash`") && e.contains("git-bash"), "{e}");

    // exec_job：list 可成功；未知 task_id 的 output / kill → 干净报错（不 panic）
    let r = call(&app, "exec_job", r#"{"action":"list"}"#, &ws_path)
        .await
        .expect("exec_job list 应成功");
    assert!(!r.is_empty(), "exec_job list 应有输出: {r}");
    for action in ["output", "kill"] {
        let args = format!(r#"{{"action":"{action}","task_id":"no_such_task"}}"#);
        let e = call(&app, "exec_job", &args, &ws_path)
            .await
            .expect_err("未知 task_id 应报错");
        assert!(e.contains("no_such_task"), "{action} 报错应可定位: {e}");
    }
    let e = call(&app, "exec_job", r#"{"action":"output"}"#, &ws_path)
        .await
        .expect_err("缺 task_id 应报错");
    assert!(e.contains("task_id"), "{e}");

    // 切到 powershell 后端：shell 可用、bash 被拒
    set_exec_backend(&app, "powershell");
    let r = call(
        &app,
        "shell",
        r#"{"command":"Write-Output shell_sweep_ok","timeout_secs":60}"#,
        &ws_path,
    )
    .await
    .expect("powershell 后端下 shell 应成功");
    assert!(r.contains("shell_sweep_ok"), "shell 应回显输出: {r}");
    let e = call(&app, "bash", r#"{"command":"echo hi"}"#, &ws_path)
        .await
        .expect_err("powershell 后端下 bash 不可用");
    assert!(e.contains("`shell`") && e.contains("powershell"), "{e}");
    cleanup(&app);
}

// ── 3. todo 组：会话清单全生命周期（计划步骤由 goal 引擎投影，task 组覆盖其读写）────

#[tokio::test]
async fn sweep_todo_lifecycle() {
    let (_app, app) = sweep_app("com.yeli.sweep.todo");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    // todo add → list 汇总行 → complete
    call(
        &app,
        "todo",
        r#"{"action":"add","items":[{"title":"巡检待办A"}]}"#,
        &ws_path,
    )
    .await
    .expect("todo add 应成功");
    let r = call(&app, "todo", r#"{"action":"list"}"#, &ws_path)
        .await
        .expect("todo list 应成功");
    assert!(r.contains("汇总"), "todo list 首行应为汇总: {r}");
    assert!(r.contains("巡检待办A"), "todo list 应含新条目: {r}");
    call(
        &app,
        "todo",
        r#"{"action":"complete","items":[{"title":"巡检待办A"}]}"#,
        &ws_path,
    )
    .await
    .expect("todo complete 应成功");

    cleanup(&app);
}

// ── 4. 任务组：task(create exec=false 离线) → list/get/update/output/view/wait/stop ─

#[tokio::test]
async fn sweep_task_lifecycle_offline() {
    let (_app, app) = sweep_app("com.yeli.sweep.task");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    // create exec=false：仅登记 pending（不 spawn 子代理，测试离线确定性）
    // 返回 JSON {"task_id": "<uuid>", "status": "pending"}——直接解析
    let r = call(
        &app,
        "task",
        r#"{"action":"create","title":"巡检任务X","goal":"离线验证","exec":false}"#,
        &ws_path,
    )
    .await
    .expect("task create(exec=false) 应成功");
    let created: serde_json::Value = serde_json::from_str(&r).expect("task create 应返回 JSON");
    let task_id = created["task_id"]
        .as_str()
        .expect("task_id 字段")
        .to_string();

    // list：统一清单可见
    let r = call(&app, "task", r#"{"action":"list"}"#, &ws_path)
        .await
        .expect("task list 应成功");
    assert!(r.contains("巡检任务X"), "task list 应含新任务: {r}");

    // get：按完整 id 查
    let r = call(
        &app,
        "task",
        &serde_json::json!({"action": "get", "task_id": task_id}).to_string(),
        &ws_path,
    )
    .await
    .expect("task get 应成功");
    assert!(
        r.contains("巡检任务X") || r.contains("pending"),
        "task get 状态: {r}"
    );

    // update：标记完成
    let r = call(
        &app,
        "task",
        &serde_json::json!({"action": "update", "task_id": task_id, "status": "completed"})
            .to_string(),
        &ws_path,
    )
    .await
    .expect("task update 应成功");
    assert!(!r.is_empty(), "task update 应有输出: {r}");

    let r = call(
        &app,
        "task",
        &serde_json::json!({"action": "output", "task_id": task_id}).to_string(),
        &ws_path,
    )
    .await
    .expect("task output 应成功");
    assert!(!r.is_empty(), "task output 应有输出: {r}");

    // view：无委托会话档案 → 明确报错（普通对话回合才允许走到这一步）
    let unavailable = call(
        &app,
        "task",
        &serde_json::json!({"action": "view", "task_id": task_id}).to_string(),
        &ws_path,
    )
    .await;
    assert!(unavailable.unwrap_err().contains("委托会话档案不存在"));

    // wait：等待已完成任务应立即返回
    let r = call(
        &app,
        "task",
        &serde_json::json!({"action": "wait", "task_ids": [task_id], "timeout_secs": 5, "mode": "all"})
            .to_string(),
        &ws_path,
    )
    .await
    .expect("task wait 对已完成任务应立即返回");
    assert!(
        r.contains("完成") || r.contains("completed"),
        "task wait 结果: {r}"
    );

    // stop：登记第二个任务并停止
    let r = call(
        &app,
        "task",
        r#"{"action":"create","title":"巡检任务Y","exec":false}"#,
        &ws_path,
    )
    .await
    .expect("第二个 task create 应成功");
    let created_y: serde_json::Value = serde_json::from_str(&r).expect("task create 应返回 JSON");
    let id_y = created_y["task_id"]
        .as_str()
        .expect("task_id 字段")
        .to_string();
    let _ = call(
        &app,
        "task",
        &serde_json::json!({"action": "stop", "task_id": id_y}).to_string(),
        &ws_path,
    )
    .await
    .expect("task stop 应成功");

    // 缺省 / 未知 action：统一报错并列出允许值
    let err = call(&app, "task", "{}", &ws_path).await.unwrap_err();
    assert!(err.contains("action"), "缺 action 应报错: {err}");
    cleanup(&app);
}

// ── 5. 配置 / MCP / 技能组：config(get/set) + mcp(list/doc) + skill(install/load/remove) ───

#[tokio::test]
async fn sweep_config_and_skill_tools() {
    let (_app, app) = sweep_app("com.yeli.sweep.config");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    // config get 无 key → 可配置项目录
    let r = call(&app, "config", r#"{"action":"get"}"#, &ws_path)
        .await
        .expect("config get 目录应成功");
    assert!(
        r.contains("theme") || r.contains("workspace"),
        "目录应含常见 key: {r}"
    );

    // config set theme → 持久化（theme 可逆，无副作用）
    let original = call(
        &app,
        "config",
        r#"{"action":"get","key":"theme"}"#,
        &ws_path,
    )
    .await
    .ok();
    let r = call(
        &app,
        "config",
        r#"{"action":"set","key":"theme","value":"sweep_theme"}"#,
        &ws_path,
    )
    .await
    .expect("config set theme 应成功");
    assert!(!r.is_empty(), "config set 应有输出: {r}");
    // 恢复原值（避免影响同 identifier 的后续运行；目录隔离下主要防串扰断言）
    if let Some(orig) = original.filter(|s| !s.trim().is_empty() && !s.contains("null")) {
        let _ = call(
            &app,
            "config",
            &serde_json::json!({"action":"set","key":"theme","value":orig.trim()}).to_string(),
            &ws_path,
        )
        .await;
    }
    // 缺省 action 报错
    assert!(call(&app, "config", "{}", &ws_path).await.is_err());

    // mcp list
    let r = call(&app, "mcp", r#"{"action":"list"}"#, &ws_path)
        .await
        .expect("mcp list 应成功");
    assert!(!r.is_empty(), "mcp list 应有输出: {r}");

    // mcp doc：sweep 环境无 MCP 服务器 → 确定性错误路径（真拉全文的 node 集成
    // 测试在 mcp_tool.rs，那边才有可控 server 替身）
    let err = call(
        &app,
        "mcp",
        r#"{"action":"doc","server":"none","tool":"x"}"#,
        &ws_path,
    )
    .await
    .expect_err("无 MCP 服务器时 mcp doc 应报错");
    assert!(
        err.contains("当前无 MCP 服务器"),
        "mcp doc 错误信息应可指导排查: {err}"
    );

    // skill install → list/load → remove 全链路
    let content = "---\nname: sweep-skill\ndescription: 巡检临时技能\n---\n# 巡检技能\n这是工具巡检安装的临时技能。";
    let r = call(
        &app,
        "skill",
        &serde_json::json!({"action":"install","name":"sweep_skill","content":content}).to_string(),
        &ws_path,
    )
    .await
    .expect("skill install 应成功");
    assert!(!r.is_empty(), "skill install 应有输出: {r}");

    let r = call(&app, "skill", r#"{"action":"list"}"#, &ws_path)
        .await
        .expect("skill list 应成功");
    assert!(r.contains("sweep"), "skill list 应含刚安装的技能: {r}");

    let r = call(
        &app,
        "skill",
        r#"{"action":"load","name":"sweep_skill"}"#,
        &ws_path,
    )
    .await
    .expect("skill load 已安装技能应成功");
    assert!(r.contains("巡检技能"), "skill load 应返回技能内容: {r}");
    // load 缺 name → 明确报错（而非静默退化成 list）
    assert!(call(&app, "skill", r#"{"action":"load"}"#, &ws_path)
        .await
        .is_err());

    let r = call(
        &app,
        "skill",
        r#"{"action":"remove","name":"sweep_skill"}"#,
        &ws_path,
    )
    .await
    .expect("skill remove 应成功");
    assert!(!r.is_empty(), "skill remove 应有输出: {r}");
    cleanup(&app);
}

// ── 6. 多模态组：vision(read 2x2 PNG / screenshot 真实主屏) / show_float ─────

/// 用 png crate 现编码 2x2 RGBA PNG（截图工具同依赖，保证字节流有效）
fn tiny_png_bytes() -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut buf, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        writer
            .write_image_data(&[
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
            ])
            .expect("PNG 像素");
    }
    buf
}

#[tokio::test]
async fn sweep_multimodal_tools() {
    // show_float 末端读真机沉浸态：pin 成非全屏，真机全屏/放映/会议不再误红（拆 §7.296 引信）
    let _live = crate::session_loop::perception::blockers::pin_detect_live(
        crate::session_loop::perception::blockers::HardState::default,
    );
    let (_app, app) = sweep_app("com.yeli.sweep.mm");
    let ws = tempfile::tempdir().unwrap();
    let img_path = ws.path().join("tiny.png");
    std::fs::write(&img_path, tiny_png_bytes()).expect("写入测试 PNG");
    let ws_path = ws.path().to_string_lossy().to_string();

    // vision read：入场规范化 + 内容寻址引用
    let r = call(
        &app,
        "vision",
        &serde_json::json!({"action": "read", "file_path": img_path.to_string_lossy()}).to_string(),
        &ws_path,
    )
    .await
    .expect("vision read 应成功");
    assert!(
        r.contains("[image:sha256:"),
        "vision read 应返回 sha256 引用: {r}"
    );

    // vision screenshot：GDI 截主屏 → PNG 落盘 + 直接入库（真实屏幕，桌面会话下确定性）
    let r = call(&app, "vision", r#"{"action":"screenshot"}"#, &ws_path)
        .await
        .expect("vision screenshot 应成功");
    assert!(r.contains(".png"), "vision screenshot 应返回 PNG 路径: {r}");
    assert!(
        r.contains("[image:sha256:"),
        "vision screenshot 应直接返回图片引用（无需再读图）: {r}"
    );
    // 缺省 / 未知 action
    assert!(call(&app, "vision", "{}", &ws_path).await.is_err());

    // show_float：首次 shown + 5s 内二次 blocked（复用 feature_verify 契约）
    use crate::ai_chat::tools::float_window::reset_rate_limit_for_test;
    reset_rate_limit_for_test();
    let r1 = call(
        &app,
        "show_float",
        r#"{"content":"巡检提示","style":"notice","position":"top_right"}"#,
        &ws_path,
    )
    .await
    .expect("show_float 首次应成功");
    assert!(r1.starts_with("shown:"), "首次应显示: {r1}");
    let r2 = call(&app, "show_float", r#"{"content":"巡检提示2"}"#, &ws_path)
        .await
        .expect("频率限制走 Ok(blocked:)");
    assert!(r2.starts_with("blocked:"), "应触发频率限制: {r2}");
    cleanup(&app);
}

// ── 7. 优雅降级组：生产专属 state 缺席时的干净错误 + ask 直通 ────────────────

#[tokio::test]
async fn sweep_graceful_degradation_tools() {
    let (_app, app) = sweep_app("com.yeli.sweep.degrade");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    // memory_write：无 AnimaState（测试未装配 DB）→ 明确降级文案
    let r = call(&app, "memory_write", r#"{"content":"巡检记忆"}"#, &ws_path)
        .await
        .expect_err("无 AnimaState 的 memory_write 应报错");
    assert_eq!(r, "记忆系统未初始化", "降级文案应明确: {r}");

    // goal_control：无 RuntimeState → 明确报错
    let r = call(
        &app,
        "goal_control",
        r#"{"action":"pause","goal_id":"g1"}"#,
        &ws_path,
    )
    .await
    .expect_err("无 RuntimeState 的 goal_control 应报错");
    assert_eq!(r, "RuntimeState 未初始化", "goal_control 降级: {r}");

    // context_fold：无 RuntimeState / 活跃线程 → 明确报错（参数解析见 context_fold::tests）
    let r = call(&app, "context_fold", r#"{"summary":"交接"}"#, &ws_path)
        .await
        .expect_err("无 RuntimeState 的 context_fold 应报错");
    assert!(
        r.contains("RuntimeState") || r.contains("无活跃线程"),
        "context_fold 降级: {r}"
    );

    // im_send：渠道未绑定 owner → 干净报错（不进入 30s 等待）
    let r = call(
        &app,
        "im_send",
        r#"{"channel":"qq","text":"巡检消息"}"#,
        &ws_path,
    )
    .await
    .expect_err("未绑定 owner 的 im_send 应报错");
    assert!(r.contains("owner"), "im_send 降级应说明 owner 绑定: {r}");

    // ask：确认门批准后直通（无真实执行器）
    let r = call(&app, "ask", r#"{"question":"巡检确认？"}"#, &ws_path)
        .await
        .expect("ask 应直通成功");
    assert!(r.contains("确认"), "ask 返回: {r}");

    cleanup(&app);
}

// ── 8. 网络组（#[ignore]，opt-in）：websearch / webfetch 真实联网 ────────────

#[tokio::test]
#[ignore = "真实网络调用（Exa/公共站点），runner 脚本 --network 时 opt-in"]
async fn sweep_web_tools_network() {
    let (_app, app) = sweep_app("com.yeli.sweep.web");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    let r = call(
        &app,
        "websearch",
        r#"{"query":"hello world","numResults":1}"#,
        &ws_path,
    )
    .await
    .expect("websearch 应成功（需网络与 Exa 配置）");
    assert!(!r.is_empty(), "websearch 应有结果: {r}");

    let r = call(
        &app,
        "webfetch",
        r#"{"url":"https://example.com"}"#,
        &ws_path,
    )
    .await
    .expect("webfetch 应成功（需网络）");
    assert!(r.contains("Example Domain"), "webfetch 应抓到页面内容: {r}");
    cleanup(&app);
}

// ── 8b. 媒体生成组：默认关闭闸门 + 引用形状校验（不联网、不扣费）──────────────
//
// 为什么不在这里跑真生成：这需要一个能稳定返回的供应商，而巡检的定位是**确定性**。
// 生成链路的行为证据在 media/service.rs（hyper mock 供应商，覆盖 240s 慢响应、
// 外链当轮下载、空串回落、错误体归一化、发起前零请求）。本用例钉的是两件事：
//   ① 未启用时钱花不出去（R7 的运行时形态）；
//   ② 文件路径不能当输入图（否则绕过附件门禁）。
#[tokio::test]
async fn sweep_media_tools_guarded() {
    let (_app, app) = sweep_app("com.yeli.sweep.media");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();

    // ① 默认关闭：媒体工具都必须拒绝，且给出可操作的启用指引
    //    （media_image 用「不传 images / 传 1 张引用」两种形态各驱动一次）
    for (name, args) in [
        ("media_image", r#"{"prompt":"一只小熊猫"}"#),
        (
            "media_image",
            r#"{"prompt":"改画","images":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
        ),
        (
            "media_generate_video",
            r#"{"prompt":"一只小熊猫在雪地里打滚，镜头缓慢推近"}"#,
        ),
    ] {
        let err = call(&app, name, args, &ws_path)
            .await
            .expect_err("媒体生成默认必须关闭（R7）");
        assert!(
            err.contains("启用"),
            "{name} 的关闭文案要给出启用路径: {err}"
        );
        assert!(!err.contains("sk-"), "错误文案不得回显任何密钥: {err}");
        if name == "media_generate_video" {
            // 视频组与图像组是两个开关：只开图像不该让视频能扣费
            assert!(err.contains("视频"), "{name} 的文案要指向视频那一组: {err}");
        }
    }

    // ② 即使启用，文件路径也不是合法输入图
    let cm = app.state::<crate::config::ConfigManager<MockRuntime>>();
    cm.set(
        "media.image",
        serde_json::json!({"baseUrl": "https://x.test/v1", "kind": "openai_compat", "model": "m", "enabled": true}),
    )
    .expect("写入测试配置");
    let err = call(
        &app,
        "media_image",
        r#"{"prompt":"改画","images":"C:\\pics\\cat.png"}"#,
        &ws_path,
    )
    .await
    .expect_err("文件路径不是合法图片引用");
    assert!(err.contains("vision"), "要告诉模型怎么取合法引用: {err}");
    assert!(!err.contains("x.test"), "校验失败不得先打出站地址: {err}");

    // ③ 启用了但从未保存过密钥 → 必须是中文的「未配置」原因，且**一次出站都没有**
    //   （x.test 是保留域名，真出站必然失败；这里断言的是它在出站前就被拦下了）
    let err = call(&app, "media_image", r#"{"prompt":"一只小熊猫"}"#, &ws_path)
        .await
        .expect_err("未保存密钥时必须失败");
    assert!(err.contains("API Key"), "要说清缺的是密钥: {err}");
    assert!(
        !err.trim().starts_with('{'),
        "不得把原始 JSON 当错误文案: {err}"
    );
    assert!(!err.contains("x.test"), "拦截不应触及出站地址: {err}");

    drop(cm);
    cleanup(&app);
}

/// 视频输入张数上限：3 张以上在**读配置之前**就拒，所以这条与开关状态无关。
/// 钉的是"越界形状不产生任何出站"——`ReferenceToVideo` 首版未开放，
/// 放行下去只会在供应商那里变成一条 400，而我们已经付了一次请求的钱。
#[tokio::test]
async fn sweep_media_video_rejects_too_many_frames() {
    let (_app, app) = sweep_app("com.yeli.sweep.media_frames");
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().to_string_lossy().to_string();
    let hex = |c: char| format!("sha256:{}", c.to_string().repeat(64));
    let err = call(
        &app,
        "media_generate_video",
        &format!(
            r#"{{"prompt":"三段式运镜","images":["{}","{}","{}"]}}"#,
            hex('a'),
            hex('b'),
            hex('c')
        ),
        &ws_path,
    )
    .await
    .expect_err("3 张输入图必须被拒");
    assert!(err.contains("2 张"), "要说清上限: {err}");
    assert!(
        !err.contains("启用"),
        "张数判定要先于配置读取，否则这条断言毫无意义: {err}"
    );
    cleanup(&app);
}

// ── 9. 覆盖完整性锚定：目录中每个内置工具都被本巡检驱动过 ───────────────────

/// 本模块通过 `call()`（聊天分发同入口）驱动过的内置工具名。
///
/// ⚠️ **这是一份"声称"，不是"证据"**（2026-09-15 踩坑后更正）。
///
/// `sweep_covers_full_catalog` 只断言 `SWEPT_BUILTIN_TOOLS` 与 `TOOL_CATALOG`
/// 的内置集**集合相等**——它**无法**验证名单里的某个名字是否真有一组参数驱动过。
/// 所以「把名字加进本表」与「写一个驱动用例」是**两件独立的事**，只做前者会
/// **通过测试却什么都没测**。
///
/// 新增工具时的正确顺序：**先写用例，再把名字加进本表**——这样名单里的每一项
/// 都是刚被实际跑过的。反序（先加名后忘记写用例）不会报错，只会静默虚报。
const SWEPT_BUILTIN_TOOLS: &[&str] = &[
    // fs
    "read",
    "write",
    "edit",
    "bash",
    "grep",
    "glob",
    // web（网络用例 #[ignore]，但至少被驱动；确定性校验由 fs/shell 组兜底）
    "websearch",
    "webfetch",
    // todo + 提问 + 记忆写入
    "todo",
    "ask",
    "memory_write",
    // 任务（原 8 个 task_* 合并；view 的窗口联动由 task_view 单测覆盖，这里驱动无档案错误路径）
    "task",
    // L2 + 窗口
    "goal_control",
    "context_fold",
    // 自我配置：config(get/set) / mcp(list/doc) / skill(list/load/install/remove)。
    // mcp doc 驱动的是无 MCP 服务器的确定性错误路径——拉全文的 node 集成测试在
    // mcp_tool.rs（那边有可控 server 替身）。
    "config",
    "mcp",
    "skill",
    // 视觉（读图 + 截屏）+ 悬浮提示
    "vision",
    "show_float",
    // 命令行（bash/shell 互斥注入）+ 后台任务管理
    "shell",
    "exec_job",
    // IM
    "im_send",
    // 2026-09-24：图像生成（文生图 / 改画 / 多图合成合一）。驱动用例 sweep_media_tools_guarded
    // 跑的是**默认关闭闸门**与**引用形状校验**两条确定性路径——不联网、不扣费。生成链路本身的
    // 可判定证据在 media/service.rs 的 mock server 测试里（那边才有可控的供应商替身）。
    "media_image",
    // 2026-09-25：视频生成。同样只钉确定性路径（默认关闭 + 输入张数上限），
    // 前台预算转后台/退避/取消/冷启动恢复的可判定证据在 media/video.rs 的 mock 测试里。
    "media_generate_video",
];

/// **机械堵死"只登记不驱动"**（2026-09-15）。
///
/// `sweep_covers_full_catalog` 只做集合相等断言——把名字加进 `SWEPT_BUILTIN_TOOLS`
/// 却忘了写用例，它照样绿（等于测试虚报覆盖）。
///
/// 本测试扫自己的源码：名单里每个名字都必须在**代码行**（非注释）里
/// 以 `"<name>"` 形式**至少出现两次**——一次是名单本身，一次是 `call(...)` 调用点。
/// 只出现一次 = 只在名单里 = 没有驱动用例，当场失败。
///
/// 前提约定：`call()` 的第一层工具名传**字面量**（本文件全部如此）。
/// 若将来改用变量拼名，本测试会误报——那时请保持字面量约定。
#[test]
fn sweep_list_entries_are_actually_driven() {
    const SRC: &str = concat!(
        include_str!("tool_sweep.rs"),
        include_str!("tool_sweep_body.rs")
    ); // 具身组驱动用例住在 tool_sweep_body.rs（本文件受行数棘轮约束）
       // 去注释行：注释里提到的名字不算驱动证据
    let code: String = SRC
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");

    let undriven: Vec<&str> = [
        SWEPT_BUILTIN_TOOLS,
        super::tool_sweep_body::SWEPT_EMBODIMENT_TOOLS,
    ]
    .concat()
    .iter()
    .copied()
    .filter(|name| code.matches(&format!("\"{}\"", name)).count() < 2)
    .collect();

    assert!(
        undriven.is_empty(),
        "以下工具只登记在 SWEPT_BUILTIN_TOOLS 里、没有 call(...) 驱动用例：{:?}\n\
集合断言 sweep_covers_full_catalog 发现不了这种虚报——必须真写一组参数把它跑一遍，\
并把名字留在名单里（先写用例、再加名单）。",
        undriven
    );
}

#[test]
fn sweep_covers_full_catalog() {
    let catalog_builtin: Vec<&str> = super::TOOL_CATALOG
        .iter()
        .filter(|m| m.builtin)
        .map(|m| m.name)
        .collect();
    let mut swept = [
        SWEPT_BUILTIN_TOOLS,
        super::tool_sweep_body::SWEPT_EMBODIMENT_TOOLS,
    ]
    .concat();
    swept.sort_unstable();
    let mut catalog_sorted = catalog_builtin.clone();
    catalog_sorted.sort_unstable();
    assert_eq!(
        swept, catalog_sorted,
        "巡检覆盖与 TOOL_CATALOG 内置集不一致——新增工具须同步补 tool_sweep 用例"
    );
}
