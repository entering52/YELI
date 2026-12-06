//! agent_loop 测试 · tool_limits_and_danger（自原 `agent_loop.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

// ---------- Phase 9: 工具输出模式验证 ----------

#[test]
fn test_validate_tool_output_bash_contract() {
    // 正常前台完成（exit_code 头 + 空 stderr）→ 无异常
    assert_eq!(
        validate_tool_output("bash", "exit_code: 0\n--- stdout ---\nok\n--- stderr ---\n"),
        None
    );
    // 转后台 → 无异常
    assert_eq!(
        validate_tool_output("bash", "已转后台\nbackground_task_id: t1"),
        None
    );
    // 缺 exit_code 前缀 → 契约破坏
    assert!(validate_tool_output("bash", "raw output without header").is_some());
    // exit_code=0 但 stderr 非空 → 告警
    let anom = validate_tool_output(
        "bash",
        "exit_code: 0\n--- stdout ---\nok\n--- stderr ---\nwarning: deprecated",
    );
    assert_eq!(anom, Some("exit_code=0 但 stderr 非空（命令有告警输出）"));
    // 非零退出码 + stderr → 工具自身错误语义（不算模式异常）
    assert_eq!(
        validate_tool_output(
            "bash",
            "exit_code: 1\n--- stdout ---\n\n--- stderr ---\nboom"
        ),
        None
    );
    // shell 工具同契约
    assert!(validate_tool_output("shell", "no header").is_some());
}

#[test]
fn test_validate_tool_output_web_empty() {
    // 空输出 → 上游异常线索
    assert!(validate_tool_output("websearch", "").is_some());
    assert!(validate_tool_output("webfetch", "   \n  ").is_some());
    // 有内容 → 无异常（"无结果"文本是正常业务输出）
    assert_eq!(validate_tool_output("websearch", "无结果"), None);
    // 未定义模式的工具 → 恒无异常
    assert_eq!(validate_tool_output("read", ""), None);
    assert_eq!(validate_tool_output("grep", ""), None);
}

fn mcp_cfg(name: &str, command: &str, args: Vec<String>, enabled: bool) -> McpConfig {
    McpConfig {
        name: name.into(),
        command: command.into(),
        args,
        env: None,
        enabled,
        danger: DangerLevel::Safe,
        tools: None,
    }
}

// ---------- mcp_danger_level (MCP 工具危险等级映射) ----------

#[test]
fn test_mcp_danger_level_safe_server() {
    let configs = vec![mcp_cfg("srv-a", "node", vec![], true)];
    assert_eq!(mcp_danger_level(&configs, "srv-a"), DangerLevel::Safe);
}

// ---------- resolve_max_parallel（dsh maxParallelToolCalls 配置解析） ----------

#[test]
fn test_resolve_max_parallel_default_when_unset() {
    assert_eq!(resolve_max_parallel(None), DEFAULT_MAX_PARALLEL_TOOL_CALLS);
    assert_eq!(resolve_max_parallel(None), 10); // dsh DEFAULT_MAX_PARALLEL_TOOL_CALLS 同值
}

#[test]
fn test_resolve_max_parallel_clamps_out_of_range() {
    assert_eq!(resolve_max_parallel(Some(0)), MIN_MAX_PARALLEL_TOOL_CALLS);
    assert_eq!(
        resolve_max_parallel(Some(9999)),
        MAX_MAX_PARALLEL_TOOL_CALLS
    );
}

#[test]
fn test_resolve_max_parallel_passes_through_valid() {
    assert_eq!(resolve_max_parallel(Some(1)), 1);
    assert_eq!(resolve_max_parallel(Some(4)), 4);
    assert_eq!(resolve_max_parallel(Some(64)), 64);
}

#[test]
fn test_mcp_danger_level_confirm_server() {
    let mut cfg = mcp_cfg("srv-b", "node", vec![], true);
    cfg.danger = DangerLevel::Confirm;
    let configs = vec![cfg];
    assert_eq!(mcp_danger_level(&configs, "srv-b"), DangerLevel::Confirm);
}

#[test]
fn test_mcp_danger_level_unknown_server_fail_closed() {
    let configs = vec![mcp_cfg("srv-a", "node", vec![], true)];
    assert_eq!(
        mcp_danger_level(&configs, "someone_else"),
        DangerLevel::Confirm
    );
}

#[test]
fn test_mcp_danger_level_empty_configs_fail_closed() {
    assert_eq!(mcp_danger_level(&[], "srv-a"), DangerLevel::Confirm);
}

#[test]
fn test_mcp_danger_level_disabled_server_still_maps() {
    // 危险等级映射只看配置存在性（enabled 过滤发生在枚举阶段）
    let configs = vec![mcp_cfg("srv-a", "node", vec![], false)];
    assert_eq!(mcp_danger_level(&configs, "srv-a"), DangerLevel::Safe);
}

// mcp_cache_key / enumerate_mcp_tools / run_mcp_tool / extract_mcp_content 的测试
// 已随函数迁入 runtime::mcp_connection::tests（含新增的持久连接正确性测试）。

#[test]
fn test_tool_danger_level_builtin() {
    // T8: 内置原子工具注入后 tools 列表由 LLM 声明（stream.rs 注入段），
    // 前端可能漏传 danger_level（serde default=Confirm）→ 名称白名单兜底优先。
    // tools 留空以验证名称白名单独立生效（不依赖 request.tools 声明）。
    let req = make_request(vec![]);
    assert_eq!(tool_danger_level("read", &req), DangerLevel::Safe);
    assert_eq!(tool_danger_level("grep", &req), DangerLevel::Safe);
    assert_eq!(tool_danger_level("glob", &req), DangerLevel::Safe);
    assert_eq!(tool_danger_level("websearch", &req), DangerLevel::Safe);
    assert_eq!(tool_danger_level("todo", &req), DangerLevel::Safe);
    assert_eq!(tool_danger_level("write", &req), DangerLevel::Confirm);
    assert_eq!(tool_danger_level("edit", &req), DangerLevel::Confirm);
    assert_eq!(tool_danger_level("bash", &req), DangerLevel::Confirm);
    assert_eq!(tool_danger_level("webfetch", &req), DangerLevel::Confirm);
}

// ---------- 并行组分类器（2026-08-21）----------

#[test]
fn test_is_concurrency_safe_readonly_tools() {
    // 只读检索类 → 可并行
    for name in ["read", "grep", "glob", "websearch", "webfetch", "memory"] {
        assert!(is_concurrency_safe(name), "{name} 应可并行");
    }
}

#[test]
fn test_is_concurrency_safe_stateful_tools_excluded() {
    // 写状态/确认门/文件写/未知工具 → 一律串行（保守）
    for name in [
        "write",
        "edit",
        "bash",
        "shell",
        "exec_job",
        "todo",
        "task",
        "ask",
        "im_send",
        "skill",
        "memory_write",
        "goal_control",
        "config",
        "mcp",
        "vision",
        "media_image",
        "show_float",
        // MCP/插件/未知工具
        "mcp_some_tool",
        "delegate_to_opencode",
        "random_unknown",
    ] {
        assert!(!is_concurrency_safe(name), "{name} 不应并行");
    }
}

#[test]
fn test_tool_danger_level_merged_tools_use_strictest_catalog_level() {
    // 2026-12-06：只读/写并存的工具合并为单一 action 工具后，目录等级取最严的 Confirm；
    // 按 action 细分（list/get/… → Safe）由 dispatch 用 `effective_danger_level` 完成（见 tools::tests）。
    // ask 必须仍命中 dispatch 无条件门。
    let req = make_request(vec![]);
    for name in ["task", "config", "skill", "mcp", "vision", "ask"] {
        assert_eq!(
            tool_danger_level(name, &req),
            DangerLevel::Confirm,
            "{name}"
        );
    }
}

#[test]
fn test_danger_level_from_tools_safe() {
    let req = make_request(vec![tool_def("read_file", DangerLevel::Safe)]);
    assert_eq!(tool_danger_level("read_file", &req), DangerLevel::Safe);
}

#[test]
fn test_danger_level_from_tools_confirm() {
    let req = make_request(vec![tool_def("write_file", DangerLevel::Confirm)]);
    assert_eq!(tool_danger_level("write_file", &req), DangerLevel::Confirm);
}

#[test]
fn test_danger_level_from_tools_forbidden() {
    let req = make_request(vec![tool_def("rm", DangerLevel::Forbidden)]);
    assert_eq!(tool_danger_level("rm", &req), DangerLevel::Forbidden);
}

#[test]
fn test_danger_level_memory_safe_when_not_in_tools() {
    let req = make_request(vec![]);
    assert_eq!(tool_danger_level("memory", &req), DangerLevel::Safe);
}

#[test]
fn test_danger_level_delegate_confirm() {
    let req = make_request(vec![]);
    assert_eq!(
        tool_danger_level("delegate_to_codex", &req),
        DangerLevel::Confirm
    );
}

#[test]
fn test_danger_level_unknown_confirm() {
    let req = make_request(vec![]);
    assert_eq!(
        tool_danger_level("totally_unknown", &req),
        DangerLevel::Confirm
    );
}

#[test]
fn test_danger_level_tools_take_precedence_over_name_pattern() {
    // 名称白名单（只读检索工具）最高优先 — tools 声明了更高级别也必须 Safe，
    // 防止前端漏传 danger_level（serde default=Confirm）时记忆检索卡确认弹窗
    let req = make_request(vec![tool_def("memory", DangerLevel::Forbidden)]);
    assert_eq!(tool_danger_level("memory", &req), DangerLevel::Safe);

    // 其余工具仍以 tools 声明优先
    let req2 = make_request(vec![tool_def("delegate_to_codex", DangerLevel::Safe)]);
    assert_eq!(
        tool_danger_level("delegate_to_codex", &req2),
        DangerLevel::Safe
    );
}

// read_mcp_line 的测试已随函数迁入 runtime::mcp_connection::tests。

// ---------- truncate_tool_result (R3.3.3 #36) ----------

#[test]
fn test_truncate_short_passthrough() {
    let s = "hello 世界";
    assert_eq!(truncate_tool_result(s), s);
}

#[test]
fn test_truncate_exact_limit_passthrough() {
    let s = "x".repeat(MAX_TOOL_RESULT_BYTES);
    assert_eq!(truncate_tool_result(&s), s);
}

#[test]
fn test_truncate_keeps_head_tail_and_marker() {
    let s = "x".repeat(MAX_TOOL_RESULT_BYTES + 4096);
    let out = truncate_tool_result(&s);
    assert!(
        out.len() < s.len(),
        "should shrink: {} -> {}",
        s.len(),
        out.len()
    );
    assert!(out.contains("[工具结果过长，已截断"), "marker = {}", out);
    assert!(out.starts_with("xxx"), "head preserved");
    assert!(out.ends_with("xxx"), "tail preserved");
    // 截断后长度应 ≤ 上限 + 标记长度余量
    assert!(out.len() <= MAX_TOOL_RESULT_BYTES + 128);
}

#[test]
fn test_truncate_edge_empty_suffices() {
    assert_eq!(truncate_tool_result(""), "");
}

/// 边界安全：截断点恰好落在多字节 UTF-8 字符中间时也不该 panic / 产生坏切片
#[test]
fn test_truncate_utf8_boundary_safe() {
    // 每个 token 是 3 字节的中文字符，构造远超上限的串
    let ch = "中"; // 3 bytes
    let mut s = String::new();
    while s.len() <= MAX_TOOL_RESULT_BYTES * 2 {
        s.push_str(ch);
    }
    let out = truncate_tool_result(&s);
    // 无 panic 即切片安全；且恢复合法 UTF-8
    assert!(String::from_utf8(out.into_bytes()).is_ok());
}

#[test]
fn test_delegation_ack_message() {
    let msg = delegation_ack_message("task-123");
    assert!(msg.contains("task-123"), "ack 必须包含 task_id");
    assert!(msg.contains("后台执行中"), "ack 必须说明后台执行");
}

/// 轮次上限解析：回合覆盖 > 配置 > 默认；下限钳制 1
#[test]
fn test_resolve_max_rounds_precedence() {
    assert_eq!(resolve_max_rounds(Some(3), Some(9)), 3, "回合覆盖优先");
    assert_eq!(resolve_max_rounds(None, Some(9)), 9, "配置值次之");
    assert_eq!(resolve_max_rounds(None, None), MAX_TOOL_ROUNDS, "回退默认");
    assert_eq!(resolve_max_rounds(None, Some(0)), 1, "下限钳制为 1");
    assert_eq!(resolve_max_rounds(Some(0), None), 1, "覆盖值同样钳制");
}
