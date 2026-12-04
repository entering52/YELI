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
    for name in ["todo", "task_list", "task_update"] {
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
        enum_sites, 2,
        "task_list / task_update 都该有 status enum —— 扫到 {enum_sites} 处说明 schema 结构变了"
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
/// + new_context_window（迁移后新增，Safe：仅登记窗口标志）
#[test]
fn test_catalog_danger_matches_legacy_whitelist() {
    let legacy_safe = [
        "memory",
        "history",
        "read",
        "grep",
        "glob",
        "websearch",
        "todo",
        "plan",
        "task_list",
        "task_get",
        "task_output",
        "skill",
        "memory_write",
        "task_wait",
        "config_get",
        "read_image",
        "show_float",
        "live2d_act",
        "speak", // 2026-10-14 身体表达：只下发前端事件
        "send_sticker",
        "shell_env",
        "bash_output",
        "bash_list",
        "goal_control",
        "new_context_window",
        // 2026-09-13 批量 2：list_files（只读列目录）归入 Safe 集
        "list_files",
        // mcp_doc 只读；desktop_task 按 2026-11-10 用户裁决免确认
        "mcp_doc",
        "desktop_task",
        "task_view",
        // 2026-11-27：主人的回答即确认，offered 闸拦「替主人决定」
        "evolution_decide",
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
        "history",
        "task_list",
        "task_get",
        "task_output",
        "config_get",
        "bash_output",
        "bash_list",
        "read_image",
        // 2026-09-13 批量 2：list_files（只读列目录）→ 并行组
        "list_files",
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
    let legacy_report_safe = [
        "read",
        "grep",
        "glob",
        "websearch",
        "task_list",
        "task_get",
        "task_output",
        "task_wait",
        "skill",
        "memory",
        "history",
        "memory_write",
        "config_get",
        // 2026-09-13 批量 2：list_files 只读 → 汇报回合放行
        "list_files",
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

/// 闲聊集迁移快照：memory（单一回忆入口）+ websearch/todo/task_list/task_get/memory_write
#[test]
fn test_chat_tool_set_matches_legacy_composition() {
    let defs = chat_tool_definitions();
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    for expected in [
        "memory",
        "websearch",
        "todo",
        "task_list",
        "task_get",
        "memory_write",
        // 2026-09-15 新增：计划档的两件"求人"工具——ask 是该档唯一的结构化
        // 提问通道；switch_mode 是该档唯一的能力提升通道。二者均无条件门 +
        // 不可 grant（见 test_report_safe_and_chat_tool_imply_safe_or_unconditional_gate）
        "ask",
        "switch_mode",
        "task_view",
        // 2026-11-27：主人在闲聊里答应/拒绝进化提案，她要能当场照办
        "evolution_decide",
    ] {
        assert!(
            names.contains(&expected),
            "计划集应含 {expected}: {names:?}"
        );
    }
    assert_eq!(names.len(), 10, "计划集为 10 个: {names:?}");
    // 2026-12-04：memory + history 收口为单一回忆入口——模型只看得到 memory（history 是不再注入的兼容别名）
    assert!(
        !names.contains(&"history"),
        "history 不得再注入闲聊集: {names:?}"
    );
}

/// 不变式：report_safe / chat_tool 必为 Safe 级——**例外只有无条件确认门族**。
///
/// 原意是「汇报与陪聊不放行确认级工具，免得闲聊时冷不丁弹窗打扰」。
/// `ask` / `switch_mode` 不违背这个原意：它们的弹窗**就是功能本身**
/// （提问要人答、切模式要人准），且二者走无条件门 + 不可 session grant，
/// 不会被静默放行——打扰是有意的，不是副作用。
///
/// 例外名单自身也受检：名字列在这里却不同时满足「无条件门 + 不可 grant」，
/// 就说明例外被滥用成漏洞了。
#[test]
fn test_report_safe_and_chat_tool_imply_safe_or_unconditional_gate() {
    const UNCONDITIONAL_EXCEPTIONS: &[&str] = &["ask", "im_send", "switch_mode"];
    for m in TOOL_CATALOG {
        if m.report_safe {
            assert_eq!(
                m.danger,
                DangerLevel::Safe,
                "{} report_safe 但非 Safe",
                m.name
            );
        }
        // 汇报回合不放行任何例外（report_safe 已单独断言为 Safe）
        if m.chat_tool && !UNCONDITIONAL_EXCEPTIONS.contains(&m.name) {
            assert_eq!(
                m.danger,
                DangerLevel::Safe,
                "{} chat_tool 但非 Safe",
                m.name
            );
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
    }
}

/// 内置工具边界：memory/history 是回忆工具（claims 覆盖但非 builtin 路由）
#[test]
fn test_is_builtin_tool_boundary() {
    assert!(is_builtin_tool("read"));
    assert!(is_builtin_tool("bash"));
    assert!(!is_builtin_tool("memory"));
    assert!(!is_builtin_tool("history"));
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
///   按 D4 裁定**只含 `delete_file`**（`task_stop`/`bash_kill` 是急停安全阀）。
/// 给本列加一项**不会**自动让它需要确认；反之亦然。
#[test]
fn test_catalog_irreversible_snapshot() {
    const EXPECTED: &[&str] = &["bash_kill", "delete_file", "task_stop"];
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
/// "新工具的 danger / concurrent / report_safe / chat_tool / irreversible 五列填对没有"
/// 这一类问题——而其余 6 条 `test_catalog_*` 守卫只做**跨列一致性**（旧清单 vs 新表），
/// 对"两边同时漏登记一个新工具"是盲的。本测试提供一个**必须显式改**的锚点：
/// 加工具时被迫停下来问一句"五列都填了吗"。
///
/// ⚠️ 它**不**断言 `builtin_tool_definitions`（那是 50 条，见 `stream.rs` 的
/// `all.len() == 50` 锚——catalog 多出的 2 条是 memory/history 回忆工具，
/// 由 runtime 侧注入而非前端定义表）。两个数字不同是**正确的**，勿"对齐"它们。
#[test]
fn test_catalog_len_snapshot() {
    // 52 = 50 内置（含 2026-10-14 live2d_act / speak / send_sticker、2026-09-15 switch_mode、
    // 2026-09-24/25 媒体生成 3 条、批225 mcp_doc、2026-11-03 desktop_task、2026-11 task_view、
    // 2026-11-27 evolution_decide）+ memory/history 回忆工具 2 条
    const EXPECTED: usize = 52;
    assert_eq!(
        TOOL_CATALOG.len(),
        EXPECTED,
        "TOOL_CATALOG 条数变化：新增/删除工具必须显式改本快照，\
         并逐列复核 danger / concurrent / report_safe / chat_tool / irreversible"
    );
}

/// 快照：`confirm_gate_policy` 的**无条件门且不可 grant**家族。
///
/// 这一族的三条工具**不接受**会话级 grant——grant 的语义是「这类操作以后别再问我」，
/// 而它们每次的理由/方向/对象都不同：模式切换改的是**权限边界**、`ask` 是向用户提问
/// 本身、`im_send` 以 owner 名义对外发消息。会话级放行 = 让这些动作静默发生。
///
/// 与 `test_dispatch_switch_mode_unconditional_gate_rejected`（`runtime/agent_loop.rs`）
/// 的分工：那里断言**行为**（auto 模式下仍弹窗 + 已有 grant 也不生效），
/// 这里断言**名单**（谁属于这一族）。两者一起才拦得住"把某工具挪出这一族"
/// ——只改名单会让行为测试红，只改行为实现（比如给这一族加上 grant 读取）会让本测试绿而漏检，
/// 所以本测试额外断言 `session_grantable` 全为 false。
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
        vec!["ask", "im_send", "switch_mode"],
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
