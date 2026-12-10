// L3 Agent 核心 — 用户确认门（弹窗往返）
// 职责: emit tool://confirm-required + 等待应答；ask 表单态、命令类「始终允许此命令」、
//       越界访问门共用同一套往返（原住在 bash_tools.rs，随该文件删除迁出）。
// 规则: R4.4.4 限制#11/#35, R3.2.3 限制#34/#35, R5.4.1/5.4.2
use crate::ai_chat::types::ToolConfirmationWaiters;
use crate::events::ToolConfirmRequiredPayload;
use tauri::{Emitter, Manager};
use tokio::time::{timeout, Duration};

/// 二值确认门（工具确认 / 越界访问 / 子代理权限）的等待上限：秒。
/// 随 `ToolConfirmRequiredPayload.timeout_secs` 下发，前端倒计时与此逐位一致。
pub(crate) const CONFIRM_TIMEOUT_SECS: u64 = 30;

/// 确认门结果：批准与否 + 是否要求持久记住该命令（「始终允许此命令」）。
pub(crate) struct ApprovalOutcome {
    pub approved: bool,
    /// 仅命令类工具（bash/shell）语义：把本次规范命令行写入 command_allowlist.txt。其余工具恒 false。
    pub remember: bool,
    /// 仅 ask 表单态语义（2026-09-13）：用户逐题作答的 AskAnswers JSON。其余工具恒 None。
    pub answers: Option<String>,
}

/// 确认门（tool_loop 确认段复用）：emit tool://confirm-required + 等待应答
/// `canonical_command`：命令类工具专用——弹窗据此展示"将要记住的命令"，**只读不回传**
/// （前端无法指名任意命令，落盘文本由 Rust 侧的规范形决定，杜绝两端规范化漂移）；
/// `None` 时弹窗不提供「始终允许此命令」（如带 shell 元字符、不可记住的命令）。
/// `ask_form`：ask 结构化提问（2026-09-13）——Some 时 payload 带表单，弹窗渲染
/// 表单态；等待上限从 30s 放宽到 `ask_tools::ASK_FORM_TIMEOUT_SECS`（逐题作答远比
/// 二值确认慢）。
pub(crate) async fn request_user_approval<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    tool_call_id: &str,
    name: &str,
    args: &str,
    canonical_command: Option<&str>,
    ask_form: Option<crate::events::AskForm>,
) -> Result<ApprovalOutcome, String> {
    request_user_approval_ex(
        app,
        tool_call_id,
        name,
        args,
        canonical_command,
        ask_form,
        None,
    )
    .await
}

/// 带 `session_grantable` 覆盖的变体（越界访问门用）。
///
/// 覆盖的理由：`session_grantable` 必须与**门本身**的判定一致，否则弹窗会给出一个
/// 对该门无效的按钮（死授权）——越界门的批准只活到本次调用结束，不查 `SessionGrants`，
/// 故它必须显式传 `Some(false)` 让前端隐藏「会话始终允许」。`None` = 按工具策略推定
/// （既有行为，工具自身的确认门用）。
pub(crate) async fn request_user_approval_ex<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    tool_call_id: &str,
    name: &str,
    args: &str,
    canonical_command: Option<&str>,
    ask_form: Option<crate::events::AskForm>,
    session_grantable_override: Option<bool>,
) -> Result<ApprovalOutcome, String> {
    let wait_secs = if ask_form.is_some() {
        super::ask_tools::ASK_FORM_TIMEOUT_SECS
    } else {
        CONFIRM_TIMEOUT_SECS
    };
    let waiters = app.state::<ToolConfirmationWaiters>();
    let rx = waiters.register(tool_call_id.to_string()).await;
    app.emit(
        crate::events::EVENT_TOOL_CONFIRM_REQUIRED,
        ToolConfirmRequiredPayload {
            tool_call_id: tool_call_id.to_string(),
            name: name.to_string(),
            args: args.to_string(),
            risk_tier: "confirm".to_string(),
            session_grantable: session_grantable_override.unwrap_or_else(|| {
                crate::ai_chat::tools::confirm_gate_policy(name).session_grantable
            }),
            canonical_command: canonical_command.map(str::to_string),
            ask_form,
            timeout_secs: wait_secs,
        },
    )
    .map_err(|e| format!("emit ToolConfirmRequired failed: {}", e))?;
    match timeout(Duration::from_secs(wait_secs), rx).await {
        Ok(Ok(reply)) if reply.approved => Ok(ApprovalOutcome {
            approved: true,
            remember: reply.remember,
            answers: reply.answers,
        }),
        Ok(Ok(_)) => Ok(ApprovalOutcome {
            approved: false,
            remember: false,
            answers: None,
        }),
        _ => {
            waiters.cleanup(tool_call_id).await;
            // 超时也回播 resolved：各窗口弹窗按 toolCallId 匹配关闭（fail-closed）
            let _ = app.emit(
                crate::events::EVENT_TOOL_CONFIRM_RESOLVED,
                crate::events::ToolConfirmResolvedPayload {
                    tool_call_id: tool_call_id.to_string(),
                    approved: false,
                    reason: "timeout".to_string(),
                },
            );
            // C：超时文案明确「弹窗可能被忽略」——此前静默超时，LLM 与用户都不知道
            // 为什么命令被拒（日志曾出现反复「确认超时」且 agent 无解释）
            Err(format!("用户未在 {wait_secs} 秒内确认（确认弹窗可能被忽略或不在当前窗口），已按拒绝处理；请向用户说明需要确认的操作"))
        }
    }
}
