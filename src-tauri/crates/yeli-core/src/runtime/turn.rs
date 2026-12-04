// runtime 回合执行：采样、工具反馈、上下文压缩与历史持久化。

use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Listener, Manager};

use crate::ai_chat::stream::{is_report_turn_kind, is_silent_turn_kind, run_chat_stream};
use crate::ai_chat::types::{
    AgentMode, CancelToken, ChatMessage, ChatRequest, ProviderConfig, StreamEventEnvelope,
    TurnKind, YeliError, YeliStreamEvent,
};
use crate::events::{AgentStatePayload, EVENT_AGENT_STATE, EVENT_STREAM};
use crate::runtime::history::{now_ms, RolloutItem};
use crate::runtime::protocol::{ThreadEvent, TurnInputPayload, TurnInputRequest};
use crate::runtime::session::Session;
use crate::runtime::turn_context::TurnContext;
use crate::session_loop::types::TurnOutcome;

mod input_history;
mod persona;
mod recent_interactions;
use input_history::{record_assistant_reply, record_hook_prompt, record_turn_input};
#[cfg(test)]
use persona::persona_prompt;
pub(crate) use persona::resolve_persona;

/// run_turn — 一个回合的完整生命周期（codex 语义）。
/// 返回 TurnOutcome（供 submission_loop 串行侧处理 goal 喂入 / turn://completed 广播）。
pub(crate) async fn run_turn<R: tauri::Runtime>(
    sess: Arc<Session>,
    app: AppHandle<R>,
    request: TurnInputRequest,
    cancel: CancelToken,
) -> TurnOutcome {
    // pre-sampling compact（token 超阈值先压缩，失败不阻断——codex run_pre_sampling_compact）
    crate::runtime::compact::run_pre_sampling_compact(&sess, &app).await;

    // 记录本回合输入（user 消息 / IM / 指令模板）进历史 + rollout。
    record_turn_input(&sess, &request).await;

    // WorldState 快照（Anima 心境/关系/待办）: hash 变化才落 rollout（codex
    // record_step_world_state_if_changed）；模型请求侧每回合注入新鲜块（见 build_request）。
    record_world_state_if_changed(&sess, &app).await;

    // 回合快照（codex new_turn_context_from_configuration）: provider/auth/workspace/
    // persona/env 回合启动一次解析，采样循环只读——回合中途切引擎/改人格不偷换进行中回合。
    let ctx = match TurnContext::build(&app, &request).await {
        Ok(ctx) => ctx,
        Err(e) => {
            crate::emit_log(
                &app,
                "error",
                "Runtime",
                &format!("构建回合上下文失败（turn_id={}）: {e}", request.turn_id),
            );
            emit_error_for_turn(&app, &request.turn_id, &request.turn_kind, None);
            return TurnOutcome {
                reply_text: String::new(),
                tool_calls: vec![],
                cancelled: cancel.is_cancelled(),
                error: Some("构建回合上下文失败".into()),
                // 还没进采样循环 ⇒ 不可能有工具调用 ⇒ 观测警告必然为空
                warnings: vec![],
            };
        }
    };

    // Phase 6: 按回合 provider 模型名回填上下文窗口（每回合同步——切引擎即时生效）。
    // 未知模型家族返回 None 时维持现值（默认 200k）。
    if let Some(window) =
        crate::token_counter::TokenCounter::context_window_for_model(&ctx.provider.model_name)
    {
        sess.context().lock().await.set_context_window(window);
    }

    // ModelClientSession 语义（codex）在 yeli 无对应物——run_chat_stream 每次独立建连。
    // Pending input 排空延迟规则（codex 双 defer）: 回合首采样先于 steer 输入。
    let mut can_drain_pending_input = false;
    // stop-hook 续跑已激活（codex stop_hook_active: 传给钩子自限，防无限循环）。
    let mut stop_hook_active = false;
    let mut current_input_ids = vec![request.turn_id.clone()];

    let last_outcome = loop {
        // ── drain pending（steer 注入的用户消息）──
        let pending = if can_drain_pending_input {
            sess.take_pending_input().await
        } else {
            Vec::new()
        };
        for p in &pending {
            record_turn_input(&sess, p).await;
            current_input_ids.push(p.turn_id.clone());
        }

        let chat_request =
            match build_request(&sess, &app, &request, &ctx, &pending, &current_input_ids).await {
                Ok(req) => req,
                Err(e) => {
                    crate::emit_log(
                        &app,
                        "error",
                        "Runtime",
                        &format!("构建 ChatRequest 失败（turn_id={}）: {e}", request.turn_id),
                    );
                    emit_error_for_turn(&app, &request.turn_id, &request.turn_kind, None);
                    return TurnOutcome {
                        reply_text: String::new(),
                        tool_calls: vec![],
                        cancelled: cancel.is_cancelled(),
                        error: Some("构建 ChatRequest 失败".into()),
                        // 同上：请求都没构造出来，没有任何工具被调用
                        warnings: vec![],
                    };
                }
            };

        // usage 探针（本采样轮: EVENT_STREAM Usage 按 request_id 过滤）
        let usage = UsageProbe::register(&app, &request.turn_id);

        // ── sampling request（yeli: run_chat_stream，内含工具反馈轮循环）──
        let chat_request_for_persist = chat_request.clone();
        let result = crate::orchestrator::task_origin::scope(
            &sess.session_id,
            &sess.thread_id,
            run_chat_stream_with_retry(
                app.clone(),
                chat_request,
                cancel.clone(),
                ctx.limits.clone(),
                &request.turn_kind,
            ),
        )
        .await;
        let cancelled = cancel.is_cancelled();
        let tool_calls = app
            .try_state::<crate::session_loop::types::ToolCallRegistry>()
            .map(|reg| reg.read_clear(&request.turn_id))
            .unwrap_or_default();
        // Phase 3(a) 观测（2026-09-19，零行为）：本回合「有文件改动但没有任何验证」的候选信号。
        // 纯函数、只产出字符串；**不参与任何判定**（D6 未决，见 verify.rs 模块头）。
        // 数据源 = 上面刚落下的 `tool_calls`（本回合**实际执行**的工具名，由
        // `execute_tool_batch` 在扇出前逐个登记，跨全部反馈轮累计）。
        // 唯一读点 = `handle_turn_end` 的 `tracing::warn!`（**不得**改 `emit_log`——那会全局广播）。
        let warnings: Vec<String> =
            crate::runtime::verify::unverified_mutation_warning(&tool_calls)
                .into_iter()
                .collect();
        crate::runtime::agent_loop::clear_tool_failure_count(&request.turn_id, &request.session_id);
        // D2 观测回合汇总（2026-09-18）：**必须在 clear 之前取**——clear 会清掉观测账本。
        // 只在真的有跨越事件时产出（无观测 → None → 不记，避免每回合刷一行）。
        if let Some(line) = crate::runtime::agent_loop::take_doom_target_summary(&request.turn_id) {
            crate::emit_log(&app, "info", "AI_Tool", &line);
        }
        crate::runtime::agent_loop::clear_doom_call_counts(&request.turn_id);

        // usage 记账（ContextManager token 驱动 auto-compact 数据源）
        record_usage(&sess, &usage, &app).await;

        let outcome = match result {
            Ok(reply_text) => {
                // 助手回复入历史 + rollout
                record_assistant_reply(&sess, &request.turn_id, &reply_text).await;
                // 回合后持久化（Anima 记忆 + chat_history UI 投影；沿旧 TurnExecutor 语义）
                persist_after_success(
                    &app,
                    &request,
                    &reply_text,
                    &chat_request_for_persist,
                    cancelled,
                )
                .await;
                TurnOutcome {
                    reply_text,
                    tool_calls,
                    cancelled,
                    error: None,
                    warnings,
                }
            }
            Err(e) => {
                // 超时等错误可能携带 partial_reply（已产出的部分内容）
                let reply_text = e.partial_reply.clone().unwrap_or_default();
                let has_partial = !reply_text.is_empty();

                if has_partial {
                    crate::emit_log(
                        &app,
                        "warn",
                        "Runtime",
                        &format!(
                            "回合执行失败但保留部分回复（turn_id={}, code={:?}, partial_len={}, cancelled={}）: {}",
                            request.turn_id, e.code, reply_text.len(), cancelled, e.message
                        ),
                    );
                    // 部分回复也要入历史 + rollout（超时回合可能已完成有效工作）
                    record_assistant_reply(&sess, &request.turn_id, &reply_text).await;
                    // 2026-09-23 裁决 D6-(a)：这半句话**用户已经在屏幕上看到了**，
                    // 不落 chat_history 就等于"我看到的和库里存的不是一回事"。
                    // 只落全量记录，**不写 anima**（语义蒸馏记忆仍只对成功回合写）。
                    // 此分支内 has_partial 恒真 ⇒ 状态必然 Some（决策表见纯函数测试）
                    if let Some(status) = failure_chat_status(true, cancelled) {
                        persist_chat_row(
                            &app,
                            &request,
                            &reply_text,
                            &chat_request_for_persist,
                            status,
                        )
                        .await;
                    }
                } else {
                    crate::emit_log(
                        &app,
                        "warn",
                        "Runtime",
                        &format!(
                            "回合执行失败（turn_id={}, code={:?}, cancelled={}）: {}",
                            request.turn_id, e.code, cancelled, e.message
                        ),
                    );
                }

                emit_error_for_turn(&app, &request.turn_id, &request.turn_kind, Some(&e));
                TurnOutcome {
                    reply_text,
                    tool_calls,
                    cancelled,
                    error: Some(e.message),
                    // 回合失败也保留观测信号：失败回合同样可能"改了没验证"，
                    // 而它恰恰是更值得看的那一类（设计稿 §6.3 a 档不提失败时丢弃）
                    warnings,
                }
            }
        };

        // ── post-sampling 状态（codex: needs_follow_up / should_roll_over）──
        can_drain_pending_input = true;
        let has_pending_input = sess.has_pending_input().await;
        let token_limit_reached = sess.context().lock().await.should_compact();

        // yeli 适配: `runtime::agent_loop::run_agent_loop`（**工具循环的唯一拥有者**，
        // 2026-09-19 刀 2 起循环体就住在这里）内部闭环了 模型↔工具 全部采样
        // → model_needs_follow_up 恒 false，
        // needs_follow_up = steer 输入已到达（模型需再采样消化）。
        // ⚠️ 勿写成「工具循环已上移到 turn 层」——循环仍在 `run_chat_stream` 之内，
        // turn 层看不到每步的 follow-up 状态（那需要 codex rollout 级集成，设计稿 §10 明确不做）。
        // codex should_roll_over = needs_follow_up && (take_new_context_window_request
        // || token_limit_reached)。take 只在有 follow-up 时调用（短路保护）——无
        // follow-up 时请求保留给下一回合 pre-sampling 的 fresh window；无输入续采样
        // = 双回复（P0-2），token 超限同理交给下一回合。
        // 窗口推进二分（codex 语义）: 显式请求 → 无摘要 fresh window（TokenBudget
        // 路径）；token 超限 → 摘要压缩（run_auto_compact）。
        let needs_follow_up = has_pending_input;
        if needs_follow_up {
            let new_window_requested = sess.take_new_context_window_request().await;
            if new_window_requested || token_limit_reached {
                let rolled = if new_window_requested {
                    crate::runtime::compact::run_fresh_window_rollover(
                        &sess,
                        &app,
                        "new_context_window_request",
                    )
                    .await
                    .map(|_| ())
                } else {
                    crate::runtime::compact::run_auto_compact(&sess, &app).await
                };
                if let Err(e) = rolled {
                    crate::emit_log(
                        &app,
                        "warn",
                        "Runtime",
                        &format!("mid-turn 窗口推进失败（继续循环）: {e}"),
                    );
                }
                continue;
            }
            // needs_follow_up 且未超限: 直接续跑消化 steer 输入（codex 无压缩 continue 路径）。
            continue;
        }

        // ── stop hooks（codex run_turn_stop_hooks: 模型停笔后、回合收束前）──
        let stop_outcome = crate::runtime::hooks::run_turn_stop_hooks(
            &sess,
            &app,
            &request,
            stop_hook_active,
            &outcome.reply_text,
        )
        .await;
        if stop_outcome.should_block {
            if let Some(prompt) = stop_outcome.continuation_prompt {
                record_hook_prompt(&sess, &request.turn_id, &prompt).await;
                stop_hook_active = true;
                continue;
            }
            // block 无续跑提示: 忽略阻断（codex Warning「continuation without a
            // prompt; ignoring the block.」同语义）。
            crate::emit_log(
                &app,
                "warn",
                "Runtime",
                "stop hook 请求阻断但未给续跑提示，忽略本次阻断",
            );
        }
        // after-agent hooks（codex run_legacy_after_agent_hook: 回合最终收束前观察点；
        // 任一中止 → return Ok(None) 语义——保留已产出回复但标记 error，异常收束）。
        if let Some(hook_name) =
            crate::runtime::hooks::run_after_agent_hooks(&sess, &app, &request, &outcome.reply_text)
                .await
        {
            break TurnOutcome {
                reply_text: outcome.reply_text,
                tool_calls: outcome.tool_calls,
                cancelled: cancel.is_cancelled(),
                error: Some(format!("after-agent hook '{hook_name}' 中止回合")),
                // 观测警告原样带出：hook 中止的是回合的**收束**，不改变
                // "本回合改过东西、且没验证"这个既成事实
                warnings: outcome.warnings,
            };
        }
        break outcome;
    };

    // M1 修复：取消令牌清理已由 start_turn 注册的 RAII guard（register_with_guard）
    // 在回合任务 Drop 时自动完成——键统一为 (turn_id, request.session_id)。
    // 此前此处用 sess.session_id 手动注销，与注册键不一致（子代理线程为 "default"），
    // 且两个早退路径（TurnContext::build / build_request 失败）会跳过清理导致泄漏。
    last_outcome
}

/// 静默回合重试包装（迁移自 TurnExecutor::execute 的重试段）:
/// a) retryable 错误（RateLimit/ProviderInternal）指数退避 1.5s/3s 至多 2 次；
/// b) 汇报回合成功但空回复 → 单次重试。Normal 回合不重试。
async fn run_chat_stream_with_retry<R: tauri::Runtime>(
    app: AppHandle<R>,
    mut request: ChatRequest,
    cancel: CancelToken,
    limits: Option<crate::session_loop::types::TurnLimits>,
    turn_kind: &TurnKind,
) -> Result<String, YeliError> {
    // ── P1-a（2026-09-17 用户决策 (a)：接受修复）回合级注入在此发生**一次**，位于 retry 循环之外 ──
    // 此前注入在 `run_turn_body` 内（= 每个 `run_chat_stream` 一次）：静默回合（HiddenReport /
    // GoalCompletionReport / GoalStep）遇 retryable 错误最多重试 2 次、汇报回合空回复再重试 1 次，
    // 于是 Anima 召回 / 回忆强化（stability 写回）/ mood 扰动 + mood_log / graph 激活会被重复
    // 2~4 次。重复扰动**系统性偏负**（mood 负面偏差 α=0.25 > 正面 0.15），且集中在用户不在场的
    // 自主回合（GoalEngine 每一步都是静默回合）——这是「一次回忆行为计一次费」语义的修复。
    // 各次尝试 `request.clone()` 克隆的是**已注入**的请求，故重试与空回复重试都复用同一份注入。
    crate::ai_chat::stream::prepare_turn_context(&app, &mut request).await?;
    let mut result =
        run_chat_stream(app.clone(), request.clone(), cancel.clone(), limits.clone()).await;
    if is_silent_turn_kind(turn_kind) && !cancel.is_cancelled() {
        let mut attempt = 0usize;
        while let Err(e) = &result {
            if !e.retryable || attempt >= 2 || cancel.is_cancelled() {
                break;
            }
            let backoff_ms = 1500u64 << attempt; // 1.5s → 3s
            crate::emit_log(
                &app,
                "warn",
                "Runtime",
                &format!(
                    "静默回合失败但可重试（code={:?}），退避 {backoff_ms}ms 后第 {} 次重试",
                    e.code,
                    attempt + 1
                ),
            );
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            if cancel.is_cancelled() {
                break;
            }
            result =
                run_chat_stream(app.clone(), request.clone(), cancel.clone(), limits.clone()).await;
            attempt += 1;
        }
        if let Ok(reply) = &result {
            if reply.trim().is_empty() && is_report_turn_kind(turn_kind) && !cancel.is_cancelled() {
                crate::emit_log(
                    &app,
                    "warn",
                    "Runtime",
                    "汇报回合返回空回复，1.5s 后重试一次",
                );
                tokio::time::sleep(Duration::from_millis(1500)).await;
                if !cancel.is_cancelled() {
                    result = run_chat_stream(app, request, cancel, limits).await;
                }
            }
        }
    }
    result
}

/// WorldState 快照: hash 变化才落 rollout（codex record_step_world_state_if_changed）。
async fn record_world_state_if_changed<R: tauri::Runtime>(sess: &Session, app: &AppHandle<R>) {
    let block = crate::session_loop::world_state::build_world_block(app, Some(sess)).await;
    if block.is_empty() {
        return;
    }
    let hash = crate::runtime::context::world_block_hash(&block);
    let changed = sess
        .context()
        .lock()
        .await
        .items()
        .iter()
        .rev()
        .find_map(|i| match i {
            RolloutItem::WorldState(w) => Some(w.hash),
            _ => None,
        })
        .map(|last| last != hash)
        .unwrap_or(true);
    if !changed {
        return;
    }
    sess.record_item(RolloutItem::WorldState(
        crate::runtime::history::WorldStateItem {
            hash,
            world_block: block,
            created_at_ms: now_ms(),
        },
    ))
    .await;
}

/// usage 探针（本采样轮: EVENT_STREAM Usage 按 request_id 过滤）。
/// register 后捕获 Usage 事件，record_usage 读取并注销监听（run_turn 循环内成对调用）。
pub(crate) struct UsageProbe {
    id: tauri::EventId,
    captured: Arc<std::sync::Mutex<(u64, u64)>>,
}

impl UsageProbe {
    pub(crate) fn register<R: tauri::Runtime>(app: &AppHandle<R>, turn_id: &str) -> Self {
        let captured = Arc::new(std::sync::Mutex::new((0u64, 0u64)));
        let cap = captured.clone();
        let turn = turn_id.to_string();
        let id = app.listen(EVENT_STREAM, move |event| {
            let Ok(envelope) = serde_json::from_str::<StreamEventEnvelope>(event.payload()) else {
                return;
            };
            if envelope.request_id != turn {
                return;
            }
            if let YeliStreamEvent::Usage {
                input_tokens,
                output_tokens,
                ..
            } = &envelope.event
            {
                if let Ok(mut g) = cap.lock() {
                    g.0 = *input_tokens as u64;
                    g.1 = *output_tokens as u64;
                }
            }
        });
        Self { id, captured }
    }
}

/// 回合结束: 读探针捕获的 usage 记入 ContextManager（token 驱动 auto-compact 数据源）。
async fn record_usage<R: tauri::Runtime>(sess: &Session, probe: &UsageProbe, app: &AppHandle<R>) {
    let (input, output) = *probe.captured.lock().unwrap_or_else(|p| p.into_inner());
    if input > 0 || output > 0 {
        sess.context().lock().await.record_usage(input, output);
        sess.send_event(ThreadEvent::TokenCount {
            thread_id: sess.thread_id.clone(),
            input_tokens: input,
            output_tokens: output,
        });
    }
    app.unlisten(probe.id);
}

// 历史与当前指令按 turn_id 区分；provider/persona 始终沿用回合快照。
async fn build_request<R: tauri::Runtime>(
    sess: &Session,
    app: &AppHandle<R>,
    request: &TurnInputRequest,
    ctx: &TurnContext,
    pending: &[TurnInputRequest],
    current_input_ids: &[String],
) -> Result<ChatRequest, String> {
    // 当前及待补入的用户消息已经归档，历史投影须按回合 ID 排除，不能按文字去重。
    let history = input_history::request_history(sess, request, pending, current_input_ids).await;

    match &request.payload {
        TurnInputPayload::ChatRequest(front) => {
            let mut req = (**front).clone();
            // provider 回合快照（含回合启动补全的 api_key——auth 快照语义）
            req.provider = ctx.provider.clone();
            req.request_id = request.turn_id.clone();
            req.turn_kind = request.turn_kind.clone();
            req.session_id = request.session_id.clone();
            // 稳定前缀（前端 env/persona system 块）保留在头部
            let prefix_len = req
                .messages
                .iter()
                .take_while(|m| m.role == "system")
                .count();
            let prefix: Vec<ChatMessage> = req.messages.drain(..prefix_len).collect();
            // 前缀分区（KV 缓存前缀稳定性）：稳定块（env/persona）留头部；动态块
            // （当前时间——分钟级变化）后移到历史之后。OpenAI 兼容路径按字节前缀
            // 匹配缓存，头部动态字节作废整段历史；Anthropic 路径由
            // build_anthropic_request_body 把中段 system 合并进末条 user 消息，
            // 同样要求动态内容位于历史之后。
            let mut stable_prefix: Vec<ChatMessage> = Vec::with_capacity(prefix.len());
            let mut dynamic_tail: Vec<ChatMessage> = Vec::new();
            for m in prefix {
                if m.content.contains("当前时间") {
                    dynamic_tail.push(m);
                } else {
                    stable_prefix.push(m);
                }
            }
            // 运行准则区：静态块，位于**人设之后**、历史之前。位置理由见
            // ai_chat::harness_prompt 模块文档（缓存锚点取稳定区末块，准则在人设
            // 之后时 position/rposition 两种实现都不会把锚点挪到人设之前）。
            // 组成 = 运行准则 +（开关打开时的）情绪输出协议片段，顺序由 harness_region
            // 固化；Perception 回合返回空 → 准则与情绪片段都不注入。
            for content in
                harness_region(&req.agent_mode, &req.turn_kind, ctx.emotion_prefix_enabled)
            {
                stable_prefix.push(ChatMessage {
                    role: "system".into(),
                    content,
                });
            }
            stable_prefix.extend(ctx.profile_message()); // 核心画像：稳定区末块（准则之后、历史之前）
                                                         // WorldState 快照注入（位置: 历史之后、当前 user 消息之前——内容每轮
                                                         // 必变（心情/精力/目标进度/todo），置于头部会作废历史缓存前缀）
            let world = crate::session_loop::world_state::build_world_block(app, Some(sess)).await;
            if !world.is_empty() {
                dynamic_tail.push(ChatMessage {
                    role: "system".into(),
                    content: world,
                });
            }
            // 环境感知块（具身阶段 2）：紧随 world 块，同为动态尾部；IM 路径不注入
            let env = crate::session_loop::world_state::build_environment_block(app);
            if !env.is_empty() {
                dynamic_tail.push(ChatMessage {
                    role: "system".into(),
                    content: env,
                });
            }
            // 新 user 消息（前端 messages 的末条 user）
            let user_msg = req
                .messages
                .iter()
                .rev()
                .find(|m| m.role == "user")
                .cloned()
                .unwrap_or_else(|| ChatMessage {
                    role: "user".into(),
                    content: String::new(),
                });
            // 历史（ContextManager 视图: Compacted 摘要 + 近窗口消息）
            let mut messages = stable_prefix;
            messages.extend(history);
            // pending（steer）输入
            for p in pending {
                if let Some(m) = pending_user_text(p) {
                    messages.push(ChatMessage {
                        role: "user".into(),
                        content: if matches!(&p.payload, TurnInputPayload::Instruction { .. }) {
                            format!(
                                "{}:\n{m}",
                                crate::runtime::history::ACTIVE_INSTRUCTION_LABEL
                            )
                        } else {
                            m
                        },
                    });
                }
            }
            // 模式告知（Pure/Chat 档，按需注入动态尾部；2026-10-23 扩到计划档）：
            // 计划档模型同样看不到干活档才注入的 MCP 扩展（cua 等），被问
            // 「有没有电脑控制」会误答「没有」——告知文本现附 MCP 扩展清单。
            if matches!(req.agent_mode, AgentMode::Pure | AgentMode::Chat)
                && crate::ai_chat::harness_prompt::wants_settings_notice(&user_msg.content)
            {
                let mcp = crate::mcp_policy::mcp_capability_lines(app, &req.workspace_path);
                dynamic_tail.push(ChatMessage {
                    role: "system".into(),
                    content: crate::ai_chat::harness_prompt::settings_notice(&req.agent_mode, &mcp),
                });
            }
            // 动态尾部（时间 + WorldState）位于全部历史之后、当前 user 消息之前
            messages.extend(dynamic_tail);
            if !user_msg.content.is_empty() {
                messages.push(user_msg);
            }
            req.messages = messages;
            // 模式收窄（沿旧逻辑: 闲聊/纯粹模式工具集替换）
            if req.turn_kind == TurnKind::Normal {
                match req.agent_mode {
                    AgentMode::Chat => {
                        req.tools = crate::ai_chat::tools::chat_tool_definitions();
                        req.tools_curated = true;
                    }
                    AgentMode::Pure => {
                        req.tools.clear();
                        req.tools_curated = true;
                    }
                    AgentMode::Build => {}
                }
            }
            // 近期原话进动态区，不混入稳定人设，也不写入长期记忆。
            recent_interactions::inject(app, &mut req, request).await;
            Ok(req)
        }
        TurnInputPayload::ImMessage { content, .. } => {
            // 稳定前缀（人设/准则/画像）留头部；<env>（分钟级「当前时间」）与 WorldState（每轮必变）
            // 后移到历史之后——头部动态内容会作废 KV/前缀缓存（同 ChatRequest 路径）
            let mut system_parts: Vec<String> = Vec::new();
            if !ctx.persona.is_empty() {
                system_parts.push(ctx.persona.clone());
            }
            // 运行准则区（人设之后）：IM 路径 agent_mode 恒为 Chat，故取计划档准则；到达此分支的只可能是
            // 机主本人（2026-11-02 起单用户口径）。情绪输出协议同区注入（IM 对话同样驱动表情通道）。
            system_parts.extend(harness_region(
                &AgentMode::Chat,
                &request.turn_kind,
                ctx.emotion_prefix_enabled,
            ));
            system_parts.extend(ctx.core_profile.clone()); // 核心画像：稳定前缀末块
            let world = crate::session_loop::world_state::build_world_block(app, Some(sess)).await;
            let mut messages: Vec<ChatMessage> = system_parts
                .into_iter()
                .map(|c| ChatMessage {
                    role: "system".into(),
                    content: c,
                })
                .collect();
            messages.extend(history);
            messages.extend(ctx.env_message()); // 动态尾部：<env>（含当前时间）
            if !world.is_empty() {
                messages.push(ChatMessage {
                    role: "system".into(),
                    content: world,
                });
            }
            // IM 路径不注入环境块（远程渠道不带桌面信息——安全边界，见
            // world_state::build_environment_block 注释）
            messages.push(ChatMessage {
                role: "user".into(),
                content: content.clone(),
            });
            Ok(ChatRequest {
                session_id: request.session_id.clone(),
                messages,
                system_prompt: String::new(),
                provider: ctx.provider.clone(),
                tools: crate::ai_chat::tools::chat_tool_definitions(),
                workspace_path: ctx.workspace.clone(),
                temperature: None,
                round: 0,
                request_id: request.turn_id.clone(),
                turn_kind: request.turn_kind.clone(),
                tools_curated: true,
                agent_mode: AgentMode::Chat,
                subject: String::new(),
            })
        }
        TurnInputPayload::Instruction {
            user_message,
            system_prompt_override,
        } => {
            // 稳定前缀（人设/准则/画像）留头部；<env> 与 WorldState 后移到历史之后（缓存前缀
            // 稳定性，同 ChatRequest/ImMessage 路径）
            let mut system_parts: Vec<String> = Vec::new();
            if !ctx.persona.is_empty() {
                system_parts.push(ctx.persona.clone());
            }
            // 运行准则：位于人设之后。本分支 agent_mode 末端置 Build（该字段在
            // Instruction 路径不被消费），按 Build 档取准则；Perception 回合返回
            // None 不注入，HiddenReport/GoalCompletionReport 自动追加汇报回合约束。
            // 情绪输出协议**不在此分支注入**：Instruction 走的是隐藏汇报 / GoalStep /
            // 感知等非用户可见回合，不产生 TTS 与面容表现，注入只是白占 token。
            if let Some(h) =
                crate::ai_chat::harness_prompt::build_harness(&AgentMode::Build, &request.turn_kind)
            {
                system_parts.push(h);
            }
            system_parts.extend(ctx.core_profile.clone()); // 核心画像：稳定前缀末块（Perception 回合为 None）
            let world = crate::session_loop::world_state::build_world_block(app, Some(sess)).await;
            let user_content = user_message
                .clone()
                .or_else(|| system_prompt_override.clone())
                .unwrap_or_default();
            let mut messages: Vec<ChatMessage> = system_parts
                .into_iter()
                .map(|c| ChatMessage {
                    role: "system".into(),
                    content: c,
                })
                .collect();
            // 隐藏汇报 / GoalStep 携带历史（codex 语义：GoalStep 需要知道前序步骤做了什么）
            messages.extend(history);
            messages.extend(ctx.env_message()); // 动态尾部：<env>（含当前时间）
            if !world.is_empty() {
                messages.push(ChatMessage {
                    role: "system".into(),
                    content: world,
                });
            }
            // 环境感知块（具身阶段 2）：紧随 world 块（汇报时机判断「用户在不在」有用）；IM 语义回合不注入
            let env = crate::session_loop::world_state::build_environment_block(app);
            if !env.is_empty() {
                messages.push(ChatMessage {
                    role: "system".into(),
                    content: env,
                });
            }
            messages.push(ChatMessage {
                role: "user".into(),
                content: format!(
                    "{}:\n{user_content}",
                    crate::runtime::history::ACTIVE_INSTRUCTION_LABEL
                ),
            });
            // 隐藏/GoalStep: 空工具集由 stream.rs 注入 + 按 turn_kind 过滤（沿旧语义）
            Ok(ChatRequest {
                session_id: request.session_id.clone(),
                messages,
                system_prompt: String::new(),
                provider: ctx.provider.clone(),
                tools: vec![],
                workspace_path: ctx.workspace.clone(),
                temperature: None,
                round: 0,
                request_id: request.turn_id.clone(),
                turn_kind: request.turn_kind.clone(),
                tools_curated: false,
                agent_mode: AgentMode::Build,
                subject: String::new(),
            })
        }
    }
}

fn pending_user_text(request: &TurnInputRequest) -> Option<String> {
    match &request.payload {
        TurnInputPayload::ChatRequest(req) => req
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .map(|m| m.content.clone()),
        TurnInputPayload::ImMessage { content, .. } => Some(content.clone()),
        TurnInputPayload::Instruction {
            user_message,
            system_prompt_override,
        } => user_message
            .clone()
            .or_else(|| system_prompt_override.clone()),
    }
}

/// 错误向消费者传递（迁移自 TurnExecutor::emit_error_for_turn）。
fn emit_error_for_turn<R: tauri::Runtime>(
    app: &AppHandle<R>,
    turn_id: &str,
    turn_kind: &TurnKind,
    err: Option<&YeliError>,
) {
    if is_silent_turn_kind(turn_kind) {
        return;
    }
    let code = err
        .map(|e| e.code.clone())
        .unwrap_or(crate::ai_chat::types::YeliErrorCode::Unknown);
    let message = err
        .map(|e| e.message.clone())
        .unwrap_or_else(|| "构建请求失败".into());
    let retryable = err.map(|e| e.retryable).unwrap_or(false);
    let _ = app.emit(
        EVENT_STREAM,
        StreamEventEnvelope::with_request_id(
            turn_id,
            &YeliStreamEvent::Error {
                code,
                message,
                retryable,
            },
        ),
    );
    let _ = app.emit(
        EVENT_AGENT_STATE,
        AgentStatePayload {
            state: "recovering".into(),
            tool_name: None,
        },
    );
    let _ = app.emit(
        EVENT_AGENT_STATE,
        AgentStatePayload {
            state: "idle".into(),
            tool_name: None,
        },
    );
}

/// `TurnKind` → 归档 `meta.turn_kind` 的稳定 snake_case 串（不用 serde——消掉
/// 对命名策略的隐式依赖；未知变体一律 `"unknown"`，不 panic）。
fn turn_kind_slug(kind: &TurnKind) -> &'static str {
    match kind {
        TurnKind::Normal => "normal",
        TurnKind::HiddenReport => "hidden_report",
        TurnKind::GoalStep => "goal_step",
        TurnKind::GoalCompletionReport => "goal_completion_report",
        TurnKind::Perception => "perception",
    }
}

/// 失败回合是否落 `chat_history`、以什么状态落（纯函数，可测）。
///
/// - 有 partial 文本 → 落库（用户**已经在屏幕上看到**那半句话了）；
/// - 无内容 → 不写行（与既有"空回合不落库"一致，避免制造空行）。
fn failure_chat_status(has_partial: bool, cancelled: bool) -> Option<&'static str> {
    if !has_partial {
        return None;
    }
    Some(if cancelled { "cancelled" } else { "failed" })
}

/// 构造归档归因 JSON（`chat_history.meta`）。
///
/// ⚠️ **字段白名单**，不做结构体整体序列化：`ProviderConfig` 里 `api_key` 就在
/// 手边，整体序列化会把密钥写进对话归档（`anima` 与前端都永不落明文，这里更不能）。
fn chat_meta_json(provider: &ProviderConfig, turn_kind: &TurnKind, status: &str) -> String {
    serde_json::json!({
        "model": provider.model_name,
        "provider": provider.id,
        "provider_name": provider.name,
        "turn_kind": turn_kind_slug(turn_kind),
        "status": status,
    })
    .to_string()
}

fn build_chat_meta(request: &TurnInputRequest, chat_request: &ChatRequest, status: &str) -> String {
    chat_meta_json(&chat_request.provider, &request.turn_kind, status)
}

/// 写一行 assistant 到 `chat_history`（全量记录的唯一入口）。
///
/// 只负责"落库 + emit HISTORY_UPDATED"，**不碰 anima** —— 失败回合也要落库
/// （裁决 D6-(a)），但语义蒸馏记忆只对成功回合写（保持现状）。
async fn persist_chat_row<R: tauri::Runtime>(
    app: &AppHandle<R>,
    request: &TurnInputRequest,
    reply_text: &str,
    chat_request: &ChatRequest,
    status: &str,
) {
    let parts = app
        .try_state::<crate::session_loop::types::TurnPartsRegistry>()
        .and_then(|reg| reg.read_clear(&request.turn_id));
    let Some(source) = input_history::chat_row_source(&request.turn_kind, &request.source) else {
        return; // 感知观察回合的内心笔记不进用户可见的对话投影（见 chat_row_source）
    };
    // M7：persist_turn_history 返回插入行 id（spontaneous 消费）；本调用方不使用
    let _ = crate::chat_history::persist_turn_history(
        app,
        &request.session_id,
        source,
        reply_text,
        parts,
        // D6-(d2)：assistant 行补写 turn_id（此前恒 NULL ⇒ 分叉边界对 assistant 恒真）
        Some(request.turn_id.clone()),
        Some(build_chat_meta(request, chat_request, status)),
    )
    .await;
}

/// 回合成功收尾（迁移自 TurnExecutor::execute 成功分支）:
/// 自动提炼仅限 Normal 用户/IM 回合；非 GoalStep 保留压缩，chat_history 全量记录。
async fn persist_after_success<R: tauri::Runtime>(
    app: &AppHandle<R>,
    request: &TurnInputRequest,
    reply_text: &str,
    chat_request: &ChatRequest,
    cancelled: bool,
) {
    if !matches!(request.turn_kind, TurnKind::GoalStep) {
        let cancel = CancelToken::new();
        if cancelled {
            cancel.cancel();
        }
        crate::ai_chat::turn_persist::persist_successful_turn(
            app,
            chat_request,
            reply_text,
            &cancel,
            &request.source,
        )
        .await;
    }
    let status = if cancelled { "cancelled" } else { "ok" };
    persist_chat_row(app, request, reply_text, chat_request, status).await;
}

// ── provider/persona/env 解析（迁移自 TurnExecutor 公共静态，供 compact/session 共用）──

pub(crate) async fn resolve_provider_and_workspace<R: tauri::Runtime>(
    app: &AppHandle<R>,
) -> Result<(ProviderConfig, String), String> {
    let cm = app
        .try_state::<crate::config::ConfigManager<R>>()
        .ok_or_else(|| "ConfigManager 不可用".to_string())?;
    let workspace = cm.get_workspace_path();
    let active_id = cm
        .get_active_provider_id()
        .ok_or_else(|| "未配置活动 AI 引擎".to_string())?;
    let provider = cm
        .get_provider_by_id(&active_id)
        .ok_or_else(|| format!("活动 AI 引擎不存在: {active_id}"))?;
    Ok((provider, workspace))
}

/// 每回合读取：是否注入「情绪输出协议（前置结构头）」。
///
/// 开关 `emotion.output_prefix`，**默认开**（2026-10-14 用户决策；键缺失→true，用户显式存过的 false 原样尊重；设置页一键可关）。
/// 关态文本与历史版本逐字节相同（回归护栏，见 docs/情绪信号协议改造设计.md 第 0.1 节 Q2）；`ConfigManager` 不可用 → false。
/// 与 [`resolve_persona`] 同为回合启动一次的快照读取——采样循环中途不得再读全局配置。
pub(crate) fn resolve_emotion_prefix<R: tauri::Runtime>(app: &AppHandle<R>) -> bool {
    let cm = match app.try_state::<crate::config::ConfigManager<R>>() {
        Some(cm) => cm,
        None => return false,
    };
    cm.get::<bool>("emotion.output_prefix").unwrap_or(true)
}

/// 「运行准则区」的组装：运行准则 + （开关打开时）情绪输出协议片段。
///
/// 抽成纯函数有两个目的：
/// 1. **顺序约定可测**——情绪片段必须**紧跟准则之后**（同处稳定前缀；`tests` 固化）；
/// 2. **感知回合不注入**——`build_harness` 返回 `None` 时（TurnKind::Perception，空工具
///    单轮采样）情绪片段同样不注入：那条通路不产生用户可见输出，注入只是白占 token。
///
/// 片段逐字节稳定 → 开关不变时稳定前缀一字不改；开关切换只让前缀缓存作废一次。
fn harness_region(mode: &AgentMode, turn_kind: &TurnKind, emotion_prefix: bool) -> Vec<String> {
    let Some(harness) = crate::ai_chat::harness_prompt::build_harness(mode, turn_kind) else {
        return Vec::new();
    };
    let mut parts = vec![harness];
    if let Some(fragment) =
        crate::ai_chat::harness_prompt::emotion_protocol_fragment(emotion_prefix)
    {
        parts.push(fragment.to_string());
    }
    parts
}

pub(crate) fn build_env_block(workspace: &str) -> String {
    use chrono::Datelike;
    let now = chrono::Local::now();
    let wd = match now.weekday() {
        chrono::Weekday::Mon => "一",
        chrono::Weekday::Tue => "二",
        chrono::Weekday::Wed => "三",
        chrono::Weekday::Thu => "四",
        chrono::Weekday::Fri => "五",
        chrono::Weekday::Sat => "六",
        chrono::Weekday::Sun => "日",
    };
    let weekend = if matches!(now.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun) {
        "（周末）"
    } else {
        "（工作日）"
    };
    let time_str = now.format("%Y-%m-%d %H:%M").to_string();
    format!("<env>\n工作目录: {workspace}\n当前时间: {time_str} 周{wd}{weekend}\n</env>")
}

#[cfg(test)]
mod tests;
