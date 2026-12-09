use std::path::{Path, PathBuf};
use yeli_protocol::{is_loopback_url, is_safe_native_id, NativeSessionRef, OpenNativeHint};

pub struct OpenContext<'a> {
    pub native: Option<&'a NativeSessionRef>,
    pub live_url: Option<&'a str>,
    pub workspace: &'a Path,
    pub running: bool,
    pub cli_program: Option<String>,
}

fn none(note: impl Into<String>) -> OpenNativeHint {
    OpenNativeHint {
        kind: "none".into(),
        program: None,
        args: vec![],
        cwd: None,
        url: None,
        launched: false,
        note: note.into(),
    }
}

pub fn build_hint(agent: &str, ctx: &OpenContext) -> OpenNativeHint {
    if agent == "claude" {
        if let Some(id) = ctx
            .native
            .and_then(|n| n.background_id.as_deref())
            .filter(|id| is_safe_native_id(id))
        {
            let Some(program) = ctx.cli_program.clone() else {
                return none("本机 Claude Code CLI 不可用，无法附着后台会话");
            };
            return OpenNativeHint {
                kind: "terminal".into(), program: Some(program), args: vec!["attach".into(), id.into()],
                cwd: Some(ctx.workspace.to_string_lossy().into_owned()), url: None, launched: false,
                note: "在终端附着本次 Claude 后台会话；权限提示由 Claude 原生界面处理，离开界面不等于停止任务".into(),
            };
        }
    }
    let id = ctx
        .native
        .and_then(|n| n.native_session_id.as_deref())
        .filter(|id| is_safe_native_id(id));
    let Some(id) = id else {
        return none("尚无有效的原生会话 ID；可查看 YELI 实时记录");
    };
    if ctx.running {
        if agent == "opencode" {
            if let Some(url) = ctx.live_url.filter(|url| is_loopback_url(url)) {
                return OpenNativeHint {
                    kind: "url".into(),
                    program: None,
                    args: vec![],
                    cwd: None,
                    url: Some(url.into()),
                    launched: false,
                    note: "打开本次委托同一服务、同一会话的实时页面，不另起任务".into(),
                };
            }
        }
        return none(format!("{agent} 本次以后台协议执行，尚无可验证的同会话原生附着入口；请查看实时记录。不会另开续聊进程冒充实时界面。"));
    }
    let Some(program) = ctx.cli_program.clone() else {
        return none(format!(
            "未找到可运行的本机 {agent} CLI；历史记录仍可查看，不使用包内 SDK 或猜测命令续接"
        ));
    };
    let args: Vec<String> = match agent {
        "opencode" => vec![
            "--session".into(),
            id.into(),
            ctx.workspace.to_string_lossy().into_owned(),
        ],
        "claude" => vec!["--resume".into(), id.into()],
        // dsh / cmd 尚无已验证的「按会话 id 续接」入口：不猜参数，只给实时记录。
        _ => return none(format!("{agent} 暂无已验证的原生续接入口，请查看执行记录")),
    };
    OpenNativeHint {
        kind: "terminal".into(),
        program: Some(program),
        args,
        cwd: Some(ctx.workspace.to_string_lossy().into_owned()),
        url: None,
        launched: false,
        note: "原任务已结束；将在新终端续接历史会话，不是接管旧进程".into(),
    }
}

pub fn workspace_path(workspace: &str) -> PathBuf {
    PathBuf::from(workspace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_resume_uses_safe_id_and_detected_program_only() {
        let workspace = PathBuf::from("D:/w");
        let native = NativeSessionRef {
            native_session_id: Some("abc-123".into()),
            background_id: None,
            log_path: None,
            live_url: None,
        };
        let mut ctx = OpenContext {
            native: Some(&native),
            live_url: None,
            workspace: &workspace,
            running: false,
            cli_program: Some("D:/Program Files/claude.exe".into()),
        };
        let hint = build_hint("claude", &ctx);
        assert_eq!(hint.kind, "terminal");
        assert_eq!(hint.program.as_deref(), Some("D:/Program Files/claude.exe"));
        assert_eq!(hint.args, vec!["--resume", "abc-123"]);
        ctx.running = true;
        assert_eq!(build_hint("claude", &ctx).kind, "none");
        ctx.running = false;
        ctx.cli_program = None;
        assert_eq!(build_hint("claude", &ctx).kind, "none");
        let evil = NativeSessionRef {
            native_session_id: Some("id;rm -rf".into()),
            background_id: None,
            log_path: None,
            live_url: None,
        };
        ctx.native = Some(&evil);
        assert_eq!(build_hint("claude", &ctx).kind, "none");
    }

    #[test]
    fn claude_background_attaches_without_a_conversation_id() {
        let workspace = PathBuf::from("D:/w");
        let native = NativeSessionRef {
            native_session_id: None,
            background_id: Some("bg_123".into()),
            log_path: None,
            live_url: None,
        };
        let mut ctx = OpenContext {
            native: Some(&native),
            live_url: None,
            workspace: &workspace,
            running: true,
            cli_program: Some("D:/claude.exe".into()),
        };
        for running in [true, false] {
            ctx.running = running;
            let hint = build_hint("claude", &ctx);
            assert_eq!(hint.kind, "terminal");
            assert_eq!(hint.args, vec!["attach", "bg_123"]);
            assert!(!hint.launched);
        }
        ctx.cli_program = None;
        assert_eq!(build_hint("claude", &ctx).kind, "none");
        let invalid = NativeSessionRef {
            background_id: Some("id;bad".into()),
            ..native.clone()
        };
        ctx.native = Some(&invalid);
        ctx.cli_program = Some("D:/claude.exe".into());
        assert_eq!(build_hint("claude", &ctx).kind, "none");
    }

    #[test]
    fn running_opencode_uses_its_live_service_not_a_new_terminal() {
        let workspace = PathBuf::from("D:/w");
        let native = NativeSessionRef {
            native_session_id: Some("ses_1".into()),
            background_id: None,
            log_path: None,
            live_url: None,
        };
        let mut ctx = OpenContext {
            native: Some(&native),
            live_url: Some("http://127.0.0.1:4096/session/ses_1"),
            workspace: &workspace,
            running: true,
            cli_program: Some("opencode".into()),
        };
        let hint = build_hint("opencode", &ctx);
        assert_eq!(hint.kind, "url");
        assert!(hint.program.is_none());
        assert_eq!(hint.url.as_deref(), ctx.live_url);
        ctx.running = false;
        let finished = build_hint("opencode", &ctx);
        assert_eq!(finished.kind, "terminal");
        assert!(finished.url.is_none());
    }

    #[test]
    fn acp_agents_without_verified_resume_entry_get_no_command() {
        let workspace = PathBuf::from("D:/w");
        let native = NativeSessionRef {
            native_session_id: Some("sess-1".into()),
            background_id: None,
            log_path: None,
            live_url: None,
        };
        let ctx = OpenContext {
            native: Some(&native),
            live_url: None,
            workspace: &workspace,
            running: false,
            cli_program: Some("D:/npm/dsh.cmd".into()),
        };
        for agent in ["deepseek", "command_code"] {
            let hint = build_hint(agent, &ctx);
            assert_eq!(hint.kind, "none", "{agent} 不得猜测续接参数");
            assert!(hint.program.is_none());
        }
    }

    #[test]
    fn external_url_is_never_propagated() {
        let workspace = PathBuf::from("D:/w");
        let native = NativeSessionRef {
            native_session_id: Some("ses_1".into()),
            background_id: None,
            log_path: None,
            live_url: None,
        };
        let ctx = OpenContext {
            native: Some(&native),
            live_url: Some("http://evil.example.com/x"),
            workspace: &workspace,
            running: true,
            cli_program: None,
        };
        let hint = build_hint("opencode", &ctx);
        assert!(hint.url.is_none());
        assert_eq!(hint.kind, "none");
    }
}
