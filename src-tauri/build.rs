// S1 P0-1 R4.4.1：按窗口最小授权门禁 app 直接命令。
// 声明 AppManifest 命令白名单后，tauri-build 会为每个命令自动生成
// allow-<kebab-case> / deny-<kebab-case> 权限，注册在 app ACL（__app-acl__）下，
// 并令 has_app_acl_manifest 变 true —— 此时全部 app 命令（含未声明的）
// 都受 capability ACL 门禁。
// 因此此处必须与 lib.rs generate_handler! 注册的命令**一一对应、只多不少**，
// 否则未列出的命令在所有窗口静默失效。
// capability 中引用 app 命令权限用**无前缀**标识符（如 "allow-rpc-handler"）：
// 本工具链（tauri-build 2.5.6 / tauri-utils 2.8.3）的 PermissionId 不做
// "app:" → __app-acl__ 映射，带 "app:" 前缀会被当作未知 manifest 拒绝。
fn main() {
    let mut attributes =
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
            // rpc_handler 信封：所有 FrontendCmd 变体（聊天/工具/配置/MCP/编排等）的唯一入口
            "rpc_handler",
            "request_app_exit",
            "get_startup_status",
            "report_startup_stage",
            // Anima 记忆系统（commands / graph / relations / backup）
            "anima_remember",
            "anima_recall",
            "anima_get_mood",
            "anima_reflect",
            "anima_wander",
            "anima_stats",
            "anima_clear_all",
            "anima_delete_memory",
            "anima_get_embedding_status",
            "anima_open_embedding_dir",
            "anima_start_reembed",
            "anima_stop_reembed",
            "anima_set_embedder",
            "anima_graph_query",
            "anima_graph_detail",
            "anima_memory_erase",
            "anima_memory_restore",
            "anima_memory_list_revoked",
            "anima_memory_history",
            "anima_memory_book_list",
            "anima_memory_set_pinned",
            "anima_memory_correct",
            "anima_memory_forget",
            "anima_relation_interact",
            "anima_export",
            // 感知关怀系统只读视图（延迟关怀池 / 决策审计 / 当日统计）
            "anima_deferred_care_list",
            "anima_care_decisions",
            "anima_perception_stats",
            // 内置默认 Live2D 模型路径（只读资源路径，无敏感数据）
            "get_builtin_model_path",
            // 窗口管理与鼠标跟踪
            "window_restore_position",
            "toggle_mouse_tracking",
            // QQ 网关受控 WebSocket
            "ws_connect",
            "ws_send",
            "ws_close",
            // im_send 工具回执通道（hub IMLifecycle → ImSendWaiters）
            "im_send_result",
            // Todo 状态查询（agent-space 待办展示；T11 唯一消费者）
            // + todo_edit 用户编辑（2026-08-22 Agent 空间编辑模式）
            "get_todo_state",
            "todo_edit",
            // 设置页技能管理文件源列表（list_skill_files；ACL 仅 settings 窗口放行）
            "list_skill_files",
            // show_float 浮窗挂载后拉取暂存载荷（float-overlay 窗口唯一消费；
            // 首建窗口 webview 未就绪时事件丢失的补偿路径）
            "get_pending_float",
            // SessionLoop 渲染交接 + IM 迁移 + L2 GoalEngine（prewire 接口 stub）
            // ACL 放行窗：hub / chat-room / agent-space
            "claim_turn",
            "turn_poll",
            "push_im_message",
            "goal_confirm",
            "goal_confirm_steps",
            "goal_cancel",
            "goal_pause",
            "goal_resume",
            // Git 项目任务历史（agent-space 历史树）
            "git_history_list",
            // SkillOpt 风格自我进化（harvest→mine→gate→stage→adopt）
            "evolution_run_cycle",
            "evolution_staging_list",
            "evolution_last_report",
            "evolution_adopt",
            "evolution_discard",
            // A2A 协议服务端配置（设置页 A2A 服务面板；ACL 仅 settings 窗口放行）
            "a2a_get_config",
            "a2a_set_enabled",
            "a2a_set_port",
            "a2a_set_token",
            "a2a_set_bind",
            "a2a_set_max_calls",
            // CUA 急停热键健康状态（缺陷 I/R，realtest3/5）：设置面「急停不可用」警示；
            // ACL 仅 settings 窗口放行（capabilities/settings.json）
            "cua_emergency_status",
        ]));
    #[cfg(windows)]
    {
        attributes = attributes
            .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest());
        embed_windows_manifest();
    }
    tauri_build::try_build(attributes).unwrap();
}

// tauri-build 的 embed-resource 只给主 exe 嵌 manifest（rustc-link-arg-bins），
// cargo test 的 lib 测试 exe 没有 manifest → 加载器绑定 comctl32 v5.82 stub →
// TaskDialogIndirect 等 v6 导出不存在 → STATUS_ENTRYPOINT_NOT_FOUND (0xC0000139)。
// 这里用无后缀的 rustc-link-arg 把 Common-Controls v6 manifest 嵌进每个链接目标
//（含测试 exe），与主 exe 的 manifest 字节一致，行为不变。
// 参考: tauri-apps/tauri#13419 / #13948 / #13954, psysonic PR #1257
#[cfg(windows)]
fn embed_windows_manifest() {
    let manifest = std::env::current_dir()
        .unwrap()
        .join("windows-app-manifest.xml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
}
