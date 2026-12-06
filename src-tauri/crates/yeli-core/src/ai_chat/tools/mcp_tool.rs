//! `mcp` 工具：管理 MCP 服务器条目（list/add/update/enable/disable/remove，实现在 `config_tool`）
//! 并按需拉取 MCP 工具完整操作说明（`action=doc`，实现见下）。管理与查阅合并为同一工具，按 action 分级权限。
//!
//! MCP 工具完整操作说明的按需拉取通道（批 225，评审「没做到的」项①）。
//!
//! 背景：注入清单只给「名字 + 首段摘要（≤400 字符）」收口上下文膨胀（批 224），
//! 但重型 server（cua 实测 59 工具 desc 共 42KB）的完整使用手册在首段之后——
//! 模型真要调研某个工具时需要全文。对齐业界做法（Anthropic defer_loading +
//! Tool Search Tool / Claude Code ToolSearch：注入面只放摘要，模型按需用专用
//! 工具拉取完整定义）：
//! - 枚举缓存（McpToolCache，30s TTL）存**完整** description，router 注册注入时
//!   才经 `shorten_mcp_description` 瘦身为首段摘要（截断标记指路本工具）；
//! - mcp action=doc 两级取数：缓存命中 → 直接回全文；miss → 现场 enumerate（spawn
//!   server + tools/list）并写回缓存。
//!
//! 安全边界：**只读**——只做 tools/list，永不 tools/call；查找面与注入面同源
//! （枚举结果已经白名单过滤），拉不到未注入工具的说明。

use serde_json::Value;
use tauri::Manager as _;

/// TOOL_CATALOG 登记项。目录等级取最严的 Confirm；实际等级由 `effective_danger_level` 按 action 细分
/// （list / doc → Safe；add/update/enable/disable/remove → Confirm）。
pub(super) const META: super::ToolMeta = super::ToolMeta {
    name: "mcp",
    danger: crate::ai_chat::types::DangerLevel::Confirm,
    concurrent: false,
    report_safe: false,
    minimal: false,
    builtin: true,
    timeout_secs: super::TOOL_TIMEOUT_SLOW_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

/// `mcp` 的全部 action（schema 枚举、错误提示与危险分级单测共用）。
pub(crate) const MCP_ACTIONS: &[&str] = &[
    "list", "doc", "add", "update", "enable", "disable", "remove",
];

/// 模型看见的 schema（builtin_tool_definitions 引用）。
pub fn tool_definition() -> crate::ai_chat::types::ToolDefinition {
    crate::ai_chat::types::ToolDefinition {
        name: "mcp".into(),
        description: "管理 MCP 服务器并查阅其工具说明（按条目操作），用 action 选择：list 查看现有服务器；doc 拉取某个 MCP 工具的完整操作说明（需 server+tool）——注入清单里的工具说明只保留首段摘要（≤400 字符），说明带「已截断」标记、或需要完整使用手册（分步用法/参数细节/注意事项）时调用，只读：仅查询工具清单，不执行任何工具；add 需要 name+command（如 npx/uvx 启动命令）及可选 args/env/danger(safe|confirm)；update 按 name 合并修改（只改传入的字段，env 仅在确需更换时传新值——list 显示的 env 已掩码，勿回传）；enable/disable 切换启停；remove 移除。修改后约 30 秒内生效（客户端缓存刷新）。add/update/enable/disable/remove 是改动共享/外部状态的操作，执行前向用户说明要改什么、有何影响；拿不准某个 MCP 工具的参数时，用 action=doc 拉取完整说明，不要凭名字猜".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "action":{"type":"string","enum":MCP_ACTIONS},
            "server":{"type":"string","description":"doc：MCP 服务器名（action=list 可查）"},
            "tool":{"type":"string","description":"doc：工具名"},
            "name":{"type":"string","description":"add/update/enable/disable/remove：服务器名"},
            "command":{"type":"string"},
            "args":{"type":"array","items":{"type":"string"}},
            "env":{"type":"object","additionalProperties":{"type":"string"}},
            "enabled":{"type":"boolean"},
            "danger":{"type":"string","enum":["safe","confirm"]}
        },"required":["action"]}),
        output_schema: None,
        danger_level: crate::ai_chat::types::DangerLevel::Confirm,
    }
}

/// `mcp` 工具入口：`doc` 走本文件的说明拉取，其余 action 转给条目管理（`config_tool`）。
pub(crate) async fn execute_mcp_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    workspace: &str,
) -> Result<String, String> {
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
    match v["action"].as_str().map(str::trim).unwrap_or_default() {
        "doc" => execute_mcp_doc_tool(app, args, workspace).await,
        a if MCP_ACTIONS.contains(&a) => {
            super::config_tool::execute_mcp_manage_tool(app, args).await
        }
        "" => Err(format!("缺少 action 参数（{}）", MCP_ACTIONS.join("/"))),
        other => Err(format!(
            "未知 action: {other}（允许 {}）",
            MCP_ACTIONS.join("/")
        )),
    }
}

/// mcp action=doc 核心查找（configs 由调用方喂入——对齐 run_mcp_tool 的测试形态，
/// 单测不依赖 ConfigManager/store 串行锁）。
///
/// 返回指定 server+tool 的**完整** description；两级取数：
/// 30s TTL 枚举缓存（注入路径写、本工具读，同 key 同结构）→ 现场枚举并写回。
pub(crate) async fn mcp_doc_lookup<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    configs: &[crate::config::McpConfig],
    workspace: &str,
    server: &str,
    tool: &str,
) -> Result<String, String> {
    // 未配置/未启用的 server 快速失败——否则 cache miss 时会 spawn 一轮全部 server
    // 才发现名字对不上
    if !configs.iter().any(|c| c.enabled && c.name == server) {
        return Err(format!(
            "没有启用中的 MCP 服务器 '{server}'（用 mcp action=list 查看现有服务器）"
        ));
    }

    let find_doc = |tools: &[Value]| -> Option<String> {
        tools.iter().find_map(|t| {
            if t["mcp_server_name"].as_str() == Some(server)
                && t["function"]["name"].as_str() == Some(tool)
            {
                t["function"]["description"].as_str().map(String::from)
            } else {
                None
            }
        })
    };

    // 工具未命中时的错误文案（2026-10-23）：附带该 server **当前已注入**的工具名
    // 清单——把死胡同错误变成可行动指引，模型下一轮直接换名单内的工具，而不是
    // 继续猜名字（真机回归：模型想用 `list_windows`，被白名单过滤后只拿到一句
    // 「可能被 tools 白名单过滤」，没有替代项可选）。
    let not_found_err = |tools: &[Value]| -> String {
        let names: Vec<&str> = tools
            .iter()
            .filter(|t| t["mcp_server_name"].as_str() == Some(server))
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        if names.is_empty() {
            format!(
                "MCP 服务器 '{server}' 当前没有任何已注入工具（tools 白名单为空）。\
                 需要该服务器的能力时，请用户在 MCP 设置里调整白名单（mcp action=update）"
            )
        } else {
            format!(
                "MCP 服务器 '{server}' 的已注入工具中没有 '{tool}'（被 tools 白名单过滤\
                 或服务器未提供）。该服务器当前可用的工具：{}。请改用名单内的工具；\
                 确需 '{tool}' 时让用户在 MCP 设置里把它加进白名单",
                names.join("、")
            )
        }
    };

    // 第一级：枚举缓存。命中即权威——缓存就是注入面（白名单过滤后的子集），
    // 里面有 server、没有这个 tool = 工具不在白名单/不存在，不必再 spawn。
    if let Some(cache) = app.try_state::<crate::config::McpToolCache>() {
        let key = crate::runtime::agent_loop::mcp_cache_key(workspace, configs);
        if let Some(cached) = cache.get(&key) {
            if let Ok(tools) = serde_json::from_str::<Vec<Value>>(&cached) {
                return match find_doc(&tools) {
                    Some(doc) => Ok(doc),
                    None => Err(not_found_err(&tools)),
                };
            }
        }
    }

    // 第二级：cache miss → 现场枚举（真实 spawn server + tools/list），写回缓存
    let tools = crate::runtime::agent_loop::enumerate_mcp_tools(app, configs, workspace).await;
    if let Some(cache) = app.try_state::<crate::config::McpToolCache>() {
        cache.set(
            crate::runtime::agent_loop::mcp_cache_key(workspace, configs),
            serde_json::to_string(&tools).unwrap_or_else(|_| "[]".into()),
        );
    }
    find_doc(&tools).ok_or_else(|| not_found_err(&tools))
}

/// mcp action=doc 执行入口（execute_builtin_tool 分派臂）：解析参数 → 读配置 → 委托查找。
pub(crate) async fn execute_mcp_doc_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    workspace: &str,
) -> Result<String, String> {
    let parsed: Value = serde_json::from_str(args).map_err(|e| format!("参数格式错误: {e}"))?;
    let server = parsed["server"]
        .as_str()
        .ok_or("缺少 server 参数（MCP 服务器名）")?;
    let tool = parsed["tool"].as_str().ok_or("缺少 tool 参数（工具名）")?;
    let configs: Vec<crate::config::McpConfig> = match app
        .try_state::<crate::config::ConfigManager<R>>()
    {
        Some(m) => m.get_mcp_configs(),
        None => return Err("配置存储不可用（ConfigManager 初始化失败），无法读取 MCP 配置".into()),
    };
    if configs.is_empty() {
        return Err("当前无 MCP 服务器。用 mcp action=add 添加".into());
    }
    mcp_doc_lookup(app, &configs, workspace, server, tool).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::types::DangerLevel;
    use crate::config::{McpConfig, McpToolCache};

    /// echo 的 description 是三段长文——mcp action=doc 的全部意义就是把第二段之后的手册
    /// 文按需拉回来（注入面只有首段摘要）。
    const DOC_TEST_SERVER_JS: &str = r#"const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'doc-test', version: '1.0.0' } } }));
  } else if (msg.method === 'tools/list') {
    console.log(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { tools: [
      { name: 'echo', description: 'Echo the input text back.\n\n完整操作手册第二段：分步用法、参数细节与注意事项。\n第三段续：常见问题。', inputSchema: { type: 'object', properties: { text: { type: 'string' } } } },
      { name: 'add', description: 'Add two numbers', inputSchema: { type: 'object', properties: { a: { type: 'number' }, b: { type: 'number' } } } }
    ] } }));
  }
});"#;

    fn doc_handle() -> tauri::AppHandle<tauri::test::MockRuntime> {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(McpToolCache::new());
        // enumerate_mcp_tools（mcp_doc_lookup 的 cache-miss 兜底）现经 McpConnectionPool
        // 取（或建）连接——测试夹具须注册，否则枚举会报"连接池未初始化"返回空
        handle.manage(crate::runtime::mcp_connection::McpConnectionPool::new());
        handle
    }

    fn write_server_script(tag: &str) -> std::path::PathBuf {
        let script =
            std::env::temp_dir().join(format!("yeli_mcp_doc_{}_{}.cjs", tag, std::process::id()));
        std::fs::write(&script, DOC_TEST_SERVER_JS).expect("写入临时 MCP server 脚本");
        script
    }

    fn cfg(script: &std::path::Path) -> McpConfig {
        McpConfig {
            name: "doc-server".into(),
            command: "node".into(),
            args: vec![script.to_string_lossy().into_owned()],
            env: None,
            enabled: true,
            danger: DangerLevel::Safe,
            tools: None,
        }
    }

    /// 冷缓存 → 现场枚举 → 回传**完整**说明（含第二段手册文，非注入摘要）。
    /// 真实 node 子进程走完整 stdio JSON-RPC 握手，对齐 agent_loop 既有集成测试。
    #[tokio::test]
    async fn test_mcp_doc_lookup_returns_full_description() {
        let handle = doc_handle();
        let script = write_server_script("full");
        let out = mcp_doc_lookup(&handle, &[cfg(&script)], "", "doc-server", "echo")
            .await
            .expect("echo 说明拉取应成功");
        let _ = std::fs::remove_file(&script);
        assert!(
            out.contains("Echo the input text back."),
            "应以首段开头: {out}"
        );
        assert!(
            out.contains("完整操作手册第二段"),
            "mcp action=doc 必须回传完整说明文（第二段手册文是注入摘要丢掉的部分）: {out}"
        );
        assert!(
            !out.contains("说明已截断"),
            "回传的必须是全文而非注入摘要: {out}"
        );
    }

    /// 缓存路径：首次调用写回缓存后，删掉 server 脚本再调——仍能取到全文，
    /// 证明第二跳不重新 spawn（30s TTL 枚举缓存与注入路径共用）。
    #[tokio::test]
    async fn test_mcp_doc_lookup_serves_from_cache_after_server_gone() {
        let handle = doc_handle();
        let script = write_server_script("cache");
        let first = mcp_doc_lookup(&handle, &[cfg(&script)], "", "doc-server", "echo")
            .await
            .expect("首次调用应成功（现场枚举并写回缓存）");
        assert!(
            first.contains("完整操作手册第二段"),
            "首跳即应取到全文: {first}"
        );
        let _ = std::fs::remove_file(&script);
        let second = mcp_doc_lookup(&handle, &[cfg(&script)], "", "doc-server", "echo")
            .await
            .expect("脚本已删，第二次必须命中枚举缓存而非重新 spawn");
        assert_eq!(first, second, "缓存路径与现场枚举结果须一致");
    }

    /// 错误路径：server 未配置 → 快速失败（不 spawn）；工具不存在/被白名单过滤 → Err。
    #[tokio::test]
    async fn test_mcp_doc_lookup_unknown_server_or_tool_errs() {
        let handle = doc_handle();
        let script = write_server_script("err");
        let configs = [cfg(&script)];

        let err = mcp_doc_lookup(&handle, &configs, "", "no-such-server", "echo")
            .await
            .expect_err("未配置的 server 应报错");
        assert!(
            err.contains("没有启用中的 MCP 服务器"),
            "应指明服务器不存在: {err}"
        );

        let err = mcp_doc_lookup(&handle, &configs, "", "doc-server", "no_such_tool")
            .await
            .expect_err("不存在的工具应报错");
        let _ = std::fs::remove_file(&script);
        assert!(err.contains("no_such_tool"), "应指明工具名: {err}");
        // 2026-10-23 锚：错误必须附带该 server 当前已注入的工具清单——
        // 死胡同错误（只说"没有"）会让模型下一轮继续猜名字
        assert!(
            err.contains("echo") && err.contains("add"),
            "错误应列出该服务器当前可用的工具（echo/add）: {err}"
        );
        assert!(
            err.contains("改用名单内的工具"),
            "错误应指引改用名单内工具: {err}"
        );
    }

    /// 白名单为空 = server 一个工具都没注入：错误必须明说「没有任何已注入工具」，
    /// 而不是渲染一个空的可用清单。
    #[tokio::test]
    async fn test_mcp_doc_lookup_empty_whitelist_errs_explicitly() {
        let handle = doc_handle();
        let script = write_server_script("empty-wl");
        let mut config = cfg(&script);
        config.tools = Some(vec![]); // 空白名单 = 显式一个都不注入
        let err = mcp_doc_lookup(&handle, &[config], "", "doc-server", "echo")
            .await
            .expect_err("空白名单下任何工具都不可注入，应报错");
        let _ = std::fs::remove_file(&script);
        assert!(
            err.contains("没有任何已注入工具"),
            "空白名单应明说没有已注入工具: {err}"
        );
        assert!(err.contains("白名单"), "应指引调整白名单: {err}");
    }

    /// execute 层参数校验：缺参数/坏 JSON/无 ConfigManager 全部确定性失败（不 spawn）。
    #[tokio::test]
    async fn test_execute_mcp_doc_tool_validates_args() {
        let handle = doc_handle(); // 无 ConfigManager（隔离 mock）——配置存储不可用路径
        let err = execute_mcp_doc_tool(&handle, "not json", "")
            .await
            .expect_err("坏 JSON 应报错");
        assert!(err.contains("参数格式错误"), "err={err}");

        let err = execute_mcp_doc_tool(&handle, r#"{"tool":"x"}"#, "")
            .await
            .expect_err("缺 server 参数应报错");
        assert!(err.contains("server"), "err={err}");

        let err = execute_mcp_doc_tool(&handle, r#"{"server":"s","tool":"t"}"#, "")
            .await
            .expect_err("无 ConfigManager 应报配置存储不可用");
        assert!(err.contains("配置存储不可用"), "err={err}");
    }
}
