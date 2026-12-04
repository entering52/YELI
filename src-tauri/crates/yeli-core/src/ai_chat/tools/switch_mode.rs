//! L3 Agent 核心层 — 模式自我切换（单向阶梯）
//!
//! 职责: 计划模式下、经用户确认后切到更高的工具档位。**永不反向。**
//! 规则: R3.7.2（人设与系统安全指令分层）
//!
//! # 为什么需要它
//!
//! 计划模式（`AgentMode::Chat`，UI 标签「计划」）只有 7 个轻量工具，遇到
//! 「帮我改代码」这类请求时无能为力；而 `ask` / `config_set` 在该模式下
//! **都不存在**（`TOOL_CATALOG.chat_tool == false`），夜璃连"问一句"都做不到。
//! 本工具是该档位**唯一**的能力提升通道。
//!
//! # 为什么不让它改 `config_set` 白名单
//!
//! `config_set` 是 Confirm + **可 session grant** 的。若把 `chat.mode` 加进
//! `AGENT_WRITABLE_EXACT_KEYS`，用户点过一次「会话始终允许」后，夜璃就能
//! **静默切换模式**，绕开专用弹窗。所以本工具持有自己的取值校验并直连
//! `ConfigManager`，不经过 `config_set` 的白名单。
//!
//! # 为什么不可 session grant
//!
//! grant 的语义是「这类操作以后别再问我」。模式切换每次的方向和理由都不同，
//! 会话级放行等于让夜璃在用户不知情时反复改自己的权限边界。
//! 见 `tools::confirm_gate_policy` 的 `unconditional` 组。

use crate::ai_chat::types::{DangerLevel, ToolDefinition};
use tauri::Manager;

/// 模式阶梯序：闲聊 0 < 计划 1 < 干活 2。
///
/// 内部键 ← UI 标签对应见 `ChatView.vue`（2026-08-28 更名重排）：
/// `pure`=闲聊 / `chat`=计划 / `build`=干活。持久化 key 为 `chat.mode`。
fn rank(mode: &str) -> Option<u8> {
    match mode {
        "pure" => Some(0),
        "chat" => Some(1),
        "build" => Some(2),
        _ => None,
    }
}

/// 内部键 → 用户可见标签（错误信息与审计日志里用标签，用户看得懂）。
fn label(mode: &str) -> &'static str {
    match mode {
        "pure" => "闲聊",
        "chat" => "计划",
        "build" => "干活",
        _ => "未知",
    }
}

/// 工具定义（`builtin_tool_definitions` 用）。
pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "switch_mode".into(),
        description: "请求切换到更高的工具档位（需用户确认，不可直接切）。\
当前在「计划」模式下、而用户的请求需要读写文件、执行命令，\
或需要屏幕控制/电脑操作等 MCP 扩展工具（这些只在「干活」模式注入）时，用它提议切到「干活」。\
只能向上切换（闲聊→计划→干活），降级会被拒绝——降级只有用户自己在聊天室右上角能做。\
调用前先在回复里说清为什么，用户会看到弹窗并决定是否同意。"
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "mode": {
                    "type": "string",
                    "enum": ["build"],
                    "description": "目标模式。计划模式下唯一可切的目标是 build（干活）"
                },
                "reason": {
                    "type": "string",
                    "description": "为什么要切——会原样展示给用户，一句话说清用户当前请求需要什么工具"
                }
            },
            "required": ["mode", "reason"]
        }),
        output_schema: None,
        danger_level: DangerLevel::Confirm,
    }
}

/// 执行模式切换。
///
/// 到达此处时用户**已经**在弹窗里点过「允许」（确认门由 `tool_loop` 的 Confirm 段
/// 负责，拒绝路径根本不会 dispatch 到这里）。因此本函数只做三件事：
/// 校验阶梯方向 → 写 `chat.mode` → 写审计日志。
pub async fn execute_switch_mode_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
    let target = v["mode"].as_str().unwrap_or("").trim().to_string();
    let reason = v["reason"].as_str().unwrap_or("").trim().to_string();

    let Some(t) = rank(&target) else {
        return Err(format!(
            "未知模式 '{}'：只能切到 chat（计划）或 build（干活）",
            target
        ));
    };

    // 配置降级：读不到当前模式就不切——fail-closed，不放行任何权限提升
    let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() else {
        return Err("配置存储不可用，无法切换模式（未做任何改动）".to_string());
    };

    // 默认 build：与 useChatConfig.AgentModeValue 的默认值一致
    let current = cm
        .get_raw("chat.mode")
        .as_str()
        .unwrap_or("build")
        .to_string();
    let Some(c) = rank(&current) else {
        return Err(format!("当前模式值异常（{}），拒绝切换", current));
    };

    // 单向阶梯：只能向上。反向切换等于让夜璃把自己的能力关掉——那是用户
    // 自己的选择，不是模型该提的（提示词里也写了，这里是第二道防线：
    // 提示词只是第一道，模型可以无视）。
    if t <= c {
        return Err(format!(
            "只能沿阶梯向上切换：当前是「{}」，目标是「{}」，这是降级。\
降级只有用户自己在聊天室右上角能做。",
            label(&current),
            label(&target)
        ));
    }

    cm.set_raw("chat.mode", serde_json::json!(target.clone()))
        .map_err(|e| format!("写入 chat.mode 失败: {e}"))?;

    // 审计（复用 emit_log → 广播 + %TEMP%/yeli_logs 文件通道）
    crate::emit_log(
        app,
        "info",
        "AI_Mode",
        &format!(
            "模式切换获准：{} → {}｜理由：{}",
            label(&current),
            label(&target),
            if reason.is_empty() {
                "（未给）"
            } else {
                &reason
            }
        ),
    );

    // 回传给 LLM 的结果必须写明"下一回合才生效"——否则模型会在同一回合里
    // 接着调用一个"切过去才有"的工具，然后困惑于工具不存在。
    Ok(format!(
        "已切换到「{}」模式。注意：**下一回合才生效**，本回合的工具集不会变化——\
不要在本回合继续调用需要新工具才能做的事，先把这次回复说完。",
        label(&target)
    ))
}

/// 记录一次**被拒绝**的模式切换请求（审计）。
///
/// 调用点在确认门的拒绝/超时分支——那里不经过 `execute_switch_mode_tool`，
/// 但用户否决同样需要留痕（"谁在什么时候要求切模式、被拒了"）。
pub fn log_switch_denied<R: tauri::Runtime>(app: &tauri::AppHandle<R>, args: &str, reason: &str) {
    let target = serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .and_then(|v| v["mode"].as_str().map(str::to_string))
        .unwrap_or_else(|| "（参数不可解析）".to_string());
    let why = serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .and_then(|v| v["reason"].as_str().map(str::to_string))
        .unwrap_or_default();
    crate::emit_log(
        app,
        "info",
        "AI_Mode",
        &format!(
            "模式切换被{}：目标 {}｜理由：{}",
            reason,
            label(&target),
            if why.is_empty() { "（未给）" } else { &why }
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 阶梯序必须与 UI 标签一致：闲聊 < 计划 < 干活。
    #[test]
    fn test_rank_matches_ui_ladder() {
        assert!(rank("pure").unwrap() < rank("chat").unwrap());
        assert!(rank("chat").unwrap() < rank("build").unwrap());
        assert_eq!(rank("nonsense"), None);
    }

    /// 标签映射——错误信息与审计日志的用户可见文案。
    #[test]
    fn test_labels_match_ui() {
        assert_eq!(label("pure"), "闲聊");
        assert_eq!(label("chat"), "计划");
        assert_eq!(label("build"), "干活");
    }

    /// 工具定义的取值集合只含向上目标——降级目标不下发，从 schema 层就堵住。
    #[test]
    fn test_definition_only_advertises_upward_targets() {
        let d = tool_definition();
        let allowed = d.input_schema["properties"]["mode"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(allowed, vec!["build".to_string()]);
        // 目标集合里不得出现降级目标
        assert!(!allowed.contains(&"chat".to_string()));
        assert!(!allowed.contains(&"pure".to_string()));
    }
}
