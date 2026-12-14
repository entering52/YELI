// 业务工具清算（2026-12-06）后新增的目录快照 / 合并工具契约测试（从 tests.rs 拆出：单文件不得超 800 行）。
use super::*;

/// 最终工作档固定内置工具名单（31 个）——快照：增删工具必须显式改本测试。
#[test]
fn test_final_builtin_tool_roster_snapshot() {
    let mut actual: Vec<String> = builtin_tool_definitions()
        .into_iter()
        .map(|d| d.name)
        .collect();
    actual.sort_unstable();
    let mut expected = vec![
        // 文件 / 网络
        "read",
        "write",
        "edit",
        "grep",
        "glob",
        "websearch",
        "webfetch",
        // 命令行（bash / shell 注入时互斥）+ 后台任务
        "bash",
        "shell",
        "exec_job",
        // 任务 / 待办 / 目标 / 提问 / 上下文
        "task",
        "todo",
        "goal_control",
        "ask",
        "context_fold",
        // 记忆 / 技能 / 配置 / MCP
        "memory_write",
        "evolution_decide",
        "skill",
        "config",
        "mcp",
        // 桌面 / 视觉 / 媒体 / 日志自省 / 窗口控制
        "desktop_task",
        "vision",
        "read_console",
        "yeli_window",
        "media_image",
        "media_generate_video",
        // 表达与 IM
        "show_float",
        "live2d_act",
        "speak",
        "send_sticker",
        "im_send",
    ];
    expected.sort_unstable();
    assert_eq!(expected.len(), 31);
    assert_eq!(actual, expected, "最终工作档内置工具名单变化必须是有意的");
}

/// 业务工具清算：被删除 / 被合并掉的旧工具名不得残留在目录或定义里（零兼容，不留别名）。
#[test]
fn test_removed_and_merged_legacy_tool_names_are_gone() {
    let defs = builtin_tool_definitions();
    for legacy in [
        // 直接删除
        "delete_file",
        "copy_files",
        "list_files",
        "apply_patch",
        "plan",
        "history",
        // 合并进 task / config / skill / mcp / vision / media_image
        "task_create",
        "task_list",
        "task_get",
        "task_output",
        "task_update",
        "task_stop",
        "task_wait",
        "task_view",
        "config_get",
        "config_set",
        "skill_manage",
        "mcp_manage",
        "mcp_doc",
        "read_image",
        "screenshot",
        "media_generate_image",
        "media_edit_image",
    ] {
        assert!(
            tool_meta(legacy).is_none(),
            "{legacy} 不应再在 TOOL_CATALOG"
        );
        assert!(
            !defs.iter().any(|d| d.name == legacy),
            "{legacy} 不应再有定义"
        );
        assert!(!is_builtin_tool(legacy), "{legacy} 不应再可路由");
    }
}

/// 合并工具的 schema 契约：必有 `action` 枚举且 required；vision 外均不进日常集，均不进并行组；
/// 目录等级取最严的 Confirm（实际等级按 action 细分）。
#[test]
fn test_merged_action_tools_schema_contract() {
    let defs = builtin_tool_definitions();
    let expect: &[(&str, &[&str])] = &[
        (
            "task",
            &[
                "create", "list", "get", "output", "update", "stop", "wait", "view",
            ],
        ),
        ("config", &["get", "set"]),
        ("skill", &["list", "load", "install", "remove"]),
        (
            "mcp",
            &[
                "list", "doc", "add", "update", "enable", "disable", "remove",
            ],
        ),
        ("vision", &["screenshot", "read"]),
    ];
    for (name, actions) in expect {
        let d = defs
            .iter()
            .find(|d| d.name == *name)
            .unwrap_or_else(|| panic!("{name} 缺定义"));
        let mut got: Vec<String> = d.input_schema["properties"]["action"]["enum"]
            .as_array()
            .unwrap_or_else(|| panic!("{name} 缺 action 枚举"))
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let mut want: Vec<String> = actions.iter().map(|s| s.to_string()).collect();
        got.sort();
        want.sort();
        assert_eq!(got, want, "{name} 的 action 枚举");
        assert!(
            d.input_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r == "action"),
            "{name}: action 必填"
        );
        let m = tool_meta(name).unwrap();
        assert_eq!(m.danger, DangerLevel::Confirm, "{name} 目录等级取最严");
        assert!(!m.concurrent, "{name}");
        // vision 已扩入日常集；其余合并工具仍不进日常集
        assert_eq!(m.minimal, *name == "vision", "{name}");
        // 只有 task / config / skill 按名进汇报回合（dispatch 按 action 收窄）；mcp / vision 完全不进
        assert_eq!(
            m.report_safe,
            report_safe_actions(name).is_some(),
            "{name} 的 report_safe 必须与 report_safe_actions 名单一致"
        );
    }
    // media_image：不传 images = 文生图，1 张 = 改画，2+ = 合成（与 media_generate_video 同风格）
    let img = defs.iter().find(|d| d.name == "media_image").unwrap();
    assert!(img.input_schema["properties"].get("images").is_some());
    assert_eq!(img.input_schema["required"], serde_json::json!(["prompt"]));
    assert!(!tool_meta("media_image").unwrap().minimal);
}

/// 合并工具按 `action` 分流危险等级：只读 action → Safe，写 / 改共享状态 → Confirm；
/// 缺省 / 未知 / 带空白 / 坏 JSON 一律 fail-closed 为 Confirm。
#[test]
fn test_effective_danger_level_merged_tools_by_action() {
    use DangerLevel::{Confirm, Safe};
    let table: &[(&str, &[&str], &[&str])] = &[
        (
            "task",
            &["list", "get", "output", "wait", "view"],
            &["create", "update", "stop"],
        ),
        ("config", &["get"], &["set"]),
        ("skill", &["list", "load"], &["install", "remove"]),
        (
            "mcp",
            &["list", "doc"],
            &["add", "update", "enable", "disable", "remove"],
        ),
        ("vision", &["read"], &["screenshot"]),
    ];
    for (tool, safe, confirm) in table {
        for a in *safe {
            let args = format!(r#"{{"action":"{a}"}}"#);
            assert_eq!(effective_danger_level(tool, &args), Safe, "{tool} {a}");
        }
        for a in *confirm {
            let args = format!(r#"{{"action":"{a}"}}"#);
            assert_eq!(effective_danger_level(tool, &args), Confirm, "{tool} {a}");
        }
        for bad in [
            "{}",
            "",
            "not json",
            r#"{"action":""}"#,
            r#"{"action":"purge"}"#,
            r#"{"action":3}"#,
            r#"{"action":" list "}"#,
            r#"{"action":"LIST"}"#,
        ] {
            assert_eq!(
                effective_danger_level(tool, bad),
                Confirm,
                "{tool} args={bad:?}"
            );
        }
    }
    // 其余工具不受 action 字段影响（等于目录等级）
    assert_eq!(effective_danger_level("read", r#"{"action":"set"}"#), Safe);
    assert_eq!(
        effective_danger_level("write", r#"{"action":"get"}"#),
        Confirm
    );
    // 目录之外的名字（含已删除的旧工具名）fail-closed
    for gone in [
        "task_get",
        "config_get",
        "mcp_doc",
        "read_image",
        "no_such_tool",
    ] {
        assert_eq!(
            effective_danger_level(gone, r#"{"action":"get"}"#),
            Confirm,
            "{gone}"
        );
    }
}

/// 汇报回合的调用级放行：task / config / skill 只放行只读 action（核对任务、读配置与技能），
/// 写操作与缺省 / 未知 action 一律拒绝；mcp / vision 与其它非 report_safe 工具整体不放行。
#[test]
fn test_report_turn_call_safe_narrows_merged_tools_by_action() {
    for (tool, ok, bad) in [
        (
            "task",
            &["list", "get", "output", "wait"][..],
            &["create", "update", "stop", "view"][..],
        ),
        ("config", &["get"][..], &["set"][..]),
        ("skill", &["list", "load"][..], &["install", "remove"][..]),
    ] {
        for a in ok {
            let args = format!(r#"{{"action":"{a}"}}"#);
            assert!(is_report_turn_call_safe(tool, &args), "{tool} {a} 应放行");
        }
        for a in bad {
            let args = format!(r#"{{"action":"{a}"}}"#);
            assert!(
                !is_report_turn_call_safe(tool, &args),
                "{tool} {a} 不得放行"
            );
        }
        for bad_args in [
            "{}",
            "",
            "not json",
            r#"{"action":""}"#,
            r#"{"action":"purge"}"#,
        ] {
            assert!(
                !is_report_turn_call_safe(tool, bad_args),
                "{tool} args={bad_args:?}"
            );
        }
    }
    // 不按 action 区分的 report_safe 工具整体放行；其余工具整体不放行
    assert!(is_report_turn_call_safe("read", "{}"));
    assert!(is_report_turn_call_safe("memory_write", "{}"));
    for blocked in [
        "mcp",
        "vision",
        "write",
        "bash",
        "todo",
        "media_image",
        "no_such_tool",
    ] {
        assert!(
            !is_report_turn_call_safe(blocked, r#"{"action":"list"}"#),
            "{blocked} 不得进汇报回合"
        );
    }
}
