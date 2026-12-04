// src-tauri/crates/yeli-core/src/orchestrator/delegation_report.rs
// 所属层级：L3 Agent 核心层
// 职责：委托终态汇报构造 —— ACP stopReason → DelegationResult 映射 + summary/diagnostic
//       的脱敏与截断（2026-11-02 自 process_manager.rs 迁入，函数体语义不变；
//       本批同步修复在册安全债「委托 summary 未脱敏」：truncate_summary 补脱敏）
// 对应规则：限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）

use super::acp::StopReason;
use super::worker::{DelegationResult, DelegationStatus};

/// 汇报摘要的 agent 输出截断上限（字符）。隐藏回合模板/前端气泡/日志展示都在此基础上再裁剪。
pub(crate) const SUMMARY_MAX_CHARS: usize = 800;

/// 诊断信息上限（字节，对齐 dsh SubagentResult.diagnostic ≤4096）。
/// 按 UTF-8 安全截断（不会切出非法多字节序列）。
pub(crate) const DIAGNOSTIC_MAX_BYTES: usize = 4096;

/// 诊断文本处理（dsh 语义）：脱敏（token/密钥 → ***REDACTED***，复用 redact_log_message）
/// + 字节上限截断。
///
/// summary/errors 可能携带 agent 透传的工具输出/文件内容（内嵌凭据形态并不罕见），
/// diagnostic 作为运行时归因通道必须先脱敏再出边界。
pub(crate) fn redact_diagnostic(msg: &str) -> String {
    let redacted = crate::redact_log_message(msg);
    if redacted.len() <= DIAGNOSTIC_MAX_BYTES {
        return redacted;
    }
    let mut end = DIAGNOSTIC_MAX_BYTES;
    while end > 0 && !redacted.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[已截断]", &redacted[..end])
}

/// 截断 agent 输出为汇报摘要（按字符截断，UTF-8 安全）。
///
/// 2026-11-02 在册安全债修复：此前 truncate_summary **只截断不脱敏**，而同源的
/// `redact_diagnostic` 一直脱敏——summary 与 diagnostic 同源同险（都可能透传 agent
/// 工具结果/文件内容中的凭据），且 summary 的暴露面更大（隐藏回合模板/前端气泡/
/// LLM 上下文）。现在先经 `redact_log_message` 脱敏再截断（顺序与 redact_diagnostic
/// 一致：脱敏可能改变长度，占位符定长，截断不会切开明文 token）。
///
/// A/B 验证（落地前置条件，见测试）：git hash（40 位 hex）、URL/路径、普通文本零误伤；
/// `sk-…` / `key=value` / `Bearer` 形态命中。已知边界（与 redact_diagnostic 共享，
/// 既有正则 2026-08-06 起如此，不扩大差异）：含 `sk-` 子串的普通词（如 risk-assessment）
/// 会被误命中——委托汇报中此类词罕见，且 diagnostic 通道早已接受同一口径。
pub(crate) fn truncate_summary(s: &str) -> String {
    let redacted = crate::redact_log_message(s);
    if redacted.chars().count() <= SUMMARY_MAX_CHARS {
        return redacted;
    }
    let truncated: String = redacted.chars().take(SUMMARY_MAX_CHARS).collect();
    format!("{truncated}…[已截断]")
}

/// 把 ACP stopReason 映射为 DelegationResult。
/// P0（2026-08-22）：`agent_output` 为事件循环累积的 AgentMessageChunk 文本（deepseek-harness
/// AssistantOutputFold 语义）——EndTurn 时作为 summary 上报，不再丢弃 agent 实际产出。
pub(crate) fn map_stop_reason(reason: StopReason, agent_output: &str) -> DelegationResult {
    let trimmed = agent_output.trim();
    match reason {
        StopReason::EndTurn => {
            let summary = if trimmed.is_empty() {
                "stop_reason: end_turn（agent 未产出文本）".to_string()
            } else {
                truncate_summary(trimmed)
            };
            let mut r = DelegationResult::success(summary, vec![]);
            r.stop_reason = Some("end_turn".to_string());
            r
        }
        StopReason::Cancelled => {
            let summary = if trimmed.is_empty() {
                "stop_reason: cancelled".to_string()
            } else {
                truncate_summary(trimmed)
            };
            let mut r = DelegationResult::success(summary, vec![]);
            r.status = DelegationStatus::Cancelled;
            r.stop_reason = Some("cancelled".to_string());
            r
        }
        StopReason::MaxTokens => map_failure_stop_reason("max_tokens", agent_output),
        StopReason::MaxTurnRequests => map_failure_stop_reason("max_turn_requests", agent_output),
        StopReason::Refusal => map_failure_stop_reason("refusal", agent_output),
        StopReason::Unknown => map_failure_stop_reason("unknown", agent_output),
    }
}

/// Failure 构造：summary/errors 携带 stop_reason 字符串；agent 已产出部分文本时附于 summary
/// （部分结果优于无结果，超时/截断场景用户仍能拿到 agent 说了一半的话）。
/// diagnostic（dsh 语义）：harness 侧失败归因 + agent 部分输出（脱敏 + 4096 字节上限），
/// 与 summary 分离——排查者看 diagnostic，LLM/用户看 summary。
pub(crate) fn map_failure_stop_reason(sr: &str, agent_output: &str) -> DelegationResult {
    let trimmed = agent_output.trim();
    let summary = if trimmed.is_empty() {
        format!("stop_reason: {sr}")
    } else {
        format!(
            "stop_reason: {sr}；agent 已产出：{}",
            truncate_summary(trimmed)
        )
    };
    let diagnostic = redact_diagnostic(&format!(
        "失败终态 stop_reason={sr}（dsh SubagentStopReason fail-closed 语义：\
         未知/受限终态一律按失败处理）；agent 部分输出：{trimmed}"
    ));
    let mut r =
        DelegationResult::failure_with_diagnostic(summary.clone(), vec![summary], diagnostic);
    r.stop_reason = Some(sr.to_string());
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P0（2026-08-22）：EndTurn 时 agent_output 作为 summary（AssistantOutputFold 语义）。
    #[test]
    fn test_map_stop_reason_end_turn_uses_agent_output() {
        let r = map_stop_reason(
            StopReason::EndTurn,
            "已创建 parallel-test.txt 并写入 hello delegation",
        );
        assert_eq!(r.status, DelegationStatus::Success);
        assert_eq!(r.stop_reason.as_deref(), Some("end_turn"));
        assert!(
            r.summary.contains("parallel-test.txt"),
            "summary 应含 agent 实际产出: {}",
            r.summary
        );
    }

    /// EndTurn 但 agent 无文本产出 → 兜底提示（而非空 summary）。
    #[test]
    fn test_map_stop_reason_end_turn_empty_output() {
        let r = map_stop_reason(StopReason::EndTurn, "   ");
        assert_eq!(r.status, DelegationStatus::Success);
        assert!(
            r.summary.contains("end_turn"),
            "兜底 summary: {}",
            r.summary
        );
        assert!(r.summary.contains("未产出文本"));
    }

    /// 失败类 stop_reason（max_tokens）：agent 已产出的部分文本附于 summary（部分结果优于无结果）。
    #[test]
    fn test_map_stop_reason_max_tokens_keeps_partial_output() {
        let r = map_stop_reason(StopReason::MaxTokens, "改到一半的分析……");
        assert_eq!(r.status, DelegationStatus::Failure);
        assert_eq!(r.stop_reason.as_deref(), Some("max_tokens"));
        assert!(
            r.summary.contains("max_tokens") && r.summary.contains("改到一半"),
            "summary 应含 stop_reason + 部分产出: {}",
            r.summary
        );
    }

    /// Cancelled：产出文本保留在 summary（取消前的部分结果仍可上报）。
    #[test]
    fn test_map_stop_reason_cancelled_keeps_output() {
        let r = map_stop_reason(StopReason::Cancelled, "进行中的说明");
        assert_eq!(r.status, DelegationStatus::Cancelled);
        assert!(r.summary.contains("进行中的说明"), "summary: {}", r.summary);
    }

    /// 长输出截断：summary 不超过 800 字符 + 截断标记（防隐藏回合模板被撑爆）。
    #[test]
    fn test_map_stop_reason_truncates_long_output() {
        let long = "x".repeat(5000);
        let r = map_stop_reason(StopReason::EndTurn, &long);
        assert!(
            r.summary.chars().count() < 900,
            "summary 应被截断: {} chars",
            r.summary.chars().count()
        );
        assert!(r.summary.contains("已截断"));
    }

    // ── diagnostic（对齐 dsh SubagentResult.diagnostic）──

    /// 失败类 stop_reason 填充 diagnostic（与 summary 分离的运行时归因通道）。
    #[test]
    fn test_map_failure_stop_reason_fills_diagnostic() {
        let r = map_stop_reason(StopReason::MaxTokens, "改到一半……");
        assert!(r.diagnostic.is_some(), "失败终态应有 diagnostic");
        let d = r.diagnostic.unwrap();
        assert!(d.contains("max_tokens"), "diagnostic: {d}");
        assert!(d.contains("改到一半"), "部分输出附于 diagnostic: {d}");
    }

    /// 成功终态（EndTurn）不填 diagnostic —— diagnostic 只在异常时携带归因。
    #[test]
    fn test_map_stop_reason_success_no_diagnostic() {
        let r = map_stop_reason(StopReason::EndTurn, "完成了");
        assert_eq!(r.diagnostic, None, "成功终态 diagnostic 应为 None");
    }

    /// diagnostic 脱敏：token/密钥形态 → ***REDACTED***（summary 可能透传 agent
    /// 输出中的凭据，diagnostic 通道必须剥离）。
    #[test]
    fn test_redact_diagnostic_strips_secrets() {
        let d = redact_diagnostic("SDK 交互失败: fetch failed, api_key=sk-abcdef1234567890");
        assert!(d.contains("***REDACTED***"), "diagnostic 应脱敏: {d}");
        assert!(!d.contains("sk-abcdef1234567890"), "密钥明文不得残留: {d}");
    }

    /// diagnostic 字节上限 4096 + UTF-8 安全截断（中文字符不产生非法序列）。
    #[test]
    fn test_redact_diagnostic_truncates_utf8_safe() {
        let long = "失败信息".repeat(5000); // 12 字节/字 × 5000 = 60KB
        let d = redact_diagnostic(&long);
        assert!(
            d.len() <= DIAGNOSTIC_MAX_BYTES + "…[已截断]".len(),
            "diagnostic 应 ≤4096 字节 + 截断标记: {} bytes",
            d.len()
        );
        assert!(d.contains("已截断"));
        assert!(std::str::from_utf8(d.as_bytes()).is_ok(), "UTF-8 边界安全");
    }

    // ── 2026-11-02 summary 脱敏 A/B（在册安全债落地前置条件）──

    /// A 侧（不误伤）：加脱敏后，委托汇报中的正常内容必须逐字保留——
    /// git hash（40 位 hex，无 key= 前缀不命中任何形态）、URL/路径、普通中文文本。
    #[test]
    fn test_truncate_summary_no_false_positive_on_normal_content() {
        let git = "已提交 a94a8fe5ccb19ba61c4c0873d391e987982fbbd3，工作树干净";
        assert_eq!(truncate_summary(git), git, "40 位 git hash 不得误伤");
        let url = "修复记录见 https://github.com/foo/bar/pull/123 与 docs/review/x.md";
        assert_eq!(truncate_summary(url), url, "URL/路径不得误伤");
        let plain = "任务完成：新建 parallel-test.txt，写入 hello delegation，测试全绿";
        assert_eq!(truncate_summary(plain), plain, "普通文本不得误伤");
    }

    /// B 侧（要命中）：敏感形态必须脱敏，且截断路径下明文同样不得残留
    /// （先脱敏后截断——占位符定长，截断不会切开明文）。
    #[test]
    fn test_truncate_summary_strips_credentials() {
        let s = "调用时使用 sk-abcdefgh12345678 完成；备用 api_key=sk-second1234567890";
        let out = truncate_summary(s);
        assert!(out.contains("***REDACTED***"), "凭据形态应脱敏: {out}");
        assert!(
            !out.contains("sk-abcdefgh12345678") && !out.contains("sk-second1234567890"),
            "明文不得残留: {out}"
        );

        let long_secret = format!("{} sk-abcdefgh12345678", "x".repeat(900));
        let out2 = truncate_summary(&long_secret);
        assert!(
            !out2.contains("sk-abcdefgh12345678"),
            "超长输入截断后明文同样不得残留: {out2}"
        );
    }

    /// Bearer 形态（Authorization 头透传场景）同样命中。
    #[test]
    fn test_truncate_summary_strips_bearer() {
        let out = truncate_summary("请求头 Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig");
        assert!(out.contains("***REDACTED***"), "Bearer 形态应脱敏: {out}");
        assert!(!out.contains("eyJhbGciOiJIUzI1NiJ9"), "明文不得残留: {out}");
    }
}
