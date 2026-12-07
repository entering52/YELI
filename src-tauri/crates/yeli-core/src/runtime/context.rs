// runtime 上下文管理器 — 照搬 codex ContextManager 职责（2026-08-27）
// 对应 codex: state/session.rs SessionState.history（ContextManager）+ session/token_budget.rs。
// 职责: 线程 in-memory 当前历史（压缩后视图）、token 记账（auto-compact 驱动数据）、
//       resume 时从 rollout 重建（最后一个 Compacted 之后的状态）、模型上下文窗口裁剪。
// 不变量: in-memory =「当前有效历史」；rollout = 全量审计线（含被替换历史）。

use crate::ai_chat::types::ChatMessage;

use super::history::{
    CompactedItem, ResponseItem, ResponseItemEnvelope, RolloutItem, RUNTIME_INSTRUCTION_LABEL,
};
use super::meter::{TurnMeter, TurnSample};

/// 默认上下文窗口（token）。Sonnet 5 实际支持 200k，充分利用模型能力。
/// auto-compact 阈值 = 窗口 × 动态比例（基于活跃度）。
pub const CONTEXT_WINDOW_DEFAULT: u64 = 200_000;
/// token 驱动 auto-compact 触发比例基线。自动压缩只是防爆窗兜底：窗口管理的主动权在模型
/// （`[meter]` + `context_fold`），阈值因此拉到窗口尾部。
pub const COMPACT_THRESHOLD_RATIO_BASE: f64 = 0.90;
/// 活跃会话压缩比例上限。
pub const COMPACT_THRESHOLD_RATIO_MAX: f64 = 0.92;
/// 低活跃会话压缩比例下限。
pub const COMPACT_THRESHOLD_RATIO_MIN: f64 = 0.85;
/// 窗口内保留的最大消息条目数（prompt 构建层裁剪；历史本体不删）。
pub const PROMPT_WINDOW_ITEMS: usize = 40;
/// 压缩后保留近期 user 消息的字符预算（对齐 codex COMPACT_USER_MESSAGE_MAX_TOKENS
/// ≈ 20k token；中文 ≈ chars/1.6 → 32k 字符）。保留 user 消息解决「压缩后用户近期意图丢失」。
pub const RETAINED_USER_MESSAGES_BUDGET_CHARS: usize = 32_000;

/// token 记账（对应 codex TokenCount 事件的数据侧）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub last_input_tokens: u64,
    pub last_output_tokens: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    /// 上一回合最终采样的缓存读 token（0 = 供应商未返回或未命中）。
    pub last_cache_read_tokens: u64,
    /// 上一回合最终采样的缓存写 token（0 = 供应商未返回或未写入）。
    pub last_cache_write_tokens: u64,
    /// 上一回合耗时（毫秒；0 = 未知）。
    pub last_turn_elapsed_ms: u64,
}

/// 会话活跃度指标（影响动态压缩阈值）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ActivityMetrics {
    /// 最近活跃窗口内的回合计数（用户消息回合）。
    pub recent_turn_count: u32,
    /// 最后一次活跃时间戳（毫秒）。
    pub last_active_ms: i64,
}

/// WorldState 块哈希（快照变化检测；DefaultHasher——非加密用途足够）。
pub(crate) fn world_block_hash(block: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    block.hash(&mut hasher);
    hasher.finish()
}

/// codex build_compacted_history 语义: 压缩后有效历史 = 近期 user 消息 + 摘要（置尾）。
/// 从被替换历史（replacement_history）倒序挑选最近 user 消息（字符预算内，超预算
/// 的最后一条截断），恢复正序。返回的 Vec 不含 Compacted 摘要本身。
fn recent_user_messages(replacement: Option<&[ResponseItemEnvelope]>) -> Vec<RolloutItem> {
    let Some(replacement) = replacement else {
        return Vec::new();
    };
    let mut budget = RETAINED_USER_MESSAGES_BUDGET_CHARS;
    let mut picked: Vec<ResponseItemEnvelope> = Vec::new();
    for env in replacement.iter().rev() {
        if budget == 0 {
            break;
        }
        let Some((role, content)) = env.item.as_message() else {
            continue;
        };
        if role != "user" {
            continue;
        }
        let chars = content.chars().count();
        if chars <= budget {
            budget -= chars;
            picked.push(env.clone());
        } else {
            let truncated: String = content.chars().take(budget).collect();
            picked.push(ResponseItemEnvelope {
                item: ResponseItem::message("user", truncated),
                turn_id: env.turn_id.clone(),
            });
            budget = 0;
        }
    }
    picked.reverse();
    picked.into_iter().map(RolloutItem::ResponseItem).collect()
}

/// 上下文管理器。
#[derive(Debug, Clone)]
pub struct ContextManager {
    items: Vec<RolloutItem>,
    usage: TokenUsage,
    context_window: u64,
    /// 模型自主折叠请求（`context_fold` 工具置位）。
    /// `None` = 无请求；`Some(None)` = 无摘要重置；`Some(Some(s))` = 以模型写的交接摘要折叠。
    /// turn 循环 take 消费（get-and-clear），Compacted 落盘时复位（窗口推进后旧请求作废）。
    pending_context_fold: Option<Option<String>>,
    /// 活跃度指标（动态压缩阈值计算输入）。
    activity: ActivityMetrics,
    /// Per-turn Meter（窗口累计 + 上轮采样）：`[meter]` 行的数据源，窗口推进时随 `usage.last_*` 一并清零。
    meter: TurnMeter,
}

impl Default for ContextManager {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            usage: TokenUsage::default(),
            context_window: CONTEXT_WINDOW_DEFAULT,
            pending_context_fold: None,
            activity: ActivityMetrics::default(),
            meter: TurnMeter::default(),
        }
    }
}

impl ContextManager {
    /// 从 rollout 全量条目重建「当前有效历史」：
    /// 逐条重放，遇到 Compacted → 历史整体替换为 [Compacted]（codex 同语义）。
    pub fn from_stored(items: Vec<RolloutItem>) -> Self {
        let mut ctx = ContextManager {
            items: Vec::new(),
            usage: TokenUsage::default(),
            context_window: CONTEXT_WINDOW_DEFAULT,
            pending_context_fold: None,
            activity: ActivityMetrics::default(),
            meter: TurnMeter::default(),
        };
        for item in items {
            match &item {
                RolloutItem::SessionMeta(_)
                | RolloutItem::InterAgentCommunication(_)
                | RolloutItem::Event(_)
                | RolloutItem::TurnInterrupted(_) => continue,
                // 回滚标记（codex 语义）: 重放到此点时丢弃最近 N 个回合——
                // 回滚跨 resume 持久生效（标记本身不进入模型上下文）。
                RolloutItem::ThreadRolledBack(e) => {
                    ctx.drop_last_n_turns(e.num_turns);
                }
                RolloutItem::WorldState(_) => {
                    ctx.items.push(item);
                }
                RolloutItem::Compacted(c) => {
                    // 压缩点: 替换历史（WorldState 快照同样被吸收进 replacement）。
                    // codex build_compacted_history 语义: 从 replacement_history
                    // 提取近期 user 消息 + 摘要（置尾）——压缩后用户近期意图不丢。
                    ctx.items.clear();
                    ctx.items
                        .extend(recent_user_messages(c.replacement_history.as_deref()));
                    ctx.items.push(item);
                }
                RolloutItem::ResponseItem(_) => {
                    ctx.items.push(item);
                }
            }
        }
        ctx
    }

    /// 运行中更新上下文窗口（Phase 6: 回合启动时按 provider 模型名回填——
    /// 200k 默认值只对 Claude 家族正确，128k/64k 模型需下调，否则超限硬失败
    /// 而非触发压缩）。window=0 忽略。
    pub fn set_context_window(&mut self, window: u64) {
        if window > 0 {
            self.context_window = window;
        }
    }

    /// 记录条目（调用方负责把返回的 item 交 rollout 追加）——活跃度指标在此更新。
    pub fn record(&mut self, item: RolloutItem) -> RolloutItem {
        match &item {
            RolloutItem::Compacted(c) => {
                self.items.clear();
                // codex build_compacted_history 语义: 保留近期 user 消息 + 摘要（置尾）。
                self.items
                    .extend(recent_user_messages(c.replacement_history.as_deref()));
                self.items.push(item.clone());
                // 新压缩窗口: 清 last_* 基线（对应 codex AutoCompactWindow::advance——
                // 压缩前请求的 input_tokens 不再描述当前上下文，阈值判定回落到
                // 历史字符估计，直至下一回合真实 usage 到达）。total_* 保留（会话累计）。
                self.usage.last_input_tokens = 0;
                self.usage.last_output_tokens = 0;
                self.usage.last_cache_read_tokens = 0;
                self.usage.last_cache_write_tokens = 0;
                self.usage.last_turn_elapsed_ms = 0;
                // Meter 窗口计数 + 上轮采样同步清零（context_fold / auto-compact 都经此 Compacted 落盘）。
                self.meter.reset_window();
                // 窗口推进（advance）: 待处理的折叠请求作废。
                self.pending_context_fold = None;
                // 压缩重置活跃度窗口（新窗口开始重新计数）。
                self.activity = ActivityMetrics::default();
            }
            RolloutItem::SessionMeta(_)
            | RolloutItem::InterAgentCommunication(_)
            | RolloutItem::Event(_)
            | RolloutItem::ThreadRolledBack(_)
            | RolloutItem::TurnInterrupted(_) => {}
            _ => {
                self.items.push(item.clone());
                // ResponseItem → 回合计数 +1。
                if matches!(item, RolloutItem::ResponseItem(_)) {
                    self.activity.recent_turn_count =
                        self.activity.recent_turn_count.saturating_add(1);
                    self.activity.last_active_ms = chrono::Utc::now().timestamp_millis();
                }
            }
        }
        item
    }

    /// 丢弃最近 N 个回合（thread_rollback / from_stored 回滚标记重放共用）。
    /// 回合按 ResponseItem.turn_id 分组（倒序收集 N 个不同 turn_id 后整组移除）。
    /// 返回移除的条目数。
    pub fn drop_last_n_turns(&mut self, num_turns: u32) -> usize {
        let mut turn_ids: Vec<String> = Vec::new();
        for item in self.items.iter().rev() {
            if let RolloutItem::ResponseItem(env) = item {
                if let Some(tid) = &env.turn_id {
                    if !turn_ids.contains(tid) {
                        turn_ids.push(tid.clone());
                        if turn_ids.len() as u32 >= num_turns {
                            break;
                        }
                    }
                }
            }
        }
        let drop_set: std::collections::HashSet<&String> = turn_ids.iter().collect();
        let before = self.items.len();
        self.items.retain(|item| match item {
            RolloutItem::ResponseItem(env) => match &env.turn_id {
                Some(tid) => !drop_set.contains(tid),
                None => true,
            },
            _ => true,
        });
        before - self.items.len()
    }

    pub fn items(&self) -> &[RolloutItem] {
        &self.items
    }

    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    /// 更新 token 记账（run_chat_stream Usage 事件 → turn loop 调用）。
    pub fn record_usage(&mut self, input_tokens: u64, output_tokens: u64) {
        self.usage.last_input_tokens = input_tokens;
        self.usage.last_output_tokens = output_tokens;
        self.usage.total_input_tokens += input_tokens;
        self.usage.total_output_tokens += output_tokens;
    }

    /// 回合遥测：最终采样的缓存读/写 token 与回合耗时。
    /// 与 `record_usage` 同一回合成对调用；压缩重置基线时随 `last_*` 一并清零。
    pub fn record_turn_metrics(&mut self, cache_read: u64, cache_write: u64, elapsed_ms: u64) {
        self.usage.last_cache_read_tokens = cache_read;
        self.usage.last_cache_write_tokens = cache_write;
        self.usage.last_turn_elapsed_ms = elapsed_ms;
    }

    /// 回合结束记账的唯一入口：token 记账 + 回合遥测 + Meter 采样一次到位。
    /// `cache_read = None` 表示供应商没返回缓存读数据（Meter 不显示命中率）。
    pub fn record_turn_sample(
        &mut self,
        input_tokens: u64,
        output_tokens: u64,
        cache_read: Option<u64>,
        cache_write: u64,
        elapsed_ms: u64,
    ) {
        self.record_usage(input_tokens, output_tokens);
        self.record_turn_metrics(cache_read.unwrap_or(0), cache_write, elapsed_ms);
        self.meter.record(TurnSample {
            input_tokens,
            output_tokens,
            cache_read_tokens: cache_read,
            elapsed_ms,
        });
    }

    /// `[meter]` 行（Per-turn Meter）。空会话（无上下文估算且无采样）返回 `None`——没有可喂的信息。
    pub fn render_meter(&self) -> Option<String> {
        let est = self.estimated_context_tokens();
        (est > 0 || self.meter.last().is_some())
            .then(|| self.meter.render(est, self.context_window))
    }

    pub fn meter(&self) -> &TurnMeter {
        &self.meter
    }

    pub fn usage(&self) -> TokenUsage {
        self.usage
    }

    /// 当前模型上下文窗口（token）。
    pub fn context_window(&self) -> u64 {
        self.context_window
    }

    /// 当前上下文 token 估计: 优先用最近一次真实 input_tokens（含历史+system），
    /// 无记录时用字符启发（中文 ≈ chars / 1.6）。
    pub fn estimated_context_tokens(&self) -> u64 {
        if self.usage.last_input_tokens > 0 {
            return self.usage.last_input_tokens;
        }
        let chars: usize = self
            .items
            .iter()
            .filter_map(|i| match i {
                RolloutItem::ResponseItem(env) => env
                    .item
                    .as_message()
                    .map(|(_, c)| c.chars().count())
                    .or_else(|| {
                        env.item.as_runtime_instruction().map(|c| {
                            c.chars().count() + RUNTIME_INSTRUCTION_LABEL.chars().count() + 2
                        })
                    }),
                RolloutItem::Compacted(c) => Some(c.message.chars().count()),
                _ => None,
            })
            .sum();
        (chars as f64 / 1.6) as u64
    }

    /// auto-compact 阈值（token）——活跃度自适应。
    /// 低活跃（近期回合少）→ 略早压缩（MIN），高活跃 → 略晚压缩（MAX）；区间整体贴近窗口尾部。
    pub fn auto_compact_threshold(&self) -> u64 {
        let ratio = self.dynamic_compact_ratio();
        (self.context_window as f64 * ratio) as u64
    }

    /// 动态压缩比率：根据 recent_turn_count 在 [MIN, BASE, MAX] 区间调整。
    /// 阈值定标: 5 回合以下 MIN（低活跃快速压缩），10+ 回合 MAX（高活跃保留上下文）。
    fn dynamic_compact_ratio(&self) -> f64 {
        let turns = self.activity.recent_turn_count;
        match turns {
            0..=5 => COMPACT_THRESHOLD_RATIO_MIN,
            6..=9 => {
                // 线性插值: MIN → BASE (turns 6→9 映射到 0.0→1.0)。
                let t = (turns - 6) as f64 / 3.0;
                COMPACT_THRESHOLD_RATIO_MIN
                    + t * (COMPACT_THRESHOLD_RATIO_BASE - COMPACT_THRESHOLD_RATIO_MIN)
            }
            10..=14 => COMPACT_THRESHOLD_RATIO_BASE,
            15..=19 => {
                // 线性插值: BASE → MAX (turns 15→19 映射到 0.0→1.0)。
                let t = (turns - 15) as f64 / 4.0;
                COMPACT_THRESHOLD_RATIO_BASE
                    + t * (COMPACT_THRESHOLD_RATIO_MAX - COMPACT_THRESHOLD_RATIO_BASE)
            }
            _ => COMPACT_THRESHOLD_RATIO_MAX,
        }
    }

    /// 是否应触发压缩（pre-sampling 检查；对应 codex token_limit_reached）。
    pub fn should_compact(&self) -> bool {
        self.estimated_context_tokens() >= self.auto_compact_threshold()
    }

    /// 模型请求折叠上下文（`context_fold` 工具）。`summary` 为 `Some` 时以其作为交接摘要，
    /// 为 `None` 则无摘要重置；重复请求以最后一次为准。
    pub fn request_context_fold(&mut self, summary: Option<String>) {
        self.pending_context_fold = Some(summary);
    }

    /// 取走折叠请求（get-and-clear）。外层 `None` = 无请求；内层即请求携带的摘要。
    /// turn 循环 post-sampling 消费: should_roll_over = needs_follow_up && (take || token_limit)。
    pub fn take_context_fold_request(&mut self) -> Option<Option<String>> {
        self.pending_context_fold.take()
    }

    /// 压缩执行方调用: 以 CompactedItem 替换全部历史（usage 基线重置语义同 record）。
    pub fn apply_compaction(&mut self, compacted: CompactedItem) {
        self.record(RolloutItem::Compacted(compacted));
    }

    /// 构建模型上下文消息（system 段由调用方拼装，此处只产出历史 + 摘要段）。
    /// - Compacted → system 消息「<历史摘要>」
    /// - Message → 原角色原文本（窗口裁剪: 保留最近 PROMPT_WINDOW_ITEMS 条）
    /// - Reasoning/FunctionCall/FunctionCallOutput → 跳过（run_chat_stream 的工具反馈轮
    ///   在回合内自持上下文；跨回合仅保留对话消息——与本项目 LLM 协议一致）
    pub fn prompt_history_messages(&self) -> Vec<ChatMessage> {
        self.prompt_history_messages_for_turn(&[], &[])
    }

    pub(crate) fn prompt_history_messages_for_turn(
        &self,
        active_turn_ids: &[&str],
        represented_user_turn_ids: &[&str],
    ) -> Vec<ChatMessage> {
        let mut out = Vec::new();
        let mut window: Vec<ChatMessage> = Vec::new();
        for item in &self.items {
            match item {
                RolloutItem::Compacted(c) => {
                    out.push(ChatMessage {
                        role: "system".into(),
                        content: format!("<历史摘要>\n{}\n</历史摘要>", c.message),
                    });
                }
                RolloutItem::ResponseItem(env) => {
                    if let Some((role, content)) = env.item.as_message() {
                        if role == "user"
                            && env
                                .turn_id
                                .as_deref()
                                .is_some_and(|id| represented_user_turn_ids.contains(&id))
                        {
                            continue;
                        }
                        window.push(ChatMessage {
                            role: role.to_string(),
                            content: content.to_string(),
                        });
                    } else if let Some(content) = env.item.as_runtime_instruction() {
                        window.push(ChatMessage {
                            role: "user".into(),
                            content: format!(
                                "{}:\n{content}",
                                if env
                                    .turn_id
                                    .as_deref()
                                    .is_some_and(|id| active_turn_ids.contains(&id))
                                {
                                    super::history::ACTIVE_INSTRUCTION_LABEL
                                } else {
                                    RUNTIME_INSTRUCTION_LABEL
                                }
                            ),
                        });
                    }
                }
                _ => {}
            }
        }
        let start = window.len().saturating_sub(PROMPT_WINDOW_ITEMS);
        for msg in &window[start..] {
            out.push(msg.clone());
        }
        out
    }

    /// 序列化全量当前历史（压缩摘要 LLM 输入用）。
    pub fn serialize_for_summary(&self) -> String {
        let mut parts = Vec::new();
        for item in &self.items {
            match item {
                RolloutItem::Compacted(c) => {
                    parts.push(format!("[已有摘要]: {}", c.message));
                }
                RolloutItem::ResponseItem(env) => {
                    if let Some((role, content)) = env.item.as_message() {
                        let head: String = content.chars().take(600).collect();
                        parts.push(format!("[{role}]: {head}"));
                    } else if let Some(content) = env.item.as_runtime_instruction() {
                        let head: String = content.chars().take(600).collect();
                        parts.push(format!("[{RUNTIME_INSTRUCTION_LABEL}]: {head}"));
                    }
                }
                _ => {}
            }
        }
        // 从尾部往前保留，总预算 24000 字节（对齐 codex COMPACT_USER_MESSAGE_MAX_TOKENS 量级）。
        let mut budget = 24_000usize;
        let mut kept = Vec::new();
        for part in parts.iter().rev() {
            let len = part.len();
            if len > budget {
                break;
            }
            budget -= len;
            kept.push(part.clone());
        }
        kept.reverse();
        let omitted = parts.len() - kept.len();
        if omitted > 0 {
            format!("（更早的 {omitted} 条已省略）\n{}", kept.join("\n"))
        } else {
            kept.join("\n")
        }
    }
}

#[cfg(test)]
mod tests;
