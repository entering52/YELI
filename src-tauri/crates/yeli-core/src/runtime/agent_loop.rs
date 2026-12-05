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
mod tests;
