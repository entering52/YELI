// src-tauri/crates/yeli-core/src/orchestrator/agent_registry.rs
// 所属层级：L3 Agent 核心层
// 职责：外部编码智能体注册表（4 个本机 CLI）+ 传输协议声明 + CLI 发现/探测入口。
//
// 可用性唯一真相：本机 CLI 的 `--version` 实际成功（见 detection.rs）。
// 传输协议唯一真相：`AgentEntry::transport`——全仓路由（ProcessManager / list_agents）只读这里。

mod detection;

pub use detection::{ensure_availability, find_cli, resolved_executable, spawn_prewarm};

/// 委托传输协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentTransport {
    /// Rust 原生 ACP v1（`AcpClient`）：`<cli> <args...>` 走 stdio JSON-RPC。
    Acp { args: &'static [&'static str] },
    /// Rust 原生 Claude Code CLI 驱动：ask → `-p` stream-json 双向协议；auto → `--bg` 后台托管。
    ClaudeCli,
}

impl AgentTransport {
    /// 前端展示用协议短名（AgentDescriptor.kind）。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Acp { .. } => "acp",
            Self::ClaudeCli => "claude_cli",
        }
    }
}

#[derive(Debug)]
pub struct AgentEntry {
    pub name: &'static str,
    /// 本机可执行名（PATH / npm 全局目录解析）
    pub cli: Option<&'static str>,
    pub install_hint: &'static str,
    /// 协议未验证等硬性不支持原因；存在时 available 恒为 false
    pub unsupported_reason: Option<&'static str>,
    pub transport: AgentTransport,
    /// 可执行名与 Windows 系统命令撞名（Command Code 的 `cmd` ↔ `System32\cmd.exe`）：
    /// 探测跳过 %SystemRoot% 下的目录，并拒绝 Windows 命令处理器横幅冒充的 `--version` 输出。
    pub shadows_system_command: bool,
}

pub const AGENT_WHITELIST: &[AgentEntry] = &[
    AgentEntry {
        name: "opencode",
        cli: Some("opencode"),
        install_hint: "安装 OpenCode CLI（npm i -g opencode-ai），确保 opencode --version 与 opencode acp 可用",
        unsupported_reason: None,
        transport: AgentTransport::Acp { args: &["acp"] },
        shadows_system_command: false,
    },
    AgentEntry {
        name: "claude",
        cli: Some("claude"),
        install_hint: "安装 Claude Code CLI（npm i -g @anthropic-ai/claude-code），确保 claude --version 可用",
        unsupported_reason: None,
        transport: AgentTransport::ClaudeCli,
        shadows_system_command: false,
    },
    AgentEntry {
        name: "deepseek",
        cli: Some("dsh"),
        install_hint: "安装 DeepSeek Harness CLI（dsh），确保 dsh --version 与 dsh --profile acp 可用",
        unsupported_reason: None,
        transport: AgentTransport::Acp {
            args: &["--profile", "acp"],
        },
        shadows_system_command: false,
    },
    AgentEntry {
        name: "command_code",
        cli: Some("cmd"),
        install_hint: "安装 Command Code CLI（npm 全局安装，提供 cmd 命令），确保 cmd --version 与 cmd acp 可用；Windows 会跳过系统自带的 cmd.exe",
        unsupported_reason: None,
        transport: AgentTransport::Acp { args: &["acp"] },
        shadows_system_command: true,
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
