//! runtime/budget.rs — 执行熔断（预算维度，2026-11-02）
//!
//! 背景：此前唯一的执行上限是 `MAX_TOOL_ROUNDS`（轮数，**回合内**维度），缺两个独立维度：
//! - **迭代次数**（进程级总模型调用数）——每个回合各自不超限，但长驻进程下回合无限多；
//! - **token 预算**（进程级总花费）——外部调研指出的通用缺口。
//!
//! 设计：
//! - 账本是**进程级**（`LazyLock<Mutex>`，同 agent_loop 的 TOOL_FAILURE_COUNTS 模式）：
//!   预算语义是「这个常驻进程总共允许烧多少」，跨回合累计，重启即重置。
//! - 记账点两处（均在 `ai_chat::stream::model_step_with_response`）：函数入口
//!   `record_step()`（每次模型调用 +1）；函数尾部按本次请求的**最终 usage 帧**
//!   `record_usage()`（请求内 usage 是累积值，取末帧一次入账，避免 Modelscope 类
//!   多帧累积 provider 重复计数）。
//! - 熔断点两处（均在 `runtime::agent_loop::run_agent_loop`）：反馈边界（工具批执行完、
//!   反馈 LLM 调用前——复用 round_exhausted 的「清空工具 + 收尾指令 + 纯文本总结轮」
//!   优雅收敛）；回合起点（预算已耗尽时不发起 LLM 调用，本地合成终态，不烧 token）。
//! - 配置：`ai.tool.maxIterations` / `ai.tool.tokenBudget`（u32；0 或未配置 = 不设限——
//!   0 视为误配而非「立即熔断」，防把助手打死）。
//! - 终态可见性三重：`finish_reason: "budget_exhausted"`（前端对未知 reason 按 stop
//!   同款处理，安全）+ `emit_log(warning)` + 收尾总结文本（用户在 UI 直接读到为什么停）。

use crate::ai_chat::stream::emit_report_text;
use crate::ai_chat::types::*;
use crate::config::ConfigManager;
use crate::emit_log;
use crate::events::AgentStatePayload;
use crate::events::{EVENT_AGENT_STATE, EVENT_STREAM};
use tauri::Emitter;
use tauri::Manager;
// 生产账本是全局 Mutex；测试账本走 thread_local（见下方 LEDGER/TEST_LEDGER）
#[cfg(not(test))]
use std::sync::{LazyLock, Mutex};

/// 熔断维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BudgetStopKind {
    /// 迭代次数（模型调用总数）达上限
    Iterations,
    /// token 预算（输入+输出累计）达上限
    Tokens,
}

/// 一次熔断判定结果（used ≥ limit 时产生）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct BudgetStop {
    pub kind: BudgetStopKind,
    /// 已用额度（steps 或 tokens）
    pub used: u64,
    /// 配置上限
    pub limit: u64,
}

/// 解析后的预算限制（None = 该维度不设限）。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BudgetLimits {
    pub max_iterations: Option<u64>,
    pub token_budget: Option<u64>,
}

/// 纯函数：0 值过滤为 None（0 = 误配/未配置 = 不设限，防把助手立即打死）。
pub(crate) fn resolve_limits(
    max_iterations: Option<u32>,
    token_budget: Option<u32>,
) -> BudgetLimits {
    BudgetLimits {
        max_iterations: max_iterations.filter(|v| *v > 0).map(|v| v as u64),
        token_budget: token_budget.filter(|v| *v > 0).map(|v| v as u64),
    }
}

/// 进程级账本（跨回合累计；重启重置——预算语义属于本进程生命周期）。
/// `cfg(test)` 下退化为 **thread-local**：cargo test 的并行测试线程（含 stream.rs 的
/// probe 差分测试）都会经 `model_step_with_response` 记账，共享单例会让任何精确
/// 断言随机飘（变异验证时一片假红）。tokio current_thread runtime 下整个 model_step
/// 都在调用线程内联执行，thread-local 即隔离。
#[derive(Default)]
struct BudgetLedger {
    steps: u64,
    tokens_in: u64,
    tokens_out: u64,
}

#[cfg(not(test))]
static LEDGER: LazyLock<Mutex<BudgetLedger>> =
    LazyLock::new(|| Mutex::new(BudgetLedger::default()));

#[cfg(test)]
thread_local! {
    static TEST_LEDGER: std::cell::RefCell<BudgetLedger> = const {
        std::cell::RefCell::new(BudgetLedger {
            steps: 0,
            tokens_in: 0,
            tokens_out: 0,
        })
    };
}

/// 账本读写收口（生产 = 全局 Mutex；测试 = thread-local，恒成功）。
fn with_ledger<R>(f: impl FnOnce(&mut BudgetLedger) -> R) -> Option<R> {
    #[cfg(not(test))]
    {
        LEDGER.lock().ok().map(|mut l| f(&mut l))
    }
    #[cfg(test)]
    {
        Some(TEST_LEDGER.with_borrow_mut(f))
    }
}

/// 记一次模型调用（迭代维度）。调用点：`model_step_with_response` 入口。
pub(crate) fn record_step() {
    let _ = with_ledger(|l| l.steps += 1);
}

/// 记一次请求的最终 usage（token 维度）。调用点：`model_step_with_response` 尾部，
/// 传入该请求**最终**的 (input, output)——请求内 usage 为累积值，只取末帧入账。
pub(crate) fn record_usage(input_tokens: u32, output_tokens: u32) {
    let _ = with_ledger(|l| {
        l.tokens_in += input_tokens as u64;
        l.tokens_out += output_tokens as u64;
    });
}

/// 纯函数判定：账本对照限制，任一维度 used ≥ limit 即熔断（迭代维度优先报）。
fn stop_reason_with_limits(limits: &BudgetLimits, ledger: &BudgetLedger) -> Option<BudgetStop> {
    if let Some(limit) = limits.max_iterations {
        if ledger.steps >= limit {
            return Some(BudgetStop {
                kind: BudgetStopKind::Iterations,
                used: ledger.steps,
                limit,
            });
        }
    }
    if let Some(limit) = limits.token_budget {
        let used = ledger.tokens_in + ledger.tokens_out;
        if used >= limit {
            return Some(BudgetStop {
                kind: BudgetStopKind::Tokens,
                used,
                limit,
            });
        }
    }
    None
}

/// 读配置 + 对照账本。ConfigManager 不可用（降级态）→ 不设限（预算缺省本就是
/// 「不设限」，降级放行是放宽而非收紧，不会打断任何现有行为，故不 warn）。
pub(crate) fn stop_reason<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<BudgetStop> {
    let limits = match app.try_state::<ConfigManager<R>>() {
        Some(cfg) => resolve_limits(
            cfg.get::<u32>("ai.tool.maxIterations"),
            cfg.get::<u32>("ai.tool.tokenBudget"),
        ),
        None => BudgetLimits::default(),
    };
    with_ledger(|l| stop_reason_with_limits(&limits, l))?
}

/// 熔断收尾指令（注入反馈轮末条工具结果，完整替换轮次耗尽文案——同格式：
/// 禁工具 + ①②③ 总结 + 可操作的调整指引）。
pub(crate) fn summary_instruction(stop: &BudgetStop) -> String {
    let why = match stop.kind {
        BudgetStopKind::Iterations => format!(
            "已达模型调用迭代上限（本次启动以来共 {} 次，上限 {} 次）",
            stop.used, stop.limit
        ),
        BudgetStopKind::Tokens => format!(
            "已达 token 预算上限（本次启动以来已用 {} tokens，上限 {} tokens）",
            stop.used, stop.limit
        ),
    };
    format!(
        "\n\n【系统提示】{why}，所有工具现已禁用。不要再尝试调用任何工具，立即用纯文本回复总结：①目前已完成的工作；②尚未完成的事项；③建议用户接下来怎么做（可在设置的 AI 引擎中调高迭代/token 预算后重试）。"
    )
}

/// 熔断日志行（emit_log 用）。
pub(crate) fn log_line(stop: &BudgetStop) -> String {
    match stop.kind {
        BudgetStopKind::Iterations => format!(
            "budget fuse tripped: iterations {}/{} — forcing text-only summary round",
            stop.used, stop.limit
        ),
        BudgetStopKind::Tokens => format!(
            "budget fuse tripped: tokens {}/{} — forcing text-only summary round",
            stop.used, stop.limit
        ),
    }
}

/// 回合起点已耗尽的本地终态（不烧 token）：说明文本（流事件形式，前端正常渲染）
/// + Finish("budget_exhausted") + idle。与 run_agent_loop 无工具早退路径（:526-550）
/// 事件形状逐点一致。复用 `emit_report_text` 的 TextStart/Delta/End。
pub(crate) fn emit_exhausted_terminal<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &ChatRequest,
    full_reply: &mut String,
    stop: &BudgetStop,
) -> Result<(), YeliError> {
    emit_log(app, "warning", "AI_Tool", &log_line(stop));
    let text = match stop.kind {
        BudgetStopKind::Iterations => format!(
            "这一轮没有开始：本次启动以来的模型调用次数已达上限（{} 次）。如需继续，请在设置的 AI 引擎中调高「工具迭代上限」后重新发送。",
            stop.limit
        ),
        BudgetStopKind::Tokens => format!(
            "这一轮没有开始：本次启动以来的 token 花费已达预算上限（{} tokens）。如需继续，请在设置的 AI 引擎中调高「token 预算」后重新发送。",
            stop.limit
        ),
    };
    emit_report_text(app, request, &text, full_reply)?;
    app.emit(
        EVENT_STREAM,
        StreamEventEnvelope::with_request_id(
            &request.request_id,
            &YeliStreamEvent::Finish {
                finish_reason: "budget_exhausted".into(),
            },
        ),
    )
    .map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))?;
    let _ = app.emit(
        EVENT_AGENT_STATE,
        AgentStatePayload {
            state: "idle".into(),
            tool_name: None,
        },
    );
    Ok(())
}

// ── 测试专用：账本读写探针（生产零调用；账本在 cfg(test) 下是 thread-local，
// 并行测试天然隔离，无需跨测试锁）────────────────────────────────────────
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn reset_ledger() {
        let _ = with_ledger(|l| *l = BudgetLedger::default());
    }

    pub(crate) fn force_ledger(steps: u64, tokens_in: u64, tokens_out: u64) {
        let _ = with_ledger(|l| {
            *l = BudgetLedger {
                steps,
                tokens_in,
                tokens_out,
            };
        });
    }

    pub(crate) fn ledger_snapshot() -> (u64, u64, u64) {
        with_ledger(|l| (l.steps, l.tokens_in, l.tokens_out)).unwrap_or((0, 0, 0))
    }

    /// 纯函数判定直通（绕过 ConfigManager）。
    pub(crate) fn stop_reason_pure(
        limits: &BudgetLimits,
        ledger: (u64, u64, u64),
    ) -> Option<BudgetStop> {
        let (steps, tokens_in, tokens_out) = ledger;
        stop_reason_with_limits(
            limits,
            &BudgetLedger {
                steps,
                tokens_in,
                tokens_out,
            },
        )
    }
}
