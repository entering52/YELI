// L3 Agent 核心 — 回合验证观测（2026-09-19，设计稿 §6 的 a 档）
// 职责: 从本回合已执行的工具名集合里判定「有文件改动但没有任何验证」这一形态，产出警告文本
// 规则: 设计稿 §6.3「三档，只做第一档」· §10「不做 Verification 硬门」
//
// # 这一档要解决的问题
//
// 模型「声称完成但没验证过」此前**完全没有痕迹**。`validate_tool_output`
// （见 `runtime/agent_loop.rs`）只做**输出契约**校验（bash 的 stderr 非空、
// websearch 返回空串等），它回答的是"工具输出格式对不对"，不是"改完有没有验证"。
// 于是"改了 3 个文件、一次都没跑过"这种回合，在所有日志里与"改完跑了测试"长得一模一样。
//
// # 为什么只做这一档（a 档）
//
// 设计稿 §6.3 列了三档，只做 a 档：
// - **a（本模块）** 推一条 `TurnOutcome.warnings`——**零功能行为**，无消费方；
// - b（强制收尾轮前注入结构化提示）：有风险（可能引死循环），待 a 跑稳再议；
// - c（无验证拒绝 `Finish` 硬门）：**不做**——会把"改一个 typo"也拖进验证流程。
//
// 是否让 `warnings` 降级 GoalEngine 的步骤成功判定 = **独立产品决策 D6**，
// **未拍板前不得做**（见 `docs/AgentLoop 归位 · 本轮剩余任务与验收标准.md` §3）。
// 本模块因此**只产出字符串**，不读任何状态、不改任何判定。
//
// # 两条已知偏差（**方向均为低估**，不是"测到没有问题"）
//
// 1. **`bash` 的只读调用被当成"已验证"**：`git status` / `ls` 与 `cargo test` 在本模块
//    眼里没有区别（只看工具名，不看参数）。⇒ **漏报**。要治需要解析命令行，而
//    `ai_chat/tools/path_gate.rs` 已论证「不对命令行做解析/强制」（两家参照实现都不做，
//    opencode 自标 `advisory only`）——同一条理由在这里同样成立。
// 2. **`bash`/`shell` 里的写操作不可见**：`shell → rm x` 改了文件，但本模块只看到
//    "跑了 shell"，会判成"已验证"。⇒ **漏报**（与上一条同源）。
//
// 两条都朝"少报"而非"多报"——对本档的用途（可观测的软信号）是正确的取舍：
// 多报会产生噪音并让这个信号迅速失去价值。
//
// # 数据来源与覆盖边界
//
// 入参是本回合**实际调用过的工具名**（`ToolCallRegistry`，由 `execute_tool_batch`
// 在扇出前逐个登记，跨全部反馈轮累计）。两点边界：
// - 计的是**执行意图**而非"执行成功"——同批内因连续失败被 `Y13b` 中断的调用**也**登记了。
//   对本档够用（"尝试过写"本身就是要看的形态）；若将来需要精确到成功，需另加数据源。
// - 未 `manage` `ToolCallRegistry` 时（mock/无 goal 路径）登记处安全降级为空集合 →
//   本模块返回 `None`（**不产出**，而非产出错误信号）。

/// 会**改动文件系统**的工具名（判定"有没有尝试改动"的唯一真相源）。
///
/// ⚠️ 这是**独立于 `ToolMeta.irreversible` 的另一个维度**，两者不可互相派生：
/// - `irreversible` = "该操作**无逆操作**"（`delete_file` / `task_stop` / `bash_kill`）；
/// - 本列 = "该操作**会写盘**"（`write` / `edit` 可被再覆盖，故 irreversible=false，但它们是典型的改动）。
/// 拿 `irreversible` 当本列用会漏掉 `write`/`edit`（最常需要验证的两类），
/// 反而把 `task_stop`/`bash_kill`（不写文件）算成改动 —— 两个方向都错。
///
/// 只收**确实是文件内容变更**的工具。有意**不收**：
/// - `read` / `grep` / `glob` / `list_files`：只读；
/// - `bash` / `shell`：既是**改动**来源也是**验证**来源，语义由参数决定，
///   只按名字无法区分 → 归入 `VERIFICATION_TOOLS` 一侧（见该常量的偏差说明）；
/// - `task_create` / `task_stop` / `todo` 等：改的是任务状态，不是文件。
pub(crate) const MUTATION_TOOLS: &[&str] =
    &["write", "edit", "delete_file", "copy_files", "apply_patch"];

/// 视为"做过验证"的工具名。
///
/// **有意保守**：只认通用命令执行面。构建/测试/lint 全都要经它们发起，故这是
/// "模型跑过东西"的最宽且最可靠的单一信号。代价见模块头的两条低估偏差。
pub(crate) const VERIFICATION_TOOLS: &[&str] = &["bash", "shell"];

/// 本回合"改了东西但没验证过" → `Some(警告文本)`；否则 `None`。
///
/// 纯函数：不读全局状态、不 emit、不写盘。同一输入恒返回同一输出（可表驱动测试）。
pub(crate) fn unverified_mutation_warning(tool_calls: &[String]) -> Option<String> {
    let mutated: Vec<&str> = tool_calls
        .iter()
        .filter(|n| MUTATION_TOOLS.contains(&n.as_str()))
        .map(|n| n.as_str())
        .collect();
    if mutated.is_empty() {
        return None;
    }
    if tool_calls
        .iter()
        .any(|n| VERIFICATION_TOOLS.contains(&n.as_str()))
    {
        return None;
    }
    // 去重后列出工具名（同一工具多次调用不必重复；排序保证输出稳定，
    // 便于测试与日志比对——顺序不承载语义）
    let total = mutated.len();
    let mut kinds: Vec<&str> = mutated;
    kinds.sort_unstable();
    kinds.dedup();
    Some(format!(
        "本回合有 {} 处文件改动类调用（{}），但没有运行任何命令验证（无 bash/shell）。\
         该形态是「未验证就声称完成」的候选信号——仅记录，不参与任何判定（D6 未决）",
        total,
        kinds.join("/")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// 表驱动：四种形态。
    #[test]
    fn test_unverified_mutation_warning_table() {
        // ① 有改动、无验证 → Some
        let w = unverified_mutation_warning(&names(&["read", "write", "grep"]))
            .expect("改了 write 又没跑命令，必须产出警告");
        assert!(w.contains("write"), "警告文本应含工具名: {w}");

        // ② 有改动、有验证 → None（最常见的正常形态：改完跑测试）
        assert_eq!(
            unverified_mutation_warning(&names(&["write", "bash"])),
            None,
            "改完跑了 bash 就**不得**报——否则这是噪音信号"
        );
        assert_eq!(
            unverified_mutation_warning(&names(&["apply_patch", "shell"])),
            None
        );

        // ③ 只读、无验证 → None（只读回合本来就没什么可验证的）
        assert_eq!(
            unverified_mutation_warning(&names(&["read", "grep", "glob", "list_files"])),
            None
        );

        // ④ 空 → None（纯文本回合）
        assert_eq!(unverified_mutation_warning(&[]), None);
    }

    /// 计数与去重：同一工具多次调用算多次改动，但工具名只列一次。
    #[test]
    fn test_unverified_mutation_warning_counts_and_dedups_kinds() {
        let w =
            unverified_mutation_warning(&names(&["edit", "edit", "write"])).expect("应产出警告");
        assert!(w.contains("3 处"), "应计调用次数（3）: {w}");
        assert!(w.contains("edit/write"), "工具名应去重且稳定排序: {w}");
    }

    /// 漂移守卫：`MUTATION_TOOLS` / `VERIFICATION_TOOLS` 的**名单快照**。
    ///
    /// 新增一条必须显式改本测试 → 被迫回答"它真的写盘吗 / 它真的算验证吗"。
    /// 与 `ai_chat/tools/mod.rs` 的 `test_catalog_irreversible_snapshot` 同范式。
    #[test]
    fn test_mutation_and_verification_tools_snapshot() {
        assert_eq!(
            MUTATION_TOOLS,
            &["write", "edit", "delete_file", "copy_files", "apply_patch"],
            "改动类名单变化必须是有意的（并复核：是否真的写盘？是否与 irreversible 混用？）"
        );
        assert_eq!(
            VERIFICATION_TOOLS,
            &["bash", "shell"],
            "验证类名单变化必须是有意的（放宽会显著降低本信号的召回）"
        );
    }

    /// 跨源守卫：`MUTATION_TOOLS` / `VERIFICATION_TOOLS` 的每一条**都必须真实存在于
    /// `TOOL_CATALOG`**——防"工具改名/删除后名单留了死名字"，那会让判定**静默失效**
    ///（名字永不匹配 = 永远返回 None，而测试若不查 catalog 就看不出来）。
    #[test]
    fn test_mutation_and_verification_tools_exist_in_catalog() {
        use crate::ai_chat::tools::TOOL_CATALOG;
        for name in MUTATION_TOOLS.iter().chain(VERIFICATION_TOOLS.iter()) {
            assert!(
                TOOL_CATALOG.iter().any(|m| m.name == *name),
                "名单里的 '{name}' 不在 TOOL_CATALOG 中——工具已改名/移除？\
                 这会让判定静默失效（永远返回 None）"
            );
        }
    }

    /// 两个名单**不得重叠**：同一个工具不可能既是"改动"又是"验证"的判据
    ///（重叠会让 `has_mutation && !has_verification` 对同一工具自相矛盾）。
    #[test]
    fn test_mutation_and_verification_tools_are_disjoint() {
        for m in MUTATION_TOOLS {
            assert!(
                !VERIFICATION_TOOLS.contains(m),
                "'{m}' 同时出现在两个名单里——语义自相矛盾"
            );
        }
    }

    /// 接线锚：`unverified_mutation_warning` 在生产代码里**恰好被调用一次**。
    ///
    /// ⚠️ **这条锚存在的唯一理由**：调用点被删掉时，`TurnOutcome.warnings` 仍会被
    /// 编译期强制填成 `vec![]`（E0063 只保证"填了"，不保证"填的是真调用"）——
    /// 于是整个信号**静默死亡**，而所有测试照绿。这是本档唯一能静默失效的形态。
    ///
    /// 说明：`turn.rs` **没有测试模块**（`grep -c '#\[cfg(test)\]'` = 0），故整文件即生产段，
    /// 无需剥离，也不会被测试里的引用干扰。
    #[test]
    fn test_unverified_mutation_warning_wired_exactly_once_in_turn() {
        let src = include_str!("turn.rs");
        let hits = src.matches("unverified_mutation_warning(").count();
        assert_eq!(
            hits, 1,
            "`unverified_mutation_warning(` 在 turn.rs 里应恰好 1 处（生产调用点）。\
             0 处 = 信号静默死亡（warnings 恒为空且编译仍过）；>1 处 = 有人在别处也算了一遍"
        );
    }

    /// 防漂移锚（**防 D6 被顺手做**）：`TurnOutcome.warnings` 的读点**只有一处**，
    /// 且它就在 `handle_turn_end` 的观测块里。
    ///
    /// 实现方式：扫 `session.rs` **整文件**（不切测试段），数 `.warnings` 的出现次数并要求
    /// **恰好 2 次、两行相邻**（`is_empty()` 判断 + `for` 循环）——这编码的是"一处读点、一个块"。
    /// 若有人把 `warnings` 接进 GoalEngine 的步骤判定（D6），会多出至少一处读点，
    /// 且必然**远离**这两行 → 本锚变红。
    ///
    /// ⚠️ 2026-09-25 起 `session.rs` **有了测试模块**，"整文件即生产段"这个前提不再成立，
    /// 但本锚刻意**不**改成按 `#[cfg(test)]` 截断：它是肯定式计数，截断只会让切点之后的读点
    /// **看不见**（假绿），不截断则多一处就红（fail-loud）。代价是测试代码里若出现字面量
    /// `.warnings` 会误红——那时请改**读点的取用形态**（例如先 `let ws = outcome.warnings;`
    /// 再判），而不是放宽本锚。测试里构造 `TurnOutcome` 写的是字段名 `warnings:`，不含前导点，
    /// 故 session.rs 那批新测试不触发本锚。
    #[test]
    fn test_warnings_read_point_is_only_handle_turn_end() {
        let src = include_str!("session.rs");
        let idx: Vec<usize> = src
            .lines()
            .enumerate()
            .filter(|(_, l)| l.contains(".warnings"))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            idx.len(),
            2,
            "`.warnings` 在 session.rs 应恰好 2 处（都在 handle_turn_end 的 tracing 观测块）。\
             多出来的一处极可能就是把 warnings 接进了判定——那是独立产品决策 D6，未拍板前禁止"
        );
        assert!(
            idx[1] - idx[0] <= 5,
            "两处 `.warnings` 读点应相邻（同一观测块）；当前相距 {} 行 = 出现了第二个读点",
            idx[1] - idx[0]
        );
        for i in &idx {
            let line = src.lines().nth(*i).unwrap_or_default();
            assert!(
                line.contains("outcome.warnings"),
                "读点第 {} 行的形态不是 `outcome.warnings`（观测块可能被改写）: {line}",
                i + 1
            );
        }
    }

    /// 回归锚（防 D6 被顺手做）：本模块**不得**读取任何全局状态、不得 emit。
    /// 源码自扫描——行为断言需要真 app，照 `test_curated_turn_injects_no_tools` 的先例。
    #[test]
    fn test_verify_module_has_no_side_effects() {
        let src = include_str!("verify.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("verify.rs 应有测试模块");
        for forbidden in ["app.emit", "emit_log", "try_state", "AppHandle", "tauri::"] {
            assert!(
                !src.contains(forbidden),
                "verify.rs 生产段出现了 '{forbidden}'——本模块必须是纯函数、\
                 零副作用、零判定（D6 未决前 warnings 不得进任何判定或 IPC）"
            );
        }
    }
}
