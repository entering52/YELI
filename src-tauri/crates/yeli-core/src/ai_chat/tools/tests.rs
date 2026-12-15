// ai_chat/tools/mod.rs 的单测（2026-11-27 从内联 mod tests 整块迁出：源文件在 file-size 棘轮上，加工具先搬测试）。
use super::*;

/// 状态值的**第二份口径**（工具描述 + JSON-schema enum）必须与单一真相源一致。
/// 描述是长中文串、不便改成 `format!`（与串里既有的 `{}` 冲突），所以这里用
/// 断言把一致性钉住，而不是把真相源拆回两处各自维护。
#[test]
fn todo_status_copies_match_single_source() {
    let hint = todo::todo_status_hint();
    let expect = todo::todo_status_enum();
    let defs = builtin_tool_definitions();
    let mut enum_sites = 0usize;
    for name in ["todo", "task"] {
        let def = defs
            .iter()
            .find(|d| d.name == name)
            .unwrap_or_else(|| panic!("工具 {name} 不在 TOOL_CATALOG 里"));
        assert!(
            def.description.contains(&hint),
            "{name} 的 description 列出的可选项与 TODO_STATUSES 不一致"
        );
        if let Some(arr) = def.input_schema.pointer("/properties/status/enum") {
            assert_eq!(arr, &expect, "{name} 的 status enum 与单一真相源不一致");
            enum_sites += 1;
        }
    }
    assert_eq!(
        enum_sites, 1,
        "task 的 status 属性该有 enum（todo 的 status 在 items 内）—— 扫到 {enum_sites} 处说明 schema 结构变了"
    );
}

/// 校验白名单不得再出现手抄副本（原三处 `matches!` 已合并进
/// `todo::validate_todo_status`）。
#[test]
fn todo_status_whitelist_has_no_handwritten_copies() {
    let banned = "\"pending\" | \"in_progress\" | \"completed\"";
    for rel in [
        "src/ai_chat/tools/todo.rs",
        "src/ai_chat/tools/task_tools.rs",
        "src/ai_chat/tools/mod.rs",
    ] {
        let src = std::fs::read_to_string(format!("{}/{}", env!("CARGO_MANIFEST_DIR"), rel))
            .unwrap_or_else(|e| panic!("{rel} 读取失败: {e}"));
        assert!(!src.contains(banned), "{rel} 又出现手抄的 matches! 白名单");
    }
    // 说明：`matches!(t.status.as_str(), "pending" | "in_progress")` 是「未完成」
    // 子集判定而非白名单（没有"非法值"概念），保留字面量是有意的。
}

/// 迁移快照：原 tool_loop::tool_danger_level 名称白名单（Safe 集）+ goal_control
/// （定义本就是 Safe，旧白名单漏列、依赖前端声明兜底——目录统一后不再有此空档）
/// + context_fold（Safe：仅登记窗口折叠请求）。
/// 2026-12-06：只读 / 写并存的工具合并为单一 action 工具后，目录级一律 Confirm（不再有单独的 Safe 任务/配置读取工具）。
#[test]
fn test_catalog_danger_matches_legacy_whitelist() {
    // 合并工具（task/config/skill/mcp/vision）与 exec_job 的目录等级取最严的 Confirm，
    // 只读/写的细分由 `effective_danger_level` 按 action 决定（见 test_effective_danger_level_merged_tools_by_action）
    let legacy_safe = [
        "memory",
        "read",
        "grep",
        "glob",
        "websearch",
        "todo",
        "memory_write",
        "show_float",
        "live2d_act",
        "speak", // 2026-10-14 身体表达：只下发前端事件
        "send_sticker",
        "goal_control",
        "context_fold",
        // desktop_task 按 2026-11-10 用户裁决免确认
        "desktop_task",
        // 2026-11-27：主人的回答即确认，offered 闸拦「替主人决定」
        "evolution_decide",
        // 2026-12-14：日志自省只读工具
        "read_console",
        // 2026-12-14：夜璃自身窗口控制工具
        "yeli_window",
    ];
    for m in TOOL_CATALOG {
        assert_eq!(
            m.danger == DangerLevel::Safe,
            legacy_safe.contains(&m.name),
            "{} danger 分类应与迁移前白名单一致（实际 {:?}）",
            m.name,
            m.danger
        );
    }
}

/// 迁移快照：原 tool_loop::is_concurrency_safe 并行组
#[test]
fn test_catalog_concurrent_matches_legacy_classifier() {
    let legacy_concurrent = [
        "read",
        "grep",
        "glob",
        "websearch",
        "webfetch",
        "memory",
        "read_console",
    ];
    for m in TOOL_CATALOG {
        assert_eq!(
            m.concurrent,
            legacy_concurrent.contains(&m.name),
            "{} concurrent 分类应与迁移前分类器一致",
            m.name
        );
    }
}

/// 迁移快照：原 stream::REPORT_TURN_SAFE_TOOLS 汇报回合放行集
#[test]
fn test_catalog_report_safe_matches_legacy_const() {
    // task / config / skill 是合并后的 action 工具：按名放行（汇报回合要能核对子代理任务、读配置与技能），
    // 真正的放行在 dispatch 侧按 action 收窄到只读子集（见 test_report_turn_call_safe_narrows_merged_tools_by_action）
    let legacy_report_safe = [
        "read",
        "grep",
        "glob",
        "websearch",
        "task",
        "skill",
        "memory",
        "memory_write",
        "config",
        "read_console",
    ];
    for m in TOOL_CATALOG {
        assert_eq!(
            m.report_safe,
            legacy_report_safe.contains(&m.name),
            "{} report_safe 分类应与迁移前清单一致",
            m.name
        );
    }
}

/// 目录 ↔ builtin_tool_definitions 双向一致：名字集合与 danger 等级都不得漂移
#[test]
fn test_catalog_matches_builtin_definitions() {
    let defs = builtin_tool_definitions();
    for d in &defs {
        let m = tool_meta(&d.name).unwrap_or_else(|| panic!("{} 缺少 TOOL_CATALOG 条目", d.name));
        assert!(m.builtin, "{} 应标记 builtin=true", d.name);
        assert_eq!(m.danger, d.danger_level, "{} danger 与定义不一致", d.name);
    }
    for m in TOOL_CATALOG.iter().filter(|m| m.builtin) {
        assert!(
            defs.iter().any(|d| d.name == m.name),
            "{} 缺少 builtin_tool_definitions 定义",
            m.name
        );
    }
}

/// 日常集定型：17 件套 = `bash` 或 `shell`（按 exec.backend 互斥选 1 个）+ memory + memory_write
/// + todo + ask + evolution_decide + send_sticker + read + glob + edit + write + vision + speak
/// + websearch + read_console + yeli_window + show_float。task / config / skill / mcp 等仍不属于日常集。
#[test]
fn test_minimal_tool_set_is_the_daily_roster() {
    use crate::exec_runtime::ExecBackendKind;
    for (kind, exec, other) in [
        (ExecBackendKind::GitBash, "bash", "shell"),
        (ExecBackendKind::PowerShell, "shell", "bash"),
    ] {
        let defs = minimal_tool_definitions(kind);
        let mut names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        names.sort_unstable();
        let mut expected = vec![
            exec,
            "memory",
            "memory_write",
            "todo",
            "ask",
            "evolution_decide",
            "send_sticker",
            "read",
            "glob",
            "edit",
            "write",
            "vision",
            "speak",
            "websearch",
            "read_console",
            "yeli_window",
            "show_float",
        ];
        expected.sort_unstable();
        assert_eq!(names, expected, "{kind:?} 日常集应恰为 17 件套");
        assert!(!names.contains(&other), "{kind:?} 下 {other} 不得出现");
        for dropped in [
            "task", "config", "skill", "mcp", "grep", "webfetch", "im_send",
        ] {
            assert!(
                !names.contains(&dropped),
                "{dropped} 不属于日常集: {names:?}"
            );
        }
    }
}

/// 互斥注入：对任意工具列表（含全量 builtin）应用 `select_exec_tool` 后，任一配置下只出现
/// `bash` 或 `shell` 之一，绝不同时出现；其余工具一个不动。
#[test]
fn test_exec_tool_injection_is_mutually_exclusive() {
    use crate::exec_runtime::ExecBackendKind;
    let all = builtin_tool_definitions();
    let all_names: Vec<String> = all.iter().map(|d| d.name.clone()).collect();
    assert!(
        all_names.contains(&"bash".to_string()) && all_names.contains(&"shell".to_string()),
        "静态目录里两者都定义（注入时互斥）"
    );
    for (kind, keep, drop) in [
        (ExecBackendKind::GitBash, "bash", "shell"),
        (ExecBackendKind::PowerShell, "shell", "bash"),
    ] {
        let picked = select_exec_tool(all.clone(), kind);
        let names: Vec<&str> = picked.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&keep), "{kind:?} 应保留 {keep}");
        assert!(!names.contains(&drop), "{kind:?} 不得同时暴露 {drop}");
        assert_eq!(picked.len(), all.len() - 1, "只剔除另一个命令行工具");
        // 审计后的所有消费面：日常集 / 本地日常（含委派）同样互斥
        for set in [
            minimal_tool_definitions(kind),
            local_minimal_tools(&[], kind),
        ] {
            let n: Vec<&str> = set.iter().map(|d| d.name.as_str()).collect();
            assert_eq!(
                n.iter().filter(|x| **x == "bash" || **x == "shell").count(),
                1,
                "{kind:?}: {n:?}"
            );
        }
    }
    // 不含命令行工具的列表原样返回
    let plain = vec![all.iter().find(|d| d.name == "read").cloned().unwrap()];
    assert_eq!(
        select_exec_tool(plain.clone(), ExecBackendKind::PowerShell).len(),
        plain.len()
    );
}

/// 本地日常回合 = 日常 17 件套 + 前端声明的 `delegate_to_*`；其它前端工具丢弃、重名去重。
#[test]
fn test_local_minimal_tools_adds_delegates_only() {
    use crate::ai_chat::types::{DangerLevel, ToolDefinition};
    use crate::exec_runtime::ExecBackendKind;
    let mk = |name: &str| ToolDefinition {
        name: name.into(),
        description: String::new(),
        input_schema: serde_json::json!({}),
        output_schema: None,
        danger_level: DangerLevel::Safe,
    };
    let front = vec![
        mk("delegate_to_opencode"),
        mk("delegate_to_codex"),
        mk("delegate_to_codex"),
        mk("memory"),
        mk("read"),
        mk("shell"),
    ];
    let tools = local_minimal_tools(&front, ExecBackendKind::GitBash);
    let names: Vec<&str> = tools.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names.len(), 17 + 2, "17 件套 + 2 个委派: {names:?}");
    assert!(names.contains(&"delegate_to_opencode") && names.contains(&"delegate_to_codex"));
    assert!(
        names.contains(&"read") && !names.contains(&"shell"),
        "{names:?}"
    );
    assert_eq!(
        names.iter().filter(|n| **n == "memory").count(),
        1,
        "memory 不重复"
    );
    // 前端什么都没声明（或委派全不可用）→ 仍是完整的 17 件套
    assert_eq!(
        local_minimal_tools(&[], ExecBackendKind::PowerShell).len(),
        17
    );
}

/// IM（QQ/微信）远程回合：仍是 Minimal 日常集（含 send_sticker），但不含任何命令行工具（也不带委派）。
#[test]
fn test_remote_minimal_tools_exclude_command_line() {
    let defs = remote_minimal_tool_definitions();
    let mut names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "ask",
            "edit",
            "evolution_decide",
            "glob",
            "memory",
            "memory_write",
            "read",
            "read_console",
            "send_sticker",
            "show_float",
            "speak",
            "todo",
            "vision",
            "websearch",
            "write",
            "yeli_window",
        ],
        "IM 日常集 = 17 件套 − 命令行（共 16 个）"
    );
    assert!(!names.iter().any(|n| n.starts_with("delegate_to_")));
}

/// exec_job 按 action 分流危险等级：list/output → Safe，kill → Confirm；
/// 缺省/未知 action/坏 JSON 一律 fail-closed 为 Confirm。其余工具等于目录等级。
#[test]
fn test_effective_danger_level_exec_job_by_action() {
    for (args, want) in [
        (r#"{"action":"list"}"#, DangerLevel::Safe),
        (r#"{"action":"output","task_id":"t1"}"#, DangerLevel::Safe),
        (r#"{"action":"kill","task_id":"t1"}"#, DangerLevel::Confirm),
        ("{}", DangerLevel::Confirm),
        (r#"{"action":"purge"}"#, DangerLevel::Confirm),
        (r#"{"action":3}"#, DangerLevel::Confirm),
        ("not json", DangerLevel::Confirm),
        ("", DangerLevel::Confirm),
    ] {
        assert_eq!(
            effective_danger_level("exec_job", args),
            want,
            "args={args:?}"
        );
    }
    // 目录等级的工具不受参数影响
    assert_eq!(
        effective_danger_level("read", r#"{"action":"kill"}"#),
        DangerLevel::Safe
    );
    assert_eq!(effective_danger_level("bash", "{}"), DangerLevel::Confirm);
    assert_eq!(effective_danger_level("shell", "{}"), DangerLevel::Confirm);
    assert_eq!(
        effective_danger_level("no_such_tool", "{}"),
        DangerLevel::Confirm
    );
}

/// 命令行/后台任务工具已合并：旧名不得残留在目录或定义里（零兼容，不留别名）。
#[test]
fn test_legacy_exec_tool_names_are_gone() {
    let defs = builtin_tool_definitions();
    for legacy in ["shell_env", "bash_output", "bash_list", "bash_kill"] {
        assert!(
            tool_meta(legacy).is_none(),
            "{legacy} 不应再在 TOOL_CATALOG"
        );
        assert!(
            !defs.iter().any(|d| d.name == legacy),
            "{legacy} 不应再有定义"
        );
    }
    let exec_job = defs
        .iter()
        .find(|d| d.name == "exec_job")
        .expect("exec_job 定义");
    assert_eq!(
        exec_job.input_schema["properties"]["action"]["enum"],
        serde_json::json!(["list", "output", "kill"])
    );
    assert_eq!(
        exec_job.input_schema["required"],
        serde_json::json!(["action"])
    );
    assert!(
        !tool_meta("exec_job").unwrap().minimal,
        "exec_job 不进日常集"
    );
    for name in ["bash", "shell"] {
        let d = defs.iter().find(|d| d.name == name).unwrap();
        assert!(
            d.input_schema["properties"].get("cwd").is_none(),
            "{name}: cwd 由会话持久，不再有 cwd 参数"
        );
        assert_eq!(d.input_schema["properties"]["timeout_secs"]["minimum"], 1);
        assert!(
            d.description.contains("exec_job"),
            "{name}: 转后台引导需指向 exec_job"
        );
        assert!(d.description.contains("90s"));
    }
}

/// 不变式：report_safe / minimal 必为 Safe 级——**例外只有三类**：无条件确认门族（ask/im_send）、
/// 命令行工具（bash/shell）与受确认门/action 分级保护的写类工具（write/edit/vision）。
///
/// 原意是「汇报与陪聊不放行确认级工具，免得日常聊天时冷不丁弹窗打扰」。
/// `ask` 不违背这个原意：它的弹窗**就是功能本身**（提问要人答），
/// 且走无条件门 + 不可 session grant，不会被静默放行。
/// bash/shell 是日常集的「轻量命令行」槽位（用户已裁决进日常集）：它们不满足「无条件门」，
/// 但必须满足「不可 session grant」（会话级放行 = 该会话内任意命令静默发生），
/// 其边界是 dispatch 确认门 + `ExecPolicy` 快路径；IM 回合不注入它们（见 remote 一测）。
/// write/edit 为 Confirm 级，受 `tools.confirmWrites` 门控；vision 目录级 Confirm 但
/// `effective_danger_level` 按 action 分级（read → Safe，screenshot → Confirm，捕获全屏内容）。
///
/// 例外名单自身也受检：名字列在这里却不同时满足其族的门条件，就说明例外被滥用成漏洞了。
#[test]
fn test_report_safe_and_minimal_imply_safe_or_unconditional_gate() {
    const UNCONDITIONAL_EXCEPTIONS: &[&str] = &["ask", "im_send"];
    const COMMAND_LINE_EXCEPTIONS: &[&str] = &["bash", "shell"];
    const WRITE_GATE_EXCEPTIONS: &[&str] = &["write", "edit"];
    const ACTION_GRADED_EXCEPTIONS: &[&str] = &["vision"];
    for m in TOOL_CATALOG {
        if m.report_safe {
            // 例外：按 action 分级的合并工具——目录等级取最严的 Confirm，
            // 汇报回合只放行 report_safe_actions 里的只读 action，且它们必须真的是 Safe 级
            match report_safe_actions(m.name) {
                None => assert_eq!(
                    m.danger,
                    DangerLevel::Safe,
                    "{} report_safe 但非 Safe",
                    m.name
                ),
                Some(actions) => {
                    for a in actions {
                        let args = format!(r#"{{"action":"{a}"}}"#);
                        assert_eq!(
                            effective_danger_level(m.name, &args),
                            DangerLevel::Safe,
                            "{} 汇报回合放行的 action={a} 必须是 Safe 级",
                            m.name
                        );
                    }
                }
            }
        }
        // 汇报回合不放行任何例外（report_safe 已单独断言为 Safe）
        if m.minimal
            && !UNCONDITIONAL_EXCEPTIONS.contains(&m.name)
            && !COMMAND_LINE_EXCEPTIONS.contains(&m.name)
            && !WRITE_GATE_EXCEPTIONS.contains(&m.name)
            && !ACTION_GRADED_EXCEPTIONS.contains(&m.name)
        {
            assert_eq!(m.danger, DangerLevel::Safe, "{} minimal 但非 Safe", m.name);
        }
        // 例外项必须真的持无条件门且不可 grant
        if UNCONDITIONAL_EXCEPTIONS.contains(&m.name) {
            let p = confirm_gate_policy(m.name);
            assert!(p.unconditional, "{} 在例外名单里却不是无条件门", m.name);
            assert!(
                !p.session_grantable,
                "{} 在例外名单里却可 session grant——例外成了漏洞",
                m.name
            );
        }
        // 命令行例外：Confirm 级 + 不可 session grant + 不进汇报回合
        if COMMAND_LINE_EXCEPTIONS.contains(&m.name) {
            assert_eq!(m.danger, DangerLevel::Confirm, "{} 应为 Confirm", m.name);
            assert!(!m.report_safe, "{} 不得进汇报回合", m.name);
            assert!(
                !confirm_gate_policy(m.name).session_grantable,
                "{} 不得 session grant（会话级放行 = 任意命令静默发生）",
                m.name
            );
        }
        // 写类例外：Confirm 级 + 不进汇报回合（受 tools.confirmWrites 门控）
        if WRITE_GATE_EXCEPTIONS.contains(&m.name) {
            assert_eq!(m.danger, DangerLevel::Confirm, "{} 应为 Confirm", m.name);
            assert!(!m.report_safe, "{} 不得进汇报回合", m.name);
        }
        // action 分级例外：目录级 Confirm + 只读 action 为 Safe + 不进汇报回合
        if ACTION_GRADED_EXCEPTIONS.contains(&m.name) {
            assert_eq!(
                m.danger,
                DangerLevel::Confirm,
                "{} 目录级应为 Confirm",
                m.name
            );
            assert!(!m.report_safe, "{} 不得进汇报回合", m.name);
            assert_eq!(
                effective_danger_level(m.name, r#"{"action":"read"}"#),
                DangerLevel::Safe,
                "{} 的 read action 应为 Safe",
                m.name
            );
            assert_eq!(
                effective_danger_level(m.name, r#"{"action":"screenshot"}"#),
                DangerLevel::Confirm,
                "{} 的 screenshot action 应为 Confirm",
                m.name
            );
        }
    }
}

/// 内置工具边界：memory 是回忆工具（claims 覆盖但非 builtin 路由）
#[test]
fn test_is_builtin_tool_boundary() {
    assert!(is_builtin_tool("read"));
    assert!(is_builtin_tool("bash"));
    assert!(!is_builtin_tool("memory"));
    assert!(!is_builtin_tool("delegate_to_opencode"));
    assert!(!is_builtin_tool("mcp_some_tool"));
}

/// 不变式（设计稿 §2.4 守卫①）：`irreversible` ⇒ `danger == Confirm`。
/// 违反意味着"不可逆操作"落在 Safe 档 → **直执行**（连确认门都不进）。
#[test]
fn test_catalog_irreversible_implies_confirm_danger() {
    for m in TOOL_CATALOG.iter().filter(|m| m.irreversible) {
        assert_eq!(
            m.danger,
            DangerLevel::Confirm,
            "irreversible 工具 '{}' 必须是 Confirm（否则不可逆操作会走 Safe 直执行）",
            m.name
        );
    }
}

/// 不变式（设计稿 §2.4 守卫②）：`irreversible` 集合的**快照**——不得悄悄扩大。
/// 新增一条必须显式改本测试，从而被迫复核"它是否真的工具级、与 args 无关、无逆操作"。
///
/// ⚠️ **本集合与 D4 的"门集"是两个独立集合**（跨语义复用会静默扩大弹窗面）：
/// - 本列 = 静态属性（`ToolMeta`，定义"什么操作不可逆"）；
/// - D4 门集 = `confirm_gate_policy` 里"每次必弹"的名单（定义"哪些要拦"），
///   按 D4 裁定**目前为空**（`task` 的 stop 是急停安全阀；`exec_job` 的 kill 由 args 决定，不在本列）。
/// 给本列加一项**不会**自动让它需要确认；反之亦然。
#[test]
fn test_catalog_irreversible_snapshot() {
    // 文件删除工具已移除（删除走 bash/shell 的确认门）；task 的 stop 是 action 级而非工具级
    const EXPECTED: &[&str] = &[];
    // 排序后比较：本测试锁的是**集合**，不应因 catalog 里的排列顺序变化而误报
    let mut actual: Vec<&str> = TOOL_CATALOG
        .iter()
        .filter(|m| m.irreversible)
        .map(|m| m.name)
        .collect();
    actual.sort_unstable();
    assert_eq!(
        actual, EXPECTED,
        "irreversible 集合变化必须是有意的（并复核 D4 门集是否受影响）"
    );
}

/// 快照（细化 §B.1 Step 5 列为缺项，2026-09-19 补）：`TOOL_CATALOG` 的条数。
///
/// 为什么需要：catalog 是本项目**唯一的静态工具真相源**，被三条链共享——
/// 注入（`stream.rs` 的 `builtin_tool_definitions`）、门策略（`confirm_gate_policy`）、
/// 危险等级（`tool_danger_level` 的兜底）。条数变化本身无害，但它**总会**伴随
/// "新工具的 danger / concurrent / report_safe / minimal / irreversible 五列填对没有"
/// 这一类问题——而其余 6 条 `test_catalog_*` 守卫只做**跨列一致性**（旧清单 vs 新表），
/// 对"两边同时漏登记一个新工具"是盲的。本测试提供一个**必须显式改**的锚点：
/// 加工具时被迫停下来问一句"五列都填了吗"。
///
/// ⚠️ 它**不**断言 `builtin_tool_definitions`（那是 31 条，见 `stream.rs` 的
/// `all.len() == 31` 锚——catalog 多出的 1 条是 memory 回忆工具，
/// 由 runtime 侧注入而非前端定义表）。两个数字不同是**正确的**，勿"对齐"它们。
#[test]
fn test_catalog_len_snapshot() {
    // 32 = 31 内置 + memory 回忆工具 1 条（2026-12-14 新增 yeli_window）。
    // 2026-12-06 业务工具清算：删文件删除 / 复制 /
    // 列目录 / 补丁 / plan / history 共 6 个工具，8 个任务工具 → task、配置读+写 → config、
    // 技能库读+管理 → skill、MCP 管理+说明 → mcp、截屏+读图 → vision、
    // 图像生成/改画 → media_image（共 -12）：48 - 6 - 12 = 30
    const EXPECTED: usize = 32;
    assert_eq!(
        TOOL_CATALOG.len(),
        EXPECTED,
        "TOOL_CATALOG 条数变化：新增/删除工具必须显式改本快照，\
         并逐列复核 danger / concurrent / report_safe / minimal / irreversible"
    );
}

/// 快照：`confirm_gate_policy` 的**无条件门且不可 grant**家族。
///
/// 这一族的两条工具**不接受**会话级 grant——grant 的语义是「这类操作以后别再问我」，
/// 而它们每次的理由/对象都不同：`ask` 是向用户提问本身、`im_send` 以 owner 名义对外发消息。
/// 会话级放行 = 让这些动作静默发生。
///
/// 本测试断言**名单**（谁属于这一族），并额外断言 `session_grantable` 全为 false——
/// 否则给这一族加上 grant 读取时名单断言不会红。
#[test]
fn test_confirm_gate_policy_unconditional_family_snapshot() {
    let mut unconditional: Vec<&str> = TOOL_CATALOG
        .iter()
        .map(|m| m.name)
        .filter(|n| confirm_gate_policy(n).unconditional)
        .collect();
    unconditional.sort_unstable();
    assert_eq!(
        unconditional,
        vec!["ask", "im_send"],
        "无条件门家族变化必须是有意的——每一条都意味着「auto 模式也拦」"
    );
    // 同一族的第二个性质：不可 session grant。缺了这条，
    // 把某条改成 `session_grantable: true` 时上面的名单断言**不会红**。
    for name in &unconditional {
        assert!(
            !confirm_gate_policy(name).session_grantable,
            "无条件门工具 '{name}' 不得可 session grant（会话级放行 = 该动作静默发生）"
        );
    }
}

/// **执行器真值锚（2026-09-23 D2/A-1）**：`memory` 工具 schema 声明的 `limit`
/// 缺省值必须等于执行器真实缺省（`retrieval::TOOL_DEFAULT_TOP_K`）。
///
/// 拦什么：schema 是给 LLM 看的契约，执行器是 Rust 侧真值。二者不符时 LLM 会被
/// 告知"默认 10"而实际拿到 5 —— 此前两端都写 10、无人发现，正是因为**没有任何
/// 测试比对过 schema 的 default 与执行器常量**（跨端锚只比 description，
/// 见 `drift_guard::test_recall_tool_definitions_match_frontend_mirror`）。
///
/// ⚠️ 消歧方向：不符时改 **schema**（零行为变化）；改 `TOOL_DEFAULT_TOP_K` 是
/// 行为变化，裁决已否决。
#[test]
fn test_memory_tool_schema_default_matches_executor() {
    let defs = recall_tool_definitions();
    let memory = defs
        .iter()
        .find(|d| d.name == "memory")
        .expect("memory 工具定义缺失");
    let declared = memory.input_schema["properties"]["limit"]["default"]
        .as_u64()
        .expect("memory.limit.default 必须是数字（schema 形状已变，锚点需同步）");
    assert_eq!(
        declared as usize,
        crate::anima::retrieval::TOOL_DEFAULT_TOP_K,
        "memory 工具 schema 的 limit 缺省值（{declared}）与执行器真值（{}）不符 —— \
         契约在骗 LLM。修法：把 schema 改成执行器真值，**不要**改 TOOL_DEFAULT_TOP_K",
        crate::anima::retrieval::TOOL_DEFAULT_TOP_K
    );
}
