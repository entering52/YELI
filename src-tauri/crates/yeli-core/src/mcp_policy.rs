//! MCP 接入策略集中地（批：MCP 每服务器工具白名单——收口上下文膨胀）。
//! - `validate_mcp_command` 自 config.rs 原址迁入（`crate::config` 处 re-export，
//!   既有调用点路径不变）；
//! - `format_mcp_list` 自 config_tool.rs 迁入（mcp_manage 的模型可见清单渲染）；
//! - `mcp_tool_allowed` 为本批新增：`McpConfig.tools` 白名单的判定语义，
//!   `enumerate_mcp_tools` 注入段按它裁剪 tools/list 结果。

use crate::config::McpConfig;
use crate::emit_log;

/// MCP 服务器命令校验（R3.3.1 工具统一注册表 + R4.4.4 精确授权）。
///
/// 威胁模型：MCP 服务器命令来自 `mcp.configs` 配置，该配置可由前端经
/// ConfigSet 写入；一旦 webview 被 XSS 即可注入任意命令 → RCE。
/// 校验规则：
/// - 拒绝 shell/脚本解释器（含 .exe 变体），阻止"弹一个 shell 跑任意东西"
/// - 拒绝控制字符（防多行/注入）
/// - 拒绝路径遍历（`..`）
pub fn validate_mcp_command(command: &str) -> Result<(), String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("MCP 命令为空".into());
    }
    const FORBIDDEN: &[&str] = &[
        "cmd",
        "cmd.exe",
        "powershell",
        "powershell.exe",
        "pwsh",
        "pwsh.exe",
        "bash",
        "sh",
        "zsh",
        "wscript",
        "wscript.exe",
        "cscript",
        "cscript.exe",
        "mshta",
        "mshta.exe",
        "regsvr32",
        "regsvr32.exe",
        "rundll32",
        "rundll32.exe",
        "wmic",
        "wmic.exe",
        "certutil",
        "certutil.exe",
        "conhost",
        "conhost.exe",
    ];
    let exe_name = trimmed.split(['\\', '/']).next_back().unwrap_or(trimmed);
    let lower = exe_name.to_ascii_lowercase();
    if FORBIDDEN.contains(&lower.as_str()) {
        return Err(format!("MCP 命令被禁止（解释器黑名单）: {}", exe_name));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("MCP 命令含控制字符".into());
    }
    if trimmed.split(['\\', '/']).any(|seg| seg == "..") {
        return Err("MCP 命令含路径遍历".into());
    }
    Ok(())
}

/// MCP 服务器 name 校验（自 config_tool.rs 迁入）：拒绝空名、控制字符、
/// 路径分隔符与 `..`（name 会进入日志与配置键语境，防注入/穿越）。
pub(crate) fn validate_mcp_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("MCP name 不能为空".into());
    }
    if name
        .chars()
        .any(|c| c.is_control() || c == '/' || c == '\\')
        || name.contains("..")
    {
        return Err("MCP name 含非法字符（路径分隔符/控制字符）".into());
    }
    Ok(())
}

/// 每服务器工具白名单判定（本批新增）：
/// - `None` → 全量放行（缺省/旧配置，注入行为不变）；
/// - `Some(list)` → 只放行名单内**精确匹配**的工具名；空数组 = 显式一个都不注入。
///
/// 收口动机：cua 一类重型 MCP server 的 tools/list 单次即回 187KB 工具清单，
/// 每回合全量注入直接顶爆上下文预算；白名单让注入面按 server 收缩。
pub fn mcp_tool_allowed(whitelist: Option<&[String]>, tool_name: &str) -> bool {
    match whitelist {
        None => true,
        Some(list) => list.iter().any(|t| t == tool_name),
    }
}

/// 执行侧白名单判定（批 228）：违规时返回拒绝文案并留 warning，`None` = 放行。
/// 与 `mcp_tool_allowed` 同源——注入面与执行面不允许存在两套语义。白名单是
/// 授权边界：模型可见性（注入过滤）不构成防护，旧清单/提示注入/臆造都能送来
/// 名单外的工具名，故必须在 `tools/call` 之前由服务端再判一次。
pub fn mcp_execution_denial<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    config: &McpConfig,
    tool_name: &str,
) -> Option<String> {
    if mcp_tool_allowed(config.tools.as_deref(), tool_name) {
        return None;
    }
    let msg = format!(
        "工具 '{tool_name}' 不在插件 [{}] 的 tools 白名单内，已拒绝执行",
        config.name
    );
    emit_log(app, "warning", "MCP", &msg);
    Some(msg)
}

/// MCP 工具注入时的 description 瘦身（批 224 新增）：MCP server 常把完整使用手册塞进
/// description（cua 实测 59 工具 desc 共 42KB / schema 81KB——说明文占注入面 1/3）。
/// 注入清单只给「名字 + 一段描述」：取首个空行前的首段、最多 400 字符，截断时加
/// 标记；inputSchema 原样保留——参数结构是 function calling 的必需品，瘦的只是说明文。
///
/// 批 225：截断标记指路 `mcp_doc`——完整操作说明由模型**按需拉取**（对齐业界
/// Anthropic defer_loading + Tool Search Tool / Claude Code ToolSearch 的按需加载模式：
/// 注入面只放摘要，模型真要调研某工具时用专用只读工具取全文）。因此本函数只在
/// **注册注入点**（router 注册时）调用；枚举/缓存层必须保留完整 description。
pub fn shorten_mcp_description(desc: &str) -> String {
    const CAP: usize = 400;
    let full = desc.trim();
    let first_para = full.split("\n\n").next().unwrap_or("");
    let mut out: String = first_para.chars().take(CAP).collect();
    if out.chars().count() < full.chars().count() {
        out.push_str("…（说明已截断，完整操作说明用 mcp_doc 工具拉取）");
    }
    out
}

/// 已启用 MCP 扩展的能力清单行（`harness_prompt::settings_notice` 用，2026-10-23）。
///
/// 动机：cua 等能力经 MCP 只在干活档注入，闲聊/计划档模型被问「你有没有电脑
/// 控制」时会误答「没有」——模式告知附带本清单（server 名 + 工具名样本），
/// 模型看工具名（click / type_text / screenshot…）即可判断能力性质并正确作答。
///
/// 数据源：ConfigManager 的启用配置 + McpToolCache 枚举缓存（30s TTL）。
/// 缓存未命中 → 只列 server 名——**不在此处 spawn MCP 进程**：为回答一个
/// 能力问题拉起全部 server（cua 一类重型进程）不值得；用户真切到干活档后
/// 注入路径（agent_loop）自然会枚举并回填缓存，下次命中即带工具名。
pub fn mcp_capability_lines<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    workspace: &str,
) -> Vec<String> {
    use tauri::Manager as _;
    let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() else {
        return Vec::new();
    };
    let configs: Vec<McpConfig> = cm
        .get_mcp_configs()
        .into_iter()
        .filter(|c| c.enabled)
        .collect();
    if configs.is_empty() {
        return Vec::new();
    }
    let cached = app
        .try_state::<crate::config::McpToolCache>()
        .and_then(|cache| {
            cache.get(&crate::runtime::mcp_connection::mcp_cache_key(
                workspace, &configs,
            ))
        })
        .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok())
        .unwrap_or_default();
    configs
        .iter()
        .map(|cfg| {
            let names: Vec<&str> = cached
                .iter()
                .filter(|t| t["mcp_server_name"].as_str() == Some(cfg.name.as_str()))
                .filter_map(|t| t["function"]["name"].as_str())
                .collect();
            if names.is_empty() {
                format!("{}（具体工具在“干活”模式下的工具清单里）", cfg.name)
            } else {
                let sample = names.iter().take(5).copied().collect::<Vec<_>>().join("、");
                if names.len() > 5 {
                    format!("{}：{} 等 {} 个工具", cfg.name, sample, names.len())
                } else {
                    format!("{}：{}", cfg.name, sample)
                }
            }
        })
        .collect()
}

/// mcp_manage 的模型可见清单渲染（自 config_tool.rs 迁入）。
/// env 值不进输出（掩码语义在上层），工具白名单只报个数——名单内容可能很长，
/// 这是给 LLM 看的清单，不重复注入几十个工具名。
pub(crate) fn format_mcp_list(configs: &[McpConfig]) -> String {
    if configs.is_empty() {
        return "当前无 MCP 服务器。用 mcp_manage action=add 添加。".to_string();
    }
    let mut out = format!("MCP 服务器（{} 个）：\n", configs.len());
    for c in configs {
        out.push_str(&format!(
            "- {} [{}] 命令: {} {} 危险: {:?}",
            c.name,
            if c.enabled { "启用" } else { "停用" },
            c.command,
            if c.args.is_empty() {
                String::new()
            } else {
                format!("args: {:?} ", c.args)
            },
            c.danger
        ));
        if let Some(env) = &c.env {
            if !env.is_empty() {
                // 排序：这段文本进**模型可见**的工具结果，而 `HashMap::keys()` 带 per-instance
                // 随机种子 ⇒ 不排就是同一份配置每次进程启动列出不同键次序（评审 §7.25 同族）。
                let mut env_keys: Vec<String> = env.keys().cloned().collect();
                env_keys.sort();
                out.push_str(&format!(
                    " env: {}（值已掩码，update 时仅在确需更换时传新值，勿回传掩码）",
                    env_keys.join(", ")
                ));
            }
        }
        if let Some(list) = &c.tools {
            out.push_str(&format!(" 工具白名单: {} 个", list.len()));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::types::DangerLevel;
    use tauri::Manager;

    // ---------- mcp_tool_allowed（白名单判定语义） ----------

    #[test]
    fn test_mcp_tool_allowed_none_means_all() {
        assert!(mcp_tool_allowed(None, "anything"));
        assert!(mcp_tool_allowed(None, ""));
    }

    #[test]
    fn test_mcp_tool_allowed_some_filters_precisely() {
        let list = vec!["click".to_string(), "type_text".to_string()];
        assert!(mcp_tool_allowed(Some(&list), "click"));
        assert!(!mcp_tool_allowed(Some(&list), "click_nope"));
        // 精确匹配，不做大小写折叠
        assert!(!mcp_tool_allowed(Some(&list), "CLICK"));
    }

    #[test]
    fn test_mcp_tool_allowed_empty_list_blocks_all() {
        assert!(!mcp_tool_allowed(Some(&[]), "click"));
    }

    // ---------- shorten_mcp_description（注入说明瘦身） ----------

    #[test]
    fn test_shorten_description_short_unchanged() {
        assert_eq!(shorten_mcp_description("Echo the input"), "Echo the input");
        assert_eq!(shorten_mcp_description(""), "");
    }

    #[test]
    fn test_shorten_description_keeps_first_paragraph_only() {
        let out = shorten_mcp_description("首段一句话说明。\n\n第二段：完整使用手册……\n第三段续。");
        assert!(out.starts_with("首段一句话说明。"), "got: {out}");
        assert!(out.contains("说明已截断"), "丢了后文必须带截断标记: {out}");
        assert!(
            out.contains("mcp_doc"),
            "截断标记必须指路按需拉取工具 mcp_doc: {out}"
        );
        assert!(!out.contains("完整使用手册"), "第二段不得进入注入面: {out}");
    }

    #[test]
    fn test_shorten_description_caps_at_400_chars() {
        let long = "x".repeat(1000);
        let out = shorten_mcp_description(&long);
        assert_eq!(
            out.chars().count(),
            400 + "…（说明已截断，完整操作说明用 mcp_doc 工具拉取）"
                .chars()
                .count()
        );
    }

    // ---------- McpConfig.tools serde ----------

    #[test]
    fn test_mcp_config_tools_serde_roundtrip() {
        let cfg: McpConfig = serde_json::from_value(serde_json::json!({
            "name": "cua", "command": "node", "args": [], "env": null, "enabled": true,
            "tools": ["click", "type_text"]
        }))
        .unwrap();
        assert_eq!(
            cfg.tools,
            Some(vec!["click".to_string(), "type_text".to_string()])
        );
        let back = serde_json::to_value(&cfg).unwrap();
        assert_eq!(back["tools"][0], "click", "键名仍为 tools: {back}");
    }

    #[test]
    fn test_mcp_config_missing_tools_defaults_to_none() {
        let cfg: McpConfig = serde_json::from_value(serde_json::json!({
            "name": "legacy", "command": "node", "args": [], "env": null, "enabled": true
        }))
        .unwrap();
        assert_eq!(cfg.tools, None, "缺省必须等价于全量（行为不变）");
    }

    // ---------- format_mcp_list 白名单展示 ----------

    #[test]
    fn test_format_mcp_list_shows_whitelist_count() {
        let cfg = McpConfig {
            name: "cua".into(),
            command: "node".into(),
            args: vec![],
            env: None,
            enabled: true,
            danger: DangerLevel::Safe,
            tools: Some(vec!["click".into(), "type_text".into()]),
        };
        let out = format_mcp_list(&[cfg]);
        assert!(out.contains("工具白名单: 2 个"), "实际输出: {out}");
    }

    #[test]
    fn test_format_mcp_list_without_whitelist_unchanged() {
        let cfg = McpConfig {
            name: "plain".into(),
            command: "node".into(),
            args: vec![],
            env: None,
            enabled: true,
            danger: DangerLevel::Safe,
            tools: None,
        };
        let out = format_mcp_list(&[cfg]);
        assert!(!out.contains("工具白名单"), "None 不展示白名单: {out}");
    }

    // ---------- enumerate_mcp_tools 白名单过滤（集成：真实 node 子进程） ----------

    const WHITELIST_TEST_SERVER_JS: &str = r#"const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'wl-test', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [
      { name: 'echo', description: 'Echo the input text back.\n\nDetailed usage manual: paragraph two with lots of operational detail that must NOT enter the injection surface.\nThird paragraph more detail.', inputSchema: { type: 'object', properties: { text: { type: 'string' } } } },
      { name: 'add', description: 'Add two numbers', inputSchema: { type: 'object', properties: { a: { type: 'number' }, b: { type: 'number' } } } }
    ] } }));
  }
});"#;

    fn mock_handle() -> tauri::AppHandle<tauri::test::MockRuntime> {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        // enumerate_mcp_tools 现经 McpConnectionPool 取（或建）连接——测试夹具须注册
        handle.manage(crate::runtime::mcp_connection::McpConnectionPool::new());
        handle
    }

    /// 白名单只放行名单内工具；批 225 起**枚举/缓存层保留完整 description**（截断
    /// 只发生在 router 注册注入点，注入面行为不变）；None = 全量（缺省行为不变）。
    /// 完整说明是 mcp_doc 按需拉取通道的数据源。真实 node 子进程走完整 stdio
    /// JSON-RPC 握手，对齐 agent_loop 既有 enumerate 集成测试。
    #[tokio::test]
    async fn test_enumerate_mcp_tools_whitelist_keeps_full_desc() {
        let handle = mock_handle();
        let script = std::env::temp_dir().join(format!("yeli_mcp_wl_{}.cjs", std::process::id()));
        std::fs::write(&script, WHITELIST_TEST_SERVER_JS).expect("写入临时 MCP server 脚本");
        let mk = |tools: Option<Vec<String>>| McpConfig {
            name: "wl-server".into(),
            command: "node".into(),
            args: vec![script.to_string_lossy().into_owned()],
            env: None,
            enabled: true,
            danger: DangerLevel::Safe,
            tools,
        };

        let trimmed = crate::runtime::agent_loop::enumerate_mcp_tools(
            &handle,
            &[mk(Some(vec!["echo".into()]))],
            "",
        )
        .await;
        assert_eq!(trimmed.len(), 1, "白名单应只放行 echo: {trimmed:?}");
        assert_eq!(trimmed[0]["function"]["name"], "echo");
        assert_eq!(trimmed[0]["mcp_server_name"], "wl-server");
        let desc = trimmed[0]["function"]["description"].as_str().unwrap_or("");
        assert!(
            desc.starts_with("Echo the input text back."),
            "desc 应以首段开头: {desc}"
        );
        assert!(
            desc.contains("Detailed usage manual"),
            "枚举/缓存层必须保留完整说明文（截断只发生在注册注入点）: {desc}"
        );
        assert!(
            !desc.contains("说明已截断"),
            "截断是注入点的事，不得提前到枚举层（完整说明是 mcp_doc 的数据源）: {desc}"
        );

        let full = crate::runtime::agent_loop::enumerate_mcp_tools(&handle, &[mk(None)], "").await;
        let _ = std::fs::remove_file(&script);
        assert_eq!(full.len(), 2, "None = 全量（缺省行为不变）: {full:?}");
    }

    /// 空白名单 = 显式一个都不注入（不静默兜底成全量）。
    #[tokio::test]
    async fn test_enumerate_mcp_tools_empty_whitelist_blocks_all() {
        let handle = mock_handle();
        let script =
            std::env::temp_dir().join(format!("yeli_mcp_wl_empty_{}.cjs", std::process::id()));
        std::fs::write(&script, WHITELIST_TEST_SERVER_JS).expect("写入临时 MCP server 脚本");
        let cfg = McpConfig {
            name: "wl-server".into(),
            command: "node".into(),
            args: vec![script.to_string_lossy().into_owned()],
            env: None,
            enabled: true,
            danger: DangerLevel::Safe,
            tools: Some(vec![]),
        };
        let out = crate::runtime::agent_loop::enumerate_mcp_tools(&handle, &[cfg], "").await;
        let _ = std::fs::remove_file(&script);
        assert_eq!(out.len(), 0, "空数组 = 一个都不注入: {out:?}");
    }
}
