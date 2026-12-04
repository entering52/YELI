//! runtime/agent_loop.rs — Agent Loop（循环中心）
//!
//! 职责：本批工具调用 → 执行（批内去重 / 滑动窗口调度 / 分级超时 / 确认门）→ 结果回填
//! 模型上下文 → 再采样，直到模型不再调用工具（或轮次 / 连续失败 / 取消预算用尽）。
//! 即 Thread → Turn → **AgentLoop** 的循环本体：每次工具结果重新进入模型上下文继续循环
//! （与 codex `core/runtime` 同构）。
//!
//! 边界（2026-09-17 从 `ai_chat/tool_loop.rs` **迁入 runtime，函数体逐字未改**）：
//! - 本模块含**工具分发**（`dispatch_tool` / `execute_builtin_tool` 路由 / MCP 侧助手）
//!   —— Runtime 既执行也约束；
//! - **不含** provider 协议与 SSE 解析（`ai_chat/stream.rs`）、工具实现（`ai_chat/tools/`）；
//! - 注入类内容（Anima 记忆 / 压缩 / 准则）由 `ai_chat::stream::prepare_turn_context` 与
//!   `runtime/turn.rs` 负责，本模块只读 `ChatRequest`。

use super::budget;
use super::cancel_repair::{emit_aborted_skips, emit_cancel_repair, emit_synthetic_skip};
use crate::ai_chat::stream::{
    build_tool_error_report, emit_report_text, is_report_turn_kind, is_silent_turn_kind,
    model_step, CancelOrder, FinishPolicy, ModelStepOutcome, ModelStepParams, StepStrategy,
    ToolCallEmit, TransportErrorPolicy, MAX_TOOL_ROUNDS, SSE_CHUNK_TIMEOUT,
    TOOL_ERROR_REPORT_THRESHOLD,
};
use crate::ai_chat::tool_outcome::{ToolError, ToolErrorKind, ToolOutcome};
use crate::ai_chat::tools::is_concurrency_safe;
use crate::ai_chat::types::*;
use crate::config::ConfigManager;
use crate::config::McpConfig;
use crate::emit_log;
use crate::events::AgentStatePayload;
use crate::events::{EVENT_AGENT_STATE, EVENT_STREAM};
use crate::session_loop::types::TurnLimits;
use futures_util::StreamExt;
use serde_json::json;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::Emitter;
use tauri::Manager;
use tokio::time::{timeout, Duration as TokioDuration};

/// R3.3.3 [限制#36/71]: 工具结果长度截断上限（原 8KB，2026-10-06 提到 32KB——8KB 连一份技能文件都装不下）。
/// 超长工具输出会撑爆上下文预算，截断时保留头尾正文、中间打占位标记（修复三问：占位符可识别）。
/// 头部保留重点摘要，尾部保留最新/最终状态。
const MAX_TOOL_RESULT_BYTES: usize = 32 * 1024;

/// 并行工具调用默认并发上限（与 deepseek-harness DEFAULT_MAX_PARALLEL_TOOL_CALLS = 10 同值）。
/// 可通过设置 `ai.tool.maxParallel` 覆盖（前端设置页 → AI 引擎 → 工具执行）。
const DEFAULT_MAX_PARALLEL_TOOL_CALLS: usize = 10;
/// maxParallel 配置钳制下限：0 会让安全组退化成纯串行（无意义但易误配）。
const MIN_MAX_PARALLEL_TOOL_CALLS: usize = 1;
/// maxParallel 配置钳制上限：防误配成几百——安全工具虽只读，同时几百个
/// 进程/句柄/插件调用仍会挤压系统资源（上限本身的意义）。
const MAX_MAX_PARALLEL_TOOL_CALLS: usize = 64;

/// 解析并行工具调用并发上限（参照 dsh resolveMaxParallelToolCalls 的正整数校验）：
/// 未配置 → 默认 10；配置值钳制到 [1, 64]。
fn resolve_max_parallel(config_value: Option<u32>) -> usize {
    match config_value {
        Some(v) => (v as usize).clamp(MIN_MAX_PARALLEL_TOOL_CALLS, MAX_MAX_PARALLEL_TOOL_CALLS),
        None => DEFAULT_MAX_PARALLEL_TOOL_CALLS,
    }
}

/// 轮次上限解析（纯函数，便于单测）：回合覆盖值优先 → 配置值 → 默认 MAX_TOOL_ROUNDS；下限钳制 1。
fn resolve_max_rounds(override_rounds: Option<u32>, configured: Option<u32>) -> u32 {
    override_rounds
        .or(configured)
        .unwrap_or(MAX_TOOL_ROUNDS)
        .max(1)
}

/// 读取配置 ai.tool.maxRounds（降级可观测，2026-09-12）。
/// 与 `resolve_max_parallel` 同口径：ConfigManager 不可用（降级态）→ 显式 warn 后按
/// 未配置处理；key 未配置属常规默认，不记日志。此前 `.map(...).unwrap_or(...)` 把
/// 「降级」与「未配置」压成同一个默认值，排查设置不生效时分不清是哪种。
fn read_configured_max_rounds<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<u32> {
    match app.try_state::<ConfigManager<R>>() {
        Some(cfg) => cfg.get::<u32>("ai.tool.maxRounds"),
        None => {
            emit_log(
                app,
                "warn",
                "AI_Tool",
                &format!("ConfigManager 不可用（降级态）：工具轮次上限 ai.tool.maxRounds 未生效，回退默认 {MAX_TOOL_ROUNDS}"),
            );
            None
        }
    }
}

/// bash 命令白名单所需的 app_data 目录。解析失败 → None = 视为「无白名单」，
/// 按配置正常走确认门（白名单只放宽门，缺席不放宽任何东西，故这里不记日志：
/// `app_data_dir()` 失败会让 DB/skills/config 全线不可用，另有明确报错点）。
fn bash_app_data<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<std::path::PathBuf> {
    app.path().app_data_dir().ok()
}

/// 取 bash 工具参数里的原始命令串（校验与落盘用**原始串**；规范形只用于匹配/展示）。
fn command_arg(args: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .and_then(|v| v["command"].as_str().map(str::to_string))
}

/// 取 bash 工具参数里的 cwd（缺省时调用方回落到 request.workspace_path，与
/// `execute_bash_tool` 的 `unwrap_or(workspace)` 同语义——remember_command 的校验要用）。
fn command_cwd(args: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(args)
        .ok()
        .and_then(|v| v["cwd"].as_str().map(str::to_string))
}

/// doom-loop 检测阈值：同一 (tool, args) 签名在本回合累计出现达到该次数即注入警告
///（参照 QwenPaw DoomLoopGate window_size=3 的本地化取值）。
const DOOM_REPEAT_THRESHOLD: u32 = 3;

// 滑动窗口组内单调用硬超时（P1-B 兜底，2026-08-22；2026-08-25 分级化）：
// 调度器保证组内每个调用有界。并行组只收只读工具，正常路径秒级完成——此超时
// 只为兜住无内部超时的挂死路径（如网络工具慢滴流 body），超时即中止该 future，
// drain 不再无限等待在飞调用。
// 分级取值（参照 codex ExecExpiration 按调用分级的思路，本项目按工具类型静态
// 分级）：目录 `ToolMeta::timeout_secs` 单一来源（快检索 60s / 网络 150s / 记忆
// 120s）；串行路径共用同一分级（自管类 0 = 不包裹）。取代统一 120s 粗粒度兜底
// ——慢源 webfetch 不再被 120s 一刀切判死，快检索类反而收紧到 60s 更快暴露挂死。
// 只读工具（retry_on_timeout）超时自动重试一次：网络抖动重试可救回，写/执行类
// 副作用不可预知永不重试。

/// 截断过长的工具结果字符串。
/// 返回 `(截断后的文本)`：长度 ≤ 上限时原样返回；超过上限时保留头部 + 尾部，
/// 中间用可识别占位标记「（工具结果过长已被截断：共 N bytes）」替代。
/// 截断点始终保持 UTF-8 字符边界，不会切出半个字符。
pub(crate) fn truncate_tool_result(result: &str) -> String {
    if result.len() <= MAX_TOOL_RESULT_BYTES {
        return result.to_string();
    }
    let head = MAX_TOOL_RESULT_BYTES / 3;
    let tail = MAX_TOOL_RESULT_BYTES / 3;
    // 头部向后找 UTF-8 边界，避免在 multi-byte 字符中间切开
    let mut head_end = head;
    while head_end < result.len() && !result.is_char_boundary(head_end) {
        head_end += 1;
    }
    // 尾部向前找 UTF-8 边界
    let mut tail_start = result.len().saturating_sub(tail);
    while tail_start > 0 && !result.is_char_boundary(tail_start) {
        tail_start -= 1;
    }
    if head_end >= tail_start {
        // 头尾重叠（极端短 both boundary），直接截断头部即可
        return result[..head_end].to_string();
    }
    let mut out = String::with_capacity(MAX_TOOL_RESULT_BYTES + 64);
    out.push_str(&result[..head_end]);
    out.push_str(&format!(
        "\n\n[工具结果过长，已截断 {}→{} bytes]\n\n",
        result.len(),
        head_end + (result.len() - tail_start)
    ));
    out.push_str(&result[tail_start..]);
    out
}

/// 一个回合的「回合体」：准备（api_key 补齐 / strategy / ToolRouter 组装 / 回合级注入）
/// → `run_agent_loop`（初始采样 + 工具循环 + 收尾 emit）→ 返回已生成文本。
///
/// 2026-09-17 A5d：从 `ai_chat/stream.rs::run_chat_stream_inner` **逐字搬入 runtime**（219 行），
/// 仅做声明层改写（改名 + 跨模块引用去前缀 + `pub(crate)`）。至此 `ai_chat/stream.rs` 只剩
/// **传输原语**（provider 协议 / SSE 解析 / 流消费），回合体与循环都在 runtime。
///
/// ⚠️ **`_tool_router_slot` 的 Drop 作用域是本函数的行为敏感点**：守卫必须活到本函数结束
/// （即覆盖 `run_agent_loop` 全程）——一旦提前 Drop，请求级 ToolRouter 被摘除，工具会退回旧
/// 三级路由甚至路由失败，而**测试不会变红**（测试里 router 是可选路径）。
///
/// ⚠️ 调用位置未变：仍由 `ai_chat::stream::run_chat_stream` 在 **retry 循环内**调用——
/// 「注入每次 retry 重跑一遍」的现状（P1-a / A3 决策项）**原样保留**。
pub(crate) async fn run_turn_body<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    mut request: ChatRequest,
    cancel: CancelToken,
    turn_limits: Option<TurnLimits>,
    partial_buf: Option<Arc<Mutex<String>>>,
) -> Result<String, YeliError> {
    // L1-1b（prewire）：turn_limits 的 max_rounds 覆盖反馈轮的配置读取。
    // None 时行为与现状逐字节一致（走 ai.tool.maxRounds，默认 MAX_TOOL_ROUNDS = 500）。
    // 一次性 as_ref() 借用解构三字段，避免所有权消费 Option<TurnLimits>；max_duration 由
    // 外层 run_chat_stream timeout 包裹使用，task_wait_exempt 是 L2 GoalStep 语义（Phase 1
    // 恒 false）——两者本函数内不用，_ 前缀避免 unused 警告（摘掉 prewire 的 #[allow(unused)]）。
    let (max_rounds_override, _max_duration, _task_wait_exempt) = turn_limits
        .as_ref()
        .map(|tl| (tl.max_rounds, tl.max_duration, tl.task_wait_exempt))
        .unwrap_or((None, None, false));
    // A1（B'）：静默回合（HiddenReport/GoalCompletionReport/GoalStep）不广播 agent://state。
    let is_silent = is_silent_turn_kind(&request.turn_kind);
    let mut full_reply = String::new();
    // Fill-in-blank: resolve api_key from ConfigManager if frontend sent empty
    // (frontend can never read api_key — SENSITIVE_KEY_PREFIXES blocks it)
    if request.provider.api_key.is_empty() {
        // B4: ConfigManager 未初始化 → 无法解析 key，保留空 api_key + warn，交由 provider 层报错
        if let Some(cfg_manager) = app.try_state::<crate::config::ConfigManager<R>>() {
            if let Some(cfg) = cfg_manager.get_provider_by_id(&request.provider.id) {
                request.provider.api_key = cfg.api_key;
                if request.provider.api_key.is_empty() {
                    emit_log(&app, "warn", &format!("ChatStream|req={}", request.request_id),
                        &format!("provider '{}' found but api_key still empty after resolution (keychain + config both missing)", request.provider.id));
                }
            } else {
                let count = cfg_manager.get_providers().len();
                emit_log(&app, "warn", &format!("ChatStream|req={}", request.request_id),
                    &format!("provider '{}' not found in ConfigManager ({} providers loaded; check activeId)", request.provider.id, count));
            }
        } else {
            emit_log(&app, "warn", &format!("ChatStream|req={}", request.request_id),
                &format!("配置存储不可用（ConfigManager 初始化失败），无法解析 provider '{}' 的 api_key，保持为空", request.provider.id));
            // 不 return —— 走后续 provider 层统一报"缺 api_key"错误
        }
    }

    // ponytail: match on provider type field (e.g. "anthropic"), not user-assigned id (e.g. "1", "ai_xxx")
    let strategy = if crate::ai_chat::provider::is_anthropic(&request.provider.provider) {
        StepStrategy::Anthropic
    } else {
        StepStrategy::OpenAI
    };

    // curated 回合由构造方收窄工具；其余回合的 router 由 Drop 守卫按 request_id 注销。
    let _tool_router_slot = if request.tools_curated {
        emit_log(
            &app,
            "info",
            &format!("ChatStream|req={}", request.request_id),
            "工具集已由回合构造方收窄（curated），跳过内置/MCP 注入",
        );
        None
    } else {
        let mut router = crate::runtime::tool_router::ToolRouter::new();
        let agents = if is_report_turn_kind(&request.turn_kind) {
            Vec::new()
        } else {
            crate::ai_chat::tools::task_tools::available_agents(&app)
                .await
                .inspect_err(|error| emit_log(&app, "warn", "Delegation", error))
                .unwrap_or_default() // error 已含「CLI 检测失败」前缀
        };
        request.tools.retain(|tool| {
            tool.name.strip_prefix("delegate_to_").is_none_or(|name| {
                agents
                    .iter()
                    .any(|agent| agent.available && agent.name == name)
            })
        });

        // MCP 工具收集（原注入逻辑原样: 30s TTL 缓存 + cache miss 惰性枚举——
        // 自驱动发现，对齐 grok-build/opencode）→ server 命名空间注册。
        // 危险等级按 server 映射: McpConfig.danger（默认 Safe；显式 "confirm" 走
        // 30s 前端确认门，超时 fail-closed 拒绝）。
        // P1-1：汇报回合（HiddenReport/GoalCompletionReport）不注入 MCP——
        // dispatch 层 A3 会拒绝，注入只是浪费 token + 引诱无效调用。
        {
            let cache = app.state::<crate::config::McpToolCache>();
            // B4: ConfigManager 未初始化 → 无 MCP 配置，跳过 MCP 工具注入（warn）
            let configs = match app.try_state::<crate::config::ConfigManager<R>>() {
                Some(manager) if !is_report_turn_kind(&request.turn_kind) => {
                    manager.get_mcp_configs()
                }
                Some(_) => Vec::new(),
                None => {
                    emit_log(
                        &app,
                        "warn",
                        &format!("ChatStream|req={}", request.request_id),
                        "配置存储不可用（ConfigManager 初始化失败），跳过 MCP 工具注入",
                    );
                    Vec::new()
                }
            };
            if !configs.is_empty() {
                let cache_key = mcp_cache_key(&request.workspace_path, &configs);
                let mcp_tools: Vec<serde_json::Value> = match cache.get(&cache_key) {
                    Some(cached_json) => serde_json::from_str(&cached_json).unwrap_or_default(),
                    None => {
                        let tools =
                            enumerate_mcp_tools(&app, &configs, &request.workspace_path).await;
                        cache.set(
                            cache_key,
                            serde_json::to_string(&tools).unwrap_or_else(|_| "[]".into()),
                        );
                        tools
                    }
                };
                for tool in mcp_tools {
                    if let (Some(name), Some(desc)) = (
                        tool["function"]["name"].as_str(),
                        tool["function"]["description"].as_str(),
                    ) {
                        let server = tool["mcp_server_name"].as_str().unwrap_or_default();
                        let danger_level: DangerLevel = mcp_danger_level(&configs, server);
                        let registered = router.register_mcp(
                            server,
                            ToolDefinition {
                                name: name.to_string(),
                                // 批 225：注入面瘦身在此发生（截断标记指路 mcp_doc 按需拉取）
                                description: crate::mcp_policy::shorten_mcp_description(desc),
                                input_schema: tool["function"]["parameters"].clone(),
                                output_schema: None,
                                danger_level,
                            },
                            crate::runtime::tool_router::ToolExposure::Direct,
                        );
                        if !registered {
                            emit_log(&app, "warn",
                                &format!("ChatStream|req={}", request.request_id),
                                &format!("MCP 工具 '{name}'（server {server}）与已注册工具重名，保留先注册者"));
                        }
                    }
                }
            }
        }

        // 内置原子工具注入（agent harness 能力扩展，常驻不依赖配置）。
        // A2（L1-1b）：汇报型回合（HiddenReport/GoalCompletionReport）只注入 Safe
        // 子集，防 LLM 在隐藏汇报中调用写/执行/委托/ask 等危险工具；GoalStep/Normal
        // 注入全量。汇报回合补注 memory（单一回忆入口；report_safe 本就预期放行，但
        // builtin_tool_definitions 从未包含它）。
        // 2026-08-21：移除 tools.enabled 总开关——与闲聊/干活模式职责重叠，危险操作
        // 防护由 tools.confirmWrites 确认门承担。
        for mut def in crate::ai_chat::stream::filter_builtin_tools_for_turn(
            crate::ai_chat::tools::builtin_tool_definitions(),
            &request.turn_kind,
        ) {
            crate::ai_chat::tools::media_tools::annotate_disabled_media_tool(&app, &mut def);
            crate::ai_chat::tools::task_tools::annotate_available_agents(&mut def, &agents);
            router.register_builtin(def);
        }
        if is_report_turn_kind(&request.turn_kind) {
            for def in crate::ai_chat::tools::recall_tool_definitions() {
                router.register_builtin(def);
            }
        }

        // 插件工具（R3.3.1）: registry "plugin" 提供者的实时工具集。
        // 汇报回合不注入（只允许内置 Safe 白名单，dispatch 侧同样拦截）；
        // 与前端已声明工具去重（沿旧语义——router 冲突检查只覆盖自身注册集）。
        if !is_report_turn_kind(&request.turn_kind) {
            if let Some(reg) =
                app.try_state::<std::sync::Arc<crate::plugins::registry::ToolRegistry<R>>>()
            {
                let plugin_tools = reg.list_tools_by_provider("plugin");
                let existing: Vec<String> = request.tools.iter().map(|t| t.name.clone()).collect();
                for def in plugin_tools {
                    if existing.contains(&def.name) {
                        continue;
                    }
                    router.register_plugin("plugin", def);
                }
            }
        }

        request.tools.extend(router.model_visible_specs());
        app.try_state::<std::sync::Arc<crate::runtime::tool_router::ToolRouterRegistry>>()
            .map(|st| st.insert(&request.request_id, router))
    };

    // ── 回合级上下文注入已上移（2026-09-17 P1-a，用户决策 (a)）──
    // 注入现在发生在 `runtime/turn.rs::run_chat_stream_with_retry` 内、**retry 循环之外**——
    // 每 Turn 一次。此前在本函数内（每个 `run_chat_stream` 调用一次）会让静默回合的重试
    // 重复注入，把记忆强化 / 心境扰动放大 2~4 倍。
    // ⚠️ **不要在此处重新加回调用**：那会让重试路径再次重复注入（见 turn.rs 该处注释）。

    // 落点 3「每轮底线重复」已删除（2026-09-15，见常量区注释）。

    // R3.5 #31: emit agent state → Thinking before LLM call
    // A1（B'）：静默回合不广播 agent://state（无气泡却闪「思考」指示）
    if !is_silent {
        let _ = app.emit(
            EVENT_AGENT_STATE,
            AgentStatePayload {
                state: "thinking".into(),
                tool_name: None,
            },
        );
    }

    // ── 循环入口：初始采样 + 工具循环 + 收尾 emit 全在 run_agent_loop（同模块）──
    run_agent_loop(
        &app,
        &request,
        &cancel,
        strategy,
        &mut full_reply,
        partial_buf.as_ref(),
        max_rounds_override,
    )
    .await?;
    Ok(full_reply.clone())
}

/// 回合级工具失败链（**链②**）——**只累计、从不清零**。
///
/// ⚠️ 它与**链①**（`track_tool_failure` 的 `(turn_id, session_id)` map，**任一工具成功即清零**）
/// 是两条语义不同的链，**不得合并**：
///
/// | 链 | 容器 | 清零 | 驱动 |
/// |---|---|---|---|
/// | ① 真·连续 | `TOOL_FAILURE_COUNTS`（进程级 map） | 任一成功即清零 | 【系统提示】「连续第 N 次」文本 + Y13b 批内中断 |
/// | ② 只累计（本类型） | 每次采样一份 | **无清零 API** | 模板汇报兜底 + **`GoalStep` → 回合级 `Err`** |
///
/// 合并二者的后果：本链触发条件会从「累计 3」悄悄变成「连续 3」，而**该分支此前零测试覆盖**
/// （D8 就是为它加的现状锁定，见 `test_turn_failure_chain_accumulates_without_reset`）。
///
/// 本类型**不提供 `clear()`**——"没有这个 API"正是它的语义，不要为了方便补上。
struct TurnFailureChain {
    errors: Vec<String>,
}

impl TurnFailureChain {
    fn new() -> Self {
        Self { errors: Vec::new() }
    }

    /// 追加本批失败，返回是否达到报告阈值。
    ///
    /// **空批直接返回 `false` 且不改动累计**（与抽出前 `if !outcome.tool_errors.is_empty()`
    /// 的外层 guard 等价）：「本批没有失败」**不等于**「失败链中断」——这正是链② 与链① 的分野，
    /// 也是本方法没有「成功即清零」分支的原因。
    fn record(&mut self, errors: Vec<String>) -> bool {
        if errors.is_empty() {
            return false;
        }
        self.errors.extend(errors);
        self.errors.len() >= TOOL_ERROR_REPORT_THRESHOLD as usize
    }

    fn errors(&self) -> &[String] {
        &self.errors
    }
}

/// 一个回合的完整「模型 ↔ 工具」循环（2026-09-17 A5b：从 `stream.rs::run_chat_stream_inner`
/// 原地搬入 runtime，**逐字搬运零行为**）。
///
/// 覆盖：初始采样（`model_step`：发送 + 流消费一体）→ 工具循环
/// （本函数内的**单一循环**：批执行 → 反馈轮 → 以嵌套工具调用作为下一轮迭代）→ 收尾 emit。
///
/// **必须保持的 6 个行为点**（搬入时逐点核对；设计稿 §1.1）：
/// ① `Finish("tool_calls")` 在批执行**之前** emit（否则前端工具气泡 offset 分段失效）；
/// ② 无工具调用 → `Finish("stop")` + idle 后返回；
/// ③ step0 取消、④ 循环中取消，都**不 emit Finish**（只 Error(Cancelled) + idle）；
/// ⑤ 连续失败 ≥ 阈值且 `turn_kind == GoalStep` → `Err`（回合级失败信号，勿降级为软提示）；
/// ⑥ `full_reply` 累计顺序 = 初始流文本 → 反馈轮文本。
///
/// 取消与正常结束时**已生成文本都在 `full_reply` 中**，故本函数只需 `Ok(())`——调用方
/// 统一 `Ok(full_reply.clone())`（与原三处 `return Ok(full_reply.clone())` 等价）。
pub(crate) async fn run_agent_loop<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &ChatRequest,
    cancel: &CancelToken,
    strategy: StepStrategy,
    full_reply: &mut String,
    partial_buf: Option<&Arc<Mutex<String>>>,
    max_rounds_override: Option<u32>,
) -> Result<(), YeliError> {
    // 预算熔断（回合起点）：进程级预算已在先前回合耗尽时，不再发起 LLM 调用——
    // 本地合成「预算用尽」终态（文本说明 + Finish(budget_exhausted) + idle），
    // 事件形状与下方无工具早退路径一致，前端正常渲染与收尾。
    if let Some(stop) = budget::stop_reason(app) {
        budget::emit_exhausted_terminal(app, request, full_reply, &stop)?;
        return Ok(());
    }
    // 2026-09-19 刀 3b：初始采样与反馈轮改走**同一个** `model_step`（设计稿 §4.7 判据①：
    // `send_chat_request` 的生产调用点收敛为 1 处，在 `model_step` 内）。
    // 本侧参数 = **初始采样现状的逐维取值**（零行为）：收集不 emit / finish 走 stripper /
    // 传输错误整回合失败 / 先查取消 / 无日志前缀 / 有文本落点（流中增量写 `full_reply`
    // 与 `partial_buf`）。逐维对照见 stream.rs 的 `test_model_step_probe_*`。
    //
    // Y14 语义不变：边解析边 emit（真流式）——TextDelta 随 SSE chunk 实时到达前端；
    // ToolCall 事件收集到流结束统一执行（执行时机与缓冲版一致）。
    let step = model_step(
        app,
        request,
        ModelStepParams {
            tool_call_emit: ToolCallEmit::CollectOnly,
            finish_policy: FinishPolicy::CollectAndStrip,
            transport_error: TransportErrorPolicy::FailTurn,
            cancel_order: CancelOrder::CancelFirst,
            // 与 `StreamState::with_strategy` 的默认值一致（该字段全 crate 无读取点）
            round: 0,
            log_prefix: None,
            full_reply: Some(&mut *full_reply),
            partial_buf,
            chunk_timeout: SSE_CHUNK_TIMEOUT,
        },
        cancel,
        strategy,
    )
    .await?;
    // 差异维 ①（取消出口）：消费者只返回标记，**事件由调用方 emit**（全链路只一次）。
    // 零行为依据：旧实现在消费者内部 emit `Error(Cancelled)` + `idle` 之后**立即**返回，
    // 中间零 emit ⇒ 在此处紧邻补发即逐字节同序。两个 emit 的错误处理也必须照抄——
    // Error 用 `?` 传播、idle 用 `let _ =` 忽略。
    if step.cancelled {
        // 修复1（2026-11-02，5264b72 语义）：初始流取消时 step.tool_calls 里可能有已
        // 流式收到但未派发的 ToolCall——CollectOnly 下 stream.rs 已 mark_tool（running）、
        // 前端已见 ToolInput 事件，直接丢弃即悬挂 tool_use 无配对结果（registry 永远
        // running、前端条目转圈、工具轨迹被 rebuild 滤掉）。先为每个悬挂 id 补合成
        // cancelled 结果，再广播回合级取消。
        emit_cancel_repair(app, &request.request_id, &step.tool_calls);
        app.emit(
            EVENT_STREAM,
            StreamEventEnvelope::with_request_id(
                &request.request_id,
                &YeliStreamEvent::Error {
                    code: YeliErrorCode::Cancelled,
                    message: "已取消".into(),
                    retryable: false,
                },
            ),
        )
        .map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))?;
        // 取消也复位 agent 状态（idle 是「清除信号」而非「闪显指示」，静默回合同样必须发）
        let _ = app.emit(
            EVENT_AGENT_STATE,
            AgentStatePayload {
                state: "idle".into(),
                tool_name: None,
            },
        );
        // 不 emit Finish（前端 cancelChat 已乐观复位），返回已生成部分
        return Ok(());
    }
    let tool_events = step.tool_calls;

    if tool_events.is_empty() {
        // 无工具调用：emit Finish("stop") 收尾（对应缓冲版 parse_response_stream
        // 末尾 push 的 Finish 批次）
        app.emit(
            EVENT_STREAM,
            StreamEventEnvelope::with_request_id(
                &request.request_id,
                &YeliStreamEvent::Finish {
                    finish_reason: "stop".into(),
                },
            ),
        )
        .map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))?;
        // R3.5 #31: emit agent state → Idle
        // 2026-08-23：回合结束 idle 不再区分静默回合——idle 承担「清除前端进度」职责
        // （useAgentProgress 依赖它清 step/tool），静默回合不发会导致 NOW 卡永久卡在
        // 最后一步（实测：目标完成后仍显示「LIVE 工具调用 第8/10步」）。静默抑制只
        // 保留给 thinking/speaking 等会「闪显」的中间态（见下方 turn 开始处的门）。
        let _ = app.emit(
            EVENT_AGENT_STATE,
            AgentStatePayload {
                state: "idle".into(),
                tool_name: None,
            },
        );
        return Ok(());
    }

    // P0-2: emit Finish before entering tool loop so frontend knows initial stream ended
    // 修复（2026-08）：初始响应的 ToolCall 此前只收集执行、从不 emit 给前端——
    // 前端 onToolCall 从未触发 → toolEntries 为空 → offset 分段切片失效 → 工具气泡
    // 不显示、反馈轮文本堆成一个完整气泡（「两段测试结果连在一起」的根因）。
    // 先 emit ToolCall（前端创建工具条目，offset=已完整累积的初始文本），再 emit Finish(tool_calls)。
    for tool_ev in &tool_events {
        if matches!(tool_ev, YeliStreamEvent::ToolCall { .. }) {
            app.emit(
                EVENT_STREAM,
                StreamEventEnvelope::with_request_id(&request.request_id, tool_ev),
            )
            .map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))?;
        }
    }
    app.emit(
        EVENT_STREAM,
        StreamEventEnvelope::with_request_id(
            &request.request_id,
            &YeliStreamEvent::Finish {
                finish_reason: "tool_calls".into(),
            },
        ),
    )
    .map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))?;
    // ── 回合内「模型 ↔ 工具」单一循环（2026-09-19 刀 2：A5c + A6 合并）──
    //
    // 此前是 `execute_tool_loop` ↔ `run_feedback_round` **互递归**：每轮反馈流里再出现
    // 工具调用就递归回 `execute_tool_loop`。本刀把递归改为**同一函数内的循环**，使
    // `run_agent_loop` 成为循环的唯一拥有者——取消 emit / Finish emit / 轮次预算 /
    // 失败链判定全部集中在此。
    //
    // **零行为**：每一步的顺序与语义逐点对齐原递归（8 条不变量见提交信息）。唯一的形式
    // 差异是 `speaking` 事件的**发射点**：原递归里每层各自在末尾 emit 一次（载荷恒等，
    // 顺序为「内层先于外层」，且全部落在最后一轮消费之后），本刀改为循环结束后按**同样
    // 次数**补发——线上字节完全一致（见 `speaking_pending`）。
    //
    // Y13/Y14 语义不变：连续 3 次 dispatch 失败时停止执行本批后续工具（Y13b，批内）；
    // 每次失败都经反馈轮回传 LLM，3 连败时注入「停止重试并汇报」，模板文本仅作**兜底**
    //（LLM 反馈轮无文本输出时才发），避免与 LLM 汇报双发。
    // 批处理（2026-08-16 重复回复修复）：每批工具 → 恰好 1 次反馈轮 LLM 调用。
    // 链②（`TurnFailureChain`）——**只投喂首批 errors 一次**，语义与链① 不同，见其文档。
    let mut failure_chain = TurnFailureChain::new();
    // 预算熔断是否在本回合触发过（反馈边界置位 → 最终 Finish 用 budget_exhausted
    // 而非 stop，让前端/日志能区分「正常收尾」与「预算用尽收敛」）。
    let mut budget_tripped: Option<budget::BudgetStop> = None;
    // 首轮（初始 step 所在层）的 dispatch 失败——链② 的唯一投喂源。
    // ⚠️ **不要**改成"每批都投喂"：那会静默改变 `GoalStep → Err` 的触发条件
    //（原递归里嵌套层的 `tool_errors` 被调用方丢弃，见 E2 核实与
    // `test_single_loop_records_only_first_batch_errors`）。
    let mut first_batch_tool_errors: Vec<String> = Vec::new();
    // 迭代载体（相当于原递归里每层的 `original_request`）
    let mut cur_request: ChatRequest = request.clone();
    let mut cur_events: Vec<YeliStreamEvent> = tool_events;
    // 反馈轮累计文本（原 `ToolLoopOutcome.feedback_text`）
    let mut feedback_total = String::new();
    // 待补发的 speaking 事件数（每完成一层 +1；取消路径不计，同原早退）
    let mut speaking_pending: u32 = 0;
    let mut cancelled = false;
    let mut first_iteration = true;

    loop {
        // ── L2（G8）：GoalStep 可暂停计时边界检查（**工具轮边界**）──
        if let Some(reg) = app.try_state::<crate::session_loop::types::TurnTimerRegistry>() {
            if reg.is_expired(&cur_request.request_id) {
                cancel.cancel();
                return Err(YeliError::new(
                    YeliErrorCode::Timeout,
                    "GoalStep max_duration exceeded (tool round boundary)",
                ));
            }
        }
        let calls: Vec<(&str, &str, &str)> = cur_events
            .iter()
            .filter_map(|ev| match ev {
                YeliStreamEvent::ToolCall {
                    tool_call_id,
                    name,
                    args,
                } => Some((tool_call_id.as_str(), name.as_str(), args.as_str())),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            return Err(YeliError::new(
                YeliErrorCode::InvalidRequest,
                "expected ToolCall event",
            ));
        }
        // 缺陷2修复：取消检查（嵌套批入口）——用户停止后不再执行任何工具/反馈轮 LLM 调用。
        // 2026-08-22 对齐 dsh appendSkippedToolCall：整批 skipped 也要补合成结果。
        if cancel.is_cancelled() {
            emit_aborted_skips(app, &cur_request.request_id, &calls);
            cancelled = true;
            break;
        }

        // ── 本批执行：去重 → doom → 调度 → 扇出 ──
        let batch = execute_tool_batch(app, &cur_request, &calls, cancel).await;
        let results = batch.results;
        let tool_errors = batch.tool_errors;
        let assistant_msg = batch.assistant_message;
        let doom_note = batch.doom_note;
        // 链②：**只有首轮**投喂（原递归里嵌套层的 `tool_errors` 被调用方丢弃——勿改成
        // "每批都投喂"，那会静默改变 `GoalStep → Err` 的触发条件）。判定时机仍与原来
        // 一致：在**整个循环结束之后**（见函数末尾），不是在这里。
        if first_iteration {
            first_batch_tool_errors = tool_errors;
            first_iteration = false;
        }
        // 缺陷2修复：批后取消检查——已收集的结果不再发起反馈轮 LLM 调用
        if cancel.is_cancelled() {
            cancelled = true;
            break;
        }

        // 反馈轮状态前置（2026-08-24）：本批工具已全部执行完，接下来是一次完整 LLM 调用
        //（模型消化结果并组织回复，慢首 token / 30s chunk 超时下可长达数十秒）。此前状态
        // 停留 tool_calling，前端「⚙️ 正在执行：<tool>…」气泡要等整个反馈轮结束才被
        // idle 清掉——工具明明已完成却显示"正在执行"（show_float 已销毁仍挂 30s 的直接
        // 原因）。切到 thinking 让显示与真实阶段一致（🤔 正在思考…）。
        if !is_silent_turn_kind(&cur_request.turn_kind) {
            let _ = app.emit(
                EVENT_AGENT_STATE,
                AgentStatePayload {
                    state: "thinking".into(),
                    tool_name: None,
                },
            );
        }

        // ── 一次反馈轮：全部工具结果合并（重复回复修复核心）──
        // Y14：失败也回传 LLM（反馈轮）——工具失败 = 把错误回传继续，由模型决定下一步。
        // 反馈轮 LLM 调用失败时降级为 Y12 原行为（不中断回合、文本记空、循环结束）。
        let round = cur_request.round + 1;
        let max_rounds = resolve_max_rounds(max_rounds_override, read_configured_max_rounds(app));
        // 预算熔断（反馈边界）：迭代/token 任一维度达限即并入 round_exhausted 的
        // 优雅收敛（清空工具 + 收尾指令 + 纯文本总结轮），不硬中断。
        let budget_stop = budget::stop_reason(app);
        let round_exhausted = round > max_rounds || budget_stop.is_some();
        if round > max_rounds {
            emit_log(
                app,
                "warning",
                "AI_Tool",
                &format!(
                    "max tool rounds ({}) exceeded at r{} (batch of {} tools) — forcing text-only summary round",
                    max_rounds,
                    round,
                    results.len()
                ),
            );
        }
        if let Some(stop) = &budget_stop {
            emit_log(app, "warning", "AI_Tool", &budget::log_line(stop));
        }
        // L2（G8）：GoalStep 可暂停计时边界检查（**反馈轮 LLM 调用前**）
        if let Some(reg) = app.try_state::<crate::session_loop::types::TurnTimerRegistry>() {
            if reg.is_expired(&cur_request.request_id) {
                cancel.cancel();
                return Err(YeliError::new(
                    YeliErrorCode::Timeout,
                    "GoalStep max_duration exceeded (feedback boundary)",
                ));
            }
        }
        let next_request = build_feedback_request(
            &cur_request,
            &assistant_msg,
            &results,
            doom_note.as_deref(),
            round,
            max_rounds,
            round_exhausted,
            budget_stop
                .as_ref()
                .map(budget::summary_instruction)
                .as_deref(),
        );
        if budget_stop.is_some() {
            budget_tripped = budget_stop;
        }
        match feedback_step(app, &next_request, strategy, cancel, round).await {
            Ok(out) => {
                feedback_total.push_str(&out.text);
                if out.cancelled {
                    // 修复1（2026-11-02，5264b72 语义）：反馈轮 EmitNow 下 ToolCall 已
                    // emit + 已 mark_tool（running），取消时若随 break 丢弃 out.tool_calls
                    // 即悬挂——与初始流取消出口同口径，先补合成配对结果。
                    emit_cancel_repair(app, &cur_request.request_id, &out.tool_calls);
                    // 原：`Ok(outcome) if outcome.cancelled` 早退 → 本层不 emit speaking
                    cancelled = true;
                    break;
                }
                speaking_pending += 1;
                if out.early_exit {
                    break;
                }
                if !out.tool_calls.is_empty() {
                    if round_exhausted {
                        // 收尾轮模型违约仍发起工具调用：轮次预算已耗尽，丢弃不执行
                        //（工具已从请求移除，正常不会出现；防御 provider 忽略 tools 缺失）
                        emit_log(
                            app,
                            "warning",
                            "AI_Tool",
                            &format!(
                                "summary round emitted {} tool call(s) despite tools disabled — dropped",
                                out.tool_calls.len()
                            ),
                        );
                        break;
                    }
                    cur_request = next_request;
                    cur_events = out.tool_calls;
                    continue;
                }
                break;
            }
            Err(fb_err) => {
                // 反馈轮 LLM 调用失败时降级为 Y12 原行为（不中断回合、文本记空）
                emit_log(
                    app,
                    "warn",
                    "AI_Tool",
                    &format!("[feedback] 失败回传降级（LLM 不可达）: {}", fb_err.message),
                );
                speaking_pending += 1;
                break;
            }
        }
    }

    // Y7: 反馈轮累计文本拼入 full_reply 供 Anima 记忆存储完整回复（取消路径同样保留半截）
    full_reply.push_str(&feedback_total);
    // 缺陷2修复：工具循环中途取消——对齐初始流取消路径（`model_step` 只返 `cancelled`
    // 标记，取消事件由调用方在紧邻处补发；初始侧同构，见 `run_agent_loop` 开头）：
    // emit Cancelled（+ idle），**不 emit Finish**（前端 cancelChat 已乐观复位），返回已
    // 生成部分。此前取消被当成功：Finish("stop") + speaking/idle 照发、回合按成功落库。
    // 取消事件全链路只在此处 emit 一次（各级工具循环只传播标记）。
    if cancelled {
        app.emit(
            EVENT_STREAM,
            StreamEventEnvelope::with_request_id(
                &request.request_id,
                &YeliStreamEvent::Error {
                    code: YeliErrorCode::Cancelled,
                    message: "已取消".into(),
                    retryable: false,
                },
            ),
        )
        .map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))?;
        // idle 清除前端进度不受静默回合约束
        let _ = app.emit(
            EVENT_AGENT_STATE,
            AgentStatePayload {
                state: "idle".into(),
                tool_name: None,
            },
        );
        return Ok(());
    }
    // R3.5 #31: emit agent state → Speaking after tool loop + feedback round completes
    // 补发（见函数内「单一循环」注释）：每完成一层一次，载荷恒等 → 与原递归线上字节一致
    if !is_silent_turn_kind(&request.turn_kind) {
        for _ in 0..speaking_pending {
            let _ = app.emit(
                EVENT_AGENT_STATE,
                AgentStatePayload {
                    state: "speaking".into(),
                    tool_name: None,
                },
            );
        }
    }
    if failure_chain.record(first_batch_tool_errors) {
        // 兜底：反馈轮未产生汇报文本（LLM 未按提示汇报）→ 模板汇报
        if feedback_total.trim().is_empty() {
            let report = build_tool_error_report(failure_chain.errors());
            emit_report_text(app, request, &report, full_reply)?;
        }
        // P0-1 ③：GoalStep 回合工具连续失败 → 回合级失败信号（返回 Err）。
        // 此前该分支被套在"LLM 反馈轮无文本"判断内——LLM 哪怕附带一个无关字，
        // 都会压掉这次升级，导致引擎误判步骤 Success（completed + rollup 记入
        // 失败文本，目标带着"假完成"继续推进）。3 连败本身就应无条件升级，
        // 与 LLM 是否附带文本无关（模板汇报仅决定是否需要兜底 reply 文本）。
        // 指纹稳定（模板文本不含易变片段）→ 3 连败守卫可正确累计。
        if request.turn_kind == TurnKind::GoalStep {
            let report = build_tool_error_report(failure_chain.errors());
            return Err(YeliError::new(YeliErrorCode::Unknown, report));
        }
    }
    // I5: emit Finish only after ALL tool loops complete
    // finish_reason：预算熔断收敛 → "budget_exhausted"（前端对未知 reason 按 stop
    // 同款处理，安全；同时保留区分度供日志/调试）。轮次耗尽的既有路径仍为 "stop"
    //（零行为变更）。
    let finish_reason = if budget_tripped.is_some() {
        "budget_exhausted"
    } else {
        "stop"
    };
    app.emit(
        EVENT_STREAM,
        StreamEventEnvelope::with_request_id(
            &request.request_id,
            &YeliStreamEvent::Finish {
                finish_reason: finish_reason.into(),
            },
        ),
    )
    .map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))?;
    // R3.5 #31: emit agent state → Idle
    // 2026-08-23：回合结束 idle 不再区分静默回合——idle 承担「清除前端进度」职责
    //（useAgentProgress 依赖它清 step/tool），静默回合不发会导致 NOW 卡永久卡在
    // 最后一步（实测：目标完成后仍显示「LIVE 工具调用 第8/10步」）。静默抑制只
    // 保留给 thinking/speaking 等会「闪显」的中间态（见下方 turn 开始处的门）。
    let _ = app.emit(
        EVENT_AGENT_STATE,
        AgentStatePayload {
            state: "idle".into(),
            tool_name: None,
        },
    );
    Ok(())
}

/// 一批工具调用的执行结果（`execute_tool_batch` 返回值）。
pub(crate) struct BatchOutcome {
    /// 扇出后结果，与传入 `calls` 逐位对位（含重复 id 与合成 skipped）。
    pub results: Vec<(String, String, String)>,
    /// 本批**真实** dispatch 失败文本（不含合成 skipped——Y12 阈值语义依赖）。
    pub tool_errors: Vec<String>,
    /// 本批 assistant(tool_calls) 消息（反馈轮拼上下文用，原生工具协议）。
    pub assistant_message: ChatMessage,
    /// doom-loop 警告文本（达阈值时 Some，由反馈轮注入最后一条工具结果）。
    pub doom_note: Option<String>,
}

fn tool_outcome_text(outcome: &ToolOutcome) -> String {
    match outcome {
        Ok(text) => text.clone(),
        Err(error) => format!("【工具执行失败】\n{}", error.message),
    }
}

/// 执行一批工具调用（2026-09-17 A1 切缝：从 `execute_tool_loop` 原地抽出，逐字搬运）。
///
/// 流程：批内去重（同 `name:canonical(args)` 只执行一次，结果扇出至全部重复 id）→
/// doom 签名累计 → I1 工具名采集 → `agent://state` + progress 事件 → assistant(tool_calls)
/// 消息组装 → 滑动窗口调度（只读并发 / 有状态串行；Y13b 达阈值中断）→ 未执行调用合成
/// skipped 结果（协议有效性 + 前端终态化）。
///
/// **不承担控制流**：空调用校验、取消检查、轮次预算与反馈轮都在调用方——本函数是
/// 无 early-return 的直线段，便于 Phase 1 的 AgentLoop 直接驱动。
pub(crate) async fn execute_tool_batch<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &ChatRequest,
    calls: &[(&str, &str, &str)],
    cancel: &CancelToken,
) -> BatchOutcome {
    // ── 批内去重（2026-08-21，参照 QwenPaw doom_loop 的 args_hash 签名）──
    // 模型在同一次响应里发出完全相同的 (name, args) 调用是常见幻觉：只读工具白白
    // 重复执行，Confirm 级工具会让用户连点多次确认，写操作重复施加副作用。
    // 签名 = name:canonical(args)，canonical 为 JSON 解析后重序列化（键序无关）；
    // 解析失败退回原始串（保守：仅去重字节级相同的）。首个出现负责执行，
    // 结果扇出至所有重复 tool_call_id（原生协议要求每个 id 都有 tool 消息）。
    let mut unique_calls: Vec<(&str, &str, &str)> = Vec::new();
    let mut sig_to_unique: HashMap<String, usize> = HashMap::new();
    let mut call_sigs: Vec<String> = Vec::with_capacity(calls.len());
    // A1 搬运：`calls` 由 Vec 局部量变为切片参数 → 迭代去掉一层 `&`（纯类型适配，逐元素同型）
    for &(id, name, args) in calls {
        let sig = format!("{}:{}", name, canonical_args(args));
        call_sigs.push(sig.clone());
        match sig_to_unique.entry(sig) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(unique_calls.len());
                unique_calls.push((id, name, args));
            }
            std::collections::hash_map::Entry::Occupied(_) => {}
        }
    }

    // ── 跨轮重复调用检测（doom-loop，参照 QwenPaw DoomLoopGate 滑动窗口的简化版）──
    // Y13b 只统计失败；模型「成功地」反复调用同一工具+同一参数（原地打转）此前
    // 无任何检测，会一直烧到 max_rounds 才被截断。按 request_id 累计唯一签名出现
    // 次数，同一签名累计 ≥ DOOM_REPEAT_THRESHOLD 次 → 反馈轮注入警告，让模型
    // 改换方法或向用户说明困难。回合结束由 TurnExecutor 清理（与失败计数同点）。
    let doom_note = record_doom_signatures(&request.request_id, &unique_calls);
    // D2 观测（2026-09-18，零行为）：并列累计 target 键，只产出日志行、**不参与判定**。
    // 必须在本行（legacy 记录）之后调用——快照需含本批计数。判据见设计稿 §8 的 D2。
    for line in observe_doom_targets(&request.request_id, &unique_calls) {
        emit_log(app, "info", "AI_Tool", &line);
    }

    // I1（stationarity 采集）：记录本回合实际调用的工具名到注册表（TurnExecutor 回合结束 read_clear）。
    // 未 manage ToolCallRegistry 时 try_state None → 不采集（mock/无 goal 路径安全降级）。
    if let Some(reg) = app.try_state::<crate::session_loop::types::ToolCallRegistry>() {
        for (_, name, _) in calls {
            reg.add(&request.request_id, (*name).to_string());
        }
    }

    // R3.5 #31: emit agent state → ToolCalling
    // A1（B'）：静默回合（HiddenReport/GoalCompletionReport/GoalStep）不广播 agent://state——
    // 长步骤/隐藏汇报期间 hub 不闪「调用工具」误导指示（进度经 agent-space 面板/turn:// 渲染）。
    if !is_silent_turn_kind(&request.turn_kind) {
        let _ = app.emit(
            EVENT_AGENT_STATE,
            AgentStatePayload {
                state: "tool_calling".into(),
                tool_name: Some(calls[0].1.to_string()),
            },
        );
    }

    // progress：工具调用事件（用户感知任务进行——agent-space 面板「当前动作」区）
    {
        let (tool_call_id, name, args) = calls[0];
        let args_brief: String = args.chars().take(200).collect();
        let _ = app.emit(
            crate::events::EVENT_AGENT_PROGRESS,
            crate::events::AgentProgressPayload {
                kind: "tool_call".into(),
                step_index: None,
                step_total: Some(calls.len() as u32),
                step_title: None,
                tool_name: Some(name.to_string()),
                tool_args: Some(args_brief),
                goal_title: None,
                session_id: request.session_id.clone(),
            },
        );
        let _ = tool_call_id;
    }

    // I1: construct assistant message with ALL tool_calls for provider context（成功/失败反馈轮共用）
    // 缺陷3修复（原生工具协议）：content 携带 {"tool_calls":[...]}（OpenAI wire 形状），
    // 序列化层（messages_to_*_values）识别后映射为原生格式——OpenAI 顶层 tool_calls 字段 /
    // Anthropic content 内 tool_use 块，不再是「文本 dump 假装工具调用」。
    let assistant_msg = ChatMessage {
        role: "assistant".into(),
        content: json!({
            "tool_calls": calls
                .iter()
                .map(|(id, name, args)| json!({
                    "id": id,
                    "type": "function",
                    "function": { "name": name, "arguments": args }
                }))
                .collect::<Vec<_>>()
        })
        .to_string(),
    };

    // ── 本批工具执行（2026-08-22 槽位池滑动窗口，dsh tool-calls.ts runGroup 移植）──
    // 缺陷3修复（原生工具协议）：结果携带 tool_call_id（原生协议按 id 关联 tool 消息与 tool_calls）
    // 连续的只读安全工具（is_concurrency_safe）成组并行 dispatch，有状态/确认级工具串行。
    // 滑动窗口调度（替换此前的分块 join_all）：next_to_start 按模型序启动，在飞数
    // < max_parallel 即滚动补位——慢工具只占住自己的槽位，不再拖住整块（队头阻塞消除）；
    // 乱序完成的结果暂存 pending[idx]，commit_ready 沿模型序连续推进（事件/结果
    // 顺序 = 模型序，与分块版一致，且首个工具完成即发前端事件，无需等整块）。
    // 并发上限 max_parallel：默认 10（dsh 同值），配置 ai.tool.maxParallel 覆盖。
    // Y13b 三连败停止语义保留：触发后停止启动新调用，已在飞的 drain 完成并回传
    //（诚实优于隐瞒），组后停止本批剩余。
    // 执行对象为去重后的 unique_calls；results[m] 与 unique_calls[m] 对位
    //（启动按序推进，Y13b/取消中断时已执行集合仍是 unique_calls 的前缀）。
    let mut results: Vec<(String, String, ToolOutcome)> = Vec::new();
    let mut tool_errors: Vec<String> = Vec::new();
    // 降级分支不再静默（2026-09-12）：ConfigManager 不可用与「key 未配置」此前都汇成
    // 同一个 `and_then → None`（→ 默认 10），排查设置页改值不生效时分不清是没配、
    // 还是配置整体降级。降级态显式 warn；key 未配置属常规默认，不记日志（避免每批刷屏）。
    let configured_max_parallel = match app.try_state::<ConfigManager<R>>() {
        Some(cfg) => cfg.get::<u32>("ai.tool.maxParallel"),
        None => {
            emit_log(
                app,
                "warn",
                "AI_Tool",
                "ConfigManager 不可用（降级态）：并行工具调用上限 ai.tool.maxParallel 未生效，回退默认 10",
            );
            None
        }
    };
    let max_parallel = resolve_max_parallel(configured_max_parallel);
    let mut i = 0;
    while i < unique_calls.len() {
        // 缺陷2修复：组/单工具边界取消检查——用户停止后跳过剩余工具（不再 dispatch）
        if cancel.is_cancelled() {
            break;
        }
        if is_concurrency_safe(unique_calls[i].1) {
            // 收集从 i 起的连续安全工具（is_concurrency_safe 静态查表，
            // 预扫描与 dsh 的 fillPool 动态再分类等价——TOOL_CATALOG 运行时不变）
            let mut group_end = i + 1;
            while group_end < unique_calls.len() && is_concurrency_safe(unique_calls[group_end].1) {
                group_end += 1;
            }
            let group = &unique_calls[i..group_end];
            // 调度核心抽出为 run_sliding_window_group（仅为可测性：注入 dispatch /
            // on_outcome 即可锚定调度语义；语义与原内联版逐行一致）
            let dispatch = |idx: usize| {
                let (tool_call_id, name, args) = group[idx];
                async move {
                    dispatch_tool(app, request, name, args, tool_call_id)
                        .await
                        .map_err(ToolError::execution)
                }
            };
            // 分级超时（2026-08-25）：组内按工具取目录预算（网络 150s / 快检索 60s），
            // 只读网络类超时重试一次——取代统一 120s 兜底。
            let timeout_secs = |idx: usize| crate::ai_chat::tools::tool_timeout_secs(group[idx].1);
            let retry_on_timeout =
                |idx: usize| crate::ai_chat::tools::tool_retry_on_timeout(group[idx].1);
            let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
                let (tool_call_id, name, _) = group[idx];
                handle_tool_outcome(
                    app,
                    request,
                    tool_call_id,
                    name,
                    outcome,
                    &mut results,
                    &mut tool_errors,
                )
            };
            let group_reached = run_sliding_window_group(
                group.len(),
                max_parallel,
                cancel,
                &dispatch,
                &timeout_secs,
                &retry_on_timeout,
                &mut on_outcome,
            )
            .await;
            i = group_end;
            if group_reached {
                break; // Y13b：组后达到阈值 → 跳过本批剩余工具
            }
        } else {
            let (tool_call_id, name, args) = unique_calls[i];
            // 分级超时（2026-08-25，串行路径）：目录预算包裹——自管类（bash/shell
            // 前台预算转后台、task_wait 等待语义、ask 确认门）timeout_secs=0 跳过；
            // 未知工具（MCP/插件）SLOW 默认 120s。超时中止 future 并以 Err 提交
            //（与并行组同语义），串行路径不再无限等待挂死工具。
            let budget = crate::ai_chat::tools::tool_timeout_secs(name);
            let call = async {
                dispatch_tool(app, request, name, args, tool_call_id)
                    .await
                    .map_err(ToolError::execution)
            };
            let outcome = if budget > 0 {
                tokio::select! {
                    _ = cancel.cancelled() => Err(ToolError::cancelled("Error: tool call cancelled during dispatch（用户取消）")),
                    result = timeout(TokioDuration::from_secs(budget), call) => match result {
                        Ok(outcome) => outcome,
                        Err(_) => Err(ToolError::timeout(format!("工具执行超时（{budget}s 上限），已被调度器中止"))),
                    }
                }
            } else {
                tokio::select! {
                    _ = cancel.cancelled() => Err(ToolError::cancelled("Error: tool call cancelled during dispatch（用户取消）")),
                    outcome = call => outcome,
                }
            };
            let reached = handle_tool_outcome(
                app,
                request,
                tool_call_id,
                name,
                outcome,
                &mut results,
                &mut tool_errors,
            );
            i += 1;
            if reached {
                break; // Y13b：3 连败立即停止本批剩余（原语义）
            }
        }
    }

    // ── 结果扇出（批内去重的另一半）：重复调用复用首次执行结果 ──
    // 每个原始 tool_call_id 都需要 ToolResult/ToolError 事件（前端条目）与反馈轮
    // tool 消息（原生协议按 id 关联）；重复 id 直接复用唯一执行的文本。
    // 未执行的唯一调用（Y13b 停止/取消中断的前缀之外）补合成错误结果
    //（2026-08-22 对齐 dsh appendSkippedToolCall——abort 也为 skipped 调用记录
    // 合成结果，保证 replay 有效）。修复两个真实缺陷：
    // ① 协议有效性：assistant_msg 携带本批全部 tool_calls，Y13b 提前中断时
    //   反馈轮只回传已执行的工具消息——OpenAI/Anthropic 均要求每个 tool_call_id
    //   有配对 tool 结果，缺失会 400（"tool_calls must be followed by tool
    //   messages responding to each tool_call_id"）。
    // ② 残留终态化：流式阶段 ToolCall 事件已发（stream.rs），未执行调用
    //   永远停在 running——合成 ToolError 让前端条目与 TurnPartsRegistry 终态化。
    let executed = results.len();
    let mut fanout: Vec<(String, String, ToolOutcome)> = Vec::with_capacity(calls.len());
    for (ci, &(id, name, _)) in calls.iter().enumerate() {
        let uidx = sig_to_unique[&call_sigs[ci]];
        if uidx >= executed {
            let outcome = if cancel.is_cancelled() {
                Err(ToolError::cancelled(
                    "Error: tool call aborted before dispatch（用户取消，此调用未执行）",
                ))
            } else {
                Err(ToolError::skipped(
                    "Error: tool call skipped（本批工具因连续失败达到阈值提前中断，此调用未执行）",
                ))
            };
            emit_synthetic_skip(
                app,
                &request.request_id,
                id,
                name,
                &tool_outcome_text(&outcome),
            );
            fanout.push((id.to_string(), name.to_string(), outcome));
            continue;
        }
        if unique_calls[uidx].0 == id {
            fanout.push(results[uidx].clone());
        } else {
            let outcome = results[uidx].2.clone();
            let failed = outcome.is_err();
            let text = match &outcome {
                Ok(text) => text.clone(),
                Err(error) => error.message.clone(),
            };
            if let Some(reg) = app.try_state::<crate::session_loop::types::TurnPartsRegistry>() {
                reg.finish_tool(
                    &request.request_id,
                    id,
                    if failed { "failed" } else { "done" },
                    &text,
                );
            }
            let event = if failed {
                YeliStreamEvent::ToolError {
                    tool_call_id: id.to_string(),
                    name: name.to_string(),
                    error: text,
                }
            } else {
                YeliStreamEvent::ToolResult {
                    tool_call_id: id.to_string(),
                    name: name.to_string(),
                    result_type: "text".into(),
                    result_value: text,
                }
            };
            let _ = app.emit(
                EVENT_STREAM,
                StreamEventEnvelope::with_request_id(&request.request_id, &event),
            );
            fanout.push((id.to_string(), name.to_string(), outcome));
        }
    }
    let results = fanout
        .into_iter()
        .map(|(id, name, outcome)| (id, name, tool_outcome_text(&outcome)))
        .collect();
    BatchOutcome {
        results,
        tool_errors,
        assistant_message: assistant_msg,
        doom_note,
    }
}

/// 滑动窗口调度核心（2026-08-22 从批内执行循环抽出，仅为可测性——语义与原内联版
/// 逐行一致；dsh tool-calls.ts runGroup 移植，调度语义锚定测试见 tests 模块
/// sliding_window 系列）：
/// - fillPool：按模型序滚动启动，在飞数 < max_parallel 即补位——慢工具只占住
///   自己的槽位，不拖住整块（队头阻塞消除）；取消/Y13b 触发后停止启动新调用，
///   取消会中止在飞 future，Y13b 则等待在飞结果并如实回传；
/// - race：收割任意一个完成（乱序完成合法，暂存 pending[idx]）；
/// - commitReady：沿模型序连续推进——乱序完成不乱序提交（事件/结果顺序 = 模型序）；
/// - 硬超时兜底（P1-B，dsh 无此机制；2026-08-25 分级化）：组内单调用按
///   `timeout_secs(idx)` 目录预算设上限，挂死的 dispatch（无内部超时的路径）
///   被中止并以 Err 提交——否则 Y13b 的 drain 语义会无限等待在飞 future；
/// - 只读超时重试（2026-08-25）：`retry_on_timeout(idx)` 为 true 的调用首次超时
///   后自动重试一次（网络类慢源抖动可救回）；取消后不再重试。
///
/// 注入点：`dispatch(idx)` 执行第 idx 个调用（生产 = dispatch_tool）；
/// `timeout_secs(idx)` 返回该调用的硬超时秒数（生产 = 目录 ToolMeta::timeout_secs）；
/// `retry_on_timeout(idx)` 返回超时是否重试（生产 = 目录 ToolMeta::retry_on_timeout）；
/// `on_outcome(idx, outcome)` 按模型序提交单个结果（生产 = handle_tool_outcome，
/// 含 Y13b 连败计数），返回是否命中阈值。返回值：本组是否命中 Y13b
/// （调用方据此停止本批剩余工具）。
async fn run_sliding_window_group<D, F, T, G>(
    group_len: usize,
    max_parallel: usize,
    cancel: &CancelToken,
    dispatch: &D,
    timeout_secs: &T,
    retry_on_timeout: &G,
    mut on_outcome: impl FnMut(usize, ToolOutcome) -> bool,
) -> bool
where
    D: Fn(usize) -> F,
    F: std::future::Future<Output = ToolOutcome>,
    T: Fn(usize) -> u64,
    G: Fn(usize) -> bool,
{
    // dsh runGroup 核心数据结构：slots→pending（乱序暂存）、nextToStart、committed
    let mut pending: Vec<Option<ToolOutcome>> = vec![None; group_len];
    let mut in_flight = futures_util::stream::FuturesUnordered::new();
    let mut next_to_start = 0usize;
    let mut committed = 0usize;
    let mut reached = false;
    loop {
        // fillPool：取消/Y13b 停止补位；取消中止在飞，Y13b 仅 drain。
        while next_to_start < group_len
            && !cancel.is_cancelled()
            && !reached
            && in_flight.len() < max_parallel
        {
            let start_idx = next_to_start;
            in_flight.push(async move {
                let budget = timeout_secs(start_idx).max(1);
                let run = async {
                    let mut attempt = 0u32;
                    loop {
                        attempt += 1;
                        match timeout(TokioDuration::from_secs(budget), dispatch(start_idx)).await {
                            Ok(outcome) => break outcome,
                            Err(_) => {
                                if attempt < 2 && retry_on_timeout(start_idx) && !cancel.is_cancelled() {
                                    continue;
                                }
                                let message = if retry_on_timeout(start_idx) {
                                    format!("工具执行超时（{budget}s 上限，重试 1 次后仍超时），已被调度器中止")
                                } else {
                                    format!("工具执行超时（{budget}s 上限），已被调度器中止")
                                };
                                break Err(ToolError::timeout(message));
                            }
                        }
                    }
                };
                let outcome = tokio::select! {
                    _ = cancel.cancelled() => Err(ToolError::cancelled("Error: tool call cancelled during dispatch（用户取消）")),
                    outcome = run => outcome,
                };
                (start_idx, outcome)
            });
            next_to_start += 1;
        }
        if in_flight.is_empty() {
            break; // 无在飞且无法再启动（耗尽/取消/Y13b）→ 组结束
        }
        // race：收割任意一个完成（select_next_some 即 Promise.race 等价物）
        let (idx, outcome) = in_flight.select_next_some().await;
        pending[idx] = Some(outcome);
        // commitReady：沿模型序连续推进——乱序完成不乱序提交
        while committed < group_len {
            match pending[committed].take() {
                Some(outcome) => {
                    reached |= on_outcome(committed, outcome);
                    committed += 1;
                }
                None => break, // 出现未完成空洞——等它完成再继续提交
            }
        }
    }
    reached
}

/// Phase 9: 工具输出模式验证——关键工具 Ok 结果的契约检查。
/// 返回 Some(异常描述) 时调用方记警告日志（不改结果、不自动重试——
/// 副作用工具盲目重试危险；网络工具的重试由 ToolResultCache 层语义保证）。
/// 模式契约:
/// - bash/shell: 前台完成必须带 `exit_code:` 头（转后台为 `已转后台`）；
///   exit_code=0 但 stderr 非空 → 命令告警输出提示
/// - websearch/webfetch: Ok 但空输出 → 上游响应异常线索
/// - 媒体生成三工具: 信封形状即模型的行为指令，前缀与产出方**共用常量**
///   （`media_tools::ENVELOPE_DONE_PREFIX` / `ENVELOPE_BACKGROUNDED_PREFIX`），
///   两侧各写一份字面量就是下一次静默漂移的起点
///
/// `pub(crate)` 的唯一理由：让产出方的测试能拿**真信封**过一遍校验器
/// （`media_tools.rs::envelopes_satisfy_the_runtime_output_contract`），
/// 而不是两边各自断言一套字面量。
pub(crate) fn validate_tool_output(name: &str, output: &str) -> Option<&'static str> {
    use crate::ai_chat::tools::media_tools::{ENVELOPE_BACKGROUNDED_PREFIX, ENVELOPE_DONE_PREFIX};
    match name {
        "bash" | "shell" => {
            if !output.starts_with("exit_code:") && !output.starts_with("已转后台") {
                return Some("输出缺少 exit_code 前缀（执行层契约破坏）");
            }
            if output.starts_with("exit_code: 0") && has_nonempty_stderr(output) {
                return Some("exit_code=0 但 stderr 非空（命令有告警输出）");
            }
            None
        }
        "websearch" | "webfetch" if output.trim().is_empty() => {
            Some("Ok 但返回空输出（上游响应可能异常）")
        }
        // 媒体生成三工具：信封里的前缀与引用行同时是**模型的行为指令**
        // （"已转后台"= 别再等、"已生成 N 个"= 已完成、`[image:]`/`[video:]` = 可引用）。
        // 形状破了 = 模型继续等一个不会来的结果，或以为图不存在而重做一遍。
        "media_generate_image" | "media_edit_image" | "media_generate_video" => {
            if let Some(rest) = output.strip_prefix(ENVELOPE_BACKGROUNDED_PREFIX) {
                // 转后台：task_id 紧跟首行，前端任务卡与完成回报都按它对号
                let task_id = rest.split('\n').next().unwrap_or_default();
                if task_id.trim().is_empty() {
                    return Some("转后台信封的 background_task_id 为空（无法与任务卡对上）");
                }
                None
            } else if !output.starts_with(ENVELOPE_DONE_PREFIX) {
                Some("未知信封形状（既非「已生成 …」前台信封，也非「已转后台」+task_id）")
            } else if output[ENVELOPE_DONE_PREFIX.len()..].starts_with("0 ") {
                // 200 但零产物：上游空结果的典型形态，模型会以为"生成了但看不见"
                Some("声称成功但生成物为 0 个")
            } else if !output
                .lines()
                .any(|l| l.starts_with("[image:") || l.starts_with("[video:"))
            {
                // ⚠️ **必须按整行判**，不能 `output.contains("[image:")`：
                // 图像信封结尾的提示语里就有一个示意用的 `[image:sha256:…]`，
                // 用 contains 会在引用行真的丢失时仍然"通过"（变异测试实测到的假绿）。
                Some("信封缺少引用行（图像侧回展开与视频侧媒体库寻址都会断链）")
            } else {
                None
            }
        }
        _ => None,
    }
}

/// bash 输出 stderr 段非空判定（`--- stderr ---` 后到结尾/截断标记前有非空白内容）。
fn has_nonempty_stderr(output: &str) -> bool {
    let Some(idx) = output.find("--- stderr ---") else {
        return false;
    };
    let tail = &output[idx + "--- stderr ---".len()..];
    let tail = tail.split("[输出已截断").next().unwrap_or("");
    !tail.trim().is_empty()
}

/// 单个工具结果的统一后处理（并行组/串行共用）：Y13b 连续失败计数、
/// TurnParts 落库素材、ToolResult/ToolError 事件、反馈素材收集。
/// 并行组分类：单一来源 TOOL_CATALOG（tools::is_concurrency_safe），分类理由
/// 与保守排除项见 ToolMeta::concurrent 文档。
/// 返回是否命中 Y13b 阈值（调用方据此停止本批剩余工具）。
fn handle_tool_outcome<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &ChatRequest,
    tool_call_id: &str,
    name: &str,
    outcome: ToolOutcome,
    results: &mut Vec<(String, String, ToolOutcome)>,
    tool_errors: &mut Vec<String>,
) -> bool {
    // request_id/session_id 收拢自 request（clippy too_many_arguments：8 → 7 参数）
    let request_id = request.request_id.as_str();
    let session_id = request.session_id.as_str();
    match outcome {
        Ok(r) => {
            // Phase 9: 输出模式验证（异常仅记警告——不改结果、不自动重试）
            if let Some(anomaly) = validate_tool_output(name, &r) {
                emit_log(
                    app,
                    "warn",
                    "AI_Tool",
                    &format!("tool '{}' output anomaly: {}", name, anomaly),
                );
            }
            // Y13b：任一工具成功 → 连续失败计数清零（跨反馈轮累计的失败链中断）
            track_tool_failure(request_id, session_id, false);
            let result = truncate_tool_result(&r);
            // B（R3.1.3 落库素材收集）：工具成功 → tool part done
            if let Some(reg) = app.try_state::<crate::session_loop::types::TurnPartsRegistry>() {
                reg.finish_tool(request_id, tool_call_id, "done", &result);
            }
            let _ = app.emit(
                EVENT_STREAM,
                StreamEventEnvelope::with_request_id(
                    request_id,
                    &YeliStreamEvent::ToolResult {
                        tool_call_id: tool_call_id.to_string(),
                        name: name.to_string(),
                        result_type: "text".into(),
                        result_value: result.clone(),
                    },
                ),
            );
            results.push((tool_call_id.to_string(), name.to_string(), Ok(result)));
            false
        }
        Err(e) => {
            emit_log(
                app,
                if e.kind == ToolErrorKind::Cancelled {
                    "info"
                } else {
                    "error"
                },
                "AI_Tool",
                &format!("tool '{}' error: {}", name, e.message),
            );
            if let Some(reg) = app.try_state::<crate::session_loop::types::TurnPartsRegistry>() {
                reg.finish_tool(request_id, tool_call_id, "failed", &e.message);
            }
            let _ = app.emit(
                EVENT_STREAM,
                StreamEventEnvelope::with_request_id(
                    request_id,
                    &YeliStreamEvent::ToolError {
                        tool_call_id: tool_call_id.to_string(),
                        name: name.to_string(),
                        error: e.message.clone(),
                    },
                ),
            );
            let cancelled = e.kind == ToolErrorKind::Cancelled;
            let (fail_count, reached) = if cancelled {
                (0, false)
            } else {
                track_tool_failure(request_id, session_id, true)
            };
            let mut error = ToolError {
                kind: e.kind,
                message: e.message,
            };
            if reached {
                error.message = format!(
                    "{}\n【系统提示】这是本回合连续第 {fail_count} 次工具失败。请停止继续尝试调用工具，直接向用户说明失败情况和可能的原因，并给出建议（如检查配置/环境）。",
                    error.message
                );
            }
            if !cancelled {
                tool_errors.push(error.message.clone());
            }
            results.push((tool_call_id.to_string(), name.to_string(), Err(error)));
            reached
        }
    }
}

/// 工具分发 (3 种路由) + 危险等级检查 (R3.2.3 #34/#35)
/// 2026-08-24 扁平化（对齐 codex router 直达 handler 模式）：
/// - 目录元数据单次查找（meta）贯穿 report_safe / danger 两处判定，
///   替代此前 is_report_turn_safe + tool_danger_level 两次独立扫描；
/// - builtin 原子工具（meta.builtin）直连 execute_builtin_tool——这些名字在
///   ToolRegistry 注册期即 fail-closed 拒绝插件同名认领（PRIORITY_BUILTIN=0
///   先注册、冲突拒绝），registry resolve + provider 间接层纯属绕路
///   （原 5 层：dispatch_tool → registry → BuiltinProvider →
///   execute_builtin_dispatch → execute_builtin_tool，现 3 层）；
/// - memory/history/delegate_to_*（回忆/动态名，不在 builtin 集）与插件工具
///   仍走 registry；registry 未装配（测试/降级）直连 execute_builtin_dispatch；
/// - 未知工具 MCP 兜底不变。
async fn dispatch_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &ChatRequest,
    name: &str,
    args: &str,
    tool_call_id: &str,
) -> Result<String, String> {
    // 单次目录查找，贯穿本函数全部判定（codex dispatch 前 registry O(1) 查一次等价）
    let meta = crate::ai_chat::tools::tool_meta(name);
    // A3（L1-1b）：汇报型回合工具收窄 —— 只放行 Safe 清单，其余一律拒绝。
    // 不依赖 danger level：auto 模式 confirmWrites=false 时 Confirm 级直执行，门形同虚设。
    // 禁用清单：todo/plan（工具名不区分 action，todo complete 是写操作且无用户确认）、
    // ask（无条件确认门 → 幽灵弹窗）、delegate_to_*（防隐藏回合递归委托）、bash/write/edit/
    // apply_patch/webfetch/task_create/task_stop/task_update；MCP 工具同样不放行。
    if is_report_turn_kind(&request.turn_kind) && !meta.is_some_and(|m| m.report_safe) {
        emit_log(
            app,
            "warning",
            "AI_Tool",
            &format!("blocked '{}' in report turn (safe-whitelist only)", name),
        );
        return Err(format!(
            "工具 '{}' 在隐藏汇报回合中禁用（只允许安全只读工具）",
            name
        ));
    }
    let allowed = match (&request.turn_kind, &request.agent_mode) {
        (TurnKind::Perception, _) | (TurnKind::Normal, AgentMode::Pure) => false,
        (TurnKind::Normal, AgentMode::Chat) => meta.is_some_and(|m| m.chat_tool),
        _ if request.tools_curated => request.tools.iter().any(|tool| tool.name == name),
        _ => true,
    };
    if !allowed {
        emit_log(
            app,
            "warning",
            "AI_Tool",
            &format!("blocked unauthorized tool '{name}'"),
        );
        let scope = if request.tools.is_empty() {
            "当前回合未授权任何工具"
        } else {
            "当前回合的工具白名单之外"
        };
        return Err(format!("工具 '{name}' 在{scope}，禁止执行"));
    }
    // 参数门（2026-10-24，ai_chat/tools/args_guard.rs，include_str! 接线锚钉住）：内置工具 arguments 统一「修复→校验」，坏 JSON/越界枚举
    // 此前要等执行器报弱错误再往返试错；在 report 收窄后（被禁工具给终局信号）、危险/越界/确认门前（非法参数不消耗弹窗）；计入 Y13b 失败链。
    let args = &crate::ai_chat::tools::args_guard::guard_tool_args(name, args)?;
    // R3.2.3 #34/#35: 危险等级检查（目录命中直接用；miss 才扫前端声明回退）
    let danger = match meta {
        Some(m) => m.danger.clone(),
        None => tool_danger_level(name, request),
    };
    // L1-3: 记录本次调用是否已获用户确认（Confirm 门批准 或 会话级 grant），
    // 供 bash 第二道门复用，杜绝 confirmWrites=true 时非白名单命令双弹窗
    let mut pre_approved = false;
    // ── 越界访问门（2026-09-18，第三层 1.6 判决 A）──
    // fs 族工具的目标路径若在工作区/app_data 之外，走**与 Confirm 级同一套确认门**，
    // 并**跟随全局 `tools.confirmWrites`**：auto（默认）直执行 + info 留痕；确认模式弹窗。
    // 参照实现：Codex 的 `require_escalated` 申报＋审批、opencode 的 `external_directory`
    // （默认 `ask`）——两家都把「越界」做成**可批准**的缺口，而非死路。
    //
    // **为何放在危险等级之前**：Confirm 级工具的越界要与工具自身的确认**共用一次弹窗**
    //（一次调用只弹一次），故先算、并把批准结果落在 `pre_approved` 上，下方 Confirm 臂
    // 见 `pre_approved` 即不再二次弹窗。
    //
    // **能力增量的诚实交代**：auto 模式下本门不放行任何此前做不到的事——`bash`/`shell`
    // 本就可越界且无门（第三层 1.6 表）。它消掉的是「确认模式下 fs 越界 = 死路（既没执行
    // 也没有弹窗）」这一不一致。
    //
    // **为何不给 bash/shell 做**：命令行路径提取无法强制（Codex 遇到重定向/替换/变量/通配
    // 主动放弃规则匹配；opencode 自标 advisory only 并挂着改 parser 的 TODO）。做了只会
    // 给出虚假的安全感。
    //
    // **本门在 `DangerLevel::Forbidden` 之前执行是安全的**：Forbidden 只可能来自**目录之外**
    // 的前端声明名（目录命中的工具一律用目录里的等级），而那些名字不在 `path_fields` 的
    // 白名单里 → `oo` 必空 → 本门不介入，不会出现「先弹窗、再以 Forbidden 拒绝」。
    let path_grant = {
        let oo = match app.path().app_data_dir() {
            Ok(app_data) => crate::ai_chat::tools::path_gate::out_of_workspace(
                &request.workspace_path,
                &app_data,
                name,
                args,
            ),
            // app_data 不可用 → 无法判定边界 → 不设门（执行器同样拿不到 app_data，
            // 会以「app_data 不可用」失败，不存在由此放行的路径）
            Err(_) => Vec::new(),
        };
        if oo.is_empty() {
            crate::ai_chat::tools::path_gate::PathGrant::none()
        } else {
            let confirm_writes = crate::ai_chat::tools::resolve_confirm_writes(app);
            let approved = if !confirm_writes {
                // auto（默认，用户决策 2026-08-11）：授权自主执行 → 直执行 + info 留痕
                // （与 2026-09-12 bash 非白名单命令同口径：auto 下不弹窗、只留痕）
                emit_log(
                    app,
                    "info",
                    "AI_Tool",
                    &format!(
                        "越界访问（auto 模式直执行，未弹窗）: tool={} paths={}",
                        name,
                        oo.len()
                    ),
                );
                true
            } else {
                let tool_call_id = uuid::Uuid::new_v4().to_string();
                // 显式 session_grantable=false：本门的批准只活到本次调用（不查
                // SessionGrants），弹窗若给出「会话始终允许」就是死授权
                let outcome = crate::ai_chat::tools::bash_tools::request_user_approval_ex(
                    app,
                    &tool_call_id,
                    name,
                    args,
                    None,
                    None,
                    Some(false),
                )
                .await?;
                if outcome.approved {
                    emit_log(
                        app,
                        "info",
                        "AI_Tool",
                        &format!("越界访问已获批准: tool={} paths={}", name, oo.len()),
                    );
                } else {
                    emit_log(
                        app,
                        "info",
                        "AI_Tool",
                        &format!("越界访问被用户拒绝: tool={} paths={}", name, oo.len()),
                    );
                }
                outcome.approved
            };
            if !approved {
                // 错误文案**不携带路径**（安全断言同 path_allowed：错误不得成为路径探测面）
                return Err(format!(
                    "工具 '{name}' 被用户拒绝：目标路径在工作区之外，用户未允许本次访问"
                ));
            }
            // 本次调用已获批准 → 下游确认门（Confirm 臂 / bash 第二道门）不再二次打扰
            pre_approved = true;
            // 路径明细只落日志（本机文件），不进回传 LLM 的错误文案
            for p in &oo {
                emit_log(
                    app,
                    "info",
                    "AI_Tool",
                    &format!("越界访问目标: tool={} path={}", name, p.raw),
                );
            }
            crate::ai_chat::tools::path_gate::PathGrant::grant(&oo)
        }
    };
    // ask 表单态答案（2026-09-13）：Confirm 门批准且 payload 带 answers 时回填，
    // 执行路由前短路为「用户回答」文本（ask 无真实执行器，见 tools/mod.rs ask 臂注释）
    let mut ask_answers: Option<String> = None;
    match danger {
        DangerLevel::Forbidden => {
            emit_log(
                app,
                "warning",
                "AI_Tool",
                &format!("blocked forbidden tool '{}'", name),
            );
            return Err(format!("工具 '{}' 被禁止执行 (Forbidden)", name));
        }
        DangerLevel::Confirm => {
            // auto 模式（tools.confirmWrites=false，用户 2026-08-11 决策）：Confirm 级直接执行
            // DEVIATION(R3.3.2): 用户选择乐观放行，写操作确认由设置开关控制。
            // 2026-09-12 安全修复：改走 tools::resolve_confirm_writes —— ConfigManager
            // 降级态按 true 处理（fail-closed）+ warn，此前 `and_then(...).unwrap_or(false)`
            // 会让降级时整个写确认门静默消失（用户看到的开关状态与实际行为不符）。
            let confirm_writes = crate::ai_chat::tools::resolve_confirm_writes(app);
            // 工具级门策略（单一真相源见 tools::confirm_gate_policy）：
            // ask / im_send 无条件确认门且不可 grant；bash 可 grant 但**不参与 SessionGrants**
            // ——「始终允许此命令」（逐条白名单）才是命令类工具的唯一「不再询问」入口，
            // 会话级 grant 会放行该会话内任意 bash 命令（语义过宽，2026-09-12 收敛）。
            let policy = crate::ai_chat::tools::confirm_gate_policy(name);
            let unconditional_gate = policy.unconditional;
            let session_granted = if policy.session_grantable {
                app.state::<SessionGrants>()
                    .has_grant(&request.session_id, name)
                    .await
            } else {
                false
            };
            // 用户命令白名单（2026-09-12，仅 bash）：命中即视为已授权 → 免弹窗。
            // 它只放宽「确认门」，不放宽危险等级 / cwd 校验 / 内联代码拦截
            // （那些仍在 execute_bash_tool 内执行）。
            // canonical_command 同时供弹窗展示「将要记住的命令」（Rust 是规范形唯一来源，
            // 前端只读不回传）。
            let canonical_command: Option<String> = if name == "bash" && !unconditional_gate {
                command_arg(args)
                    .map(|c| crate::ai_chat::tools::command_allowlist::canonical_command_line(&c))
                    .filter(|c| !c.is_empty())
            } else {
                None
            };
            let allowlist_hit = match (canonical_command.as_deref(), bash_app_data(app)) {
                (Some(cmd), Some(app_data)) => {
                    crate::ai_chat::tools::command_allowlist_hit(app, &app_data, cmd)
                }
                _ => false,
            };
            if unconditional_gate
                || (confirm_writes && !pre_approved && !session_granted && !allowlist_hit)
            {
                let tool_call_id = uuid::Uuid::new_v4().to_string();
                // ask 结构化提问（2026-09-13）：questions[] → 校验归一化为表单随 payload
                // 下发（前端只渲染已验证结构）；非法参数直接报错回传 LLM（**不弹窗**——
                // 让用户看到畸形表单再拒绝是双重打扰）。legacy {question,detail} 为 None。
                let ask_form = if name == "ask" {
                    crate::ai_chat::tools::ask_tools::parse_form(args)?
                } else {
                    None
                };
                // 会话级批准检查：前端 SubmitToolConfirmation 传 approved=true 且带 grant 语义——
                // 前端「会话始终允许」按钮将调用新命令 grantToolApproval（见 Task 9），
                // 这里仅等待本次批准
                let outcome = crate::ai_chat::tools::bash_tools::request_user_approval(
                    app,
                    &tool_call_id,
                    name,
                    args,
                    canonical_command.as_deref(),
                    ask_form,
                )
                .await?;
                if !outcome.approved {
                    emit_log(
                        app,
                        "info",
                        "AI_Tool",
                        &format!("tool '{}' rejected by user", name),
                    );
                    // 模式切换的审计（2026-09-15）：批准路径由 execute_switch_mode_tool
                    // 记录，拒绝/超时路径到不了那里——但用户否决同样需要留痕
                    // （"谁在什么时候要求切模式、被拒了"）。此处是两条路径的唯一汇合点：
                    // request_user_approval 的拒绝与 30s 超时都返回 approved=false
                    // （fail-closed），故文案写"拒绝或超时"。
                    if name == "switch_mode" {
                        crate::ai_chat::tools::switch_mode::log_switch_denied(
                            app,
                            args,
                            "拒绝或超时未答",
                        );
                    }
                    return Err(format!("工具 '{}' 被用户拒绝", name));
                }
                pre_approved = true; // L1-3: Confirm 门已批准本次调用 → 下游 bash 第二道门跳过
                ask_answers = outcome.answers;
                // 「始终允许此命令」→ 落盘（仅 bash）。写失败只 warn：用户已批准，命令必须执行。
                if outcome.remember && name == "bash" {
                    if let (Some(app_data), Some(cmd)) = (bash_app_data(app), command_arg(args)) {
                        let cwd =
                            command_cwd(args).unwrap_or_else(|| request.workspace_path.clone());
                        if let Err(e) = crate::ai_chat::tools::bash_tools::remember_command(
                            &app_data, &cmd, &cwd,
                        ) {
                            emit_log(
                                app,
                                "warn",
                                "AI_Tool",
                                &format!("写入命令白名单失败（本次命令仍执行）: {e}"),
                            );
                        }
                    }
                }
            } else if session_granted || allowlist_hit {
                pre_approved = true; // L1-3: 会话级 grant / 白名单命中视为已批准
            }
        }
        DangerLevel::Safe => { /* 直接执行 */ }
    }

    // ── 插件 pre-tool hook（R3.3.2：任一订阅插件 deny → 拒绝；无订阅零开销快路径）──
    if let Some(mgr) = app.try_state::<std::sync::Arc<crate::plugins::manager::PluginManager>>() {
        mgr.pre_tool_execute(name, args).await?;
    }

    // ask 无真实执行器：确认门批准后把用户答案格式化回传（2026-09-13 表单态——
    // 「用户已回答提问：Q1 … → …」；legacy / 旧弹窗无 answers 时为「用户已确认」）。
    // 短路在执行路由之前：router/registry 对 ask 本就无注册项，语义与升级前一致。
    if name == "ask" {
        return Ok(crate::ai_chat::tools::ask_tools::format_result(
            ask_answers.as_deref(),
        ));
    }

    // ── 执行路由 ──
    // ToolRouter 优先（codex registry.tool(name) → dispatch）: stream 注入段注册的
    // 请求级路由表。Mcp{server} 直连 server（免 execute_mcp_via_internal_command
    // 的名称反查——修复多 server 同名工具反查歧义）；Dynamic 回调直调（动态注册
    // 工具的唯一执行路）；Builtin/Plugin 路由与 legacy 路径指向同一执行器，落
    // legacy 复用既有分发代码。router miss（curated 回合 / 未注册名 / 单测降级）→
    // legacy 三级路由。
    let router_arc = app
        .try_state::<std::sync::Arc<crate::runtime::tool_router::ToolRouterRegistry>>()
        .and_then(|reg| reg.get(&request.request_id));
    let routed = match router_arc.as_deref().and_then(|router| router.route(name)) {
        Some(route) => match &route.executor {
            crate::runtime::tool_router::ToolExecutor::Mcp { server } => {
                Some(execute_mcp_routed(app, server, name, args, request).await)
            }
            crate::runtime::tool_router::ToolExecutor::Dynamic(handler) => {
                Some(handler.execute(name, args).await)
            }
            _ => None,
        },
        None => None,
    };
    let result = match routed {
        Some(res) => res,
        // builtin 原子工具直连（见函数头注释：5 层 → 3 层，无语义变化——插件无法认领
        // 这些名字，registry 路径对它们必然解析到 BuiltinProvider 再回到同一执行器）
        None if meta.is_some_and(|m| m.builtin) => {
            crate::ai_chat::tools::execute_builtin_tool(
                app,
                name,
                args,
                &request.session_id,
                &request.workspace_path,
                pre_approved,
                &path_grant,
                &request.turn_kind,
                Some((&request.request_id, tool_call_id)),
            )
            .await
        }
        None => {
            // ── registry 分发（R3.3.1）：memory/history/delegate → plugin → MCP 兜底 ──
            match app.try_state::<std::sync::Arc<crate::plugins::registry::ToolRegistry<R>>>() {
                Some(registry) => {
                    let ctx = crate::plugins::types::ToolExecCtx {
                        app,
                        request,
                        pre_approved,
                    };
                    match registry.execute(name, args, &ctx).await {
                        Some(res) => res,
                        None => execute_mcp_via_internal_command(app, name, args, request).await,
                    }
                }
                None => {
                    // 注册表未装配（单元测试/降级）→ 直连内置分发；未知工具走 MCP 兜底
                    match crate::plugins::builtin::execute_builtin_dispatch(
                        app,
                        request,
                        name,
                        args,
                        pre_approved,
                    )
                    .await
                    {
                        Err(e) if e.starts_with("未知工具") => {
                            execute_mcp_via_internal_command(app, name, args, request).await
                        }
                        other => other,
                    }
                }
            }
        }
    };

    // ── 插件 post-tool hook（成功结果可被订阅插件按序改写）──
    // 无订阅时零分配直通：post_tool_execute 返回 String 必然 clone 全部结果文本
    //（bash 输出可达 32KB），预检跳过后原文本所有权直接移交调用方
    match result {
        Ok(text) => {
            match app.try_state::<std::sync::Arc<crate::plugins::manager::PluginManager>>() {
                Some(m)
                    if m.has_hook_subscribers(crate::plugins::manager::HOOK_TOOL_POST_EXECUTE) =>
                {
                    Ok(m.post_tool_execute(name, &text).await)
                }
                _ => Ok(text),
            }
        }
        Err(e) => Err(e),
    }
}

/// 查找工具的 DangerLevel (从 ToolDefinition fallback 到名称匹配)
/// R3.2.3 #34/#35
fn tool_danger_level(name: &str, request: &ChatRequest) -> DangerLevel {
    // 单一来源（TOOL_CATALOG）优先——内置/回忆工具的危险等级以 Rust 目录为准，
    // 不信任前端声明（防降级；也覆盖前端声明缺 danger_level 的 serde default=Confirm 场景）
    if let Some(meta) = crate::ai_chat::tools::tool_meta(name) {
        return meta.danger.clone();
    }
    if let Some(tool) = request.tools.iter().find(|t| t.name == name) {
        return tool.danger_level.clone();
    }
    // 未在 tools 列表中找到则按名称模式匹配
    match name {
        n if n.starts_with("delegate_to_") => DangerLevel::Confirm,
        _ => DangerLevel::Confirm,
    }
}

/// 委托派发后的即时确认文案（异步委托 spec: docs/superpowers/specs/2026-08-03-async-delegation-design.md）
/// 回合立即结束，结果通过 orchestrator TaskStatusEvent 推送，前端在完成后注入新对话回合
pub(crate) fn delegation_ack_message(task_id: &str) -> String {
    format!(
        "已派发委托任务 {}（后台执行中，完成后我会主动告诉你结果）",
        task_id
    )
}

/// 构造反馈轮请求：把本批工具结果按**原生工具协议**追加到消息序列。
///
/// 2026-09-19 刀 2：从 `run_feedback_round` 原地搬出（逐字搬运），抽成**纯函数**——
/// 消息装配是循环里唯一不依赖 IO 的一段，单独成函数后循环体只留控制流。
///
/// 缺陷3修复（原生工具协议）：assistant(tool_calls) + 每工具一条 role="tool" 结果消息，
/// 由序列化层（messages_to_*_values）映射为 OpenAI {role:"tool",tool_call_id,content} /
/// Anthropic user 消息内 tool_result 块。此前把全部结果拼成一条 user 文本（【系统通知】）
/// ——初始请求用原生协议声明 tools、模型以原生 tool_calls 响应，历史里却是文本 dump，
/// 协议混搭会教唆模型把 tool_calls dump 成正文。
/// 批处理约束不变（2026-08-16）：每批一次反馈轮 LLM 调用；反重复总结提示随最后一条
/// 工具结果下发（保持批处理语义）。
/// 注：反馈消息只存在于返回的 next_request（不落库/不 emit），入参 original_request 不受影响。
fn build_feedback_request(
    original_request: &ChatRequest,
    assistant_message: &ChatMessage,
    tool_results: &[(String, String, String)],
    doom_note: Option<&str>,
    round: u32,
    max_rounds: u32,
    round_exhausted: bool,
    budget_note: Option<&str>,
) -> ChatRequest {
    let mut next_request = original_request.clone();
    next_request.round = round;
    if round_exhausted {
        // 收尾轮不带工具：build_*_request_body 对空 tools 省略字段，
        // 模型无从调用工具，只能产出文本总结（opencode isLastStep 同款语义）
        next_request.tools.clear();
    }
    next_request.messages.push(assistant_message.clone());
    let last_idx = tool_results.len().saturating_sub(1);
    for (i, (tool_call_id, tool_name, result)) in tool_results.iter().enumerate() {
        let mut content = result.clone();
        if i == last_idx {
            if round_exhausted {
                // 收尾指令（opencode MAX_STEPS_PROMPT 的本地化）：明确告知轮次/预算耗尽、
                // 工具已禁用、必须立即文本总结——只发最后一条工具结果，保持批语义。
                // budget_note（预算熔断）完整替换轮次文案：同一格式（禁工具 + ①②③ 总结），
                // 但说明的是迭代/token 维度的耗尽与调整指引。
                match budget_note {
                    Some(note) => content.push_str(note),
                    None => content.push_str(&format!(
                        "\n\n【系统提示】已达最大工具轮次上限（{max_rounds} 轮），所有工具现已禁用。不要再尝试调用任何工具，立即用纯文本回复总结：①目前已完成的工作；②尚未完成的事项；③建议用户接下来怎么做。"
                    )),
                }
            } else {
                content.push_str(&format!(
                    "\n\n【系统提示】本批 {} 个工具全部执行完毕，继续执行当前任务即可。不要在每轮工具调用后重复总结或复述工具结果；如有最终结论，在任务完成后的最终回复中统一总结。",
                    tool_results.len()
                ));
                // doom-loop 警告（QwenPaw DoomLoopGate「modify_prompt」阶段的等价物）：
                // 注入警告让模型改换方法/向用户说明，而非原地打转到轮次耗尽
                if let Some(note) = doom_note {
                    content.push_str(note);
                }
            }
        }
        next_request.messages.push(ChatMessage {
            role: "tool".to_string(),
            content: json!({
                "tool_call_id": tool_call_id,
                "tool_name": tool_name,
                "content": content,
            })
            .to_string(),
        });
    }
    next_request
}

/// 一次反馈轮 LLM 步进：发送 → 流消费。返回 `ModelStepOutcome`（`tool_calls` 即原
/// `nested_tools` 的等价物）。
///
/// 2026-09-19 刀 2：从 `run_feedback_round` 尾部搬出（逐字搬运）。**不再递归**——
/// 收集到的工具调用交由调用方（`run_agent_loop` 的单循环）作为下一轮迭代的输入，
/// 这正是「消除互递归」的落点。
///
/// 2026-09-19 刀 3b/3c：内部实现由 `send_chat_request` + 本模块的
/// `consume_feedback_stream`（已删除）改为共享的 `ai_chat::stream::model_step`
/// （反馈参数组）。**本函数保留为薄包装**：它的存在让循环体不必直接构造那一组参数。
///
/// 错误语义不变：`model_step` 的 `Err` 向上抛，由调用方**降级为「文本记空、结束循环」**
/// （Y12：不中断回合），而不是把回合判失败。
/// 反馈轮的 `model_step` 参数 —— **生产与 golden 测试的单一真相源**。
///
/// ⚠️ **本函数存在的理由（踩过的坑）**：golden 测试必须跑**与生产完全相同**的参数组，
/// 否则它验证的是一个生产上不存在的配置。刀 4 翻转 `cancel_order` 时，生产改了、
/// 测试助手 `fb_run_new` 里那份**硬编码副本没改**，于是 `test_feedback_golden_07`
/// 报出与生产相反的形态（`cancelled=false`）——**测试在测一个已经不存在的行为**。
/// 把参数收进本函数后，生产与测试同源，这类漂移在结构上不可能再发生。
///
/// 逐维取值（均为**反馈轮现状**；与初始侧逐维不同处见 `ModelStepParams` 各字段注释）：
/// 解析到即 emit ToolCall / `finish()` 全量无条件 emit / 传输错误保留半截文本 /
/// **取消优先**（刀 4）/ `[feedback] ` 日志前缀 / 无文本落点。
fn feedback_step_params(round: u32) -> ModelStepParams<'static> {
    ModelStepParams {
        tool_call_emit: ToolCallEmit::EmitNow,
        finish_policy: FinishPolicy::EmitAllRaw,
        transport_error: TransportErrorPolicy::KeepPartial,
        // 刀 4（P1-c）：取消优先。此前是 `ChunkFirst`（错误胜）⇒ 已取消的回合被当成功收尾。
        cancel_order: CancelOrder::CancelFirst,
        round,
        log_prefix: Some("[feedback] "),
        full_reply: None,
        partial_buf: None,
        chunk_timeout: SSE_CHUNK_TIMEOUT,
    }
}

async fn feedback_step<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    next_request: &ChatRequest,
    strategy: StepStrategy,
    cancel: &CancelToken,
    round: u32,
) -> Result<ModelStepOutcome, YeliError> {
    // 2026-09-19 刀 3b：与初始采样走**同一个** `model_step`。本侧参数 = **反馈轮现状的
    // 逐维取值**（零行为）：解析到即 emit ToolCall / `finish()` 全量无条件 emit /
    // 传输错误保留半截文本 / 先处理 chunk 结果再查取消 / `[feedback] ` 日志前缀 /
    // 无文本落点（文本只经返回值交给调用方）。
    //
    // `original_request` 形参已去除：旧实现单独传它只为取 `request_id`（emit 信封与
    // registry 用），而 `build_feedback_request` 是 `original_request.clone()` 之后
    // **只改 `round`/`tools`/`messages`** ⇒ `next_request.request_id` 逐字节相同
    // （锚：`test_build_feedback_request_preserves_request_id`）。
    //
    // P1-2 语义保留：`model_step` 内部走共享 `send_chat_request`（含反馈轮原先缺失的
    // 状态码检查）；发送失败经 `log_prefix` 记 `[feedback] <code>: <msg>`。
    model_step(
        app,
        next_request,
        feedback_step_params(round),
        cancel,
        strategy,
    )
    .await
}

/// Y13b：回合级连续工具失败计数（跨反馈轮累计）。
/// 此前 3 连败只统计「同一批次（一次 LLM 响应的多个 tool_calls）」内的连续 dispatch 失败；
/// 跨反馈轮的连续失败（如 python 不存在反复重试）每次清零、永不触发汇报。
/// 本注册表按 request_id 维度累计：dispatch 失败 +1、任一工具成功清零；
/// 达到 TOOL_ERROR_REPORT_THRESHOLD 时 dispatch 失败返回的错误文本附带「停止重试并向用户说明」，
/// LLM 在反馈轮收到提示后主动开口汇报。回合结束由 TurnExecutor 清理（read_clear 幂等）。
/// 工具失败计数键（turn_id + session_id），防止跨会话污染
#[derive(Hash, Eq, PartialEq, Clone)]
struct FailureCountKey {
    turn_id: String,
    session_id: String,
}

impl FailureCountKey {
    fn new(turn_id: &str, session_id: &str) -> Self {
        Self {
            turn_id: turn_id.to_string(),
            session_id: session_id.to_string(),
        }
    }
}

/// 工具连续失败计数（按 (turn_id, session_id) 键控，防止跨会话污染）。
static TOOL_FAILURE_COUNTS: std::sync::LazyLock<std::sync::Mutex<HashMap<FailureCountKey, u32>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// 记录一次工具执行结果对连续失败计数的影响。返回 (当前连续失败数, 是否达到阈值)。
fn track_tool_failure(turn_id: &str, session_id: &str, failed: bool) -> (u32, bool) {
    let key = FailureCountKey::new(turn_id, session_id);
    let mut map = TOOL_FAILURE_COUNTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if failed {
        let n = map.entry(key).or_insert(0);
        *n = n.saturating_add(1);
        (*n, *n >= TOOL_ERROR_REPORT_THRESHOLD)
    } else {
        map.remove(&key);
        (0, false)
    }
}

/// 回合结束清理连续失败计数（TurnExecutor 在回合收尾调用）。
pub(crate) fn clear_tool_failure_count(turn_id: &str, session_id: &str) {
    let key = FailureCountKey::new(turn_id, session_id);
    if let Ok(mut map) = TOOL_FAILURE_COUNTS.lock() {
        map.remove(&key);
    }
}

/// doom-loop 签名计数（request_id → sig → (tool_name, 累计次数)）。
/// 与 TOOL_FAILURE_COUNTS 同生命周期：TurnExecutor 回合收尾统一清理。
type DoomSigCounts = HashMap<String, HashMap<String, (String, u32)>>;
static DOOM_CALL_COUNTS: std::sync::LazyLock<std::sync::Mutex<DoomSigCounts>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// 工具参数规范化（用于签名比较，不改变执行参数）：JSON 解析成功 → 重序列化
///（serde_json 默认 BTreeMap，键序无关——`{"a":1,"b":2}` 与 `{"b":2,"a":1}` 同签名），
/// 解析失败 → 原始串（保守：仅去重字节级相同的）。
fn canonical_args(args: &str) -> String {
    match serde_json::from_str::<Value>(args) {
        Ok(v) => v.to_string(),
        Err(_) => args.to_string(),
    }
}

/// 从命令行里取程序名（D2 观测用）：**先剥引号段**（路径常带空格）→ 取路径末段 →
/// **先小写再去 `.exe`**（剥离大小写敏感，否则 `FOO.EXE` 与 `foo` 会裂成两个 target）
/// → 识别不出返回 `None`（不返回空串，否则 key 会塌缩成 `bash|`）。
///
/// **通用启动器排除表（D2 裁定 R1-1）**：这些程序名不承载"目标"语义，若计入则
/// `shell` 的惯用写法 `cd x && …` 会恒得 target=`cd`、`npx/uvx/node/python` 会把互不相关的
/// 任务全部塌缩成同一 target → **在按批计数之后依然产生假增益**。故它们返回 `None`
/// （该调用不进入 target 账本）。⚠️ 已知偏差：名单内程序的重复调用**测不到**（是"测不到"，
/// 不是"测到没有"）。
fn program_name(cmd: &str) -> Option<String> {
    const GENERIC_LAUNCHERS: &[&str] = &[
        "cd",
        "npx",
        "uvx",
        "node",
        "python",
        "python3",
        "py",
        "powershell",
        "pwsh",
        "cmd",
        "bash",
        "sh",
        "env",
        "sudo",
        "time",
        "nohup",
        "start",
    ];
    let s = cmd.trim_start();
    let first = if let Some(rest) = s.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else if let Some(rest) = s.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or("")
    } else {
        s.split_whitespace().next().unwrap_or("")
    };
    let base = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let lower = base.trim().to_ascii_lowercase();
    let base = lower.strip_suffix(".exe").unwrap_or(&lower);
    if base.is_empty() || GENERIC_LAUNCHERS.contains(&base) {
        None
    } else {
        Some(base.to_string())
    }
}

/// **D2 观测**：抽出"这次操作作用在哪些目标上"（0..n 个）。
///
/// 与 `canonical_args` 有意不同：**识别不出就返回空**（不 fallback 到原始串）——
/// target 是"能认出来才记"的观测维度。
///
/// **为什么返回 `Vec` 而不是拼一个复合串**：拼串（`排序后 join(",")`）有两个真问题——
/// ① 分隔符碰撞（逗号在 Windows 路径与 URL query 里合法）；② 长度失控（`copy_files`
/// 可带几百个 item）。返回集合后**每个目标各计一次**，"同一组目标不同顺序"天然同结果，
/// 信息不丢、也没有排序这个环节。
///
/// ⚠️ `apply_patch` **有意不映射**（需解析 diff 才能得到多文件目标）——这意味着若 D2 的
/// 收益主要来自多文件改写，本轮观测测不到（已知盲区）。
fn canonical_targets(tool: &str, args: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(args) else {
        return Vec::new(); // 非法 JSON → 空（不 panic）
    };
    let field = |k: &str| -> Option<String> {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let one = |o: Option<String>| -> Vec<String> { o.into_iter().collect() };
    match tool {
        "read" | "write" | "edit" | "delete_file" | "list_files" | "glob" | "grep" => {
            one(field("path"))
        }
        "bash" | "shell" => one(field("command").and_then(|c| program_name(&c))),
        "webfetch" => one(field("url")),
        "websearch" => one(field("query")),
        "task_get" | "task_output" | "task_stop" | "task_update" => one(field("task_id")),
        // `task_create`（新建，无 id）/ `task_list`（列举，无目标）**有意不映射**
        "task_wait" => {
            let mut ids: Vec<String> = v
                .get("task_ids")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            ids.sort();
            ids.dedup();
            ids
        }
        // `source ∪ target`（D2 裁定 R2-2）：`move=true` 时被销毁的正是 source，
        // "反复动同一个 source"是合法的循环信号；路径不产生启动器那种碰撞，零风险。
        "copy_files" => {
            let mut targets: Vec<String> = v
                .get("items")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .flat_map(|it| [it.get("source"), it.get("target")])
                        .filter_map(|x| x.and_then(|s| s.as_str()))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            targets.sort();
            targets.dedup();
            targets
        }
        _ => Vec::new(),
    }
}

/// target 账本条目。
///
/// `legacy_max` = **本 target 名下**出现过的 legacy 签名计数的最大值。
/// ⚠️ 不能按工具名前缀匹配（D-a 修复）：`sig.starts_with("{name}:")` 匹配的是**同工具下的
/// 任一签名**——当同一回合同工具有 ≥2 个 target、其中任一触发 legacy 时，另一个 target 的
/// 跨越会被误判为"重叠" → `gains` 被低估 → `E_only/E` 偏小 → 判据 1/4 可能给出假"不做"。
struct TargetEntry {
    tool: String,
    count: u32,
    legacy_max: u32,
}

/// `(tool, target)` 计数账本（D2 观测专用，request_id → key → 条目）。
/// 与 `DOOM_CALL_COUNTS` **同生命周期**：`clear_doom_call_counts` 同点清理（不新增未清理的 map）。
type DoomTargetCounts = HashMap<String, HashMap<String, TargetEntry>>;
static DOOM_TARGET_COUNTS: std::sync::LazyLock<std::sync::Mutex<DoomTargetCounts>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// 回合观测汇总（D2 观测专用）：`crossings` = target 键跨过阈值的次数，
/// `gains` = 其中 legacy 未达阈值（= 改键能多抓到）的次数。
#[derive(Default, Clone, Copy)]
struct TargetObsSummary {
    crossings: u32,
    gains: u32,
}
static DOOM_TARGET_SUMMARY: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, TargetObsSummary>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// **D2 观测（零功能行为 + 新增观测日志）**：并列累计 `(tool, target)`，返回观测行。
///
/// **不参与任何判定**——legacy 签名仍由 `record_doom_signatures` 驱动；本函数只回答
/// 「若把 doom 键换成 target 键，会不会多抓到、多抓到多少」。
///
/// 三条量纲/口径规则（否则数据会系统性高估 D2）：
/// 1. **按批计数**：批内先对 `(tool, target)` 去重 → 每批每 target 最多 +1。legacy 也是
///    批内去重后每批 +1；若按调用计数，同一响应里对同一文件的多个不同参数调用会让
///    target 第一批就跨阈值——那是**正常的多操作**，不是循环（会假性抬高收益）。
/// 2. **所有跨越事件都记一行**（不只"legacy 未达"的那些），行内带 `legacy_n` →
///    分子分母同源，跨回合/跨工具的比例可直接从日志算。
/// 3. **判定字段前置**（`emit_log` 经 `sanitize_log_message` 截断 200 字符；长路径/长 query
///    会把末尾字段切掉）。
///
/// 调用方顺序必须是 `record_doom_signatures` **之后**——legacy 计数快照需含本批。
/// ⚠️ 不得在持有互斥锁期间 emit（本函数只返回行，emit 由调用方在锁外做）。
fn observe_doom_targets(request_id: &str, unique_calls: &[(&str, &str, &str)]) -> Vec<String> {
    if request_id.is_empty() {
        return Vec::new(); // 与 doom 一致：无 request_id 不跟踪
    }
    // legacy 计数快照：独立加锁并立即释放（与下面的锁不重叠 → 无锁序/死锁面）
    let legacy_counts: HashMap<String, u32> = {
        let map = DOOM_CALL_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
        map.get(request_id)
            .map(|per| per.iter().map(|(k, (_, c))| (k.clone(), *c)).collect())
            .unwrap_or_default()
    };

    // 批内先对 (tool, target) 去重 → 每批每 target 最多 +1（与 legacy 的量纲对齐）
    let mut batch: Vec<(&str, String)> = Vec::new();
    // 本批各 (tool, target) **名下**的 legacy 签名（用于按 target 判"是否已报警"，见 D-a）
    let mut sigs_of: HashMap<(&str, String), Vec<String>> = HashMap::new();
    for &(_, name, args) in unique_calls {
        for t in canonical_targets(name, args) {
            let sig = format!("{}:{}", name, canonical_args(args));
            sigs_of.entry((name, t.clone())).or_default().push(sig);
            batch.push((name, t));
        }
    }
    batch.sort();
    batch.dedup();

    let mut lines = Vec::new();
    let mut map = DOOM_TARGET_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
    let per_req = map.entry(request_id.to_string()).or_default();
    let mut summary = TargetObsSummary::default();
    for (name, target) in &batch {
        let key = format!("{}|{}", name, target);
        // 本批该 target 名下签名的 legacy 计数最大值（**按 target**，不按工具名前缀）
        let legacy_now = sigs_of
            .get(&(*name, target.clone()))
            .map(|v| {
                v.iter()
                    .filter_map(|s| legacy_counts.get(s))
                    .copied()
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        let entry = per_req.entry(key).or_insert(TargetEntry {
            tool: name.to_string(),
            count: 0,
            legacy_max: 0,
        });
        entry.count += 1;
        entry.legacy_max = entry.legacy_max.max(legacy_now);
        if entry.count == DOOM_REPEAT_THRESHOLD {
            // legacy 侧：target 键把 sig 键**包住**（本 target 的计数 ≥ 其任一 sig 计数），
            // 故"多抓到"与否只需看此刻**该 target 名下**是否已有签名达阈值
            // （legacy 已达 → 现状也会报警 = 重叠，非增益）。
            let legacy_reached = entry.legacy_max >= DOOM_REPEAT_THRESHOLD;
            summary.crossings += 1;
            if !legacy_reached {
                summary.gains += 1;
            }
            lines.push(format!(
                "D2OBS req={request_id} tool={} n={} legacy_reached={} target={target}",
                entry.tool, entry.count, legacy_reached
            ));
        }
    }
    drop(map); // 显式释放（emit 由调用方在锁外做）
               // ⚠️ **只在真的有跨越事件时才建/更新汇总条目**——否则每回合都会留下 `crossings=0`
               // 的条目，回合末就会多刷一行无意义日志（且违背 turn.rs 处"无观测不记"的约定）。
    if summary.crossings > 0 {
        let mut sm = DOOM_TARGET_SUMMARY
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let acc = sm.entry(request_id.to_string()).or_default();
        acc.crossings += summary.crossings;
        acc.gains += summary.gains;
    }
    lines
}

/// 回合末取观测汇总行（D2 观测）：由 `runtime/turn.rs` 在 `clear_doom_call_counts` **之前**
/// 调用（那里有 `app` 可 emit；clear 之后数据已清）。无观测数据 → `None`。
pub(crate) fn take_doom_target_summary(request_id: &str) -> Option<String> {
    let mut sm = DOOM_TARGET_SUMMARY
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let s = sm.remove(request_id)?;
    Some(format!(
        "D2OBS-SUMMARY req={request_id} crossings={} gains={}",
        s.crossings, s.gains
    ))
}

/// 观测账本当前条目数（**仅供测试**断言"清理同点生效"——行为断言做不到这件事）。
#[cfg(test)]
fn doom_target_debug_len(request_id: &str) -> usize {
    DOOM_TARGET_COUNTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(request_id)
        .map(|m| m.len())
        .unwrap_or(0)
}

/// 记录本批唯一调用的签名并检测跨轮重复（doom-loop）。
/// 同一签名累计 ≥ DOOM_REPEAT_THRESHOLD 次 → 返回警告文本（注入反馈轮最后一条
/// 工具结果，让模型改换方法或向用户说明困难），否则返回 None。
fn record_doom_signatures(request_id: &str, unique_calls: &[(&str, &str, &str)]) -> Option<String> {
    if request_id.is_empty() {
        return None; // 无 request_id 的调用（旧测试路径）不跟踪
    }
    let mut map = DOOM_CALL_COUNTS.lock().unwrap_or_else(|e| e.into_inner());
    let per_req = map.entry(request_id.to_string()).or_default();
    let mut note: Option<String> = None;
    for &(_, name, args) in unique_calls {
        let sig = format!("{}:{}", name, canonical_args(args));
        let entry = per_req.entry(sig).or_insert((name.to_string(), 0));
        entry.1 += 1;
        if entry.1 >= DOOM_REPEAT_THRESHOLD && note.is_none() {
            note = Some(format!(
                "\n\n【系统提示】检测到工具「{}」以完全相同的参数重复调用了 {} 次——继续重复同样的调用不会产生新结果。请改用其他方法推进任务，或直接向用户说明遇到的困难。",
                entry.0, entry.1
            ));
        }
    }
    note
}

/// 回合结束清理 doom-loop 签名计数（TurnExecutor 收尾调用，与 clear_tool_failure_count 同点）。
/// D2 观测的 target 账本在此**同点清理**（不得新增未清理的 map → 防内存增长）。
pub(crate) fn clear_doom_call_counts(request_id: &str) {
    if let Ok(mut map) = DOOM_CALL_COUNTS.lock() {
        map.remove(request_id);
    }
    if let Ok(mut map) = DOOM_TARGET_COUNTS.lock() {
        map.remove(request_id);
    }
    if let Ok(mut map) = DOOM_TARGET_SUMMARY.lock() {
        map.remove(request_id);
    }
}

/// Anima memory recall via five-dimensional hybrid scoring (semantic + retention + importance + recency + mood).
/// Runs DB reads and embedding in spawn_blocking; returns serialized RecalledMemory results.
/// v2.0 §17.1: subject 为本回合记忆作用域（ChatRequest.subject，空串按 owner）——
/// 跨主体私事在装载侧（recall::scope_to_subject）与打分侧（recall）双层拦下。
pub(crate) async fn execute_anima_memory_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    subject: &str,
) -> Result<String, String> {
    use serde_json::Value;

    let input: Value = serde_json::from_str(args).unwrap_or(serde_json::json!({"query": args}));
    let query = input["query"].as_str().unwrap_or(args).to_string();
    // limit 只取原始值：缺省值与上限（`anima.recall.toolMaxTopK`）由
    // RecallQuery::for_agent_tool 统一夹取，避免此处成为第二处硬编码。
    let limit = input["limit"].as_u64().map(|v| v as usize);
    let Some(state) = app.try_state::<crate::anima::commands::AnimaState>() else {
        crate::emit_log(app, "warn", "Anima", "AnimaState 不可用，记忆工具降级");
        return Err("记忆系统未初始化".into());
    };
    let recall_ctx = crate::anima::retrieval::RecallCtx {
        conn: state.conn.clone(),
        embedder: state.embedder.clone(),
        mood: state.mood.clone(),
        ann: state.ann.clone(),
    };
    let app_inner = app.clone();
    // v2.0 §17.1 主体分区：空串在召回入口内统一转 "owner"
    let subject_owned = if subject.is_empty() {
        "owner".to_string()
    } else {
        subject.to_string()
    };

    // 召回参数在调用点解析一次后穿透进纯函数（纯函数不读 ConfigManager，
    // 对齐 relations / immune 的既有约定）。
    let recall_cfg = crate::anima::retrieval::RecallConfig::resolve(app);
    // 统一召回升堂（docs/记忆召回路径统一设计.md）：候选集 → 硬过滤 → 五维打分+MMR →
    // 副作用（reinforce / ann 回写 / mood 批量一条 / 联想边 / 星图激活）
    // 全部在 retrieval::retrieve 内，三条召回路径共享同一实现。
    let q = crate::anima::retrieval::RecallQuery::for_agent_tool(
        query,
        subject_owned,
        limit,
        &recall_cfg,
    );

    let json = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let outcome = crate::anima::retrieval::retrieve(&app_inner, recall_ctx, q)?;
        let results: Vec<Value> = outcome
            .items
            .iter()
            .map(|r| {
                serde_json::json!({
                    "id": r.memory.id,
                    "content": r.memory.content,
                    "memory_type": r.memory.memory_type.as_str(),
                    "relevance": r.relevance,
                    "retention": r.retention,
                    "final_score": r.final_score,
                    "feeling": r.feeling,
                })
            })
            .collect();
        serde_json::to_string(&serde_json::json!({
            "results": results,
            "count": results.len()
        }))
        .map_err(|e| format!("serialize: {}", e))
    })
    .await
    .map_err(|e| format!("spawn_blocking: {}", e))??;

    // v1.3 星图激活扩散已由 retrieval::retrieve 统一发出（三路一致），此处不再重复 emit。
    Ok(json)
}

/// `history` 工具真实现（2026-09-23 改造）：检索**全量对话记录**。
///
/// 定位（与 `memory` 工具的分工，见 `harness_prompt.rs` 的三层查找顺序）：
///   - `history` = `chat_history` 逐字原文（**跨会话、不去重、不摘要**）；
///   - `memory`  = anima 语义蒸馏记忆（去重/合并，是"语义召回专用"）。
///
/// 实现走 [`crate::chat_index`]：FTS5（trigram，BM25 排序）+ ≤2 字 LIKE 兜底
/// 合并；索引不可用时自动降级为纯 LIKE —— **工具永不失能**。
/// 纯 SQL 检索，不占召回疲劳（不动 anima 状态，无 billing）。
pub(crate) async fn execute_anima_history_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    session_id: &str,
) -> Result<String, String> {
    use crate::chat_index::{self, SessionScope};

    let query = chat_index::ChatQuery::from_tool_args(args, session_id);
    if query.text.is_empty() {
        return Err("query 不能为空（history 按关键词检索）；想看最近聊了什么，直接看你上下文里已有的消息，不要调本工具".into());
    }

    let scope = query.scope.clone();
    let text = query.text.clone();
    let narrowed = !matches!(scope, SessionScope::All);

    let hits = chat_index::search_chat_history(app, query.clone()).await;

    // 范围被收窄（current / 前缀）却 0 命中时，主动探测全量有多少条 —— 把
    // "三层查找顺序"从提示词里的建议变成工具层面的引导，避免模型一次空手
    // 而归就下"查不到"的结论。
    let total_elsewhere = if hits.is_empty() && narrowed {
        chat_index::count_matches_across_all_sessions(app, query).await
    } else {
        None
    };

    Ok(chat_index::format_hits(
        &hits,
        &scope,
        &text,
        session_id,
        total_elsewhere,
    ))
}

// MCP 连接改为持久保活（修 cua 等有状态 server 跨调用会话丢失）——
// `mcp_cache_key` / `enumerate_mcp_tools` / `run_mcp_tool` 迁入
// `runtime::mcp_connection`，原址 re-export 保持调用点不变。
pub use crate::runtime::mcp_connection::{enumerate_mcp_tools, mcp_cache_key, run_mcp_tool};

/// MCP 工具按 server 映射危险等级（stream.rs 注入段缺失时 Confirm 兜底，fail-closed）。
/// 缺省（未配置 `mcp.configs[].danger`）为 Safe —— serde default 落在 McpConfig 上；
/// 本函数只负责「已知 server → 配置值 / 未知 server → Confirm」的映射语义。
pub fn mcp_danger_level(configs: &[McpConfig], server_name: &str) -> DangerLevel {
    configs
        .iter()
        .find(|c| c.name == server_name)
        .map(|c| c.danger.clone())
        .unwrap_or(DangerLevel::Confirm)
}

// enumerate_mcp_tools / read_mcp_line / extract_mcp_content / run_mcp_tool
// 已迁入 runtime::mcp_connection（原址 re-export 见上方 mcp_cache_key 旁）。

/// ToolRouter Mcp 路由直连执行: server 已知（路由表登记时的 mcp_server_name），
/// 免 execute_mcp_via_internal_command 的名称反查缓存步骤；工具名仍兼容
/// "mcp:server:tool" 冒号前缀格式（strip 逻辑与旧路径一致）。
async fn execute_mcp_routed<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    server: &str,
    name: &str,
    args: &str,
    request: &ChatRequest,
) -> Result<String, String> {
    let configs: Vec<McpConfig> = match app.try_state::<ConfigManager<R>>() {
        Some(manager) => manager.get("mcp.configs").unwrap_or_default(),
        None => Vec::new(),
    };
    let plain_name = name.rsplit(':').next().unwrap_or(name);
    run_mcp_tool(
        app,
        &configs,
        plain_name,
        args,
        &request.workspace_path,
        Some(server),
    )
    .await
}

async fn execute_mcp_via_internal_command<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    name: &str,
    args: &str,
    request: &ChatRequest,
) -> Result<String, String> {
    // B4: ConfigManager 未初始化 → 空配置兜底（后续 run_mcp_tool 报"找不到工具"）
    let configs: Vec<McpConfig> = match app.try_state::<ConfigManager<R>>() {
        Some(manager) => manager.get("mcp.configs").unwrap_or_default(),
        None => {
            emit_log(
                app,
                "warn",
                "MCP",
                &format!(
                    "配置存储不可用（ConfigManager 初始化失败），工具 '{}' 无法加载 MCP 配置",
                    name
                ),
            );
            Vec::new()
        }
    };

    // Strip prefixes: "mcp:server:tool" or "server:tool" → "tool"
    let plain_name = name.rsplit(':').next().unwrap_or(name);

    // P0-2：复用 30s TTL 枚举缓存反查工具所属 server——命中则跳过重新 tools/list，
    // 只对该 server 做 initialize → tools/call（此前每次调用完整握手 + 重新 list）。
    // 缓存 miss / 工具不在缓存 → 走原全握手路径兜底。
    let preknown_server: Option<String> =
        app.try_state::<crate::config::McpToolCache>()
            .and_then(|cache| {
                let key = mcp_cache_key(&request.workspace_path, &configs);
                cache.get(&key).and_then(|json| {
                    serde_json::from_str::<Vec<Value>>(&json)
                        .ok()
                        .and_then(|tools| {
                            tools.iter().find_map(|t| {
                                let tname = t["function"]["name"].as_str().unwrap_or_default();
                                if tname == plain_name || tname == name {
                                    t["mcp_server_name"].as_str().map(String::from)
                                } else {
                                    None
                                }
                            })
                        })
                })
            });

    match preknown_server {
        Some(server) => {
            run_mcp_tool(
                app,
                &configs,
                plain_name,
                args,
                &request.workspace_path,
                Some(&server),
            )
            .await
        }
        None => {
            run_mcp_tool(
                app,
                &configs,
                plain_name,
                args,
                &request.workspace_path,
                None,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod tool_contract;
    // budget 熔断契约（2026-11-02 搬出为独立文件：agent_loop.rs 已顶 file-size 棘轮
    // 基线，接线需要腾行数；含原 `build_feedback_request` 两测试 + budget 新增测试）
    mod budget_fuse;
    // ⚠️ 只在测试里用（生产唯一调用者是 `model_step`，见其文档）——**必须** import 在测试模块内，
    // 放顶层会让 lib target 报 `unused import`（零警告门会红）。
    use crate::ai_chat::stream::model_step_with_response;
    // 同理：生产侧已不再 emit 情绪触发事件（那是流消费层的职责，随 `consume_feedback_stream`
    // 删除而移出本模块）；反馈侧探针要监听它，故只在这里 import。
    use crate::events::EVENT_EMOTION_TRIGGER;
    // 同理：`Duration` 现在只有测试在用（生产侧的 30s 超时随 `consume_feedback_stream`
    // 一起搬进了 `stream.rs::model_step`），放顶层会让 lib target 报 unused import。
    use tokio::time::Duration;

    /// 可靠的生产段切片 —— **必须**切在「`#[cfg(test)]` 之后第一个非空行以 `mod ` 开头」处。
    ///
    /// ⚠️ **本项目此前普遍写 `src.split("#[cfg(test)]").next()`，那个切法在
    /// `agent_loop.rs` / `stream.rs` 上是错的**：`#[cfg(test)]` 首次出现的位置修饰的是
    /// **函数**而不是测试模块——
    /// - `agent_loop.rs`：首次出现在 `doom_target_debug_len`（`#[cfg(test)] fn`），测试模块
    ///   远在其后。用错切法只剩前半段，**中间 10 个生产项全部不可见**：
    ///   `record_doom_signatures` / `clear_doom_call_counts` /
    ///   `execute_anima_memory_tool` / `execute_anima_history_tool` /
    ///   `extract_mcp_content` / `execute_mcp_routed` / `execute_mcp_via_internal_command` 等。
    /// - `stream.rs`：首次修饰 `parse_response_stream`，于是 `send_chat_request` /
    ///   `stream_response_with_emit` / `model_step` **全在被切掉的那一段里**。
    ///
    /// ⇒ 用错切法写的锚，**无论被扫的符号出现在哪都会绿**，等于**假锚**。
    /// 写新锚一律用本函数；`test_prod_src_actually_truncates` 守着它本身不退化成假锚。
    fn prod_src(src: &'static str) -> &'static str {
        const MARK: &str = "#[cfg(test)]";
        let mut from = 0usize;
        while let Some(rel) = src[from..].find(MARK) {
            let pos = from + rel;
            let after = &src[pos + MARK.len()..];
            let next = after
                .split('\n')
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            if next.trim_start().starts_with("mod ") {
                return &src[..pos];
            }
            from = pos + MARK.len();
        }
        // 没有测试模块 ⇒ 整文件即生产段
        src
    }

    /// `prod_src` 的**反向自检**：它必须真的既"切得掉测试模块"又"切得进被隐藏的生产项"。
    /// 缺了这条，`prod_src` 自己就可能变成一个永远绿的假锚——那比原来更糟（多一层假信心）。
    #[test]
    fn test_prod_src_actually_truncates() {
        let full = include_str!("agent_loop.rs");
        let own = prod_src(full);
        assert!(
            own.len() < full.len(),
            "prod_src 未切掉测试模块 ⇒ 切分逻辑失效（锚会把测试里的字面量一并扫进去）"
        );
        // 这几个生产项**必须**落在切片内——旧切法恰好把它们切掉了
        for sym in [
            "record_doom_signatures",
            "execute_anima_memory_tool",
            "extract_mcp_content",
        ] {
            assert!(
                own.contains(sym),
                "prod_src 切片未覆盖生产项 '{sym}' —— 切分点退化了，依赖它的锚全会变假"
            );
        }
        // 测试模块的独有内容不得在切片内（否则会被自己的字面量误伤）
        assert!(
            !own.contains("fn test_prod_src_actually_truncates"),
            "prod_src 把测试模块也包进来了"
        );
        // 对 stream.rs 同样验一次（那条链的判据①锚依赖它）
        let stream_full = include_str!("../ai_chat/stream.rs");
        let stream_prod = prod_src(stream_full);
        assert!(
            stream_prod.len() < stream_full.len(),
            "prod_src 对 stream.rs 未切掉测试模块"
        );
        assert!(
            stream_prod.contains("pub(crate) async fn model_step"),
            "prod_src 对 stream.rs 的切片必须覆盖 model_step —— 否则判据①锚是假的"
        );
    }

    /// P1-a 回归锚（2026-09-17，用户决策 (a)：接受修复）：**回合级注入必须只调用一次，
    /// 且必须在 retry 循环之外**。
    ///
    /// 为什么用源码自扫描而不是行为测试：要驱动「静默回合 + retryable 错误 + 重试」需要
    /// 假的 provider 接缝（当前没有），而这条不变式的破坏方式恰恰是「有人在意料之外的
    /// 地方又加了一次调用」——那种情况下 `cargo test` 全绿、记忆强化与心境扰动被静默放大
    /// 2~4 倍，且偏向负面（mood 负面偏差 α=0.25 > 0.15）。自扫描能立刻拦下。
    /// 同型先例：`tools/tool_sweep.rs` 的 `sweep_list_entries_are_actually_driven`。
    #[test]
    fn test_turn_context_injected_once_outside_retry_loop() {
        const CALL: &str = "prepare_turn_context(&app, &mut request).await";
        // ⚠️ 自扫描必须只扫**生产代码**：`include_str!` 会把本测试模块一并读入，
        // 而 CALL 这个字面量本身就在测试源码里 —— 不过滤就会匹配到自己（本测试首跑即踩）。
        let prod = prod_src;
        // ① 本模块（run_turn_body）内不得再有注入调用——它在每个采样调用上跑一次，
        //    静默回合的重试会重复注入。
        let own = prod(include_str!("agent_loop.rs"));
        let own_calls = own.matches(CALL).count();
        assert_eq!(
            own_calls, 0,
            "agent_loop.rs 内不得调用 {CALL}（应在 run_chat_stream_with_retry 内、retry 循环之外）"
        );
        // ② turn.rs 内（即 retry 包装层）恰有一处注入调用。
        let turn = prod(include_str!("turn.rs"));
        assert_eq!(
            turn.matches(CALL).count(),
            1,
            "turn.rs 内应恰有一处注入调用（run_chat_stream_with_retry、retry 循环之外）"
        );
        // ③ 上面那处必须出现在 retry 循环之前（`while let Err(e) = &result`）。
        let call_at = turn.find(CALL).expect("已断言存在");
        let loop_at = turn
            .find("while let Err(e) = &result")
            .expect("retry 循环应存在");
        assert!(
            call_at < loop_at,
            "注入必须在 retry 循环**之前**——否则每次重试都会重复注入"
        );
    }

    // ══════════════════════════════════════════════════════════════════════════
    // 反馈侧探针设施（刀 3b 建立，刀 3c 沿用）
    //
    // **为什么这一组必须在 agent_loop.rs 而不是 stream.rs**：`stream.rs` 的
    // `test_model_step_probe_*` 只覆盖**初始侧**（它们的"旧实现"半边是同文件的
    // `stream_response_with_emit`（3c 已删））。反馈侧的差分**曾经**需要一个本模块的私有 fn
    // `consume_feedback_stream` 作对照 —— 它已于刀 3c 删除，那组差分也已转为
    // 下方的 **golden 契约**（见 `FB_GOLDEN_*`）。
    //
    // **为什么这组防护不能省**：**默认测试集里没有任何存量测试直接调用**
    // `feedback_step`（已 grep 核实：仅生产引用）⇒ 反馈路径的行为漂移
    // **不会被任何存量测试拦住**。这组 golden 是唯一防线，不是锦上添花。
    //
    // 覆盖的差异维：② 传输错误（`KeepPartial`）③ 取消 vs 错误顺序（`ChunkFirst`）
    // ④ ToolCall 即时 emit（`EmitNow`）⑤ `finish()` 全量无条件 emit（`EmitAllRaw`）
    // ⑥ 无文本落点；①（取消出口）两侧一致，消费者只返标记、事件由调用方 emit。
    // ══════════════════════════════════════════════════════════════════════════

    /// 反馈侧探针装配：mock app + `TurnPartsRegistry` + `EVENT_STREAM` / `EVENT_EMOTION_TRIGGER` 收集。
    /// ⚠️ `app.listen` 的 listener 随 **app** 存活（`EventId` 丢弃不注销），故只要 `_app` 在即可。
    struct FbProbe {
        _app: tauri::App<tauri::test::MockRuntime>,
        handle: tauri::AppHandle<tauri::test::MockRuntime>,
        registry: crate::session_loop::types::TurnPartsRegistry,
        events: Arc<Mutex<Vec<(String, String)>>>,
        _guard: crate::config::TestStoreGuard,
    }

    fn fb_probe() -> FbProbe {
        use tauri::Listener;
        let (app, handle, guard) = mock_app();
        let registry = crate::session_loop::types::TurnPartsRegistry::default();
        handle.manage(registry.clone());
        let events: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        for (kind, ev) in [("stream", EVENT_STREAM), ("emotion", EVENT_EMOTION_TRIGGER)] {
            let sink = events.clone();
            app.listen(ev, move |e| {
                if let Ok(mut g) = sink.lock() {
                    g.push((kind.to_string(), e.payload().to_string()));
                }
            });
        }
        FbProbe {
            _app: app,
            handle,
            registry,
            events,
            _guard: guard,
        }
    }

    /// 归一化观测：两侧必须逐字段相同
    #[derive(Debug, PartialEq)]
    struct FbObs {
        /// `EVENT_STREAM` 的原始 payload 序列（逐字节）
        stream: Vec<String>,
        /// `EVENT_EMOTION_TRIGGER` 的原始 payload 序列
        emotion: Vec<String>,
        text: String,
        tool_calls: Vec<String>,
        cancelled: bool,
        early_exit: bool,
        /// `TurnPartsRegistry` 快照（文本长度 / reasoning / 工具标记五元组）
        parts: Option<String>,
        err: Option<String>,
    }

    fn fb_parts_snap(
        reg: &crate::session_loop::types::TurnPartsRegistry,
        rid: &str,
    ) -> Option<String> {
        reg.read_clear(rid).map(|p| {
            let marks: Vec<String> = p
                .marks
                .iter()
                .map(|m| format!("{}|{}|{}|{}|{:?}", m.id, m.name, m.args, m.offset, m.status))
                .collect();
            format!(
                "text_len={} reasoning={:?} marks=[{}]",
                p.text_len,
                p.reasoning
                    .iter()
                    .map(|r| r.text.as_str())
                    .collect::<String>(),
                marks.join(";")
            )
        })
    }

    fn fb_collect(
        probe: &FbProbe,
        rid: &str,
        text: String,
        tcs: Vec<YeliStreamEvent>,
        cancelled: bool,
        early_exit: bool,
        err: Option<String>,
    ) -> FbObs {
        let mut g = probe.events.lock().expect("fb events lock");
        let evs = std::mem::take(&mut *g);
        drop(g);
        FbObs {
            stream: evs
                .iter()
                .filter(|(k, _)| k == "stream")
                .map(|(_, p)| p.clone())
                .collect(),
            emotion: evs
                .iter()
                .filter(|(k, _)| k == "emotion")
                .map(|(_, p)| p.clone())
                .collect(),
            text,
            tool_calls: tcs
                .iter()
                .map(|e| serde_json::to_string(e).unwrap_or_default())
                .collect(),
            cancelled,
            early_exit,
            parts: fb_parts_snap(&probe.registry, rid),
            err,
        }
    }

    /// 新实现（反馈参数组）跑一次。用 `model_step_with_response` 以注入内存响应
    /// （`model_step` 会真的发 HTTP；发送失败路径由 `test_model_step_feedback_send_failure_log` 覆盖）
    async fn fb_run_new(
        probe: &FbProbe,
        request: &ChatRequest,
        response: reqwest::Response,
        cancel: &CancelToken,
        round: u32,
    ) -> FbObs {
        match model_step_with_response::<tauri::test::MockRuntime>(
            &probe.handle,
            request,
            response,
            // ⚠️ 与生产**同源**（`feedback_step` 也用它）。曾因这里留了一份硬编码副本，
            // 刀 4 翻转生产参数后测试仍在跑旧配置 ⇒ 测的是一个不存在的行为。
            feedback_step_params(round),
            cancel,
            StepStrategy::OpenAI,
        )
        .await
        {
            Ok(o) => fb_collect(
                probe,
                &request.request_id,
                o.text,
                o.tool_calls,
                o.cancelled,
                o.early_exit,
                None,
            ),
            Err(e) => fb_collect(
                probe,
                &request.request_id,
                String::new(),
                Vec::new(),
                false,
                false,
                Some(format!("{:?}: {}", e.code, e.message)),
            ),
        }
    }

    /// （原 `fb_assert_eventful`「样本非空」守卫已删除：它防的是"两边都是空"的**差分**假绿，
    /// 而刀 3c 改 golden 后，8 条里有 6 条的 golden 本身就是**非空事件序列**——空跑会直接
    /// 与 golden 不符而红，守卫的职责被 golden 吸收了。取消类样本（05/07）的 golden 就是
    /// 空序列 + `cancelled`/`early_exit` 标志位，也由逐字节比对覆盖。）

    // ── 本地内存响应构造（与 `stream.rs` 测试模块的 `make_response` / `wrap_body` 同构；
    //    测试模块之间私有不可复用，故本地实现，仅测试用）──

    fn fb_static_response(body: &str) -> reqwest::Response {
        let http_res = http::Response::builder()
            .status(200)
            .header("Content-Type", "text/event-stream")
            .header("Content-Length", body.len())
            .body(reqwest::Body::from(body.to_owned()))
            .expect("build fb static response");
        reqwest::Response::from(http_res)
    }

    fn fb_wrap_body<S>(stream: S) -> reqwest::Response
    where
        S: futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static,
    {
        let http_res = http::Response::builder()
            .status(200)
            .header("Content-Type", "text/event-stream")
            .body(reqwest::Body::wrap_stream(stream))
            .expect("build fb streamed response");
        reqwest::Response::from(http_res)
    }

    /// 先吐 `head` 再吐一个 body 错误 → 触发维 ②（chunk 错误）
    fn fb_error_response(head: &str) -> reqwest::Response {
        fb_wrap_body(futures_util::stream::iter(vec![
            Ok(head.as_bytes().to_vec()),
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "fb probe: body aborted",
            )),
        ]))
    }

    /// **首项即错误**的响应 —— 维 ③（取消 vs chunk 错误顺序）的**真判别样本**。
    ///
    /// ⚠️ 为什么不能用「先吐 head 再错误」：那样首块是**正常** chunk，`CancelFirst` 与
    /// `ChunkFirst` 都会在读完首块后撞上取消检查并返回 `cancelled=true` ⇒ 两种顺序
    /// **给出相同答案，区分不出来**（第一版样本就是这么写错的，被本测试自己抓住）。
    /// 只有当「chunk 结果」与「取消探测」落在**同一次迭代**时顺序才有意义。
    fn fb_error_first_response() -> reqwest::Response {
        fb_wrap_body(futures_util::stream::iter(vec![Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "fb probe: aborted before any chunk",
        ))]))
    }

    /// 先吐 `head` 再**永久 pending** → 触发维 ②（chunk 超时；用缩短的 `chunk_timeout`）
    fn fb_hanging_response(head: &str) -> reqwest::Response {
        fb_wrap_body(
            futures_util::stream::iter(vec![Ok(head.as_bytes().to_vec())]).chain(
                futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>(),
            ),
        )
    }

    const FB_PLAIN: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\"，世界\"}}]}\n\n\
data: {\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}}\n\n\
data: [DONE]\n";

    /// 流中 ToolCall（维 ④：`EmitNow` 应即时 emit；`CollectOnly` 不会）
    const FB_MIDSTREAM_TC: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"查询中\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_fb1\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\"\"}}]}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\": \\\"NYC\\\"}\"}}]}}]}\n\n\
data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
data: [DONE]\n";

    /// 仅由 `finish()` 补出的 ToolCall（参数未闭合）——维 ⑤ 四件事一起的判据
    const FB_FINISH_ONLY_TC: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"执行\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_fb2\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\": \\\"NYC\\\"\"}}]}}]}\n\n\
data: [DONE]\n";

    /// `[emotion:x]` 标签被 chunk 边界切开
    const FB_EMOTION_SPLIT: &str =
        "data: {\"choices\":[{\"delta\":{\"content\":\"好耶[emo\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\"tion:happy]！\"}}]}\n\n\
data: [DONE]\n";

    // ══════════════════════════════════════════════════════════════════════════
    // 反馈侧 **golden 契约**（刀 3c：旧 `consume_feedback_stream` 已删除）
    //
    // ⚠️ **这些 golden 的权威性从哪来**（关键，勿误解为"新实现自己跑啥就冻啥"）：
    // 刀 3b 期间存在过一组**差分测试**（`test_feedback_diff_01..08`），把
    // 旧 `consume_feedback_stream` 与新 `model_step`（反馈参数组）在**同一批输入上
    // 逐字段比对**并全部通过 —— 即"新实现 ≡ 旧实现"已被证明。本组 golden 是在
    // **删除旧实现之前**、由那次等价性背书的实际输出抓取（`zz_capture_golden` 打印）后
    // 逐字节冻结的。
    //
    // 旧的差分测试已随旧实现一并删除，但**漂移防护没有消失**：它从"对比旧实现"
    // 转成了"对比冻结契约"。**不要**把断言改写成"含某事件就算过"——那会把防护换成摆设
    // （本项目已出过一次假锚教训，见 `prod_src` 的文档）。
    // ══════════════════════════════════════════════════════════════════════════

    /// 纯文本：`TextStart → 2×TextDelta → Usage → TextEnd`
    const FB_GOLDEN_PLAIN: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"你好"} ~ {"request_id":"","type":"TextDelta","content":"，世界"} ~ {"request_id":"","type":"Usage","input_tokens":3,"output_tokens":4,"reasoning_tokens":null,"cache_read_tokens":null,"cache_write_tokens":null} ~ {"request_id":"","type":"TextEnd"}] emotion=[] text="你好，世界" tcs=[] cancelled=false early_exit=false parts=Some("text_len=15 reasoning=\"\" marks=[]") err=None"#;

    /// 流中 ToolCall：维 ④`EmitNow` —— ToolCall **即时**出现在事件流里（`CollectOnly` 不会）
    const FB_GOLDEN_MIDSTREAM_TC: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"查询中"} ~ {"request_id":"","type":"ToolInputStart","tool_call_id":"call_fb1","name":"get_weather"} ~ {"request_id":"","type":"ToolInputDelta","tool_call_id":"call_fb1","delta":"{\"city\""} ~ {"request_id":"","type":"TextEnd"} ~ {"request_id":"","type":"ToolInputDelta","tool_call_id":"call_fb1","delta":": \"NYC\"}"} ~ {"request_id":"","type":"ToolCall","tool_call_id":"call_fb1","name":"get_weather","args":"{\"city\": \"NYC\"}"}] emotion=[] text="查询中" tcs=[{"type":"ToolCall","tool_call_id":"call_fb1","name":"get_weather","args":"{\"city\": \"NYC\"}"}] cancelled=false early_exit=false parts=Some("text_len=9 reasoning=\"\" marks=[call_fb1|get_weather|{\"city\": \"NYC\"}|9|\"running\"]") err=None"#;

    /// 仅 `finish()` 补出的 ToolCall：维 ⑤`EmitAllRaw` 的**四件事一起**判据——
    /// 事件流里**有** ToolCall，但 `tcs`（收集表）**为空**、`marks`（落库标记）**为空**
    /// （旧实现在 `finish()` 段不收集、不 mark_tool）。参数**未闭合**（`{"city": "NYC"`）。
    const FB_GOLDEN_FINISH_ONLY_TC: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"执行"} ~ {"request_id":"","type":"ToolInputStart","tool_call_id":"call_fb2","name":"get_weather"} ~ {"request_id":"","type":"ToolInputDelta","tool_call_id":"call_fb2","delta":"{\"city\": \"NYC\""} ~ {"request_id":"","type":"TextEnd"} ~ {"request_id":"","type":"ToolCall","tool_call_id":"call_fb2","name":"get_weather","args":"{\"city\": \"NYC\""}] emotion=[] text="执行" tcs=[] cancelled=false early_exit=false parts=Some("text_len=6 reasoning=\"\" marks=[]") err=None"#;

    /// `[emotion:happy]` 跨 chunk 切开 → 缓冲到闭合才剥离，且**另发** `EVENT_EMOTION_TRIGGER`
    const FB_GOLDEN_EMOTION_SPLIT: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"好耶"} ~ {"request_id":"","type":"Emotion","emotion":"happy","intensity":1.0} ~ {"request_id":"","type":"TextDelta","content":"！"} ~ {"request_id":"","type":"TextEnd"}] emotion=["happy"] text="好耶！" tcs=[] cancelled=false early_exit=false parts=Some("text_len=9 reasoning=\"\" marks=[]") err=None"#;

    /// 读首块前已取消：`ChunkFirst` 下消费者**零事件**（差异维 ①：取消事件由调用方 emit）
    const FB_GOLDEN_CANCEL_FIRST: &str =
        r#"stream=[] emotion=[] text="" tcs=[] cancelled=true early_exit=true parts=None err=None"#;

    /// chunk 错误 → `KeepPartial`：**不是 Err**，保留半截文本；无取消时 `cancelled=false`
    const FB_GOLDEN_CHUNK_ERROR: &str = r#"stream=[{"request_id":"","type":"TextStart"} ~ {"request_id":"","type":"TextDelta","content":"半截"}] emotion=[] text="半截" tcs=[] cancelled=false early_exit=true parts=Some("text_len=6 reasoning=\"\" marks=[]") err=None"#;

    /// **刀 4 判据（P1-c 翻转后）**：取消与流错误落在**同一次迭代**（响应首项即错误）时，
    /// **取消优先** ⇒ `cancelled=true` + 零事件。
    ///
    /// 翻转前的值是 `cancelled=false early_exit=true`（错误出口胜）——那会让调用方
    /// `run_agent_loop` 走 `speaking + Finish("stop")`，把**已取消的回合当成功收尾并落库**。
    /// 本 goldens 逐字节写死，正是防它被改回去。
    const FB_GOLDEN_CANCEL_BEATS_ERROR: &str =
        r#"stream=[] emotion=[] text="" tcs=[] cancelled=true early_exit=true parts=None err=None"#;

    /// 表驱动 golden 比对：`fb_run_new`（反馈参数组）+ 整条签名逐字节相等。
    ///
    /// ⚠️ **每个测试只装配一个 probe**：`mock_app()` 内部取 `TEST_STORE_LOCK`（**非重入**
    /// `std::sync::Mutex`）——一个测试里调两次 `mock_app()` 会**同线程自死锁**（实测：四个
    /// 样本全部挂到 60s+ 无输出）。复用同一 probe 是安全的：`fb_collect` 的 `read_clear`
    /// 会摘掉 registry 条目、`std::mem::take` 会清空事件槽 ⇒ 各次运行互不污染。
    async fn fb_golden_case(what: &str, expect: &str, body: &'static str, cancel_first: bool) {
        let probe = fb_probe();
        let request = make_request(vec![tool_def("get_weather", DangerLevel::Safe)]);
        let c = CancelToken::new();
        if cancel_first {
            c.cancel();
        }
        let obs = fb_run_new(&probe, &request, fb_static_response(body), &c, 1).await;
        assert_eq!(
            fb_signature(&obs),
            expect,
            "{what}: 反馈路径行为相对冻结契约发生漂移（逐字节比对）"
        );
    }

    #[tokio::test]
    async fn test_feedback_golden_01_plain_text() {
        fb_golden_case("反馈-纯文本", FB_GOLDEN_PLAIN, FB_PLAIN, false).await;
    }

    #[tokio::test]
    async fn test_feedback_golden_02_midstream_toolcall() {
        fb_golden_case(
            "反馈-流中 ToolCall",
            FB_GOLDEN_MIDSTREAM_TC,
            FB_MIDSTREAM_TC,
            false,
        )
        .await;
    }

    #[tokio::test]
    async fn test_feedback_golden_03_finish_only_toolcall() {
        fb_golden_case(
            "反馈-finish 补漏 ToolCall",
            FB_GOLDEN_FINISH_ONLY_TC,
            FB_FINISH_ONLY_TC,
            false,
        )
        .await;
    }

    #[tokio::test]
    async fn test_feedback_golden_04_emotion_split_across_chunks() {
        fb_golden_case(
            "反馈-情绪标签跨 chunk",
            FB_GOLDEN_EMOTION_SPLIT,
            FB_EMOTION_SPLIT,
            false,
        )
        .await;
    }

    #[tokio::test]
    async fn test_feedback_golden_05_cancel_before_first_chunk() {
        fb_golden_case(
            "反馈-读首块前已取消",
            FB_GOLDEN_CANCEL_FIRST,
            FB_PLAIN,
            true,
        )
        .await;
    }

    /// 维 ②：chunk 错误 → `KeepPartial` ⇒ **不是 `Err`**，保留半截文本。
    #[tokio::test]
    async fn test_feedback_golden_06_chunk_error_keeps_partial() {
        let request = make_request(vec![tool_def("get_weather", DangerLevel::Safe)]);
        let head = "data: {\"choices\":[{\"delta\":{\"content\":\"半截\"}}]}\n\n";
        let probe = fb_probe();
        let c = CancelToken::new();
        let obs = fb_run_new(&probe, &request, fb_error_response(head), &c, 1).await;
        assert_eq!(
            fb_signature(&obs),
            FB_GOLDEN_CHUNK_ERROR,
            "反馈-chunk 错误：相对冻结契约发生漂移"
        );
        // 两条语义断言（golden 之外，直接说明"为什么是这个值"）
        assert!(
            obs.err.is_none(),
            "KeepPartial：不得返回 Err（否则上层会丢弃已 emit 的半截文本）"
        );
        assert_eq!(obs.text, "半截", "必须保留已生成的部分文本");
        assert!(!obs.cancelled, "未取消 ⇒ 不得判为取消");
    }

    /// 维 ③ 的**真**判别样本：取消与流错误落在**同一次迭代**（响应首项即错误）。
    /// 反馈侧 `ChunkFirst` ⇒ 错误出口胜（`cancelled=false`）。
    ///
    /// 这条把 `ChunkFirst` 的语义钉死，也是**刀 4 的翻转判据**：刀 4 要做的正是让这一格
    /// 变成"取消胜"（对齐初始侧 `CancelFirst`）。翻转时本条断言会红——那是**有意的**
    /// 行为变更，必须先经签字再改断言（见验收标准文档 §2 #3 与 §4）。
    /// 维 ③ 的**真**判别样本（**刀 4 判据**）：取消与流错误落在**同一次迭代**。
    ///
    /// 响应首项即错误 → 这是唯一能让两种 `CancelOrder` 给出不同答案的构造。
    /// 翻转后（`CancelFirst`）取消优先 ⇒ `cancelled=true`、零事件。
    #[tokio::test]
    async fn test_feedback_golden_07_cancel_beats_chunk_error() {
        let request = make_request(vec![tool_def("get_weather", DangerLevel::Safe)]);
        let probe = fb_probe();
        let c = CancelToken::new();
        c.cancel();
        let obs = fb_run_new(&probe, &request, fb_error_first_response(), &c, 1).await;
        assert_eq!(
            fb_signature(&obs),
            FB_GOLDEN_CANCEL_BEATS_ERROR,
            "反馈-取消与错误同次迭代：相对冻结契约发生漂移"
        );
        assert!(
            obs.early_exit,
            "该样本必须真的走到早退出口（否则断言的是空形态）"
        );
        assert!(
            obs.cancelled,
            "刀 4：取消必须优先于流错误 —— 否则调用方会把**已取消的回合按成功收尾并落库**\
             （`Finish(\"stop\")` + speaking），与 `run_agent_loop` 取消段自述的修复意图相反"
        );
    }

    /// 刀 4 的**参数一致性锚**：初始采样与反馈轮必须用**同一种** `CancelOrder`。
    ///
    /// 刀 4 之前两侧分叉（初始 `CancelFirst` / 反馈 `ChunkFirst`），后果是"取消 + 流错误
    /// 同次迭代"这一格在两侧给出**相反**答案，而反馈侧那一答案会让已取消的回合被当成功。
    /// 统一后这条分叉不应再出现：本锚扫生产段，断言 `ChunkFirst` **零出现**——
    /// 谁再把它写回任一侧，本锚即红（这正是"防止静默回退"的落点，因为该分叉的
    /// 错误答案在单侧测试里看起来完全正常）。
    #[test]
    fn test_both_paths_use_cancel_first() {
        let prod = prod_src(include_str!("agent_loop.rs"));
        assert_eq!(
            prod.matches("CancelOrder::ChunkFirst").count(),
            0,
            "生产段不得再出现 `CancelOrder::ChunkFirst` —— 两侧都必须 `CancelFirst`\
             （刀 4：取消优先；ChunkFirst 会让「取消+流错误同次迭代」那一格\
             把已取消的回合当成功收尾）"
        );
        assert_eq!(
            prod.matches("CancelOrder::CancelFirst").count(),
            2,
            "应是**恰 2 处** `CancelFirst`：初始采样（`run_agent_loop`）+ 反馈轮（`feedback_step`）\
             ——少一处说明有一条路径没有显式声明顺序"
        );
    }

    /// 维 ②：chunk **超时**（`KeepPartial`）。用极短 `chunk_timeout` 让样本在秒级内结束。
    ///
    /// 期望签名与 06（chunk 错误）**相同**——超时与错误的可观测形态一致，两例覆盖的是
    /// **不同分支**（`timeout` 分支 vs `chunk_result` 的 Err 分支）。旧实现硬编码 30s，
    /// 故本样本无法做 30s 差分；等价性由刀 3b 期差分（06）与
    /// `stream.rs::test_model_step_probe_05b_chunk_timeout_matches_legacy_30s`（初始侧真 30s，
    /// 跑在 tokio 的虚拟时钟上，**不是** `#[ignore]`）共同背书。
    #[tokio::test]
    async fn test_feedback_golden_08_chunk_timeout_keeps_partial() {
        let request = make_request(vec![tool_def("get_weather", DangerLevel::Safe)]);
        let head = "data: {\"choices\":[{\"delta\":{\"content\":\"半截\"}}]}\n\n";
        let probe = fb_probe();
        let c = CancelToken::new();
        let obs = model_step_with_response::<tauri::test::MockRuntime>(
            &probe.handle,
            &request,
            fb_hanging_response(head),
            {
                // 与生产同源（见 `fb_run_new` 的说明）；只把超时改短，让样本秒级结束。
                let mut p = feedback_step_params(1);
                p.chunk_timeout = std::time::Duration::from_millis(150);
                p
            },
            &c,
            StepStrategy::OpenAI,
        )
        .await
        .expect("KeepPartial：超时必须 Ok（否则上层丢弃半截文本）");
        assert_eq!(
            fb_signature(&fb_collect(
                &probe,
                &request.request_id,
                obs.text,
                obs.tool_calls,
                obs.cancelled,
                obs.early_exit,
                None
            )),
            FB_GOLDEN_CHUNK_ERROR,
            "反馈-chunk 超时：相对冻结契约发生漂移"
        );
    }

    /// 归一化签名：把 `FbObs` 压成**一行**字符串，便于逐字节冻结为 golden。
    /// 分隔符用 ` ~ `（事件载荷里不会自然出现，避免歧义）。
    fn fb_signature(o: &FbObs) -> String {
        format!(
            "stream=[{}] emotion=[{}] text={:?} tcs=[{}] cancelled={} early_exit={} parts={:?} err={:?}",
            o.stream.join(" ~ "),
            o.emotion.join(" ~ "),
            o.text,
            o.tool_calls.join(" ~ "),
            o.cancelled,
            o.early_exit,
            o.parts,
            o.err
        )
    }

    /// ⚠️ **golden 抓取脚本已删除**（它是一次性工具，跑完即弃）。
    /// 需要重抓时的做法：临时恢复它、跑
    /// `cargo test -p yeli-core zz_capture_golden -- --nocapture --test-threads=1`，
    /// 把 8 条签名粘回上面的 `FB_GOLDEN_*` 常量——**但那只在旧实现还在时才有权威性**。
    /// 旧实现已于刀 3c 删除 ⇒ 现在重抓 = 把"当前行为"当成"正确行为"，**不可接受**。
    /// goldens 的权威来源见本段开头的说明。

    /// 维 ⑩：反馈侧发送失败必须记 `[feedback] ` 前缀日志；初始侧不记。
    /// （`feedback_step` 的旧形态已随刀 3b 去掉 `original_request` 形参而改变，
    /// 无法再对旧实现做差分 —— 故此处断言**参数控制**：同一路径换 `log_prefix` 才决定记不记。）
    #[tokio::test]
    async fn test_model_step_feedback_send_failure_log() {
        use tauri::Listener;
        let (app, handle, _guard) = mock_app();
        let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = logs.clone();
        app.listen(crate::events::EVENT_BROADCAST_LOG, move |e| {
            if let Ok(mut g) = sink.lock() {
                g.push(e.payload().to_string());
            }
        });

        // mock 环境下没有可用 provider 配置 ⇒ send_chat_request 必然失败（不触网）
        let request = make_request(vec![]);
        let cancel = CancelToken::new();
        let res = model_step::<tauri::test::MockRuntime>(
            &handle,
            &request,
            ModelStepParams {
                tool_call_emit: ToolCallEmit::EmitNow,
                finish_policy: FinishPolicy::EmitAllRaw,
                transport_error: TransportErrorPolicy::KeepPartial,
                cancel_order: CancelOrder::ChunkFirst,
                round: 1,
                log_prefix: Some("[feedback] "),
                full_reply: None,
                partial_buf: None,
                chunk_timeout: SSE_CHUNK_TIMEOUT,
            },
            &cancel,
            StepStrategy::OpenAI,
        )
        .await;
        assert!(res.is_err(), "无 provider 配置时发送必须失败");
        let g = logs.lock().expect("logs lock");
        assert!(
            g.iter().any(|l| l.contains("[feedback] ")),
            "反馈侧发送失败必须带 `[feedback] ` 前缀留痕（差异维 ⑩）；实收: {g:?}"
        );
    }

    /// 刀 2 锚②（**R1 回退判据**）：链② **只投喂首批** errors。
    ///
    /// naive 单循环会把每一批 errors 都喂进 `failure_chain` → `GoalStep → Err` 的触发条件
    /// 被静默**放宽**（更多"假失败"打断自主执行），而现有测试**不会红**。
    /// 本锚钉死「赋值恰一次 + 在 `first_iteration` 守卫内 + 判定仍在循环结束后恰一次」。
    #[test]
    fn test_single_loop_records_only_first_batch_errors() {
        let prod = prod_src(include_str!("agent_loop.rs"));
        const ASSIGN: &str = "first_batch_tool_errors = tool_errors;";
        assert_eq!(
            prod.matches(ASSIGN).count(),
            1,
            "只应有一处把 tool_errors 交给链②——每批都投喂会静默放宽 GoalStep 失败判定"
        );
        let assign_at = prod.find(ASSIGN).expect("已断言存在");
        let guard_at = prod.find("if first_iteration {").expect("首轮守卫应存在");
        assert!(
            guard_at < assign_at,
            "赋值必须在 `if first_iteration` 守卫内"
        );
        assert_eq!(
            prod.matches("failure_chain.record(").count(),
            1,
            "链② 判定在循环结束后恰一次（勿改成每轮判定）"
        );
        let record_at = prod.find("failure_chain.record(").unwrap();
        let loop_at = prod.find("    loop {").expect("单循环应存在");
        assert!(
            loop_at < record_at,
            "链② 判定必须在单循环**之后**（与原实现同一判定时机）"
        );
    }

    /// 判据⑥（设计稿 §4.7，2026-09-19 改写）：**curated 回合不得注入任何工具**。
    ///
    /// 原判据写的是「Pure 档下 `prepared.tools` 为空」，但代码里没有 `PreparedTurn`
    /// （见设计稿 1b-3 形态裁定）→ 原判据**不可满足**。等价的真实锚点是 `tools_curated`
    ///（Pure 档落法 = 前端清空 tools + `tools_curated:true`，`ai_chat/types.rs:253`）。
    ///
    /// ⚠️ **不能用行为断言**（这是硬约束，勿再尝试）：`run_turn_body` 之后必然进
    /// `send_chat_request`（需真网络）；且 `_tool_router_slot` 的 Drop 守卫在函数结束时
    /// 摘除注册表条目 → **curated 与非 curated 在测试里观测到的 `ToolRouterRegistry`
    /// 状态相同**（都为空），行为断言区分不了。故只能源码自扫描。
    #[test]
    fn test_curated_turn_injects_no_tools() {
        let prod = prod_src(include_str!("agent_loop.rs"));
        const INJECT: &str = "request.tools.extend(router.model_visible_specs());";
        assert_eq!(
            prod.matches(INJECT).count(),
            1,
            "工具注入应恰有一处（自驱动注入段）"
        );
        let inject_at = prod.find(INJECT).expect("已断言存在");
        let guard_at = prod
            .find("if request.tools_curated")
            .expect("curated 守卫应存在");
        assert!(
            guard_at < inject_at,
            "注入必须在 curated 守卫**之后**（即 else 分支内）——否则 curated 回合会被注入工具"
        );
        // 守卫与注入之间必须恰好是 `{ None } else {`：证明注入落在 else 分支而非无条件执行
        let between = &prod[guard_at..inject_at];
        assert!(
            between.contains("} else {"),
            "注入必须落在 curated 守卫的 else 分支内，实际区间：{}",
            &between[..between.len().min(200)]
        );
    }

    /// 判据③（设计稿 §4.7）：旧壳函数**不得复现**。
    ///
    /// 判据原文是 `grep -rn "run_feedback_round" src/` → 0 命中。注释里的历史性提及
    ///（"此前是 X ↔ Y 互递归"、"刀 1 从 X 抽出"）是**有价值的考古信息**，不该为凑
    /// grep 计数而删——故收紧为「不得有**定义或调用**」：带括号的 `X(` 只可能是调用，
    /// 裸名只出现在反引号包裹的叙述里。若有人把死代码加回来，本锚即红。
    #[test]
    fn test_deleted_shell_functions_have_no_def_or_call() {
        // ⚠️ 必须用 `prod_src`：旧的 `split("#[cfg(test)]").next()` 在**两个文件上都切错**，
        // 切片只剩前半段（stream.rs 更极端——只剩前 1178 行），锚会变成假绿。
        let sources: [&str; 2] = [
            prod_src(include_str!("agent_loop.rs")),
            prod_src(include_str!("../ai_chat/stream.rs")),
        ];
        for dead in ["execute_tool_loop", "run_feedback_round"] {
            for s in sources {
                assert!(
                    !s.contains(&format!("fn {dead}")),
                    "{dead} 不应再有定义（A6 已删除）"
                );
                assert!(
                    !s.contains(&format!("{dead}(")),
                    "{dead} 不应再有调用（A6 已删除；注释中的历史提及请用反引号包裹的裸名）"
                );
            }
        }
    }

    /// **判据①（设计稿 §4.7）**：`send_chat_request` 的生产调用点**收敛为 1 处**，
    /// 且该处就在 `model_step` 内 —— 这是刀 3（1b-2b）的全部意义。
    /// 收敛前是 2 处（初始采样 `run_agent_loop` + 反馈 `feedback_step`）。
    ///
    /// ⚠️ **必须用 `prod_src`**：旧切法（`split("#[cfg(test)]").next()`）在 `stream.rs` 上
    /// 只剩**前 1178 行**，而 `send_chat_request` / `stream_response_with_emit` / `model_step`
    /// **全在被切掉的那一段里** ⇒ 用旧切法写本锚，**无论有多少调用点都会绿**——
    /// 那正是本锚要防的东西，却是它自己的实现方式。已在注释里写死，勿改回。
    #[test]
    fn test_single_send_chat_request_call_site() {
        let stream_prod = prod_src(include_str!("../ai_chat/stream.rs"));
        let agent_prod = prod_src(include_str!("agent_loop.rs"));

        // 定义行是 `pub(crate) async fn send_chat_request<R…>`，不含 `send_chat_request(`
        // ⇒ 命中数即调用点数，无需特判
        let hits = stream_prod.matches("send_chat_request(").count();
        assert_eq!(
            hits, 1,
            "stream.rs 生产段应**恰有 1 处** send_chat_request 调用（在 model_step 内）；实为 {hits}"
        );
        assert_eq!(
            agent_prod.matches("send_chat_request(").count(),
            0,
            "agent_loop.rs 生产段不得再直接调用 send_chat_request（应经 model_step）——\
             刀 3 之前此处有 2 处"
        );

        // 那唯一一处必须属于 model_step：取它之前最近的函数定义名
        let at = stream_prod.find("send_chat_request(").expect("已断言存在");
        let owner = stream_prod[..at]
            .rfind("pub(crate) async fn ")
            .expect("调用点之前应有函数定义");
        let name: String = stream_prod[owner + "pub(crate) async fn ".len()..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        assert_eq!(
            name, "model_step",
            "唯一那处 send_chat_request 调用必须属于 model_step，实际属于 '{name}'"
        );
    }

    /// 刀 2 锚③（**R3 回退判据**）：`_tool_router_slot` 的 Drop 守卫必须覆盖整个循环。
    ///
    /// 守卫住在 `run_turn_body`（循环在 `run_agent_loop`）。若有人把守卫挪进更小作用域，
    /// **测试不会红**——只会表现为「工具路由失败 / MCP 工具不可见」（请求级 ToolRouter
    /// 被提前摘除 → 工具退回旧三级路由）。故用源码扫描钉住位置关系。
    #[test]
    fn test_tool_router_slot_outlives_loop() {
        let prod = prod_src(include_str!("agent_loop.rs"));
        let decl = prod.find("let _tool_router_slot").expect("Drop 守卫应存在");
        let call = prod.find("run_agent_loop(").expect("循环调用应存在");
        assert!(
            decl < call,
            "守卫必须在调用 run_agent_loop **之前**声明，否则不覆盖循环"
        );
        assert!(
            !prod[decl..call].contains("\n}\n"),
            "守卫与循环调用之间不得出现函数结束——否则守卫不覆盖循环（工具会退回旧三级路由，且测试不会红）"
        );
    }

    /// D8 现状锁定（2026-09-17）：**链② 的语义是「只累计、从不清零」**——与本仓库另一条
    /// 「连续失败」链（`track_tool_failure` 的 map，**任一工具成功即清零**）不是同一条。
    ///
    /// 为什么必须钉住：链② 驱动 `GoalStep → 回合级 Err`（决定 GoalEngine 是否判该步骤失败），
    /// 而它此前**零测试覆盖**。最危险的改法是把链① 合并进来——触发条件会从「累计 3」变成
    /// 「连续 3」，**且不会让任何测试变红**。本测试用「中间插一个空批」把语义锁死。
    #[test]
    fn test_turn_failure_chain_accumulates_without_reset() {
        let mut chain = TurnFailureChain::new();
        assert!(!chain.record(vec!["e1".into()]), "第 1 批失败不达阈值");
        assert!(!chain.record(Vec::new()), "空批（本批无失败）不得触发升级");
        assert_eq!(
            chain.errors().len(),
            1,
            "空批不得清空累计——「本批没失败」≠「失败链中断」"
        );
        assert!(!chain.record(vec!["e2".into()]), "累计 2 < 阈值 3");
        assert_eq!(
            chain.errors()[0],
            "e1",
            "既有条目必须仍在（若改成「成功即清零」，此处会丢）"
        );
        assert!(
            chain.record(vec!["e3".into()]),
            "累计 3 达阈值 → 触发模板汇报兜底与 GoalStep 升级"
        );
        assert_eq!(chain.errors().len(), 3);
        assert_eq!(
            TOOL_ERROR_REPORT_THRESHOLD, 3,
            "阈值锁定：改它必须是有意的（链② 的触发条件 = 本回合累计失败数）"
        );
    }

    // ---------- Phase 9: 工具输出模式验证 ----------

    #[test]
    fn test_validate_tool_output_bash_contract() {
        // 正常前台完成（exit_code 头 + 空 stderr）→ 无异常
        assert_eq!(
            validate_tool_output("bash", "exit_code: 0\n--- stdout ---\nok\n--- stderr ---\n"),
            None
        );
        // 转后台 → 无异常
        assert_eq!(
            validate_tool_output("bash", "已转后台\nbackground_task_id: t1"),
            None
        );
        // 缺 exit_code 前缀 → 契约破坏
        assert!(validate_tool_output("bash", "raw output without header").is_some());
        // exit_code=0 但 stderr 非空 → 告警
        let anom = validate_tool_output(
            "bash",
            "exit_code: 0\n--- stdout ---\nok\n--- stderr ---\nwarning: deprecated",
        );
        assert_eq!(anom, Some("exit_code=0 但 stderr 非空（命令有告警输出）"));
        // 非零退出码 + stderr → 工具自身错误语义（不算模式异常）
        assert_eq!(
            validate_tool_output(
                "bash",
                "exit_code: 1\n--- stdout ---\n\n--- stderr ---\nboom"
            ),
            None
        );
        // shell 工具同契约
        assert!(validate_tool_output("shell", "no header").is_some());
    }

    #[test]
    fn test_validate_tool_output_web_empty() {
        // 空输出 → 上游异常线索
        assert!(validate_tool_output("websearch", "").is_some());
        assert!(validate_tool_output("webfetch", "   \n  ").is_some());
        // 有内容 → 无异常（"无结果"文本是正常业务输出）
        assert_eq!(validate_tool_output("websearch", "无结果"), None);
        // 未定义模式的工具 → 恒无异常
        assert_eq!(validate_tool_output("read", ""), None);
        assert_eq!(validate_tool_output("grep", ""), None);
    }

    // ---------- helpers ----------

    fn make_request(tools: Vec<ToolDefinition>) -> ChatRequest {
        ChatRequest {
            session_id: "s-1".into(),
            messages: vec![],
            system_prompt: String::new(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "t".into(),
                provider: String::new(),
                base_url: "http://localhost".into(),
                model_name: "gpt-4".into(),
                api_key: "sk-x".into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools,
            workspace_path: String::new(),
            temperature: None,
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        }
    }

    fn tool_def(name: &str, level: DangerLevel) -> ToolDefinition {
        ToolDefinition {
            name: name.into(),
            description: String::new(),
            input_schema: serde_json::json!({}),
            output_schema: None,
            danger_level: level,
        }
    }

    fn mcp_cfg(name: &str, command: &str, args: Vec<String>, enabled: bool) -> McpConfig {
        McpConfig {
            name: name.into(),
            command: command.into(),
            args,
            env: None,
            enabled,
            danger: DangerLevel::Safe,
            tools: None,
        }
    }

    // ---------- mcp_danger_level (MCP 工具危险等级映射) ----------

    #[test]
    fn test_mcp_danger_level_safe_server() {
        let configs = vec![mcp_cfg("srv-a", "node", vec![], true)];
        assert_eq!(mcp_danger_level(&configs, "srv-a"), DangerLevel::Safe);
    }

    // ---------- resolve_max_parallel（dsh maxParallelToolCalls 配置解析） ----------

    #[test]
    fn test_resolve_max_parallel_default_when_unset() {
        assert_eq!(resolve_max_parallel(None), DEFAULT_MAX_PARALLEL_TOOL_CALLS);
        assert_eq!(resolve_max_parallel(None), 10); // dsh DEFAULT_MAX_PARALLEL_TOOL_CALLS 同值
    }

    #[test]
    fn test_resolve_max_parallel_clamps_out_of_range() {
        assert_eq!(resolve_max_parallel(Some(0)), MIN_MAX_PARALLEL_TOOL_CALLS);
        assert_eq!(
            resolve_max_parallel(Some(9999)),
            MAX_MAX_PARALLEL_TOOL_CALLS
        );
    }

    #[test]
    fn test_resolve_max_parallel_passes_through_valid() {
        assert_eq!(resolve_max_parallel(Some(1)), 1);
        assert_eq!(resolve_max_parallel(Some(4)), 4);
        assert_eq!(resolve_max_parallel(Some(64)), 64);
    }

    #[test]
    fn test_mcp_danger_level_confirm_server() {
        let mut cfg = mcp_cfg("srv-b", "node", vec![], true);
        cfg.danger = DangerLevel::Confirm;
        let configs = vec![cfg];
        assert_eq!(mcp_danger_level(&configs, "srv-b"), DangerLevel::Confirm);
    }

    #[test]
    fn test_mcp_danger_level_unknown_server_fail_closed() {
        let configs = vec![mcp_cfg("srv-a", "node", vec![], true)];
        assert_eq!(
            mcp_danger_level(&configs, "someone_else"),
            DangerLevel::Confirm
        );
    }

    #[test]
    fn test_mcp_danger_level_empty_configs_fail_closed() {
        assert_eq!(mcp_danger_level(&[], "srv-a"), DangerLevel::Confirm);
    }

    #[test]
    fn test_mcp_danger_level_disabled_server_still_maps() {
        // 危险等级映射只看配置存在性（enabled 过滤发生在枚举阶段）
        let configs = vec![mcp_cfg("srv-a", "node", vec![], false)];
        assert_eq!(mcp_danger_level(&configs, "srv-a"), DangerLevel::Safe);
    }

    // mcp_cache_key / enumerate_mcp_tools / run_mcp_tool / extract_mcp_content 的测试
    // 已随函数迁入 runtime::mcp_connection::tests（含新增的持久连接正确性测试）。

    #[test]
    fn test_tool_danger_level_builtin() {
        // T8: 内置原子工具注入后 tools 列表由 LLM 声明（stream.rs 注入段），
        // 前端可能漏传 danger_level（serde default=Confirm）→ 名称白名单兜底优先。
        // tools 留空以验证名称白名单独立生效（不依赖 request.tools 声明）。
        let req = make_request(vec![]);
        assert_eq!(tool_danger_level("read", &req), DangerLevel::Safe);
        assert_eq!(tool_danger_level("grep", &req), DangerLevel::Safe);
        assert_eq!(tool_danger_level("glob", &req), DangerLevel::Safe);
        assert_eq!(tool_danger_level("websearch", &req), DangerLevel::Safe);
        assert_eq!(tool_danger_level("todo", &req), DangerLevel::Safe);
        assert_eq!(tool_danger_level("plan", &req), DangerLevel::Safe);
        assert_eq!(tool_danger_level("write", &req), DangerLevel::Confirm);
        assert_eq!(tool_danger_level("edit", &req), DangerLevel::Confirm);
        assert_eq!(tool_danger_level("bash", &req), DangerLevel::Confirm);
        assert_eq!(tool_danger_level("webfetch", &req), DangerLevel::Confirm);
    }

    // ---------- 并行组分类器（2026-08-21）----------

    /// `history` 工具端到端（2026-09-23 改造为「全量对话记录」检索）：
    /// 真实 app_data_dir 里的库 → 跨会话命中、范围收窄、2 字兜底、缺 query 报错。
    #[tokio::test]
    async fn test_execute_history_tool_searches_full_archive() {
        use tauri::Manager;

        let _store_lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let s1 = format!("hist_tool_s1_{nonce}");
        let s2 = format!("hist_tool_s2_{nonce}");

        let dir = handle.path().app_data_dir().expect("app_data_dir");
        std::fs::create_dir_all(dir.join("data")).expect("data dir");
        {
            let conn =
                rusqlite::Connection::open(dir.join("data").join("yeli.db")).expect("open db");
            crate::chat_index::ensure_chat_index(&conn, false).expect("ensure index");
            for (role, content, sid) in [
                ("user", format!("我喜欢喝美式咖啡{nonce}"), s1.as_str()),
                (
                    "assistant",
                    format!("好的，记住了你的口味{nonce}"),
                    s1.as_str(),
                ),
                (
                    "user",
                    format!("别的会话里也提到美式咖啡{nonce}"),
                    s2.as_str(),
                ),
            ] {
                conn.execute(
                    "INSERT INTO chat_history (role, content, session_id, source)
                     VALUES (?1, ?2, ?3, 'local')",
                    rusqlite::params![role, content, sid],
                )
                .expect("seed");
            }
        }

        // 默认 = 跨全部会话（这正是与旧「本会话 LIKE」版的本质差别）
        let all = execute_anima_history_tool(&handle, r#"{"query":"美式咖啡"}"#, &s1)
            .await
            .expect("tool call");
        assert!(all.contains("全部会话"), "{all}");
        assert!(all.contains("命中 2 条"), "{all}");
        assert!(all.contains("[本会话]"), "同会话命中应标注: {all}");
        assert!(all.contains("美式咖啡"), "应返回命中处原文: {all}");

        // session:"current" 收窄
        let cur =
            execute_anima_history_tool(&handle, r#"{"query":"美式咖啡","session":"current"}"#, &s1)
                .await
                .expect("tool call");
        assert!(cur.contains("命中 1 条"), "{cur}");

        // 2 字中文查询走 LIKE 兜底（trigram 结构性失效的兜底锚）
        let short = execute_anima_history_tool(&handle, r#"{"query":"美式"}"#, &s1)
            .await
            .expect("tool call");
        assert!(short.contains("命中 2 条"), "双字查询必须命中: {short}");

        // 收窄范围 0 命中 → 主动提示可跨会话重试
        let narrowed_empty = execute_anima_history_tool(
            &handle,
            &format!(r#"{{"query":"美式咖啡","session":"不存在的前缀-{nonce}"}}"#),
            &s1,
        )
        .await
        .expect("tool call");
        assert!(
            narrowed_empty.contains("session:\"all\""),
            "0 命中且范围收窄时应引导放宽: {narrowed_empty}"
        );

        // 缺 query → 明确报错（不静默返回空）
        assert!(execute_anima_history_tool(&handle, r#"{}"#, &s1)
            .await
            .is_err());

        // 角色过滤生效
        let only_user =
            execute_anima_history_tool(&handle, r#"{"query":"美式咖啡","role":"user"}"#, &s1)
                .await
                .expect("tool call");
        assert!(only_user.contains("命中 2 条"), "{only_user}");
    }

    #[test]
    fn test_is_concurrency_safe_readonly_tools() {
        // 只读检索类 → 可并行
        for name in [
            "read",
            "grep",
            "glob",
            "websearch",
            "webfetch",
            "memory",
            "history",
            "task_list",
            "task_get",
            "task_output",
            "config_get",
            "bash_output",
            "bash_list",
            "read_image",
        ] {
            assert!(is_concurrency_safe(name), "{name} 应可并行");
        }
    }

    #[test]
    fn test_is_concurrency_safe_stateful_tools_excluded() {
        // 写状态/确认门/文件写/未知工具 → 一律串行（保守）
        for name in [
            "write",
            "edit",
            "bash",
            "shell",
            "shell_env",
            "bash_kill",
            "apply_patch",
            "todo",
            "plan",
            "task_create",
            "task_stop",
            "task_update",
            "task_wait",
            "ask",
            "im_send",
            "skill",
            "memory_write",
            "goal_control",
            "config_set",
            "mcp_manage",
            "skill_manage",
            "screenshot",
            "show_float",
            // MCP/插件/未知工具
            "mcp_some_tool",
            "delegate_to_opencode",
            "random_unknown",
        ] {
            assert!(!is_concurrency_safe(name), "{name} 不应并行");
        }
    }

    #[test]
    fn test_tool_danger_level_task_tools_whitelist() {
        // 2026-08-11 任务工具白名单：task_list/get/output 只读 → Safe；
        // task_create/stop/update 与 ask 保持 Confirm（ask 必须命中 dispatch 无条件门）
        let req = make_request(vec![]);
        assert_eq!(tool_danger_level("task_list", &req), DangerLevel::Safe);
        assert_eq!(tool_danger_level("task_get", &req), DangerLevel::Safe);
        assert_eq!(tool_danger_level("task_output", &req), DangerLevel::Safe);
        assert_eq!(tool_danger_level("task_create", &req), DangerLevel::Confirm);
        assert_eq!(tool_danger_level("task_stop", &req), DangerLevel::Confirm);
        assert_eq!(tool_danger_level("task_update", &req), DangerLevel::Confirm);
        assert_eq!(tool_danger_level("ask", &req), DangerLevel::Confirm);
    }

    #[test]
    fn test_danger_level_from_tools_safe() {
        let req = make_request(vec![tool_def("read_file", DangerLevel::Safe)]);
        assert_eq!(tool_danger_level("read_file", &req), DangerLevel::Safe);
    }

    #[test]
    fn test_danger_level_from_tools_confirm() {
        let req = make_request(vec![tool_def("write_file", DangerLevel::Confirm)]);
        assert_eq!(tool_danger_level("write_file", &req), DangerLevel::Confirm);
    }

    #[test]
    fn test_danger_level_from_tools_forbidden() {
        let req = make_request(vec![tool_def("rm", DangerLevel::Forbidden)]);
        assert_eq!(tool_danger_level("rm", &req), DangerLevel::Forbidden);
    }

    #[test]
    fn test_danger_level_memory_safe_when_not_in_tools() {
        let req = make_request(vec![]);
        assert_eq!(tool_danger_level("memory", &req), DangerLevel::Safe);
    }

    #[test]
    fn test_danger_level_history_safe_when_not_in_tools() {
        let req = make_request(vec![]);
        assert_eq!(tool_danger_level("history", &req), DangerLevel::Safe);
    }

    #[test]
    fn test_danger_level_delegate_confirm() {
        let req = make_request(vec![]);
        assert_eq!(
            tool_danger_level("delegate_to_codex", &req),
            DangerLevel::Confirm
        );
    }

    #[test]
    fn test_danger_level_unknown_confirm() {
        let req = make_request(vec![]);
        assert_eq!(
            tool_danger_level("totally_unknown", &req),
            DangerLevel::Confirm
        );
    }

    #[test]
    fn test_danger_level_tools_take_precedence_over_name_pattern() {
        // 名称白名单（只读检索工具）最高优先 — tools 声明了更高级别也必须 Safe，
        // 防止前端漏传 danger_level（serde default=Confirm）时记忆检索卡确认弹窗
        let req = make_request(vec![tool_def("memory", DangerLevel::Forbidden)]);
        assert_eq!(tool_danger_level("memory", &req), DangerLevel::Safe);

        // 其余工具仍以 tools 声明优先
        let req2 = make_request(vec![tool_def("delegate_to_codex", DangerLevel::Safe)]);
        assert_eq!(
            tool_danger_level("delegate_to_codex", &req2),
            DangerLevel::Safe
        );
    }

    // read_mcp_line 的测试已随函数迁入 runtime::mcp_connection::tests。

    // ---------- truncate_tool_result (R3.3.3 #36) ----------

    #[test]
    fn test_truncate_short_passthrough() {
        let s = "hello 世界";
        assert_eq!(truncate_tool_result(s), s);
    }

    #[test]
    fn test_truncate_exact_limit_passthrough() {
        let s = "x".repeat(MAX_TOOL_RESULT_BYTES);
        assert_eq!(truncate_tool_result(&s), s);
    }

    #[test]
    fn test_truncate_keeps_head_tail_and_marker() {
        let s = "x".repeat(MAX_TOOL_RESULT_BYTES + 4096);
        let out = truncate_tool_result(&s);
        assert!(
            out.len() < s.len(),
            "should shrink: {} -> {}",
            s.len(),
            out.len()
        );
        assert!(out.contains("[工具结果过长，已截断"), "marker = {}", out);
        assert!(out.starts_with("xxx"), "head preserved");
        assert!(out.ends_with("xxx"), "tail preserved");
        // 截断后长度应 ≤ 上限 + 标记长度余量
        assert!(out.len() <= MAX_TOOL_RESULT_BYTES + 128);
    }

    #[test]
    fn test_truncate_edge_empty_suffices() {
        assert_eq!(truncate_tool_result(""), "");
    }

    /// 边界安全：截断点恰好落在多字节 UTF-8 字符中间时也不该 panic / 产生坏切片
    #[test]
    fn test_truncate_utf8_boundary_safe() {
        // 每个 token 是 3 字节的中文字符，构造远超上限的串
        let ch = "中"; // 3 bytes
        let mut s = String::new();
        while s.len() <= MAX_TOOL_RESULT_BYTES * 2 {
            s.push_str(ch);
        }
        let out = truncate_tool_result(&s);
        // 无 panic 即切片安全；且恢复合法 UTF-8
        assert!(String::from_utf8(out.into_bytes()).is_ok());
    }

    #[test]
    fn test_delegation_ack_message() {
        let msg = delegation_ack_message("task-123");
        assert!(msg.contains("task-123"), "ack 必须包含 task_id");
        assert!(msg.contains("后台执行中"), "ack 必须说明后台执行");
    }

    // ---------- dispatch_tool 三路由 (R3.3.1/R3.2.3) ----------

    fn mock_app() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
        crate::config::TestStoreGuard,
    ) {
        let _store_lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(
            ConfigManager::from_app(&handle).expect("ConfigManager::from_app under mock runtime"),
        );
        // mock 的 app_data_dir 在并行测试间共享 → 清空 store 保证隔离
        use tauri_plugin_store::StoreExt;
        let store = handle.store("yeli_rust.json").expect("open store");
        store.clear();
        store.save().expect("save cleared store");
        handle.manage(crate::config::McpToolCache::new());
        // enumerate_mcp_tools/run_mcp_tool 现经 McpConnectionPool 取（或建）连接——
        // 共享夹具须注册，否则落入"连接池未初始化"分支，污染各测试的错误断言
        handle.manage(crate::runtime::mcp_connection::McpConnectionPool::new());
        handle.manage(crate::ai_chat::types::DelegationWaiters::new());
        handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
        handle.manage(crate::ai_chat::types::ImSendWaiters::new());
        handle.manage(crate::ai_chat::types::SessionGrants::new());
        handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
        // ProcessManager（P0 2026-08-22：delegate_to_* 直连 task_create 需要）
        handle.manage(crate::orchestrator::process_manager::ProcessManager::new());
        // 工具结果缓存（web 工具 dispatch 路径需要；2026-08-11 补齐）
        handle.manage(crate::ai_chat::types::ToolResultCache::new());
        (app, handle, _store_lock)
    }

    /// 开启 tools.confirmWrites 确认门（auto 模式测试用；mock store 每次新建为空）
    fn enable_confirm_writes(handle: &tauri::AppHandle<tauri::test::MockRuntime>) {
        handle
            .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
            .set("tools.confirmWrites", true)
            .unwrap();
    }

    /// 路由①：delegate_to_* → 直连 task_create（TodoStore 登记 + ProcessManager spawn）。
    /// P0（2026-08-22）：ID 断裂修复后 delegate 与 task_create 同一代码路径。
    /// 单测环境 workspace 为空（make_request workspace_path=""，mock store 无全局配置）
    /// → spawn 前置校验失败（validate_cwd 拒绝空 cwd）→ Err「委托任务启动失败」
    /// （LLM 可感知失败，不再是假 ack）+ TodoStore 登记 failed 任务 + 不发 DelegateRequest。
    /// 成功路径（ack task_id = TaskStatusEvent task_id = TodoStore id）由 E2E smoke 覆盖。
    #[tokio::test]
    async fn test_dispatch_tool_delegate_route() {
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_STREAM, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let request = make_request(vec![tool_def("delegate_to_opencode", DangerLevel::Safe)]);
        let result = dispatch_tool::<tauri::test::MockRuntime>(
            &handle,
            &request,
            "delegate_to_opencode",
            r#"{"goal":"say hello"}"#,
            "c1",
        )
        .await;

        // 空 workspace → task_create spawn 失败 → Err
        let err = result.expect_err("空 workspace 应 spawn 失败");
        assert!(err.contains("委托任务启动失败"), "err={err}");

        // 失败也登记 TodoStore（failed 状态；task_get 可查，不再凭空消失）
        let store = handle.state::<crate::ai_chat::tools::todo::TodoStore>();
        let snap = store.snapshot().await;
        assert_eq!(snap.todos.len(), 1, "应登记 1 条委托任务");
        assert_eq!(snap.todos[0].status, "failed", "失败任务应有状态");
        assert_eq!(snap.todos[0].title, "say hello");

        // 失败路径不发 DelegateRequest 事件（无假派发）
        assert!(rx.try_recv().is_err(), "失败路径不应发 DelegateRequest");
    }

    /// 路由①补充：delegate_to_* 缺 goal 参数 → 明确 Err（工具 schema 要求 goal）
    #[tokio::test]
    async fn test_dispatch_tool_delegate_missing_goal() {
        let (_app, handle, _store_lock) = mock_app();
        let request = make_request(vec![tool_def("delegate_to_opencode", DangerLevel::Safe)]);
        let result = dispatch_tool::<tauri::test::MockRuntime>(
            &handle,
            &request,
            "delegate_to_opencode",
            r#"{"task":"no goal field"}"#,
            "c1",
        )
        .await;
        let err = result.expect_err("缺 goal 应报错");
        assert!(err.contains("缺少 goal"), "err={err}");
    }

    /// 路由②：Forbidden 等级 → 拒绝执行
    #[tokio::test]
    async fn test_dispatch_tool_forbidden_route() {
        let (_app, handle, _store_lock) = mock_app();
        let request = make_request(vec![tool_def("evil_tool", DangerLevel::Forbidden)]);
        let result =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "evil_tool", "{}", "c1")
                .await;
        let err = result.expect_err("Forbidden 工具必须被拒绝");
        assert!(err.contains("禁止执行"), "错误文案错误: {err}");
    }

    /// 路由③：Confirm 等级 + tools.confirmWrites=true + 无会话 grant →
    /// request_user_approval 确认门；用户拒绝后不执行（fail-closed）
    #[tokio::test]
    async fn test_dispatch_tool_confirm_rejected() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let request = make_request(vec![tool_def("risky_tool", DangerLevel::Confirm)]);
        let runner = tokio::spawn({
            let handle = handle.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(
                    &handle,
                    &request,
                    "risky_tool",
                    "{}",
                    "c1",
                )
                .await
            }
        });

        // 等待前端收到确认请求 → 模拟用户拒绝
        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("应收到 ToolConfirmRequired 事件")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        // 普通 Confirm 工具仍可用「会话始终允许」（策略经 payload 下发，前端不硬编码）
        assert_eq!(
            parsed["sessionGrantable"].as_bool(),
            Some(true),
            "普通 Confirm 工具应可会话级 grant: {payload}"
        );
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("应含 tool_call_id")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tool_call_id, false)
            .await;

        let result = runner.await.expect("dispatch_tool task panicked");
        let err = result.expect_err("用户拒绝后必须返回 Err");
        assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
    }

    // ── 越界访问门（2026-09-18，第三层 1.6 判决 A）────────────────────────────
    // 参照实现：Codex `require_escalated` 申报＋审批 / opencode `external_directory`（默认 ask）。
    // 三家共同点：越界是**可批准**的，不是死路。

    /// 越界门**不误伤区内访问**：确认模式下读工作区内文件仍**不弹窗**。
    /// （`read` 是 Safe 级、历史上从不过确认门；本门只对越界生效——这是这条的回归锚。）
    #[tokio::test]
    async fn test_path_gate_in_workspace_no_popup() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(tmp.path().join("a.txt"), "hello").unwrap();
        let mut request = make_request(vec![tool_def("read", DangerLevel::Safe)]);
        request.workspace_path = tmp.path().to_string_lossy().to_string();

        let out = dispatch_tool::<tauri::test::MockRuntime>(
            &handle,
            &request,
            "read",
            r#"{"path":"a.txt"}"#,
            "c1",
        )
        .await
        .expect("区内读取应成功");
        assert_eq!(out, "hello");
        assert!(
            rx.try_recv().is_err(),
            "区内路径不应触发越界门弹窗（门只对越界生效）"
        );
    }

    /// auto 模式（默认）：越界**直执行** + 留痕、不弹窗——「auto = 授权自主执行」。
    /// 注意这是**有意的行为变化**（此前越界在 auto 下也是硬拒）：能力上并未新增
    /// （bash/shell 本就可越界且无门），消掉的是「确认模式 = 死路」这一不一致。
    #[tokio::test]
    async fn test_path_gate_auto_mode_allows_outside_read() {
        let (_app, handle, _store_lock) = mock_app();
        // 刻意不 enable_confirm_writes → auto
        let ws = tempfile::tempdir().expect("ws");
        let outside = tempfile::tempdir().expect("outside");
        let f = outside.path().join("o.txt");
        std::fs::write(&f, "outside-content").unwrap();

        let mut request = make_request(vec![tool_def("read", DangerLevel::Safe)]);
        request.workspace_path = ws.path().to_string_lossy().to_string();
        let args = serde_json::json!({ "path": f.to_string_lossy() }).to_string();

        let out = dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "read", &args, "c1")
            .await
            .expect("auto 模式越界读取应放行");
        assert_eq!(out, "outside-content");
    }

    /// 确认模式 + 越界读：弹**一次**窗；批准 → 读取成功；
    /// `sessionGrantable=false`（本门的批准只活到本次调用，弹窗不得给出死授权按钮）。
    #[tokio::test]
    async fn test_path_gate_confirm_approved_read() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let ws = tempfile::tempdir().expect("ws");
        let outside = tempfile::tempdir().expect("outside");
        let f = outside.path().join("o.txt");
        std::fs::write(&f, "outside-content").unwrap();

        let mut request = make_request(vec![tool_def("read", DangerLevel::Safe)]);
        request.workspace_path = ws.path().to_string_lossy().to_string();
        let args = serde_json::json!({ "path": f.to_string_lossy() }).to_string();

        let runner = tokio::spawn({
            let handle = handle.clone();
            let request = request.clone();
            let args = args.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "read", &args, "c1")
                    .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("越界读取应弹确认窗")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        assert_eq!(
            parsed["toolCallId"].as_str().map(|_| true),
            Some(true),
            "payload 应含 toolCallId: {payload}"
        );
        assert_eq!(
            parsed["sessionGrantable"].as_bool(),
            Some(false),
            "越界门不得给出「会话始终允许」（死授权）: {payload}"
        );
        // 弹窗展示的是真实的工具名与参数（用户据此才可能同意）
        assert_eq!(parsed["name"].as_str(), Some("read"));
        let tcid = parsed["toolCallId"].as_str().unwrap().to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tcid, true)
            .await;

        let out = runner
            .await
            .expect("dispatch_tool task panicked")
            .expect("批准后应读取成功");
        assert_eq!(out, "outside-content");
    }

    /// 确认模式 + 越界写：拒绝 → Err，且**文件未被创建**（fail-closed）。
    #[tokio::test]
    async fn test_path_gate_confirm_denied_write_creates_nothing() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let ws = tempfile::tempdir().expect("ws");
        let outside = tempfile::tempdir().expect("outside");
        let f = outside.path().join("evil.txt");

        let mut request = make_request(vec![tool_def("write", DangerLevel::Confirm)]);
        request.workspace_path = ws.path().to_string_lossy().to_string();
        let args =
            serde_json::json!({ "path": f.to_string_lossy(), "content": "nope" }).to_string();

        let runner = tokio::spawn({
            let handle = handle.clone();
            let request = request.clone();
            let args = args.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "write", &args, "c1")
                    .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("越界写应弹确认窗")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        let tcid = parsed["toolCallId"].as_str().unwrap().to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tcid, false)
            .await;

        let err = runner
            .await
            .expect("dispatch_tool task panicked")
            .expect_err("拒绝后必须返回 Err");
        assert!(
            err.contains("工作区之外"),
            "错误文案应说明越界被拒（且不含路径）: {err}"
        );
        assert!(
            !err.contains(&*f.to_string_lossy()),
            "错误不得泄漏路径: {err}"
        );
        assert!(!f.exists(), "拒绝后不得创建文件（fail-closed）");
    }

    /// 一次调用**只弹一次**：Confirm 级工具（`write`）越界时，越界门与工具自身的
    /// 确认门**共用同一次弹窗**（`pre_approved` 抑制第二次）——批准一次即写成功。
    #[tokio::test]
    async fn test_path_gate_shares_single_popup_with_confirm_gate() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let ws = tempfile::tempdir().expect("ws");
        let outside = tempfile::tempdir().expect("outside");
        let f = outside.path().join("ok.txt");

        let mut request = make_request(vec![tool_def("write", DangerLevel::Confirm)]);
        request.workspace_path = ws.path().to_string_lossy().to_string();
        let args = serde_json::json!({ "path": f.to_string_lossy(), "content": "hi" }).to_string();

        let runner = tokio::spawn({
            let handle = handle.clone();
            let request = request.clone();
            let args = args.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "write", &args, "c1")
                    .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("应弹确认窗")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        let tcid = parsed["toolCallId"].as_str().unwrap().to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tcid, true)
            .await;

        let out = runner
            .await
            .expect("dispatch_tool task panicked")
            .expect("批准一次即应写入成功");
        assert!(out.contains("写入成功"), "应报告写入成功: {out}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "hi");
        assert!(
            rx.try_recv().is_err(),
            "同一调用不得出现第二次弹窗（越界门与确认门共用一次批准）"
        );
    }

    /// 语义收敛（2026-09-12）：bash 的会话级 grant **不再**绕过确认门。
    /// 会话级 grant 放行的是该会话内*任意* bash 命令（比用户点那一刻宽得多），
    /// 命令类工具的唯一「不再询问」入口是逐条白名单「始终允许此命令」。
    #[tokio::test]
    async fn test_dispatch_bash_session_grant_does_not_bypass_confirm_gate() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);
        // 即便已存在覆盖 bash 的会话级 grant（"s-1" = make_request 的 session_id）
        handle
            .state::<crate::ai_chat::types::SessionGrants>()
            .add_grant("s-1", "bash")
            .await;

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
        let args = serde_json::json!({
            "command": "yeli-gate-probe --grant",
            "cwd": tmp.path(),
        })
        .to_string();
        let runner = tokio::spawn({
            let handle = handle.clone();
            let args = args.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1")
                    .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("bash 有会话 grant 也必须弹窗（会话级 grant 对 bash 无效）")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        assert_eq!(
            parsed["sessionGrantable"].as_bool(),
            Some(false),
            "bash 不得声明可会话级 grant（弹窗也不渲染该按钮）: {payload}"
        );
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("含 toolCallId")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tool_call_id, false)
            .await;
        let err = runner
            .await
            .expect("dispatch_tool task panicked")
            .expect_err("拒绝后必须 Err");
        assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
    }

    /// 路由③'：auto 模式默认（tools.confirmWrites 未配置 → false）——
    /// Confirm 级内置工具（bash 白名单程序）不经确认门直接执行
    #[tokio::test]
    async fn test_dispatch_tool_confirm_auto_mode_direct_execute() {
        let (app, handle, _store_lock) = mock_app();
        let _ = app; // 无需监听确认事件

        let tmp = tempfile::tempdir().expect("tempdir created");
        let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
        let args = serde_json::json!({
            "command": "node --version",
            "cwd": tmp.path(),
        })
        .to_string();
        let result =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
        let out = result.expect("auto 模式应直接执行 bash");
        assert!(out.contains('v'), "node --version 应输出版本, got: {out}");
    }

    // ---------- 用户命令白名单（2026-09-12） ----------

    use crate::ai_chat::tools::command_allowlist;

    /// 把内容写进本测试实例的 app_data/command_allowlist.txt（isolated_mock_context
    /// 已保证每个测试独占一个 app_data 目录）
    fn write_command_allowlist(handle: &tauri::AppHandle<tauri::test::MockRuntime>, content: &str) {
        let dir = handle.path().app_data_dir().expect("app_data_dir");
        std::fs::create_dir_all(&dir).expect("create app_data");
        std::fs::write(command_allowlist::allowlist_path(&dir), content).expect("write allowlist");
    }

    fn read_command_allowlist(handle: &tauri::AppHandle<tauri::test::MockRuntime>) -> String {
        let dir = handle.path().app_data_dir().expect("app_data_dir");
        std::fs::read_to_string(command_allowlist::allowlist_path(&dir)).unwrap_or_default()
    }

    /// 轮次上限解析：回合覆盖 > 配置 > 默认；下限钳制 1
    #[test]
    fn test_resolve_max_rounds_precedence() {
        assert_eq!(resolve_max_rounds(Some(3), Some(9)), 3, "回合覆盖优先");
        assert_eq!(resolve_max_rounds(None, Some(9)), 9, "配置值次之");
        assert_eq!(resolve_max_rounds(None, None), MAX_TOOL_ROUNDS, "回退默认");
        assert_eq!(resolve_max_rounds(None, Some(0)), 1, "下限钳制为 1");
        assert_eq!(resolve_max_rounds(Some(0), None), 1, "覆盖值同样钳制");
    }

    /// 白名单命中 → 确认模式下也不弹窗（含 `*` 通配匹配）
    #[tokio::test]
    async fn test_dispatch_bash_allowlist_hit_skips_confirm_gate() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);
        write_command_allowlist(&handle, "# 探针\nyeli-gate-probe --flag*\n");

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
        let args = serde_json::json!({
            "command": "yeli-gate-probe --flag one",
            "cwd": tmp.path(),
        })
        .to_string();
        let result =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
        // 命中白名单 → 放行。命令本身不存在（spawn 失败可接受），但绝不能是「被用户拒绝」
        if let Err(e) = &result {
            assert!(!e.contains("被用户拒绝"), "命中白名单不应走确认门: {e}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rx.try_recv().is_err(), "命中白名单不应广播确认请求");
    }

    /// 白名单未命中 + 确认模式 → 弹窗（payload 带 canonicalCommand 供「始终允许此命令」展示）
    #[tokio::test]
    async fn test_dispatch_bash_allowlist_miss_prompts_with_canonical_command() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
        let args = serde_json::json!({
            "command": "yeli-gate-probe   --x",
            "cwd": tmp.path(),
        })
        .to_string();
        let runner = tokio::spawn({
            let handle = handle.clone();
            let args = args.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1")
                    .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("未命中白名单应弹确认窗")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        assert_eq!(
            parsed["canonicalCommand"].as_str(),
            Some("yeli-gate-probe --x"),
            "payload 应带规范化命令行供弹窗展示: {payload}"
        );
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("含 toolCallId")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tool_call_id, false)
            .await;

        let err = runner
            .await
            .expect("dispatch_tool task panicked")
            .expect_err("拒绝后必须 Err");
        assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
    }

    /// 「始终允许此命令」端到端：落盘精确命令行 → 同命令再次执行不再弹窗
    #[tokio::test]
    async fn test_dispatch_bash_remember_command_persists_and_suppresses_next_prompt() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
        let args = serde_json::json!({
            "command": "yeli-gate-probe  --persist",
            "cwd": tmp.path(),
        })
        .to_string();

        // 第一次：弹窗 → 「始终允许此命令」
        let runner = tokio::spawn({
            let handle = handle.clone();
            let args = args.clone();
            let request = request.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1")
                    .await
            }
        });
        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("应弹确认窗")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("含 toolCallId")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify_with_remember(&tool_call_id, true, true)
            .await;
        let first = runner.await.expect("dispatch_tool task panicked");
        if let Err(e) = &first {
            assert!(!e.contains("被用户拒绝"), "批准后不应报拒绝: {e}");
        }

        let file = read_command_allowlist(&handle);
        assert!(
            file.contains("\nyeli-gate-probe --persist\n"),
            "应落盘规范化后的精确命令行, got: {file}"
        );

        // 第二次：同命令直接放行，不再弹窗
        let second =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
        if let Err(e) = &second {
            assert!(!e.contains("被用户拒绝"), "白名单命中不应再拒绝: {e}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rx.try_recv().is_err(), "白名单命中后不应再次广播确认请求");
    }

    /// 手改白名单立即生效（无内存缓存，决策 1）：「允许一次」后手改文件 → 不再弹窗
    #[tokio::test]
    async fn test_dispatch_bash_allowlist_hand_edit_applies_immediately() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
        let args = serde_json::json!({
            "command": "yeli-gate-probe --edit",
            "cwd": tmp.path(),
        })
        .to_string();

        // 第一次：仅「允许一次」（不落盘）
        let runner = tokio::spawn({
            let handle = handle.clone();
            let args = args.clone();
            let request = request.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1")
                    .await
            }
        });
        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("应弹确认窗")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("含 toolCallId")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tool_call_id, true)
            .await;
        let _ = runner.await.expect("dispatch_tool task panicked");
        assert!(
            !read_command_allowlist(&handle).contains("yeli-gate-probe --edit"),
            "「允许一次」不得落盘"
        );

        // 手工编辑白名单 → 立即生效
        write_command_allowlist(&handle, "yeli-gate-probe --edit\n");
        let second =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
        if let Err(e) = &second {
            assert!(!e.contains("被用户拒绝"), "手改后应命中白名单: {e}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rx.try_recv().is_err(), "手改白名单应立即生效（不再弹窗）");
    }

    /// 白名单落盘失败（这里把文件路径占成目录）→ 命令仍执行，只留 warn
    #[tokio::test]
    async fn test_dispatch_bash_remember_write_failure_still_executes() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        enable_confirm_writes(&handle);
        let dir = handle.path().app_data_dir().expect("app_data_dir");
        std::fs::create_dir_all(&dir).expect("create app_data");
        // 白名单路径被占成目录 → 读取判 Unreadable（未命中）+ 追加必失败
        std::fs::create_dir_all(command_allowlist::allowlist_path(&dir)).expect("占位目录");

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
        let args = serde_json::json!({
            "command": "yeli-gate-probe --failwrite",
            "cwd": tmp.path(),
        })
        .to_string();
        let runner = tokio::spawn({
            let handle = handle.clone();
            let args = args.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1")
                    .await
            }
        });
        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("白名单不可读应回落到确认门")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("含 toolCallId")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify_with_remember(&tool_call_id, true, true)
            .await;

        let result = runner.await.expect("dispatch_tool task panicked");
        if let Err(e) = &result {
            assert!(!e.contains("被用户拒绝"), "写盘失败不得回滚执行: {e}");
        }
        assert!(
            command_allowlist::allowlist_path(&dir).is_dir(),
            "占位目录应保持原样（未被覆盖成文件）"
        );
    }

    /// auto 模式（confirmWrites=false）+ 非内置程序 + 未入白名单：
    /// **不弹窗、直执行 + info 留痕**（用户 2026-09-12 决策，取代原 B10「auto 也弹」语义）
    #[tokio::test]
    async fn test_dispatch_bash_auto_mode_non_whitelisted_has_trace_log_no_prompt() {
        use crate::events::{EVENT_BROADCAST_LOG, EVENT_TOOL_CONFIRM_REQUIRED};
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        // 不调用 enable_confirm_writes → auto 模式

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });
        let (log_tx, mut log_rx) = tokio::sync::mpsc::channel::<String>(16);
        let _l_log = app.listen(EVENT_BROADCAST_LOG, move |ev| {
            let _ = log_tx.try_send(ev.payload().to_string());
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
        let args = serde_json::json!({
            "command": "yeli-gate-probe --trace",
            "cwd": tmp.path(),
        })
        .to_string();
        let result =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
        if let Err(e) = &result {
            assert!(!e.contains("被用户拒绝"), "auto 模式不应走确认门: {e}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rx.try_recv().is_err(), "auto 模式不应弹确认窗");

        let mut saw_trace = false;
        while let Ok(log) = log_rx.try_recv() {
            if log.contains("未入白名单命令（auto 模式直执行）") && log.contains("yeli-gate-probe")
            {
                saw_trace = true;
            }
        }
        assert!(
            saw_trace,
            "auto 模式未命中白名单必须留痕（便于事后补白名单）"
        );
    }

    /// 安全修复回归锚：ConfigManager 降级态 → 确认门必须仍然生效（fail-closed）
    /// （修复前 `.and_then(...).unwrap_or(false)` 会让整个写确认门静默消失）
    #[tokio::test]
    async fn test_dispatch_confirm_writes_degraded_fails_closed() {
        use crate::events::{EVENT_BROADCAST_LOG, EVENT_TOOL_CONFIRM_REQUIRED};
        use tauri::Listener;

        // 同 mock_app()，但不 manage ConfigManager —— 模拟 B4 降级态
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
        handle.manage(crate::ai_chat::types::SessionGrants::new());

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });
        let (log_tx, mut log_rx) = tokio::sync::mpsc::channel::<String>(16);
        let _l_log = app.listen(EVENT_BROADCAST_LOG, move |ev| {
            let _ = log_tx.try_send(ev.payload().to_string());
        });

        let request = make_request(vec![tool_def("risky_tool", DangerLevel::Confirm)]);
        let runner = tokio::spawn({
            let handle = handle.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(
                    &handle,
                    &request,
                    "risky_tool",
                    "{}",
                    "c1",
                )
                .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("降级态必须弹确认窗（fail-closed），不得静默放行")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("含 toolCallId")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tool_call_id, false)
            .await;
        let err = runner
            .await
            .expect("dispatch_tool task panicked")
            .expect_err("拒绝后必须 Err");
        assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");

        // 降级必须留痕（warn 广播）
        let mut saw_warn = false;
        while let Ok(log) = log_rx.try_recv() {
            if log.contains("tools.confirmWrites") && log.contains("fail-closed") {
                saw_warn = true;
            }
        }
        assert!(saw_warn, "降级态应广播 warn 日志说明按开启处理");
    }

    /// 真网络 e2e：dispatch websearch 两次，第二次应命中 ToolResultCache
    /// （字节一致 + hits 计数增加）。依赖外网 Exa（mcp.exa.ai）；离线环境跑不了。
    /// 有网时验证：`cargo test -p yeli web_cache -- --ignored`
    #[tokio::test]
    #[ignore = "真网络 e2e：依赖外网 Exa（mcp.exa.ai），离线环境跑不了；有网时用 `cargo test -p yeli web_cache -- --ignored`"]
    async fn test_dispatch_websearch_cache_hit_real_network() {
        let (_app, handle, _store_lock) = mock_app();
        let request = make_request(vec![tool_def("websearch", DangerLevel::Safe)]);
        let args = r#"{"query":"rust programming language","numResults":3}"#;

        let first =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "websearch", args, "c1")
                .await
                .expect("首次 websearch 应成功（真网络 Exa）");
        assert!(!first.is_empty(), "首次结果不应为空");

        let hits_before = handle
            .state::<crate::ai_chat::types::ToolResultCache>()
            .hits();
        let second =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "websearch", args, "c1")
                .await
                .expect("二次 websearch 应成功（命中缓存）");
        assert_eq!(first, second, "缓存结果必须字节一致");
        let hits_after = handle
            .state::<crate::ai_chat::types::ToolResultCache>()
            .hits();
        assert!(
            hits_after > hits_before,
            "命中计数必须增加 (before={hits_before} after={hits_after})"
        );
    }

    /// ask 无条件门：confirmWrites=false（auto 模式）也必须走 tool://confirm-required；
    /// 用户拒绝 → Err("被用户拒绝")（LLM 得知用户说不）
    #[tokio::test]
    async fn test_dispatch_ask_unconditional_gate_rejected() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        // 刻意不 enable_confirm_writes —— ask 不依赖该开关

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let request = make_request(vec![tool_def("ask", DangerLevel::Confirm)]);
        let runner = tokio::spawn({
            let handle = handle.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(
                    &handle,
                    &request,
                    "ask",
                    r#"{"question":"可以继续吗？"}"#,
                    "c1",
                )
                .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("应收到 ToolConfirmRequired 事件")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("应含 tool_call_id")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tool_call_id, false)
            .await;

        let result = runner.await.expect("dispatch_tool task panicked");
        let err = result.expect_err("ask 被拒绝后必须返回 Err");
        assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
    }

    /// ask 无条件门：用户批准 → 返回 Ok("用户已确认（肯定回答）")（走到内置 ask 执行器）
    #[tokio::test]
    async fn test_dispatch_ask_approved_returns_confirmed() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let request = make_request(vec![tool_def("ask", DangerLevel::Confirm)]);
        let runner = tokio::spawn({
            let handle = handle.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(
                    &handle,
                    &request,
                    "ask",
                    r#"{"question":"可以继续吗？"}"#,
                    "c1",
                )
                .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("应收到 ToolConfirmRequired 事件")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("应含 tool_call_id")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tool_call_id, true)
            .await;

        let result = runner.await.expect("dispatch_tool task panicked");
        let out = result.expect("ask 批准后应成功");
        assert!(out.contains("用户已确认"), "out={out}");
    }

    /// ask 结构化提问（2026-09-13）：questions[] → payload 带归一化 askForm；
    /// 用户作答（notify_full 带 answers）→ 回传「用户已回答提问」格式化文本。
    #[tokio::test]
    async fn test_dispatch_ask_form_answers_formatted() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let args = r#"{"questions":[{"question":"界面布局选哪种？","options":[{"label":"左右分栏"},{"label":"上下堆叠"}]}]}"#;
        let request = make_request(vec![tool_def("ask", DangerLevel::Confirm)]);
        let runner = tokio::spawn({
            let handle = handle.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "ask", args, "c1")
                    .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("应收到 ToolConfirmRequired 事件")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        // 表单随 payload 下发且已归一化（header 缺省截问题首段）
        let form = &parsed["askForm"];
        assert_eq!(
            form["questions"][0]["question"], "界面布局选哪种？",
            "{parsed}"
        );
        assert_eq!(
            form["questions"][0]["header"], "界面布局选哪种？",
            "{parsed}"
        );
        assert_eq!(
            form["questions"][0]["options"][0]["label"], "左右分栏",
            "{parsed}"
        );
        let tool_call_id = parsed["toolCallId"].as_str().unwrap().to_string();

        let answers = r#"{"answers":[{"question":"界面布局选哪种？","selected":["左右分栏"]}],"notes":"先做布局"}"#;
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify_full(&tool_call_id, true, false, Some(answers.to_string()))
            .await;

        let result = runner.await.expect("dispatch_tool task panicked");
        let out = result.expect("ask 表单作答后应成功");
        assert!(out.contains("用户已回答提问"), "out={out}");
        assert!(out.contains("左右分栏"), "out={out}");
        assert!(out.contains("备注：先做布局"), "out={out}");
    }

    /// ask 结构化提问：questions 结构非法 → 直接 Err 回传 LLM（**不弹窗**）
    #[tokio::test]
    async fn test_dispatch_ask_form_invalid_args_no_popup() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        // 选项不足 2 个 → 校验失败
        let args = r#"{"questions":[{"question":"q","options":[{"label":"唯一选项"}]}]}"#;
        let request = make_request(vec![tool_def("ask", DangerLevel::Confirm)]);
        let result =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "ask", args, "c1").await;
        let err = result.expect_err("非法 questions 必须报错");
        assert!(err.contains("至少需要 2 个选项"), "err={err}");
        // 不弹窗：100ms 内不应收到 confirm-required
        assert!(
            tokio::time::timeout(Duration::from_millis(100), rx.recv())
                .await
                .is_err(),
            "非法参数不应弹确认窗"
        );
    }

    /// im_send 无条件确认门：auto 模式（confirmWrites=false）也必须弹确认，
    /// 用户拒绝 → Err（以 owner 名义发 IM 消息绝不允许静默放行）
    #[tokio::test]
    async fn test_dispatch_im_send_unconditional_gate_rejected() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        // 刻意不 enable_confirm_writes —— im_send 不依赖该开关（ask 族）

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let request = make_request(vec![tool_def("im_send", DangerLevel::Confirm)]);
        let runner = tokio::spawn({
            let handle = handle.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(
                    &handle,
                    &request,
                    "im_send",
                    r#"{"channel":"qq","text":"你好"}"#,
                    "c1",
                )
                .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("auto 模式下 im_send 仍应触发确认门")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        assert_eq!(parsed["name"].as_str(), Some("im_send"));
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("应含 tool_call_id")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tool_call_id, false)
            .await;

        let result = runner.await.expect("dispatch_tool task panicked");
        let err = result.expect_err("im_send 被拒绝后必须返回 Err");
        assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
    }

    /// switch_mode 无条件确认门（2026-09-19 补缺——此前全库无此测试）。
    ///
    /// `confirm_gate_policy` 把 `switch_mode` 归入 `unconditional: true, session_grantable: false`
    /// 组（与 `ask` / `im_send` 同族）；理由写在 `tools/switch_mode.rs` 模块头——模式切换每次的
    /// 方向和理由都不同，会话级放行等于让夜璃在用户不知情时反复改自己的**权限边界**。
    ///
    /// 本测试锁三件事：
    /// ① auto 模式（`confirmWrites=false`）**不绕过**该门；
    /// ② payload 声明 `sessionGrantable: false`（弹窗不渲染「会话始终允许」按钮）；
    /// ③ **即便会话里已存在覆盖 `switch_mode` 的 grant，仍必须弹窗**——这是
    ///    「不进 `SessionGrants` 读取点」这条注释的直接行为证据。缺了 ③，
    ///    将来给 `confirm_gate_policy` 添一条 grant 通路就会静默放行模式切换，
    ///    而没有任何测试会红（`ask` / `im_send` 同理，见
    ///    `test_dispatch_bash_session_grant_does_not_bypass_confirm_gate` 的同类形态）。
    #[tokio::test]
    async fn test_dispatch_switch_mode_unconditional_gate_rejected() {
        use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        // 刻意不 enable_confirm_writes —— switch_mode 不依赖该开关（unconditional 族）
        // 刻意预置一条覆盖 switch_mode 的会话级 grant —— 它必须**无效**
        handle
            .state::<crate::ai_chat::types::SessionGrants>()
            .add_grant("s-1", "switch_mode")
            .await;

        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let request = make_request(vec![tool_def("switch_mode", DangerLevel::Confirm)]);
        let runner = tokio::spawn({
            let handle = handle.clone();
            async move {
                dispatch_tool::<tauri::test::MockRuntime>(
                    &handle,
                    &request,
                    "switch_mode",
                    r#"{"mode":"build","reason":"需要读写文件"}"#,
                    "c1",
                )
                .await
            }
        });

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("auto 模式 + 已有会话 grant 时 switch_mode 仍应弹确认门")
            .expect("channel closed");
        let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
        assert_eq!(parsed["name"].as_str(), Some("switch_mode"));
        assert_eq!(
            parsed["sessionGrantable"].as_bool(),
            Some(false),
            "switch_mode 不得声明可会话级 grant（弹窗也不渲染该按钮）: {payload}"
        );
        let tool_call_id = parsed["toolCallId"]
            .as_str()
            .expect("应含 tool_call_id")
            .to_string();
        handle
            .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
            .notify(&tool_call_id, false)
            .await;

        let result = runner.await.expect("dispatch_tool task panicked");
        let err = result.expect_err("switch_mode 被拒绝后必须返回 Err");
        assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
    }

    /// 路由④：未注册工具（无 MCP 配置）→ 明确报错，不静默
    #[tokio::test]
    async fn test_dispatch_tool_unregistered_route() {
        let (_app, handle, _store_lock) = mock_app();
        let request = make_request(vec![tool_def("unknown_tool", DangerLevel::Safe)]);
        let result = dispatch_tool::<tauri::test::MockRuntime>(
            &handle,
            &request,
            "unknown_tool",
            "{}",
            "c1",
        )
        .await;
        let err = result.expect_err("未注册工具应报错");
        assert!(err.contains("找不到"), "错误文案错误: {err}");
    }

    // ---------- Y13：dispatch 失败契约（3 连败汇报的数据源） ----------

    /// dispatch 失败 → **不中断本批**（Y12），失败文本经 `BatchOutcome.tool_errors`
    /// 上浮给调用方累计（调用方据阈值生成汇报文本）。
    ///
    /// 2026-09-19 刀 1：靶心从 `execute_tool_loop` **下沉到 `execute_tool_batch`**——
    /// 本测试断言的全部是**批内**契约（失败不中断、errors 供累计、ToolError 事件），
    /// 与轮次预算 / 反馈轮无关，故不经整个循环触发。
    #[tokio::test]
    async fn test_execute_tool_batch_returns_tool_error_on_dispatch_failure() {
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_STREAM, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let request = make_request(vec![tool_def("rm_evil", DangerLevel::Forbidden)]);
        let calls: Vec<(&str, &str, &str)> = vec![("call-1", "rm_evil", "{}")];
        let batch = execute_tool_batch::<tauri::test::MockRuntime>(
            &handle,
            &request,
            &calls,
            &CancelToken::new(),
        )
        .await;

        let err = batch
            .tool_errors
            .first()
            .expect("应携带 tool_errors 供调用方累计");
        assert!(err.contains("禁止执行"), "err={err}");
        // 前端仍收到 ToolError 事件（Y12 通知语义保留）
        let payload = rx.try_recv().expect("应收到 ToolError 事件");
        assert!(payload.contains("ToolError"), "payload={payload}");
    }

    // ---------- 未执行调用补合成结果（2026-08-22 对齐 dsh appendSkippedToolCall） ----------

    /// Y13b 三连败中断：第 4 个未执行调用应有合成 skipped 结果——
    /// assistant_msg 携带全部 tool_calls，反馈轮必须每个 id 都有配对 tool 消息（协议有效性），
    /// 且前端/registry 条目必须终态化（不再永远 running）。
    ///
    /// 2026-09-19 刀 1：靶心下沉到 `execute_tool_batch`（Y13b 是**批内**中断）。
    #[tokio::test]
    async fn test_y13b_stop_gives_skipped_calls_synthetic_results() {
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_STREAM, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        // 4 个 Forbidden 工具（未知工具 → 非并发安全 → 串行）：前 3 连败触发 Y13b，
        // 第 4 个未启动。request_id 唯一化隔离全局失败计数器（并行测试不互踩）。
        let mut request = make_request(vec![
            tool_def("rm_a", DangerLevel::Forbidden),
            tool_def("rm_b", DangerLevel::Forbidden),
            tool_def("rm_c", DangerLevel::Forbidden),
            tool_def("rm_d", DangerLevel::Forbidden),
        ]);
        request.request_id = "test-y13b-synth".into();
        let calls: Vec<(&str, &str, &str)> = vec![
            ("call-a", "rm_a", "{}"),
            ("call-b", "rm_b", "{}"),
            ("call-c", "rm_c", "{}"),
            ("call-d", "rm_d", "{}"),
        ];
        let batch = execute_tool_batch::<tauri::test::MockRuntime>(
            &handle,
            &request,
            &calls,
            &CancelToken::new(),
        )
        .await;

        let mut payloads = Vec::new();
        while let Ok(p) = rx.try_recv() {
            payloads.push(p);
        }
        // 3 个真实失败 + 1 个合成 skipped = 4 个 tool_call_id 全部终态化
        let errors = payloads.iter().filter(|p| p.contains("ToolError")).count();
        assert_eq!(errors, 4, "每个 tool_call_id 都应有终态事件: {payloads:?}");
        let skipped = payloads
            .iter()
            .filter(|p| p.contains("tool call skipped"))
            .count();
        assert_eq!(
            skipped, 1,
            "未执行的 call-d 应有 1 条合成 skipped 结果: {payloads:?}"
        );
        // 合成结果不计入 tool_errors（Y12 汇报阈值语义不变——skipped 不是 dispatch 失败）
        assert_eq!(
            batch.tool_errors.len(),
            3,
            "tool_errors 只含 3 个真实失败: {:?}",
            batch.tool_errors
        );
    }

    /// 用户取消合成结果（emit_aborted_skips）的靶心测试已随函数迁至
    /// `runtime/cancel_repair.rs`（2026-11-02 修复1，断言逐字未改）。

    // ---------- 批内去重 + doom-loop 检测（2026-08-21 调优） ----------

    /// canonical_args：JSON 键序无关（BTreeMap 重序列化），解析失败退回原始串。
    #[test]
    fn test_canonical_args_key_order_insensitive() {
        let a = canonical_args(r#"{"path":"a.txt","offset":10}"#);
        let b = canonical_args(r#"{"offset":10,"path":"a.txt"}"#);
        assert_eq!(a, b, "键序不同的等价 JSON 应产生相同签名");
        // 非 JSON 原样返回（字节级比较）
        assert_eq!(canonical_args("not json"), "not json");
        assert_eq!(canonical_args(""), "");
    }

    /// record_doom_signatures：同一签名累计第 3 次起返回警告（QwenPaw window=3），
    /// 不同签名不累计；clear 后重新计数；空 request_id 不跟踪。
    #[test]
    fn test_record_doom_signatures_threshold_and_cleanup() {
        let req_id = "doom-test-req-1";
        let calls = [("id-1", "read", r#"{"path":"a.txt"}"#)];
        assert!(
            record_doom_signatures(req_id, &calls).is_none(),
            "第 1 次不触发"
        );
        assert!(
            record_doom_signatures(req_id, &calls).is_none(),
            "第 2 次不触发"
        );
        let note = record_doom_signatures(req_id, &calls).expect("第 3 次应返回 doom 警告");
        assert!(note.contains("read"), "警告应包含工具名: {note}");
        assert!(note.contains("3"), "警告应包含次数: {note}");
        // 第 4 次仍触发（持续警告）
        assert!(record_doom_signatures(req_id, &calls).is_some());
        // 不同签名不受影响
        let other = [("id-2", "read", r#"{"path":"b.txt"}"#)];
        assert!(record_doom_signatures(req_id, &other).is_none());
        // 清理后重新计数
        clear_doom_call_counts(req_id);
        assert!(
            record_doom_signatures(req_id, &calls).is_none(),
            "清理后从零开始"
        );
        clear_doom_call_counts(req_id);
        // 空 request_id 不跟踪（旧测试路径）
        assert!(record_doom_signatures("", &calls).is_none());
    }

    /// D2 观测：`canonical_targets` 表驱动用例（含对抗输入与多目标展开）。
    #[test]
    fn test_canonical_targets_mapping() {
        let cases: &[(&str, &str, &[&str])] = &[
            ("read", r#"{"path":"src/a.rs","offset":0}"#, &["src/a.rs"]),
            ("read", r#"{"offset":0,"path":"src/a.rs"}"#, &["src/a.rs"]), // 键序无关
            ("write", r#"{"path":"a.txt","content":"x"}"#, &["a.txt"]),
            ("edit", r#"{"path":"a.txt"}"#, &["a.txt"]),
            ("delete_file", r#"{"path":"src/a.rs"}"#, &["src/a.rs"]),
            ("list_files", r#"{"path":"src"}"#, &["src"]),
            ("glob", r#"{"pattern":"**/*.rs","path":"src"}"#, &["src"]),
            ("grep", r#"{"pattern":"x","path":"src"}"#, &["src"]),
            ("bash", r#"{"command":"cargo test --lib"}"#, &["cargo"]),
            ("bash", r#"{"command":"cargo.exe test"}"#, &["cargo"]),
            // 大小写不敏感去 `.exe`（D-b 修复：`FOO.EXE` 与 `foo` 必须是同一 target）
            ("bash", r#"{"command":"FOO.EXE run"}"#, &["foo"]),
            // 通用启动器（D2 裁定 R1-1）：不承载"目标"语义 → 返空，不进账本
            ("bash", r#"{"command":"cd /d D:/x && cargo test"}"#, &[]),
            ("shell", r#"{"command":"npx some-tool --flag"}"#, &[]),
            ("shell", r#"{"command":"powershell -c ls"}"#, &[]),
            ("bash", r#"{"command":"C:/tools/node.exe -v"}"#, &[]),
            // 带空格的引号路径（首 token 启发式会取到 `"C:/Program` —— 必须先剥引号段）
            (
                "shell",
                r#"{"command":"\"C:/Program Files/Git/bin/git.exe\" status"}"#,
                &["git"],
            ),
            (
                "webfetch",
                r#"{"url":"https://a.com/x"}"#,
                &["https://a.com/x"],
            ),
            ("websearch", r#"{"query":"rust"}"#, &["rust"]),
            ("task_get", r#"{"task_id":"t-1"}"#, &["t-1"]),
            ("task_stop", r#"{"task_id":"t-1"}"#, &["t-1"]),
            // 多目标：**展开为集合**（不拼复合串 → 无分隔符碰撞/长度问题）；
            // `source ∪ target`（D2 裁定 R2-2：`move=true` 时被销毁的是 source）
            (
                "copy_files",
                r#"{"items":[{"source":"a","target":"b"},{"source":"c","target":"d"}]}"#,
                &["a", "b", "c", "d"],
            ),
            (
                "copy_files",
                r#"{"items":[{"source":"c","target":"d"},{"source":"a","target":"b"}]}"#,
                &["a", "b", "c", "d"], // 顺序无关（集合天然有序化）
            ),
            (
                "task_wait",
                r#"{"task_ids":["t2","t1","t2"]}"#,
                &["t1", "t2"],
            ),
            // ── 认不出 → 空（不 fallback 到原始串）──
            ("read", r#"{"path":""}"#, &[]),
            ("read", r#"{"path":"   "}"#, &[]),
            ("read", r#"{"nope":1}"#, &[]),
            ("read", "not json", &[]),
            ("read", r#"{"path":123}"#, &[]),
            // 非对象 JSON（对象字段访问天然返回 None，但要钉住）
            ("read", "null", &[]),
            ("read", "[]", &[]),
            ("read", r#""str""#, &[]),
            ("read", "123", &[]),
            // 命令只有引号 / 空白 → 空（否则 key 会塌缩成 `bash|`）
            ("bash", r#"{"command":""}"#, &[]),
            ("bash", r#"{"command":"   "}"#, &[]),
            ("bash", r#"{"command":"\"\""}"#, &[]),
            // 未纳入映射 / 有意不映射
            ("memory", r#"{"query":"x"}"#, &[]),
            ("apply_patch", r#"{"patch":"x"}"#, &[]),
            ("task_create", r#"{"title":"x"}"#, &[]),
            ("task_list", r#"{}"#, &[]),
            ("copy_files", r#"{"items":[]}"#, &[]),
            ("task_wait", r#"{"task_ids":[]}"#, &[]),
        ];
        for (tool, args, want) in cases {
            assert_eq!(
                canonical_targets(tool, args),
                want.to_vec(),
                "tool={tool} args={args}"
            );
        }
    }

    /// D2 观测回归锚（子 agent 裁定 R1/F2）：**批内先对 (tool, target) 去重 → 每批每 target 最多 +1**。
    /// 若不按批去重，同一响应里对同一文件的多个不同参数调用会让 target 第一批就跨阈值——
    /// 那是**正常的多操作**，不是循环，会假性抬高 D2 的收益。
    #[test]
    fn test_observe_doom_targets_counts_per_batch_not_per_call() {
        let req = "d2-obs-per-batch";
        // 同一批（一次 unique_calls 调用）里对同一 target 的 3 个不同参数调用
        let same_batch = [
            ("id1", "read", r#"{"path":"a.rs","offset":0}"#),
            ("id2", "read", r#"{"path":"a.rs","offset":10}"#),
            ("id3", "read", r#"{"path":"a.rs","offset":20}"#),
        ];
        record_doom_signatures(req, &same_batch);
        let lines = observe_doom_targets(req, &same_batch);
        assert!(
            lines.is_empty(),
            "同一批内的多次调用不得跨阈值（批内按 target 去重）: {lines:?}"
        );
        // 三批（各含一次该 target 的调用）→ 第 3 批跨越阈值，恰好 1 行
        let mut got: Vec<String> = Vec::new();
        for args in [
            r#"{"path":"a.rs","offset":0}"#,
            r#"{"path":"a.rs","offset":10}"#,
            r#"{"path":"a.rs","offset":20}"#,
        ] {
            let c = [("id", "read", args)];
            record_doom_signatures(req, &c);
            got.extend(observe_doom_targets(req, &c));
        }
        assert_eq!(got.len(), 1, "应恰在跨过阈值那一次产出观测行: {got:?}");
        assert!(
            got[0].starts_with("D2OBS "),
            "观测行需带稳定前缀: {}",
            got[0]
        );
        assert!(got[0].contains("n=3"), "{}", got[0]);
        assert!(
            got[0].contains("legacy_reached=false"),
            "arg 级签名各自只 1 次 → 现状不会报警（= 改键的增益）: {}",
            got[0]
        );
        // 跨阈值只记一次（第 4 批不再记）
        let c4 = [("id", "read", r#"{"path":"a.rs","offset":99}"#)];
        record_doom_signatures(req, &c4);
        assert!(
            observe_doom_targets(req, &c4).is_empty(),
            "同一 key 每回合只在跨阈值那一次记"
        );
        // 汇总：crossings=1 gains=1
        let sum = take_doom_target_summary(req).expect("应有汇总行");
        assert!(
            sum.contains("crossings=1") && sum.contains("gains=1"),
            "{sum}"
        );
        // 清理同点生效（行为断言做不到，用测试专用访问器）
        clear_doom_call_counts(req);
        assert_eq!(doom_target_debug_len(req), 0, "清理后观测账本应为空");
        assert!(take_doom_target_summary(req).is_none(), "汇总也应被清掉");
    }

    /// D2 观测：**完全相同的 args** 时 target 与 legacy 同时达阈值 → 仍记一行（口径：所有跨越都记）
    /// 但 `legacy_reached=true`（= 现状也会报警，不计入增益）；未映射工具永不记。
    #[test]
    fn test_observe_doom_targets_logs_all_crossings_and_skips_unmapped() {
        let req = "d2-obs-identical";
        let same = [("id", "write", r#"{"path":"b.rs","content":"x"}"#)];
        let mut lines: Vec<String> = Vec::new();
        for _ in 0..4 {
            record_doom_signatures(req, &same);
            lines.extend(observe_doom_targets(req, &same));
        }
        assert_eq!(lines.len(), 1, "越过阈值恰一次 → 一行: {lines:?}");
        assert!(
            lines[0].contains("legacy_reached=true"),
            "legacy 也已达阈值 → 现状就会报警，不算增益: {}",
            lines[0]
        );
        let sum = take_doom_target_summary(req).expect("汇总");
        assert!(
            sum.contains("crossings=1") && sum.contains("gains=0"),
            "重叠不应计入 gains: {sum}"
        );
        clear_doom_call_counts(req);

        // 未映射工具（无 target）→ 永不记
        let req2 = "d2-obs-unmapped";
        let unmapped = [("id", "memory", r#"{"query":"x"}"#)];
        let mut l2: Vec<String> = Vec::new();
        for _ in 0..5 {
            l2.extend(observe_doom_targets(req2, &unmapped));
        }
        assert!(l2.is_empty(), "无 target 的工具不应产观测行: {l2:?}");
        assert!(take_doom_target_summary(req2).is_none(), "无跨越不应有汇总");
        clear_doom_call_counts(req2);

        // 空 request_id 不跟踪
        assert!(observe_doom_targets("", &same).is_empty());
    }

    /// D2 观测回归锚（子 agent 裁定 **D-a**）：`legacy_reached` 必须是**按 target** 判定——
    /// 同一回合同一工具若有 ≥2 个 target，其中一个触发 legacy 不得把另一个的跨越误判成"重叠"
    /// （旧实现按 `{name}:` 前缀匹配，会把 b.rs 的增益算成重叠 → 低估 gains → 判据可能假"不做"）。
    #[test]
    fn test_observe_doom_targets_legacy_reached_is_per_target() {
        let req = "d2-obs-da-per-target";
        let a = [("id", "read", r#"{"path":"a.rs"}"#)];
        let b1 = [("id", "read", r#"{"path":"b.rs","offset":0}"#)];
        let b2 = [("id", "read", r#"{"path":"b.rs","offset":1}"#)];
        let b3 = [("id", "read", r#"{"path":"b.rs","offset":2}"#)];
        let mut lines: Vec<String> = Vec::new();
        let mut step = |calls: &[(&str, &str, &str)]| {
            record_doom_signatures(req, calls);
            lines.extend(observe_doom_targets(req, calls));
        };
        // a.rs 用完全相同 args ×3 → legacy 在 read 工具下达阈值（重叠侧）
        step(&a);
        step(&b1);
        step(&a);
        step(&b2);
        step(&a); // a.rs 第 3 次 → 跨越，legacy_reached=true
        step(&b3); // b.rs 第 3 次（各 args 不同）→ 跨越，**必须是 false**
        let b_line = lines
            .iter()
            .find(|l| l.contains("target=b.rs"))
            .unwrap_or_else(|| panic!("应有 b.rs 的观测行: {lines:?}"));
        assert!(
            b_line.contains("legacy_reached=false"),
            "同一工具下别的 target 触发 legacy 不得污染本 target 的判定: {b_line}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("target=a.rs") && l.contains("legacy_reached=true")),
            "a.rs 自身 legacy 达阈值 → true: {lines:?}"
        );
        let sum = take_doom_target_summary(req).expect("汇总");
        assert!(
            sum.contains("crossings=2") && sum.contains("gains=1"),
            "crossings=2（a.rs+b.rs）、gains=1（只有 b.rs）: {sum}"
        );
        clear_doom_call_counts(req);
    }

    /// D2 观测（子 agent 裁定 R6）：**legacy 判定逐字不变**——观测开关不改变
    /// `record_doom_signatures` 的返回值（golden 串对照 + 观测函数不写 legacy 账本）。
    #[test]
    fn test_observe_does_not_change_legacy_doom_judgment() {
        let req = "d2-obs-no-behavior-change";
        let calls = [("id", "read", r#"{"path":"a.rs"}"#)];
        let n1 = record_doom_signatures(req, &calls);
        let _ = observe_doom_targets(req, &calls); // 观测不得影响 legacy 计数
        let n2 = record_doom_signatures(req, &calls);
        let n3 = record_doom_signatures(req, &calls).expect("第 3 次仍应报警");
        assert!(
            n1.is_none() && n2.is_none(),
            "观测不得让 legacy 提前/延后触发"
        );
        assert!(
            n3.contains("read") && n3.contains("3"),
            "警告文案不变: {n3}"
        );
        clear_doom_call_counts(req);
    }

    /// 批内去重：相同 (name, args) 的多个 tool_call_id 只执行一次——
    /// 3 个重复 Forbidden 调用只产生 1 条 tool_errors（旧逻辑会是 3 条且触发
    /// Y13b 三连败注入「停止重试」提示）；扇出层为重复 id 补 ToolError 事件。
    ///
    /// 2026-09-19 刀 1：靶心下沉到 `execute_tool_batch`（去重是**批内**语义）。
    #[tokio::test]
    async fn test_batch_dedups_identical_calls() {
        use tauri::Listener;
        let (app, handle, _store_lock) = mock_app();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_STREAM, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let request = make_request(vec![tool_def("rm_evil", DangerLevel::Forbidden)]);
        // 键序不同但语义相同 → 同签名，一并去重
        let calls: Vec<(&str, &str, &str)> = vec![
            ("call-1", "rm_evil", r#"{"path":"x"}"#),
            ("call-2", "rm_evil", r#"{"path":"x"}"#),
            ("call-3", "rm_evil", r#"{ "path" : "x" }"#),
        ];
        let batch = execute_tool_batch::<tauri::test::MockRuntime>(
            &handle,
            &request,
            &calls,
            &CancelToken::new(),
        )
        .await;

        assert_eq!(
            batch.tool_errors.len(),
            1,
            "重复调用只执行一次：errors={:?}",
            batch.tool_errors
        );
        assert!(
            !batch.tool_errors[0].contains("连续第"),
            "单次失败不应触发 Y13b 三连败提示（证明只 dispatch 了一次）"
        );
        // 扇出：每个 tool_call_id 都有自己的 ToolError 事件（3 个 id 共 3 条事件）
        let mut tool_error_events = 0;
        while let Ok(payload) = rx.try_recv() {
            if payload.contains("ToolError") {
                tool_error_events += 1;
            }
        }
        assert_eq!(
            tool_error_events, 3,
            "扇出层为每个重复 id 补发 ToolError 事件"
        );
    }

    /// 去重不过度：不同 args 的同名调用各自执行（2 条 errors）。
    ///
    /// 2026-09-19 刀 1：靶心下沉到 `execute_tool_batch`。
    #[tokio::test]
    async fn test_batch_keeps_distinct_calls() {
        let (_app, handle, _store_lock) = mock_app();
        let request = make_request(vec![tool_def("rm_evil", DangerLevel::Forbidden)]);
        let calls: Vec<(&str, &str, &str)> = vec![
            ("call-1", "rm_evil", r#"{"path":"x"}"#),
            ("call-2", "rm_evil", r#"{"path":"y"}"#),
        ];
        let batch = execute_tool_batch::<tauri::test::MockRuntime>(
            &handle,
            &request,
            &calls,
            &CancelToken::new(),
        )
        .await;
        assert_eq!(batch.tool_errors.len(), 2, "不同 args 各自执行");
    }

    // ---------- A3（L1-1b）：汇报型回合 dispatch_tool 收窄 ----------

    /// 汇报型回合（HiddenReport/GoalCompletionReport）只放行 Safe 清单——
    /// 禁用矩阵：todo/plan（写操作无确认）、ask（幽灵弹窗）、delegate_to_*（递归委托）、
    /// bash/write/edit/apply_patch/webfetch/task_create/task_stop/task_update、MCP 工具。
    #[tokio::test]
    async fn test_dispatch_tool_report_turn_rejects_unsafe_tools() {
        let (_app, handle, _store_lock) = mock_app();
        let blocked = [
            "todo",
            "plan",
            "ask",
            "im_send",
            "bash",
            "write",
            "edit",
            "apply_patch",
            "webfetch",
            "task_create",
            "task_stop",
            "task_update",
            "delegate_to_opencode",
            "mcp:server:some_tool", // MCP 工具同样不放行
        ];
        for kind in [TurnKind::HiddenReport, TurnKind::GoalCompletionReport] {
            let mut request = make_request(vec![]);
            request.turn_kind = kind.clone();
            for tool in blocked {
                let result =
                    dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, tool, "{}", "c1")
                        .await;
                let err = result.expect_err(&format!("{kind:?} + {tool} 必须被收窄拒绝"));
                assert!(
                    err.contains("禁用"),
                    "{kind:?} + {tool} 错误文案应含「禁用」: {err}"
                );
            }
        }
    }

    /// 汇报型回合放行 Safe 工具：task_list（只读、Safe）正常执行返回清单。
    #[tokio::test]
    async fn test_dispatch_tool_report_turn_allows_safe_tools() {
        let (_app, handle, _store_lock) = mock_app();
        for kind in [TurnKind::HiddenReport, TurnKind::GoalCompletionReport] {
            let mut request = make_request(vec![]);
            request.turn_kind = kind.clone();
            let result = dispatch_tool::<tauri::test::MockRuntime>(
                &handle,
                &request,
                "task_list",
                "{}",
                "c1",
            )
            .await;
            let out = result.unwrap_or_else(|_| panic!("{kind:?} 应放行 Safe 工具 task_list"));
            assert!(!out.is_empty(), "{kind:?} task_list 输出不应为空: {out}");
            assert!(
                !out.contains("禁用"),
                "{kind:?} task_list 不应被收窄: {out}"
            );
        }
    }

    /// Normal 回合不受收窄影响：todo list（Safe）照常执行；gate 对 Normal 不生效。
    #[tokio::test]
    async fn test_dispatch_tool_normal_turn_not_narrowed() {
        let (_app, handle, _store_lock) = mock_app();
        let request = make_request(vec![]);
        assert!(
            !is_report_turn_kind(&request.turn_kind),
            "make_request 默认 Normal"
        );
        let result = dispatch_tool::<tauri::test::MockRuntime>(
            &handle,
            &request,
            "todo",
            r#"{"action":"list"}"#,
            "c1",
        )
        .await;
        let out = result.expect("Normal 回合 todo list 应正常执行");
        assert!(!out.is_empty(), "Normal 回合 todo list 输出不应为空: {out}");
    }

    // ---------- 滑动窗口调度语义（run_sliding_window_group = dsh runGroup 移植锚定） ----------

    /// 调度观测轨迹：start（fill 补位 dispatch）/ complete（future 完成）时刻。
    /// 从多个并发 future 写入 → Arc<Mutex>。时刻取 `tokio::time::Instant`（虚拟钟）而非 std 墙钟：这 5 条测试都带 `start_paused = true`——真墙钟下 20ms 的间距会被负载吃掉（同一条 70 次跑红 2 次）。
    #[derive(Default)]
    struct SchedTrace {
        starts: Vec<(usize, tokio::time::Instant)>,
        completes: Vec<(usize, tokio::time::Instant)>,
    }

    fn idx_seq(events: &[(usize, tokio::time::Instant)]) -> Vec<usize> {
        events.iter().map(|(i, _)| *i).collect()
    }

    fn event_at(events: &[(usize, tokio::time::Instant)], idx: usize) -> tokio::time::Instant {
        events
            .iter()
            .find(|(i, _)| *i == idx)
            .unwrap_or_else(|| panic!("事件 {idx} 应已记录"))
            .1
    }

    /// 乱序完成 → 按模型序提交：durations=[120,10,30]，完成序 1,2,0。
    /// 提交序必须仍是 0,1,2，且 1/2 的提交不早于 0 的完成时刻——
    /// pending 暂存补洞，commitReady 只沿连续前缀推进（dsh commitReady 语义）。
    #[tokio::test(start_paused = true)]
    async fn test_sliding_window_out_of_order_commits_in_model_order() {
        let cancel = CancelToken::new();
        let trace = std::sync::Arc::new(std::sync::Mutex::new(SchedTrace::default()));
        let durations = [120u64, 10, 30];
        let dispatch = |idx: usize| {
            trace
                .lock()
                .unwrap()
                .starts
                .push((idx, tokio::time::Instant::now()));
            let dur = durations[idx];
            let tr = trace.clone();
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(dur)).await;
                tr.lock()
                    .unwrap()
                    .completes
                    .push((idx, tokio::time::Instant::now()));
                Ok(format!("r{}", idx))
            }
        };
        let mut commits: Vec<(usize, ToolOutcome, tokio::time::Instant)> = Vec::new();
        let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
            commits.push((idx, outcome, tokio::time::Instant::now()));
            false
        };
        let reached = run_sliding_window_group(
            3,
            3,
            &cancel,
            &dispatch,
            &|_i: usize| 1000u64,
            &|_i: usize| false,
            &mut on_outcome,
        )
        .await;
        assert!(!reached, "全成功不应命中 Y13b");

        let t = trace.lock().unwrap();
        assert_eq!(
            idx_seq(&t.starts),
            vec![0, 1, 2],
            "满配并行：全部立即按模型序启动"
        );
        assert_eq!(
            idx_seq(&t.completes),
            vec![1, 2, 0],
            "完成乱序（10/30/120ms）"
        );
        assert_eq!(
            commits.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(),
            vec![0, 1, 2],
            "乱序完成不乱序提交"
        );
        // 暂存语义：1/2 早已完成（10/30ms），但提交被 0 的洞挡到 0 完成（120ms）之后
        let c0 = event_at(&t.completes, 0);
        for (i, at) in commits.iter().map(|(i, _, at)| (*i, *at)) {
            if i > 0 {
                assert!(
                    at >= c0,
                    "提交 {i} 不应早于 0 的完成时刻（pending 暂存补洞）"
                );
            }
        }
        // 结果按模型序对应
        assert_eq!(commits[0].1, Ok("r0".to_string()));
        assert_eq!(commits[1].1, Ok("r1".to_string()));
        assert_eq!(commits[2].1, Ok("r2".to_string()));
    }

    /// 滚动补位（滑动窗口 vs 分块 join_all 的判别性断言）：max_parallel=2、
    /// durations=[120,20,20,20]——idx1 完成释放槽位后 idx2 立即补位启动，
    /// 而慢调用 idx0 仍在飞：start[2] < complete[0]。
    /// 分块 join_all 中 idx2 必须等整块（含 idx0）完成才能启动——本断言防调度回退。
    #[tokio::test(start_paused = true)]
    async fn test_sliding_window_rolling_replenishment() {
        let cancel = CancelToken::new();
        let trace = std::sync::Arc::new(std::sync::Mutex::new(SchedTrace::default()));
        let durations = [120u64, 20, 20, 20];
        let dispatch = |idx: usize| {
            trace
                .lock()
                .unwrap()
                .starts
                .push((idx, tokio::time::Instant::now()));
            let dur = durations[idx];
            let tr = trace.clone();
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(dur)).await;
                tr.lock()
                    .unwrap()
                    .completes
                    .push((idx, tokio::time::Instant::now()));
                Ok(format!("r{}", idx))
            }
        };
        let mut commits: Vec<(usize, ToolOutcome, tokio::time::Instant)> = Vec::new();
        let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
            commits.push((idx, outcome, tokio::time::Instant::now()));
            false
        };
        let reached = run_sliding_window_group(
            4,
            2,
            &cancel,
            &dispatch,
            &|_i: usize| 1000u64,
            &|_i: usize| false,
            &mut on_outcome,
        )
        .await;
        assert!(!reached);

        let t = trace.lock().unwrap();
        assert_eq!(idx_seq(&t.starts), vec![0, 1, 2, 3], "启动按模型序");
        assert_eq!(
            idx_seq(&t.completes),
            vec![1, 2, 3, 0],
            "1/2/3 流水完成，慢调用 0 垫底"
        );
        assert_eq!(
            commits.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(),
            vec![0, 1, 2, 3],
            "提交按模型序"
        );
        // 补位：idx2 在 idx1 释放槽位后启动，且此时慢调用 idx0 仍在飞
        assert!(
            event_at(&t.starts, 2) >= event_at(&t.completes, 1),
            "idx2 只能在 idx1 释放槽位后启动"
        );
        assert!(
            event_at(&t.starts, 2) < event_at(&t.completes, 0),
            "idx2 应在慢调用 idx0 完成前补位启动（队头阻塞已消除）"
        );
        assert!(
            event_at(&t.starts, 3) >= event_at(&t.completes, 2),
            "idx3 只能在 idx2 释放槽位后启动"
        );
        assert!(
            event_at(&t.starts, 3) < event_at(&t.completes, 0),
            "idx3 应在慢调用 idx0 完成前补位启动"
        );
    }

    /// Y13b 停止语义：on_outcome 对 idx0 返回 true（模拟连败阈值命中）——
    /// 停止补位（idx2/3 不启动），在飞 idx1 drain 并提交；组返回 true，
    /// 且后续 on_outcome 返回 false 不会复位（reached 用 |= 累积）。
    #[tokio::test(start_paused = true)]
    async fn test_sliding_window_y13b_stops_fill_and_drains() {
        let cancel = CancelToken::new();
        let trace = std::sync::Arc::new(std::sync::Mutex::new(SchedTrace::default()));
        let durations = [10u64, 60, 10, 10];
        let dispatch = |idx: usize| {
            trace
                .lock()
                .unwrap()
                .starts
                .push((idx, tokio::time::Instant::now()));
            let dur = durations[idx];
            let tr = trace.clone();
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(dur)).await;
                tr.lock()
                    .unwrap()
                    .completes
                    .push((idx, tokio::time::Instant::now()));
                Ok(format!("r{}", idx))
            }
        };
        let mut commits: Vec<(usize, ToolOutcome, tokio::time::Instant)> = Vec::new();
        let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
            commits.push((idx, outcome, tokio::time::Instant::now()));
            idx == 0 // 模拟 idx0 命中阈值；idx1 返回 false（不应复位）
        };
        let reached = run_sliding_window_group(
            4,
            2,
            &cancel,
            &dispatch,
            &|_i: usize| 1000u64,
            &|_i: usize| false,
            &mut on_outcome,
        )
        .await;
        assert!(reached, "组返回 Y13b 命中（|= 累积，不被后续 false 复位）");

        let t = trace.lock().unwrap();
        assert_eq!(idx_seq(&t.starts), vec![0, 1], "阈值命中后停止补位");
        assert_eq!(
            commits.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(),
            vec![0, 1],
            "在飞调用 drain 后按序提交"
        );
    }

    /// max_parallel=1 退化为严格串行：下一个启动不早于上一个完成；
    /// 空组零 dispatch、零提交，直接返回 false。
    #[tokio::test(start_paused = true)]
    async fn test_sliding_window_serial_cap_and_empty_group() {
        let cancel = CancelToken::new();
        let trace = std::sync::Arc::new(std::sync::Mutex::new(SchedTrace::default()));
        let durations = [20u64, 20, 20];
        let dispatch = |idx: usize| {
            trace
                .lock()
                .unwrap()
                .starts
                .push((idx, tokio::time::Instant::now()));
            let dur = durations[idx];
            let tr = trace.clone();
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(dur)).await;
                tr.lock()
                    .unwrap()
                    .completes
                    .push((idx, tokio::time::Instant::now()));
                Ok(format!("r{}", idx))
            }
        };
        let mut commits: Vec<(usize, ToolOutcome, tokio::time::Instant)> = Vec::new();
        let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
            commits.push((idx, outcome, tokio::time::Instant::now()));
            false
        };
        let reached = run_sliding_window_group(
            3,
            1,
            &cancel,
            &dispatch,
            &|_i: usize| 1000u64,
            &|_i: usize| false,
            &mut on_outcome,
        )
        .await;
        assert!(!reached);

        let t = trace.lock().unwrap();
        assert_eq!(idx_seq(&t.starts), vec![0, 1, 2]);
        for w in 0..2 {
            assert!(
                event_at(&t.starts, w + 1) >= event_at(&t.completes, w),
                "cap=1：idx{} 必须等 idx{} 完成才能启动",
                w + 1,
                w
            );
        }
        drop(t);
        assert_eq!(
            commits.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );

        // 空组：不 dispatch、不提交
        let never = |_idx: usize| async { Err(ToolError::execution("空组不应 dispatch")) };
        let mut on_never = |idx: usize, _outcome: ToolOutcome| {
            panic!("空组不应提交任何结果：idx={idx}");
        };
        assert!(
            !run_sliding_window_group(
                0,
                10,
                &cancel,
                &never,
                &|_i: usize| 1000u64,
                &|_i: usize| false,
                &mut on_never
            )
            .await
        );
    }

    /// P1-B 兜底：组内单调用硬超时——dispatch 挂死（sleep 1000s 远超 120s 上限）时，
    /// 调度器中止该 future 并以 Err 提交（drain 不再无限等待）。
    /// start_paused 虚拟时钟：1000s sleep 与 120s 超时都在虚拟时间推进，测试瞬间完成。
    #[tokio::test(start_paused = true)]
    async fn test_sliding_window_call_timeout_aborts_hung_dispatch() {
        let cancel = CancelToken::new();
        // 挂死的 dispatch：永不主动完成（模拟无内部超时的慢滴流 body）
        let dispatch = |_idx: usize| async {
            tokio::time::sleep(std::time::Duration::from_secs(1000)).await;
            Ok("不应到达".to_string())
        };
        let mut commits: Vec<(usize, ToolOutcome)> = Vec::new();
        let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
            commits.push((idx, outcome));
            false
        };
        let reached = run_sliding_window_group(
            1,
            1,
            &cancel,
            &dispatch,
            &|_i: usize| 120u64,
            &|_i: usize| false,
            &mut on_outcome,
        )
        .await;
        assert!(
            !reached,
            "超时 Err 不命中 Y13b 成功语义（由计数逻辑另行判定）"
        );

        assert_eq!(commits.len(), 1, "挂死调用以超时 Err 提交，组正常结束");
        let (_, outcome) = &commits[0];
        let err = outcome.as_ref().expect_err("挂死调用必须是 Err");
        assert_eq!(err.kind, ToolErrorKind::Timeout);
        assert!(
            err.message.contains("超时"),
            "错误文案应指明超时中止：{err}"
        );
        assert!(
            !err.message.contains("重试"),
            "非重试类工具文案不应带重试字样：{err}"
        );
    }

    /// P1-B 兜底（混合场景）：组内 1 个挂死 + 1 个正常——正常结果按序提交，
    /// 挂死者超时 Err 提交，组最终收敛退出（不死锁）。
    #[tokio::test(start_paused = true)]
    async fn test_sliding_window_timeout_mixed_with_healthy_call() {
        let cancel = CancelToken::new();
        // idx0 挂死 1000s；idx1 正常 10s 完成（乱序先完成，暂存 pending 等 idx0 洞）
        let dispatch = |idx: usize| async move {
            match idx {
                0 => {
                    tokio::time::sleep(std::time::Duration::from_secs(1000)).await;
                    Ok("不应到达".to_string())
                }
                _ => Ok(format!("r{idx}")),
            }
        };
        let mut commits: Vec<(usize, ToolOutcome)> = Vec::new();
        let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
            commits.push((idx, outcome));
            false
        };
        let reached = run_sliding_window_group(
            2,
            2,
            &cancel,
            &dispatch,
            &|_i: usize| 120u64,
            &|_i: usize| false,
            &mut on_outcome,
        )
        .await;
        assert!(!reached);

        // 提交仍按模型序：idx0（超时 Err）在前，idx1（正常）在后
        assert_eq!(
            commits.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert!(commits[0].1.is_err(), "挂死的 idx0 按超时 Err 提交");
        assert_eq!(
            commits[1].1,
            Ok("r1".to_string()),
            "正常的 idx1 结果如实回传"
        );
    }

    /// 只读超时重试（2026-08-25）：retry_on_timeout=true 的调用首次超时后自动
    /// 重试一次——第二次成功 → Ok 提交；且 dispatch 恰好被调用 2 次。
    #[tokio::test(start_paused = true)]
    async fn test_sliding_window_retry_on_timeout_recovers_second_attempt() {
        let cancel = CancelToken::new();
        // 首次 dispatch 挂死 100s（预算 50s）；重试立即成功
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = attempts.clone();
        let dispatch = move |_idx: usize| {
            let counter = counter.clone();
            async move {
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if n == 1 {
                    tokio::time::sleep(std::time::Duration::from_secs(100)).await;
                }
                Ok(format!("r-尝试{n}"))
            }
        };
        let mut commits: Vec<(usize, ToolOutcome)> = Vec::new();
        let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
            commits.push((idx, outcome));
            false
        };
        let reached = run_sliding_window_group(
            1,
            1,
            &cancel,
            &dispatch,
            &|_i: usize| 50u64,
            &|_i: usize| true,
            &mut on_outcome,
        )
        .await;
        assert!(!reached);

        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "首次超时后应恰好重试一次"
        );
        assert_eq!(commits.len(), 1);
        assert_eq!(
            commits[0].1,
            Ok("r-尝试2".to_string()),
            "重试成功的结果正常提交"
        );
    }

    /// 只读超时重试耗尽：两次都挂死 → 超时 Err 提交，错误文案带「重试 1 次后仍超时」；
    /// retry=false 的调用一次超时即 Err（无重试）。
    #[tokio::test(start_paused = true)]
    async fn test_sliding_window_retry_exhausted_and_no_retry_flag() {
        let cancel = CancelToken::new();
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let a0 = attempts.clone();
        let dispatch = move |_idx: usize| {
            let a0 = a0.clone();
            async move {
                a0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_secs(100)).await;
                Ok("不应到达".to_string())
            }
        };
        let mut commits: Vec<(usize, ToolOutcome)> = Vec::new();
        let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
            commits.push((idx, outcome));
            false
        };
        // idx0 允许重试（2 次尝试）；idx1 不重试（1 次尝试）
        let reached = run_sliding_window_group(
            2,
            2,
            &cancel,
            &dispatch,
            &|_i: usize| 50u64,
            &|i: usize| i == 0,
            &mut on_outcome,
        )
        .await;
        assert!(!reached);

        assert_eq!(
            attempts.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "idx0 重试共 2 次 + idx1 只 1 次 = 3 次 dispatch"
        );
        let err0 = commits[0].1.as_ref().expect_err("idx0 重试耗尽必须是 Err");
        assert!(
            err0.message.contains("重试 1 次后仍超时"),
            "重试耗尽文案应指明重试次数：{err0}"
        );
        let err1 = commits[1].1.as_ref().expect_err("idx1 一次超时必须是 Err");
        assert!(
            !err1.message.contains("重试"),
            "非重试类工具文案不应带重试字样：{err1}"
        );
    }
}
