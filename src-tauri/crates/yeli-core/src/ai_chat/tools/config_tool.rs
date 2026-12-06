// L3 Agent 核心 — 自我配置原子工具（`config` 读写配置 / `mcp` 管理 MCP 条目 / `skill` 的 install·remove）
// 职责: 让 agent 成为一等配置公民——读配置目录、写白名单 key、按条目管理 MCP、安装技能文件。
// 设计原则（对齐 QwenPaw materialize_skill）: agent 的配置写路径必须与前端 RPC 走同一
// ConfigManager 服务路径（校验 + save_atomic + config://changed 广播），绝不绕过。
// 规则: R3.2.3 限制#34（工具错误不中断回合）、限制#12（非测试代码无 unwrap/expect/panic）、
//       R3.3.1（MCP 命令校验复用 validate_mcp_command）、R4.4.4（敏感 key 双向拦截）
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use tauri::{Emitter, Manager};

use crate::config::{validate_mcp_command, ConfigManager, McpConfig, SENSITIVE_KEY_PREFIXES};

// 技能域配置键的单一真相源（skill_evolution 与前端同源引用，勿在本文件写字面量）
use super::skill_tool::{SKILLS_FILES_KEY, SKILLS_LIST_KEY, SKILL_DIRS_KEY};

/// config action=set 的 agent 可写 key 白名单（单一真相源，config action=get 目录输出同源引用）。
/// 不在白名单 = 拒绝写入。敏感 key（凭据类）结构上不可能命中本表（双保险见 execute 校验链）。
/// 注意 `mcp.configs` 刻意不在表内——整组覆写会把 list 返回的掩码 env 写回真实配置，
/// MCP 增删改必须走 mcp 按条目操作。
///
/// 两层结构：EXACT 精确匹配 + PREFIX 真前缀族（须后接子名，如 `adapter.codex.path`）。
/// 精确层防 `workspace.path.evil` 这类前缀附加伪 key 混入。
pub(crate) const AGENT_WRITABLE_EXACT_KEYS: &[&str] = &[
    "workspace.path",         // 工作目录（写入校验目录存在；下一回合热生效）
    "persona",                // 人设
    "theme",                  // 主题
    "motion_aliases",         // 动作别名
    SKILLS_LIST_KEY,          // 技能清单
    "mouse_tracking.enabled", // 鼠标追踪开关（bool）
    "providers.activeId",     // 当前激活模型（写入校验 id 存在）
];

pub(crate) const AGENT_WRITABLE_KEY_PREFIXES: &[&str] = &[
    "adapter.",         // 适配器路径（adapter.<name>.path）
    "voice.sherpa.",    // 语音模型参数
    "anima.embedding.", // 嵌入模型配置
];

/// 必须为 bool 值的 key（写前类型校验，防 LLM 传字符串 "true"）
const BOOL_KEYS: &[&str] = &["mouse_tracking.enabled"];

/// 配置目录：config action=get 无 key 时输出（key — 说明 [可写标记]）。
/// (key, 说明, agent 可写)——可写列与 AGENT_WRITABLE_KEY_PREFIXES 保持一致。
const CONFIG_KEY_CATALOG: &[(&str, &str, bool)] = &[
    ("workspace.path", "工作目录——agent 文件工具的允许根之一，修改后下一回合热生效", true),
    ("persona", "人设配置", true),
    ("theme", "界面主题", true),
    ("motion_aliases", "Live2D 动作别名映射", true),
    (SKILLS_LIST_KEY, "技能清单", true),
    (SKILL_DIRS_KEY, "额外技能扫描目录列表（字符串数组；兼容 agentskills.io <name>/SKILL.md 布局，设置页 Skill 管理维护）", false),
    ("mouse_tracking.enabled", "鼠标追踪开关（bool）", true),
    ("providers.activeId", "当前激活的模型 provider id", true),
    ("providers.list", "provider 列表（含密钥，敏感只读也不可）", false),
    ("adapter.mimocode.path", "mimocode 适配器路径", true),
    ("adapter.codex.path", "codex 适配器路径", true),
    ("adapter.opencode.path", "opencode 适配器路径", true),
    ("voice.sherpa.asrModelDir", "语音识别模型目录", true),
    ("voice.sherpa.ttsModelDir", "语音合成模型目录", true),
    ("voice.sherpa.numThreads", "语音推理线程数", true),
    ("anima.embedding.model", "记忆嵌入模型名", true),
    ("anima.embedding.modelDir", "记忆嵌入模型目录", true),
    ("anima.embedding.autoReembed", "嵌入模型变更后自动重嵌入（bool）", true),
    ("mcp.configs", "MCP 服务器列表——增删改请用 mcp 工具（env 有掩码保护，整组覆写会破坏数据）", false),
    ("session.activeId", "当前会话 id", false),
    ("tts.enabled", "TTS 开关", false),
    ("im.qq", "QQ 凭据（敏感）", false),
    ("im.wechat", "微信凭据（敏感）", false),
];

/// 单值输出截断上限（超长 JSON 值截断，引导 LLM 分块或用具体工具查看）
const VALUE_PREVIEW_LIMIT: usize = 4 * 1024;

fn is_sensitive_key(key: &str) -> bool {
    SENSITIVE_KEY_PREFIXES.iter().any(|p| key.starts_with(p))
}

/// 白名单匹配：精确 key 命中，或前缀族命中且后接非空子名（防 `adapter.` 裸前缀）。
pub(crate) fn is_agent_writable(key: &str) -> bool {
    if key.is_empty() {
        return false;
    }
    if AGENT_WRITABLE_EXACT_KEYS.contains(&key) {
        return true;
    }
    AGENT_WRITABLE_KEY_PREFIXES
        .iter()
        .any(|p| key.starts_with(p) && key.len() > p.len())
}

/// TOOL_CATALOG 登记项（读 / 写配置合并为单一 `config`）。
/// 目录等级取最严的 Confirm；实际等级由 `effective_danger_level` 按 action 细分（get → Safe）。
pub(super) const META: super::ToolMeta = super::ToolMeta {
    name: "config",
    danger: crate::ai_chat::types::DangerLevel::Confirm,
    concurrent: false,
    // 汇报回合按名放行，dispatch 再按 action 收窄到只读子集（见 `tools::report_safe_actions`）
    report_safe: true,
    minimal: false,
    builtin: true,
    timeout_secs: super::TOOL_TIMEOUT_FAST_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

/// `config` 的全部 action（schema 枚举与错误提示共用）。
pub(crate) const CONFIG_ACTIONS: &[&str] = &["get", "set"];

/// 模型看见的 schema（builtin_tool_definitions 引用）。
pub fn tool_definition() -> crate::ai_chat::types::ToolDefinition {
    crate::ai_chat::types::ToolDefinition {
        name: "config".into(),
        description: "读写应用配置，用 action 选择：get 读取——无 key 时返回全部可配置项目录（含说明、当前值摘要与可写标记），有 key 时返回该配置的当前值，敏感项（API 密钥、IM 凭据）不可读；set 写入——仅白名单 key（workspace.path 工作目录、persona 人设、theme 主题、providers.activeId 当前模型、mouse_tracking.enabled、adapter.*.path、voice.sherpa.*、anima.* 等，完整清单用 action=get 查看），写入即持久化并广播，前端界面自动刷新，路径类配置下一回合热生效，工作目录必须是已存在的目录。敏感配置（密钥/凭据/providers.list/mcp.configs）与权限、工具审批类配置不可写——MCP 请用 mcp 工具。修改前先 get 读取当前值与可写范围；set 是改动共享状态的操作，执行前向用户说明改什么、有何影响；被拒绝后不要换方式绕过".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "action":{"type":"string","enum":CONFIG_ACTIONS,"description":"get=读取；set=写入"},
            "key":{"type":"string","description":"配置 key，如 workspace.path / theme / providers.activeId；get 省略则返回目录，set 必填"},
            "value":{"description":"set 的配置值（类型依 key 而定：路径/名称为字符串，开关为布尔）"}
        },"required":["action"]}),
        output_schema: None,
        danger_level: crate::ai_chat::types::DangerLevel::Confirm,
    }
}

/// `config` 工具入口：按 `action` 分流到读 / 写。
pub(crate) async fn execute_config_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    match v["action"].as_str().map(str::trim).unwrap_or_default() {
        "get" => execute_config_get_tool(app, args).await,
        "set" => execute_config_set_tool(app, args).await,
        "" => Err(format!("缺少 action 参数（{}）", CONFIG_ACTIONS.join("/"))),
        other => Err(format!(
            "未知 action: {other}（允许 {}）",
            CONFIG_ACTIONS.join("/")
        )),
    }
}

/// config action=get：`{key?}` — 无 key 返回配置目录；有 key 返回当前值（敏感前缀拒绝）。
/// Safe 只读工具（dispatch 白名单已接线）。
pub(crate) async fn execute_config_get_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let cm = app.state::<ConfigManager<R>>();
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let key = v["key"].as_str().map(str::trim).unwrap_or("");

    if key.is_empty() {
        let mut out =
            String::from("可配置项目录（config action=set 仅允许写入标记 [可写] 的 key）：\n");
        for (k, desc, writable) in CONFIG_KEY_CATALOG {
            // C2 修复：敏感 key 在目录预览中也不回显当前值（防凭据前 80 字节泄漏）。
            let cur_short = if is_sensitive_key(k) {
                "（敏感，不可读取；MCP 清单请用 mcp action=list）".to_string()
            } else {
                let cur = cm.get_raw(k);
                let cur_str = if cur.is_null() {
                    "（未设置）".to_string()
                } else {
                    serde_json::to_string(&cur).unwrap_or_else(|_| "?".into())
                };
                // L2 修复：字符级截断（字节级 &s[..80] 在中文截断点 panic）。
                if cur_str.chars().count() > 80 {
                    let short: String = cur_str.chars().take(80).collect();
                    format!("{short}…")
                } else {
                    cur_str
                }
            };
            out.push_str(&format!(
                "- {} — {} {} 当前: {}\n",
                k,
                desc,
                if *writable { "[可写]" } else { "[只读]" },
                cur_short
            ));
        }
        return Ok(out);
    }

    if is_sensitive_key(key) {
        return Err(format!("key '{}' 属敏感配置（含凭据），不可读取", key));
    }
    let val = cm.get_raw(key);
    if val.is_null() {
        return Ok(format!("{} = （未设置）", key));
    }
    let s = serde_json::to_string_pretty(&val).map_err(|e| format!("序列化失败: {}", e))?;
    if s.len() > VALUE_PREVIEW_LIMIT {
        // L2 修复：先记原始长度、字符级截断（`truncate` 字节级切割中文会 panic，
        // 且截断后取 len 恒等于上限导致显示错误的"超出"数值）。
        let total = s.len();
        let mut cut = VALUE_PREVIEW_LIMIT;
        while cut > 0 && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        let short: String = s.chars().take(s[..cut].chars().count()).collect();
        return Ok(format!(
            "{} = {}\n…（已截断，全文共 {} 字节；如需完整内容请用更精确的专用工具）",
            key, short, total
        ));
    }
    Ok(format!("{} = {}", key, s))
}

/// config action=set：`{key, value}` — 白名单校验 + 特殊语义校验后写入。
/// Confirm 工具（用户在确认门看到具体 key/value 再批准）。
pub(crate) async fn execute_config_set_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let cm = app.state::<ConfigManager<R>>();
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let key = v["key"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("缺少 key 参数")?;
    let value = v
        .get("value")
        .filter(|val| !val.is_null())
        .ok_or("缺少 value 参数")?;

    // 校验链 1: 敏感前缀绝对拒绝（白名单本就不含，双保险）
    if is_sensitive_key(key) {
        return Err(format!("key '{}' 属敏感配置，拒绝写入", key));
    }
    // 校验链 2: 白名单（精确 key + 前缀族）
    if !is_agent_writable(key) {
        return Err(format!(
            "key '{}' 不在 agent 可写白名单内。可写：精确 key [{}] 或前缀族 [{}]",
            key,
            AGENT_WRITABLE_EXACT_KEYS.join(", "),
            AGENT_WRITABLE_KEY_PREFIXES.join(", ")
        ));
    }
    // 校验链 3: 特殊语义
    if BOOL_KEYS.contains(&key) && !value.is_boolean() {
        return Err(format!("key '{}' 的值必须为布尔类型", key));
    }
    if key == "workspace.path" {
        let path = value
            .as_str()
            .ok_or("workspace.path 的值必须为字符串路径")?;
        if !path.is_empty() && !Path::new(path).is_dir() {
            return Err(format!("目录不存在: {}（请先确认路径正确）", path));
        }
    }
    if key == "providers.activeId" {
        let id = value
            .as_str()
            .ok_or("providers.activeId 的值必须为字符串 id")?;
        let exists = cm
            .get_providers()
            .iter()
            .any(|p: &crate::ai_chat::types::ProviderConfig| p.id == id);
        if !exists {
            let names: Vec<String> = cm.get_providers().iter().map(|p| p.id.clone()).collect();
            return Err(format!(
                "provider id '{}' 不存在。可用: {}",
                id,
                names.join(", ")
            ));
        }
    }

    let old = cm.get_raw(key);
    cm.set_raw(key, value.clone())
        .map_err(|e| e.to_payload().message)?;
    Ok(format!(
        "已写入 {}（旧值: {} → 新值: {}）。config://changed 已广播，前端界面自动刷新；workspace.path 类路径配置下一回合热生效。",
        key,
        if old.is_null() { "未设置".to_string() } else { serde_json::to_string(&old).unwrap_or_default() },
        serde_json::to_string(value).unwrap_or_default(),
    ))
}

// ── MCP 按条目管理（纯函数，避免整组覆写破坏掩码 env）──

fn mcp_find_mut<'a>(configs: &'a mut [McpConfig], name: &str) -> Result<&'a mut McpConfig, String> {
    // 先收集名字摘要（结束不可变借用），再 iter_mut —— 避免可变借用期间二次借用
    let names = mcp_names_summary(configs);
    configs
        .iter_mut()
        .find(|c| c.name == name)
        .ok_or_else(move || format!("MCP '{}' 不存在。现有: {}", name, names))
}

fn mcp_names_summary(configs: &[McpConfig]) -> String {
    if configs.is_empty() {
        return "（无）".to_string();
    }
    configs
        .iter()
        .map(|c| c.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

// validate_mcp_name 迁至 mcp_policy（本文件钉在行数棘轮上）

/// add：同名拒绝 + 命令校验
fn mcp_add(configs: Vec<McpConfig>, cfg: McpConfig) -> Result<Vec<McpConfig>, String> {
    crate::mcp_policy::validate_mcp_name(&cfg.name)?;
    validate_mcp_command(&cfg.command)?;
    if configs.iter().any(|c| c.name == cfg.name) {
        return Err(format!(
            "MCP '{}' 已存在，如需修改请用 action=update",
            cfg.name
        ));
    }
    let mut out = configs;
    out.push(cfg);
    Ok(out)
}

/// update：合并语义——只改显式传入的字段；env 仅显式传入时整体替换（掩码保护）；
/// tools 传数组即设置白名单（空数组 = 清零注入），null/不传 = 保持原值；
/// 恢复全量注入需经前端/直改配置（本工具不提供该操作）
fn mcp_update(
    mut configs: Vec<McpConfig>,
    name: &str,
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<HashMap<String, String>>,
    enabled: Option<bool>,
    danger: Option<crate::ai_chat::types::DangerLevel>,
    tools: Option<Vec<String>>,
) -> Result<Vec<McpConfig>, String> {
    let target = mcp_find_mut(&mut configs, name)?;
    if let Some(cmd) = command {
        validate_mcp_command(&cmd)?;
        target.command = cmd;
    }
    if let Some(a) = args {
        target.args = a;
    }
    if let Some(e) = env {
        target.env = Some(e);
    }
    if let Some(en) = enabled {
        target.enabled = en;
    }
    if let Some(d) = danger {
        target.danger = d;
    }
    if let Some(t) = tools {
        target.tools = Some(t);
    }
    Ok(configs)
}

fn mcp_toggle(
    mut configs: Vec<McpConfig>,
    name: &str,
    enabled: bool,
) -> Result<Vec<McpConfig>, String> {
    let target = mcp_find_mut(&mut configs, name)?;
    target.enabled = enabled;
    Ok(configs)
}

fn mcp_remove(mut configs: Vec<McpConfig>, name: &str) -> Result<Vec<McpConfig>, String> {
    let before = configs.len();
    configs.retain(|c| c.name != name);
    if configs.len() == before {
        return Err(format!(
            "MCP '{}' 不存在。现有: {}",
            name,
            mcp_names_summary(&configs)
        ));
    }
    Ok(configs)
}

// format_mcp_list 迁至 mcp_policy（本文件钉在行数棘轮上）；掩码展示语义不变

/// mcp：`{action: list|add|update|enable|disable|remove, name?, command?, args?, env?, enabled?, danger?, tools?}`
/// Confirm 工具。写后 set_mcp_configs 自动广播 config://changed（前端 MCP 面板刷新，
/// MCP 客户端 30s TTL 缓存内重建连接）。
pub(crate) async fn execute_mcp_manage_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let cm = app.state::<ConfigManager<R>>();
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let action = v["action"]
        .as_str()
        .ok_or("缺少 action 参数（list|add|update|enable|disable|remove）")?;

    match action {
        "list" => Ok(crate::mcp_policy::format_mcp_list(&cm.get_mcp_configs())),
        "add" => {
            let name = v["name"].as_str().ok_or("add 需要 name")?;
            let command = v["command"]
                .as_str()
                .ok_or("add 需要 command（MCP 服务器启动命令）")?;
            let args = v["args"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let env = v["env"].as_object().and_then(|m| {
                let map: HashMap<String, String> = m
                    .iter()
                    .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect();
                if map.is_empty() {
                    None
                } else {
                    Some(map)
                }
            });
            let danger = v["danger"].as_str().and_then(|d| match d {
                "safe" => Some(crate::ai_chat::types::DangerLevel::Safe),
                "confirm" => Some(crate::ai_chat::types::DangerLevel::Confirm),
                _ => None,
            });
            let tools = v["tools"].as_array().map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            });
            let cfg = McpConfig {
                name: name.to_string(),
                command: command.to_string(),
                args,
                env,
                enabled: v["enabled"].as_bool().unwrap_or(true),
                danger: danger.unwrap_or_default(),
                tools,
            };
            cm.update("mcp.configs", |configs: Vec<McpConfig>| {
                mcp_add(configs, cfg).map_err(crate::error::AppError::Config)
            })
            .map_err(|e| e.to_payload().message)?;
            Ok(format!("MCP '{}' 已添加（默认启用）。约 30 秒内 MCP 客户端缓存刷新后生效；前端 MCP 面板自动更新。", name))
        }
        "update" => {
            let name = v["name"].as_str().ok_or("update 需要 name")?;
            let command = v["command"].as_str().map(str::to_string);
            let args = v["args"].as_array().map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            });
            let env = v["env"].as_object().and_then(|m| {
                let map: HashMap<String, String> = m
                    .iter()
                    .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect();
                if map.is_empty() {
                    None
                } else {
                    Some(map)
                }
            });
            let enabled = v["enabled"].as_bool();
            let danger = v["danger"].as_str().and_then(|d| match d {
                "safe" => Some(crate::ai_chat::types::DangerLevel::Safe),
                "confirm" => Some(crate::ai_chat::types::DangerLevel::Confirm),
                _ => None,
            });
            let tools = v["tools"].as_array().map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            });
            if command.is_none()
                && args.is_none()
                && env.is_none()
                && enabled.is_none()
                && danger.is_none()
                && tools.is_none()
            {
                return Err(
                    "update 至少提供一个要修改的字段（command/args/env/enabled/danger/tools）"
                        .into(),
                );
            }
            cm.update("mcp.configs", |configs: Vec<McpConfig>| {
                mcp_update(configs, name, command, args, env, enabled, danger, tools)
                    .map_err(crate::error::AppError::Config)
            })
            .map_err(|e| e.to_payload().message)?;
            Ok(format!(
                "MCP '{}' 已更新（未传入的字段保持原值）。约 30 秒内缓存刷新后生效。",
                name
            ))
        }
        "enable" | "disable" => {
            let name = v["name"].as_str().ok_or("enable/disable 需要 name")?;
            let enabled = action == "enable";
            cm.update("mcp.configs", |configs: Vec<McpConfig>| {
                mcp_toggle(configs, name, enabled).map_err(crate::error::AppError::Config)
            })
            .map_err(|e| e.to_payload().message)?;
            Ok(format!(
                "MCP '{}' 已{}",
                name,
                if enabled { "启用" } else { "停用" }
            ))
        }
        "remove" => {
            let name = v["name"].as_str().ok_or("remove 需要 name")?;
            cm.update("mcp.configs", |configs: Vec<McpConfig>| {
                mcp_remove(configs, name).map_err(crate::error::AppError::Config)
            })
            .map_err(|e| e.to_payload().message)?;
            Ok(format!("MCP '{}' 已移除。", name))
        }
        other => Err(format!(
            "未知 action '{}'（支持 list|add|update|enable|disable|remove）",
            other
        )),
    }
}

// ── Skill 安装管理 ──

/// 技能名规范化：仅允许字母/数字/下划线/连字符（防路径穿越与怪名文件）
pub(crate) fn validate_skill_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("技能名不能为空".into());
    }
    if name.len() > 64 {
        return Err("技能名过长（≤64 字符）".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("技能名仅允许字母/数字/_/-（与文件名 {name}.md 对应）".into());
    }
    Ok(())
}

const SKILL_CONTENT_LIMIT: usize = 64 * 1024;

/// skill：`{action: install|remove, name, content?}` — install 写
/// {appData}/skills/{name}.md（与 skill 工具同源目录，frontmatter 格式），remove 删除。
/// Confirm 工具。装完即可被 skill 工具加载；写后广播 skills.files 变更
/// （设置窗口 Skill 管理页热刷新文件源列表）。
pub(crate) async fn execute_skill_manage_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    app_data: &Path,
) -> Result<String, String> {
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let action = v["action"]
        .as_str()
        .ok_or("缺少 action 参数（install|remove）")?;
    let name = v["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("缺少 name 参数")?;
    validate_skill_name(name)?;

    let skills_dir = app_data.join("skills");
    let file = skills_dir.join(format!("{}.md", name));

    match action {
        "install" => {
            let content = v["content"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("install 需要 content（SKILL.md 内容：frontmatter + 正文）")?;
            if content.len() > SKILL_CONTENT_LIMIT {
                return Err(format!(
                    "技能内容过长（>{} KB），请精简",
                    SKILL_CONTENT_LIMIT / 1024
                ));
            }
            std::fs::create_dir_all(&skills_dir).map_err(|e| format!("创建技能目录失败: {}", e))?;
            let overwritten = file.exists();
            std::fs::write(&file, content).map_err(|e| format!("写入技能文件失败: {}", e))?;
            let _ = app.emit(
                crate::events::EVENT_CONFIG_CHANGED,
                serde_json::json!({ "key": SKILLS_FILES_KEY }),
            );
            Ok(format!(
                "技能 '{}' 已{} {}。立即可用 skill 工具加载；建议 content 以 frontmatter 开头（name/description/trigger 等元数据）。",
                name,
                if overwritten { "更新（覆盖旧版）" } else { "安装" },
                file.display()
            ))
        }
        "remove" => {
            if !file.exists() {
                return Err(format!("技能 '{}' 不存在（文件 {}）", name, file.display()));
            }
            std::fs::remove_file(&file).map_err(|e| format!("删除技能文件失败: {}", e))?;
            let _ = app.emit(
                crate::events::EVENT_CONFIG_CHANGED,
                serde_json::json!({ "key": SKILLS_FILES_KEY }),
            );
            Ok(format!("技能 '{}' 已移除。", name))
        }
        other => Err(format!("未知 action '{}'（支持 install|remove）", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_policy::format_mcp_list;

    // ── 白名单与敏感 key ──

    #[test]
    fn test_writable_whitelist() {
        assert!(is_agent_writable("workspace.path"));
        assert!(is_agent_writable("persona"));
        assert!(is_agent_writable("adapter.codex.path"));
        assert!(is_agent_writable("voice.sherpa.numThreads"));
        // 敏感/复杂结构 key 不可写
        assert!(!is_agent_writable("providers.list"));
        assert!(!is_agent_writable("tts.api_key"));
        assert!(!is_agent_writable("im.qq.appid"));
        assert!(!is_agent_writable("mcp.configs"));
        assert!(!is_agent_writable(""));
        // 精确 key 不放行前缀附加伪 key
        assert!(!is_agent_writable("workspace.path.evil"));
        assert!(!is_agent_writable("persona.evil"));
        // 前缀族要求后接非空子名
        assert!(!is_agent_writable("adapter."));
        assert!(!is_agent_writable("adapter"));
    }

    #[test]
    fn test_sensitive_key_blocked_even_if_prefix_tricks() {
        // 敏感拦截独立于白名单（双保险）
        assert!(is_sensitive_key("providers.list"));
        assert!(is_sensitive_key("providers.list.evil"));
        assert!(is_sensitive_key("im.qq.token"));
    }

    /// 目录的 `[可写]` 列必须是 `is_agent_writable()` 的**复述**，不是第二份真相。
    /// 漂移的两个方向不对称：列说可写而白名单拒 ⇒ agent 白走一次确认门（会报错，看得见）；
    /// 列说只读而实际可写 ⇒ agent 根本不去试（静默丢能力，没有任何信号）。
    /// 本文件 `:45` 那句"可写列与白名单保持一致"此前只是一句话，没有任何东西在核。
    #[test]
    fn test_catalog_writable_column_is_a_restatement_of_the_predicate() {
        for (key, _desc, writable) in CONFIG_KEY_CATALOG {
            assert_eq!(
                is_agent_writable(key),
                *writable,
                "目录里 {} 标成 [{}]，而 is_agent_writable() 判为 [{}]",
                key,
                if *writable { "可写" } else { "只读" },
                if is_agent_writable(key) {
                    "可写"
                } else {
                    "只读"
                },
            );
        }
    }

    /// 白名单 ∩ 敏感表 = 空集。`:18` 声称"敏感 key 结构上不可能命中本表"——今天为真，
    /// 但那是**两张表碰巧不相交**，不是代码性质：写侧靠"先查敏感、再查白名单"的顺序才没事，
    /// 谁把顺序换了或往白名单里加个 `im.`，双保险就只剩一层。
    #[test]
    fn test_agent_whitelist_never_covers_a_sensitive_key() {
        for key in AGENT_WRITABLE_EXACT_KEYS {
            assert!(!is_sensitive_key(key), "精确白名单里的 {} 命中敏感表", key);
        }
        for p in AGENT_WRITABLE_KEY_PREFIXES {
            assert!(
                !is_sensitive_key(p),
                "前缀族 {} 自己被敏感表拦着 ⇒ 这一族永远写不进去",
                p
            );
            for s in SENSITIVE_KEY_PREFIXES {
                // 互相包含 = 哪条规则说了算取决于检查顺序，两张表就成了同一量的两套口径
                assert!(
                    !s.starts_with(p) && !p.starts_with(s),
                    "前缀族 {} 与敏感前缀 {} 互相包含",
                    p,
                    s
                );
            }
        }
    }

    /// 白名单里的每一项都必须出现在目录里：agent 只有 `config action=get`（无 key）那一次看清单的机会，
    /// 漏一条 = 那个键 agent 永远不知道能写。这比多列一条更糟，因为它不报错。
    #[test]
    fn test_catalog_lists_the_whole_whitelist() {
        let listed = |k: &str| CONFIG_KEY_CATALOG.iter().any(|row| row.0 == k);
        for key in AGENT_WRITABLE_EXACT_KEYS {
            assert!(listed(key), "精确白名单里的 {} 没进目录", key);
        }
        for p in AGENT_WRITABLE_KEY_PREFIXES {
            assert!(
                CONFIG_KEY_CATALOG.iter().any(|row| row.0.starts_with(p)),
                "前缀族 {} 在目录里一个代表都没有 ⇒ agent 无从知道这一族可写",
                p
            );
        }
    }

    /// 目录不许有重复行：同一个键两行会打出两个标记，agent 看到的就是自相矛盾的清单。
    #[test]
    fn test_catalog_has_no_duplicate_keys() {
        let mut seen: Vec<&str> = Vec::new();
        for row in CONFIG_KEY_CATALOG {
            assert!(!seen.contains(&row.0), "目录里 {} 出现了两遍", row.0);
            seen.push(row.0);
        }
    }

    /// `BOOL_KEYS` 是"写前类型校验"（防 LLM 传字符串 "true"），它只对**可写**的键有意义：
    /// 不在白名单里的键早在前面就被拒了，那条校验守的是一条走不到的分支。
    #[test]
    fn test_bool_keys_guard_a_reachable_path() {
        for key in BOOL_KEYS {
            assert!(
                is_agent_writable(key),
                "BOOL_KEYS 里的 {} 不在可写白名单 ⇒ 类型校验永不生效",
                key
            );
        }
    }

    /// L2 写入保护（具身阶段 2 · PR3）：环境感知全族 key 不可经 agent config action=set
    /// 写入——屏幕观察（perception.screen.enabled）只能用户 UI 开启。
    /// 回归锚定：防止未来有人把 "perception." 加进 AGENT_WRITABLE_KEY_PREFIXES。
    #[test]
    fn test_perception_keys_not_agent_writable() {
        for key in [
            "perception.enabled",
            "perception.foreground_window.enabled",
            "perception.foreground_window.title_mode",
            "perception.proactive.enabled",
            "perception.screen.enabled",
            "perception.screen.interval_secs",
        ] {
            assert!(
                !is_agent_writable(key),
                "agent 不应能写 {key}（环境感知仅用户 UI 可配）"
            );
        }
        // 白名单前缀族本身也不含 perception（防前缀整体放行）
        assert!(!AGENT_WRITABLE_KEY_PREFIXES.contains(&"perception."));
    }

    // ── MCP 纯函数 ──

    fn sample_configs() -> Vec<McpConfig> {
        vec![McpConfig {
            name: "fetch".into(),
            command: "npx".into(),
            args: vec!["-y".into(), "@modelcontextprotocol/server-fetch".into()],
            env: Some(HashMap::from([(
                "API_KEY".to_string(),
                "secret123".to_string(),
            )])),
            enabled: true,
            danger: crate::ai_chat::types::DangerLevel::Safe,
            tools: None,
        }]
    }

    /// `format_mcp_list` 的 env 键名必须**稳定升序**：这段文本是模型可见的工具结果，而
    /// `HashMap::keys()` 带 per-instance 随机种子 ⇒ 不排序就是同一份配置每次进程启动列出
    /// 不同次序（评审 §7.25 同族；`sample_configs` 只有一个 env 键，看不见这个缺陷）。
    #[test]
    fn test_format_mcp_list_sorts_env_keys() {
        let cfgs = vec![McpConfig {
            name: "fetch".into(),
            command: "npx".into(),
            args: vec![],
            env: Some(HashMap::from([
                ("ZZ_TOKEN".to_string(), "z".to_string()),
                ("API_KEY".to_string(), "a".to_string()),
                ("MCP_SECRET".to_string(), "m".to_string()),
                ("Base_Url".to_string(), "b".to_string()),
                ("PROXY_URL".to_string(), "p".to_string()),
                ("NO_COLOR".to_string(), "n".to_string()),
                ("TIMEOUT_MS".to_string(), "t".to_string()),
            ])),
            enabled: true,
            danger: crate::ai_chat::types::DangerLevel::Safe,
            tools: None,
        }];
        let s = format_mcp_list(&cfgs);
        let at = s.find("env: ").expect("渲染里应有 env 段");
        let listed = &s[at + "env: ".len()..];
        let listed = listed.split('（').next().unwrap_or(listed);
        assert_eq!(
            listed, "API_KEY, Base_Url, MCP_SECRET, NO_COLOR, PROXY_URL, TIMEOUT_MS, ZZ_TOKEN",
            "env 键名必须稳定升序（七个键：不排序却撞上正确次序的概率是 1/7!）"
        );
    }

    #[test]
    fn test_mcp_add_rejects_duplicate_and_bad_command() {
        let cfg = McpConfig {
            name: "fetch".into(),
            command: "uvx".into(),
            args: vec![],
            env: None,
            enabled: true,
            danger: crate::ai_chat::types::DangerLevel::Safe,
            tools: None,
        };
        assert!(mcp_add(sample_configs(), cfg).is_err(), "同名必须拒绝");

        let sh = McpConfig {
            name: "evil".into(),
            command: "powershell".into(),
            args: vec![],
            env: None,
            enabled: true,
            danger: crate::ai_chat::types::DangerLevel::Safe,
            tools: None,
        };
        assert!(mcp_add(sample_configs(), sh).is_err(), "解释器命令必须拒绝");
    }

    #[test]
    fn test_mcp_add_success() {
        let cfg = McpConfig {
            name: "git".into(),
            command: "uvx".into(),
            args: vec!["mcp-server-git".into()],
            env: None,
            enabled: false,
            danger: crate::ai_chat::types::DangerLevel::Confirm,
            tools: None,
        };
        let out = mcp_add(sample_configs(), cfg).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].name, "git");
        assert!(!out[1].enabled);
    }

    #[test]
    fn test_mcp_update_merges_only_provided_fields() {
        // 只改 enabled，env/args/command 保持原值
        let out = mcp_update(
            sample_configs(),
            "fetch",
            None,
            None,
            None,
            Some(false),
            None,
            None,
        )
        .unwrap();
        assert!(!out[0].enabled);
        assert_eq!(out[0].command, "npx");
        assert_eq!(
            out[0]
                .env
                .as_ref()
                .unwrap()
                .get("API_KEY")
                .map(String::as_str),
            Some("secret123"),
            "未显式传入的 env 必须保持原值（掩码保护核心场景）"
        );
        // 不存在的 name
        assert!(mcp_update(
            sample_configs(),
            "nope",
            None,
            None,
            None,
            Some(true),
            None,
            None
        )
        .is_err());
    }

    #[test]
    fn test_mcp_update_sets_tools_whitelist() {
        // 显式传入 → 设置白名单；不传 → 保持原值（合并语义同 env/danger）
        let out = mcp_update(
            sample_configs(),
            "fetch",
            None,
            None,
            None,
            None,
            None,
            Some(vec!["click".into()]),
        )
        .unwrap();
        assert_eq!(out[0].tools, Some(vec!["click".into()]));
        let kept = mcp_update(out, "fetch", None, None, None, Some(true), None, None).unwrap();
        assert_eq!(
            kept[0].tools,
            Some(vec!["click".into()]),
            "不传 tools 必须保持原值"
        );
    }

    #[test]
    fn test_mcp_toggle_and_remove() {
        let out = mcp_toggle(sample_configs(), "fetch", false).unwrap();
        assert!(!out[0].enabled);
        assert!(mcp_toggle(sample_configs(), "nope", true).is_err());

        let out = mcp_remove(sample_configs(), "fetch").unwrap();
        assert!(out.is_empty());
        // 在已移除后的列表上再删 → 不存在
        assert!(mcp_remove(out, "fetch").is_err());
    }

    #[test]
    fn test_format_mcp_list_masks_env_values() {
        let s = format_mcp_list(&sample_configs());
        assert!(s.contains("fetch"));
        assert!(s.contains("API_KEY"), "env 键名可见: {s}");
        assert!(!s.contains("secret123"), "env 值不得泄露: {s}");
    }

    // ── Skill 名校验 ──

    #[test]
    fn test_skill_name_validation() {
        assert!(validate_skill_name("code-review").is_ok());
        assert!(validate_skill_name("My_Skill_2").is_ok());
        assert!(validate_skill_name("").is_err());
        assert!(validate_skill_name("../evil").is_err(), "路径穿越必须拒绝");
        assert!(validate_skill_name("a/b").is_err());
        assert!(validate_skill_name("a\\b").is_err());
        assert!(validate_skill_name("名字带空格").is_err());
        assert!(validate_skill_name(&"x".repeat(65)).is_err());
    }
}
