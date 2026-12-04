// src-tauri/crates/yeli-core/src/orchestrator/agent_registry.rs
// 所属层级：L3 Agent 核心层
// 职责：外部 Agent 注册表（本机 CLI）与 CLI 可执行文件发现/探测入口。
// 从 sdk_client.rs 拆出（2026-11-14 多 Agent 委托升级，控制单文件规模）。
//
// 可用性唯一真相：本机 CLI 的 `--version` 实际成功（见 detection.rs）。
// 不保留 SDK 元数据，也不从 SDK/native vendor 兜底。

mod detection;

pub use detection::{ensure_availability, find_cli, resolved_executable, spawn_prewarm};

#[derive(Debug)]
pub struct AgentEntry {
    pub name: &'static str,
    /// 本机可执行名（PATH / npm 全局目录解析）
    pub cli: Option<&'static str>,
    pub install_hint: &'static str,
    /// 协议未验证等硬性不支持原因；存在时 available 恒为 false
    pub unsupported_reason: Option<&'static str>,
}

pub const AGENT_WHITELIST: &[AgentEntry] = &[
    AgentEntry {
        name: "opencode",
        cli: Some("opencode"),
        install_hint: "安装 OpenCode CLI 2.x（npm i -g @opencode/cli），确保 opencode --version 可用",
        unsupported_reason: None,
    },
    AgentEntry {
        name: "claude",
        cli: Some("claude"),
        install_hint: "安装 Claude Code CLI（npm i -g @anthropic-ai/claude-code），确保 claude --version 可用",
        unsupported_reason: None,
    },
    AgentEntry {
        name: "codex",
        cli: Some("codex"),
        install_hint: "安装 Codex CLI（npm i -g @openai/codex），确保 codex --version 可用",
        unsupported_reason: None,
    },
    AgentEntry {
        name: "deepseek",
        cli: Some("dsh"),
        install_hint: "尚无受支持的本机 CLI 委托协议",
        unsupported_reason: Some("尚无受支持的本机 CLI 委托协议"),
    },
    AgentEntry {
        name: "qoder",
        cli: Some("qoder"),
        install_hint: "安装 Qoder CLI（qoder.com/cli），确保 qoder --version 可用",
        unsupported_reason: None,
    },
    AgentEntry {
        name: "trae",
        cli: Some("traecli"),
        install_hint: "安装 Trae CLI 2.0（docs.trae.cn，注意官方限定企业旗舰套餐），确保 traecli --version 可用",
        unsupported_reason: None,
    },
    AgentEntry {
        name: "workbuddy",
        cli: Some("codebuddy"),
        install_hint: "安装 CodeBuddy CLI（codebuddy.cn/docs/cli），确保 codebuddy --version 可用",
        unsupported_reason: None,
    },
    AgentEntry {
        name: "pi",
        cli: Some("pi"),
        install_hint: "安装 Pi CLI（pi.dev），确保 pi --version 可用",
        unsupported_reason: None,
    },
];

pub fn validate_agent(
    name: &str,
    override_cmd: Option<&str>,
) -> Result<&'static AgentEntry, String> {
    let selected = override_cmd.unwrap_or(name);
    if selected.contains('/') || selected.contains('\\') {
        return Err(format!("agent 名称不允许包含路径分隔符: {selected}"));
    }
    AGENT_WHITELIST
        .iter()
        .find(|entry| entry.name == selected)
        .ok_or_else(|| format!("agent 不在白名单: {selected}"))
}
