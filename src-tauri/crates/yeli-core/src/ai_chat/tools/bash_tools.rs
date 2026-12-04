// L3 Agent 核心 — bash 原子工具
// 职责: 白名单程序直接执行 + 非白名单确认门（执行走 ShellService：截断/转后台/GBK）
//       2026-09-12 起第二道门叠加「用户命令白名单」（command_allowlist.txt）：
//       命中 → 直执行；未命中 + 确认模式 → 弹窗（可「始终允许此命令」落盘）；
//       未命中 + auto 模式 → 直执行 + info 留痕（用户决策，见 tool_loop 注释）
// 规则: R4.4.4 限制#11/#35, B10, R3.2.3 限制#34/#35, R5.4.1/5.4.2
use crate::ai_chat::tools::{command_allowlist, command_allowlist_hit, resolve_confirm_writes};
use crate::ai_chat::types::ToolConfirmationWaiters;
use crate::emit_log;
use crate::events::ToolConfirmRequiredPayload;
use crate::orchestrator::commands::{
    reject_interpreter_inline, split_command_line, validate_cwd, ALLOWED_PROGRAMS,
};
use std::path::Path;
use tauri::{Emitter, Manager};
use tokio::time::{timeout, Duration};

#[cfg(test)]
const NOT_WHITELISTED_MSG: &str = "命令不在白名单（生产环境将请求用户确认）";

/// Windows 命令兼容拦截（QA 2026-08-23）：Unix 命令（ls/cat/rm…）与 cmd 内建
/// （dir/del/copy…）都不是可执行文件，直接 spawn 必然失败——此前走完确认门才
/// 报「找不到程序」，LLM 反复换姿势重试（整理任务中 ls/dir 空耗 6 轮）。
/// 提前拦截并给出内置工具/powershell 替代指引，把纠错成本从多轮 LLM 降到零轮。
fn windows_command_hint(program: &str) -> Option<&'static str> {
    if cfg!(not(windows)) {
        return None;
    }
    match program {
        "ls" | "dir" => Some("Windows 无此命令。列目录/找文件请改用 glob 工具（如 pattern: \"**/*\" 或 \"*.txt\"）"),
        "cat" | "type" => Some("Windows 无此命令。读文件请改用 read 工具"),
        "grep" | "find" | "findstr" => Some("请改用 grep 工具（搜内容）或 glob 工具（找文件名）"),
        "rm" | "del" | "rmdir" | "rd" | "mv" | "move" | "cp" | "copy" | "mkdir" | "md" | "touch" | "echo" => {
            Some("Windows 无此命令（或为 cmd 内建不可直接启动）。文件写入用 write/edit 工具；删除/移动目录等 shell 操作请执行：powershell -Command \"<PowerShell 语句>\"")
        }
        _ => None,
    }
}

/// 解析 + 安全校验命令，返回 (program, args)
fn parse_and_validate(command: &str, cwd: &str) -> Result<(String, Vec<String>), String> {
    let parts = split_command_line(command);
    if parts.is_empty() {
        return Err("命令为空".to_string());
    }
    let program = parts[0].clone();
    let args: Vec<String> = parts[1..].to_vec();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    reject_interpreter_inline(&program, &arg_refs)?;
    validate_cwd(cwd)?;
    if let Some(hint) = windows_command_hint(&program) {
        return Err(format!("命令 '{program}' 无法执行：{hint}"));
    }
    Ok((program, args))
}

/// 经 ShellService 执行（超时转后台 + 头尾截断 + GBK 解码 + 会话 env 注入）。
/// service 为 None（单测无 handle）时回退到本地 ShellService 实例（前台语义等价）。
async fn run_program_via_service<R: tauri::Runtime>(
    app: Option<&tauri::AppHandle<R>>,
    program: &str,
    args: &[String],
    cwd: &str,
    session_id: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    match app.and_then(|a| {
        a.try_state::<std::sync::Arc<crate::shell_env::ShellService>>()
            .map(|s| (*s).clone())
    }) {
        Some(svc) => {
            svc.run_program(program, args, cwd, session_id, timeout_secs)
                .await
        }
        None => {
            // 单测回退：独立实例（超时转后台的任务表为临时表，仅前台完成路径可测）
            let svc = crate::shell_env::ShellService::new();
            svc.run_program(program, args, cwd, session_id, timeout_secs)
                .await
        }
    }
}

/// 确认门结果：批准与否 + 是否要求持久记住该命令（「始终允许此命令」）。
pub(crate) struct ApprovalOutcome {
    pub approved: bool,
    /// 仅 bash 语义：把本次规范命令行写入 command_allowlist.txt。其余工具恒 false。
    pub remember: bool,
    /// 仅 ask 表单态语义（2026-09-13）：用户逐题作答的 AskAnswers JSON。其余工具恒 None。
    pub answers: Option<String>,
}

/// 确认门（T8 起 tool_loop 确认段复用）：emit tool://confirm-required + 等待应答
/// `canonical_command`：bash 专用——弹窗据此展示"将要记住的命令"，**只读不回传**
/// （前端无法指名任意命令，落盘文本由 Rust 侧的规范形决定，杜绝两端规范化漂移）。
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
        30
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

/// 「始终允许此命令」落盘：把用户刚批准的命令写入命令白名单（决策 2：精确命令行，
/// 不写通配——通配仅供手改）。
/// 入参是**原始命令串**（不是规范形）：校验必须针对原始串（规范形只用于存储/比较），
/// 复用 `parse_and_validate` 顺手实现「拒绝永远无法执行的条目」——空命令、内联代码
/// （`node -e`/`python -c`）、非法 cwd、Windows 不存在的命令（ls/dir/cat…）都写不进去。
/// 内置程序白名单（ALLOWED_PROGRAMS）成员也拒绝：它们本来就直执行，写了是噪声条目。
pub(crate) fn remember_command(
    app_data: &Path,
    raw_command: &str,
    cwd: &str,
) -> Result<command_allowlist::AppendOutcome, String> {
    let (program, _args) = parse_and_validate(raw_command, cwd)?;
    if ALLOWED_PROGRAMS.contains(&program.as_str()) {
        return Err(format!(
            "'{program}' 已在内置程序白名单内（本就直执行），无需写入命令白名单"
        ));
    }
    command_allowlist::append(
        app_data,
        &command_allowlist::canonical_command_line(raw_command),
    )
}

/// 无 handle 内部执行（测试入口）：白名单内直执行；非白名单返回固定错误
#[cfg(test)]
pub(crate) async fn execute_bash_inner(args: &str, workspace: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let command = v["command"].as_str().ok_or("缺少 command 参数")?;
    let cwd = v["cwd"].as_str().unwrap_or(workspace);
    let (program, prog_args) = parse_and_validate(command, cwd)?;
    if !ALLOWED_PROGRAMS.contains(&program.as_str()) {
        return Err(NOT_WHITELISTED_MSG.to_string());
    }
    run_program_via_service::<tauri::Wry>(None, &program, &prog_args, cwd, "test", 30).await
}

/// 生产入口：非白名单程序 → 确认门（用户原话：其他命令需要走弹窗用户确定）
/// L1-3: dispatch_tool Confirm 门已批准（pre_approved）或会话级 grant 已覆盖时，
/// 跳过第二道门（杜绝 confirmWrites=true 时非白名单命令双弹窗）。
/// 2026-09-12（用户决策）：auto 模式（confirmWrites=false）下本门不再弹窗——未命中
/// 命令白名单即直执行 + info 留痕（此前 B10 语义是 auto 也弹；回退旋钮=把
/// `resolve_confirm_writes(app)` 换成 `true`）。确认模式下本门仍是唯一确认机制。
pub(crate) async fn execute_bash_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    workspace: &str,
    session_id: &str,
    pre_approved: bool,
    app_data: &Path,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let command = v["command"].as_str().ok_or("缺少 command 参数")?;
    let cwd = v["cwd"].as_str().unwrap_or(workspace).to_string();
    let timeout_secs = v["timeout_secs"]
        .as_u64()
        .filter(|t| *t > 0)
        .unwrap_or(crate::shell_env::service::BASH_TIMEOUT_SECS);
    let (program, prog_args) = parse_and_validate(command, &cwd)?;
    if !ALLOWED_PROGRAMS.contains(&program.as_str()) {
        // 用户命令白名单：命中即放行（与 dispatch 门批准同权）。规范形只用于匹配。
        // 2026-09-12 收敛：**不再查 SessionGrants** —— bash 的会话级 grant 会放行该会话内
        // 任意命令（语义过宽），其唯一「不再询问」入口是白名单「始终允许此命令」。
        // 策略单一真相源：tools::confirm_gate_policy("bash").session_grantable == false。
        let canonical = command_allowlist::canonical_command_line(command);
        let allowed = pre_approved || command_allowlist_hit(app, app_data, &canonical);
        if !allowed {
            if resolve_confirm_writes(app) {
                let tool_call_id = uuid::Uuid::new_v4().to_string();
                let outcome =
                    request_user_approval(app, &tool_call_id, "bash", args, Some(&canonical), None)
                        .await?;
                if !outcome.approved {
                    return Err("用户拒绝执行该命令".to_string());
                }
                if outcome.remember {
                    // 写盘失败不回滚执行：用户已批准，命令必须跑；只留 warn 供排查
                    if let Err(e) = remember_command(app_data, command, &cwd) {
                        emit_log(
                            app,
                            "warn",
                            "AI_Tool",
                            &format!("写入命令白名单失败（本次命令仍执行）: {e}"),
                        );
                    }
                }
            } else {
                // auto 模式留痕（用户决策）：便于事后把常用命令补进白名单。
                // 内置程序白名单成员（npm/git/…）不记——它们本来就走既有放行路径，记了是噪声。
                emit_log(
                    app,
                    "info",
                    "AI_Tool",
                    &format!(
                        "未入白名单命令（auto 模式直执行）: {}",
                        crate::runtime::history::truncate_str(&canonical, 120)
                    ),
                );
            }
        }
    }
    run_program_via_service(
        Some(app),
        &program,
        &prog_args,
        &cwd,
        session_id,
        timeout_secs,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_bash_whitelist_direct() {
        let tmp = tempdir().unwrap();
        let args = serde_json::json!({"command": "node --version", "cwd": tmp.path()}).to_string();
        let res = execute_bash_inner(&args, tmp.path().to_str().unwrap()).await;
        assert!(res.is_ok(), "node --version 应成功, got: {:?}", res.err());
        let out = res.unwrap();
        assert!(out.contains('v'), "node --version 应输出版本, got: {out}");
    }

    #[tokio::test]
    async fn test_bash_rejects_inline_code() {
        let tmp = tempdir().unwrap();
        let args = serde_json::json!({"command": "node -e console.log(1)"}).to_string();
        let res = execute_bash_inner(&args, tmp.path().to_str().unwrap()).await;
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("内联代码"));
    }

    #[tokio::test]
    async fn test_bash_outside_whitelist_needs_approval() {
        let tmp = tempdir().unwrap();
        let args = serde_json::json!({"command": "cmd /c echo hi"}).to_string();
        let res = execute_bash_inner(&args, tmp.path().to_str().unwrap()).await;
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("不在白名单"));
    }

    /// QA 2026-08-23：Windows 下 ls/dir 等 Unix/cmd 内建命令应提前拦截并给出
    /// glob/read 等替代指引（而非走完确认门后 spawn 失败）
    #[tokio::test]
    async fn test_bash_windows_hint_replaces_spawn_failure() {
        let tmp = tempdir().unwrap();
        let args = serde_json::json!({"command": "ls -la"}).to_string();
        let res = execute_bash_inner(&args, tmp.path().to_str().unwrap()).await;
        assert!(res.is_err());
        let err = res.unwrap_err();
        if cfg!(windows) {
            assert!(err.contains("glob"), "ls 应给 glob 指引, got: {err}");
            assert!(!err.contains("找不到程序"), "不应走到 spawn 失败: {err}");
        } else {
            assert!(
                err.contains("不在白名单"),
                "非 Windows 走白名单拦截, got: {err}"
            );
        }
    }

    // ── 「始终允许此命令」落盘（2026-09-12 命令白名单） ──

    /// 契约：无 handle 的测试入口不走白名单（护住上面 4 个既有测试的语义）
    #[tokio::test]
    async fn test_bash_whitelist_direct_contract_unchanged() {
        let tmp = tempdir().unwrap();
        let args = serde_json::json!({"command": "node --version"}).to_string();
        let res = execute_bash_inner(&args, tmp.path().to_str().unwrap()).await;
        assert!(res.is_ok(), "内置程序白名单内仍直执行: {:?}", res.err());
    }

    #[test]
    fn test_remember_command_appends_canonical_line() {
        let tmp = tempdir().unwrap();
        let outcome = remember_command(
            tmp.path(),
            "powershell  -Command   \"Get-Date\"",
            tmp.path().to_str().unwrap(),
        )
        .expect("应写入白名单");
        assert_eq!(outcome, command_allowlist::AppendOutcome::Appended);
        let text = std::fs::read_to_string(command_allowlist::allowlist_path(tmp.path())).unwrap();
        assert!(
            text.contains("\npowershell -Command \"Get-Date\"\n"),
            "应写入规范化后的精确命令行, got: {text}"
        );
    }

    #[test]
    fn test_remember_command_is_idempotent() {
        let tmp = tempdir().unwrap();
        let cwd = tmp.path().to_str().unwrap();
        remember_command(tmp.path(), "powershell -NoProfile -Command ls", cwd).unwrap();
        let again =
            remember_command(tmp.path(), "powershell  -NoProfile  -Command  ls", cwd).unwrap();
        assert_eq!(again, command_allowlist::AppendOutcome::AlreadyPresent);
    }

    /// 内置程序白名单（npm/git/…）本就直执行，写入是噪声条目 → 拒绝
    #[test]
    fn test_remember_command_rejects_builtin_whitelisted_program() {
        let tmp = tempdir().unwrap();
        let err = remember_command(tmp.path(), "git status", tmp.path().to_str().unwrap())
            .expect_err("内置白名单程序应拒绝");
        assert!(err.contains("内置程序白名单"), "got: {err}");
        assert!(!command_allowlist::allowlist_path(tmp.path()).exists());
    }

    /// 「拒绝永远无法执行的条目」：内联代码 / Windows 不存在的命令都写不进去
    #[test]
    fn test_remember_command_rejects_unrunnable_command() {
        let tmp = tempdir().unwrap();
        let cwd = tmp.path().to_str().unwrap();
        let err = remember_command(tmp.path(), "node -e console.log(1)", cwd).unwrap_err();
        assert!(err.contains("内联代码"), "got: {err}");
        if cfg!(windows) {
            let err = remember_command(tmp.path(), "ls -la", cwd).unwrap_err();
            assert!(err.contains("glob"), "got: {err}");
        }
        assert!(!command_allowlist::allowlist_path(tmp.path()).exists());
    }

    #[test]
    fn test_remember_command_rejects_credential_like_command() {
        let tmp = tempdir().unwrap();
        let err = remember_command(
            tmp.path(),
            "powershell -Command \"curl -H 'Authorization: Bearer abcdefgh12345678' https://x\"",
            tmp.path().to_str().unwrap(),
        )
        .unwrap_err();
        assert!(err.contains("凭据"), "got: {err}");
        assert!(!command_allowlist::allowlist_path(tmp.path()).exists());
    }
}
