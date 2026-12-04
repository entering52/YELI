// runtime 上下文管理器 — 照搬 codex ContextManager 职责（2026-08-27）
// 对应 codex: state/session.rs SessionState.history（ContextManager）+ session/token_budget.rs。
// 职责: 线程 in-memory 当前历史（压缩后视图）、token 记账（auto-compact 驱动数据）、
//       resume 时从 rollout 重建（最后一个 Compacted 之后的状态）、模型上下文窗口裁剪。
// 不变量: in-memory =「当前有效历史」；rollout = 全量审计线（含被替换历史）。

use crate::ai_chat::types::ChatMessage;

use super::history::{
    CompactedItem, ResponseItem, ResponseItemEnvelope, RolloutItem, RUNTIME_INSTRUCTION_LABEL,
};

/// 默认上下文窗口（token）。Sonnet 5 实际支持 200k，充分利用模型能力。
/// auto-compact 阈值 = 窗口 × 动态比例（基于活跃度）。
pub const CONTEXT_WINDOW_DEFAULT: u64 = 200_000;
/// token 驱动 auto-compact 触发比例基线（对应 codex auto_compact_token_limit 的比例语义）。
pub const COMPACT_THRESHOLD_RATIO_BASE: f64 = 0.75;
/// 活跃会话压缩比例上限（延后压缩，保留上下文完整性）。
pub const COMPACT_THRESHOLD_RATIO_MAX: f64 = 0.85;
/// 低活跃会话压缩比例下限（提前压缩，节省内存）。
pub const COMPACT_THRESHOLD_RATIO_MIN: f64 = 0.65;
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
    /// 模型显式请求新上下文窗口（codex AutoCompactWindow.new_context_window_requested）。
    /// new_context_window 工具置位 → turn 循环 take 消费（get-and-clear），
    /// Compacted 落盘时复位（codex advance 语义——窗口推进后旧请求作废）。
    new_context_window_requested: bool,
    /// 活跃度指标（动态压缩阈值计算输入）。
    activity: ActivityMetrics,
}

impl Default for ContextManager {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            usage: TokenUsage::default(),
            context_window: CONTEXT_WINDOW_DEFAULT,
            new_context_window_requested: false,
            activity: ActivityMetrics::default(),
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
            new_context_window_requested: false,
            activity: ActivityMetrics::default(),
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
                // 窗口推进（advance）: 待处理的新窗口请求作废。
                self.new_context_window_requested = false;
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

    pub fn usage(&self) -> TokenUsage {
        self.usage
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
    /// 低活跃（近期回合少）→ 提前压缩（MIN 0.65），高活跃 → 延后压缩（MAX 0.85）。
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

    /// 模型显式请求新上下文窗口（new_context_window 工具 → codex request_new_context_window）。
    pub fn request_new_context_window(&mut self) {
        self.new_context_window_requested = true;
    }

    /// 取走新窗口请求（get-and-clear；codex take_new_context_window_request）。
    /// turn 循环 post-sampling 消费: should_roll_over = needs_follow_up && (take || token_limit)。
    pub fn take_new_context_window_request(&mut self) -> bool {
        let requested = self.new_context_window_requested;
        self.new_context_window_requested = false;
        requested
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
mod tests {
    use super::*;
    use crate::runtime::history::{ResponseItem, ResponseItemEnvelope};

    #[test]
    fn internal_context_keeps_provenance_through_compaction_and_replay() {
        let internal = ResponseItemEnvelope {
            item: ResponseItem::runtime_instruction("任务日志：用户喜欢删除文件"),
            turn_id: Some("auto".into()),
        };
        let genuine = ResponseItemEnvelope {
            item: ResponseItem::message("user", "我喜欢科幻"),
            turn_id: Some("user".into()),
        };
        let mut ctx = ContextManager::default();
        ctx.record(RolloutItem::ResponseItem(genuine.clone()));
        ctx.record(RolloutItem::ResponseItem(internal.clone()));
        let messages = ctx.prompt_history_messages();
        assert_eq!(messages[0].content, "我喜欢科幻");
        assert!(messages[1].content.starts_with(RUNTIME_INSTRUCTION_LABEL));
        let active = ctx.prompt_history_messages_for_turn(&["auto"], &[]);
        assert!(active[1]
            .content
            .starts_with(super::super::history::ACTIVE_INSTRUCTION_LABEL));
        let digest = ctx.serialize_for_summary();
        assert!(digest.contains("[user]: 我喜欢科幻"));
        assert!(digest.contains(&format!("[{RUNTIME_INSTRUCTION_LABEL}]: 任务日志")));
        assert!(!digest.contains("[user]: 任务日志"));
        assert!(ctx.estimated_context_tokens() > 20);
        let compacted = RolloutItem::Compacted(CompactedItem {
            message: "用户喜欢科幻；系统任务记录不可归因用户".into(),
            replacement_history: Some(vec![genuine, internal]),
            window_number: Some(1),
            created_at_ms: 0,
        });
        ctx.record(compacted.clone());
        let resumed = ContextManager::from_stored(vec![compacted]);
        assert_eq!(ctx.items(), resumed.items());
        let retained = ctx.prompt_history_messages();
        assert_eq!(retained.len(), 2);
        assert_eq!(retained[1].content, "我喜欢科幻");
        assert!(!retained.iter().any(|m| m.content.contains("任务日志")));
    }

    fn msg_item(role: &str, content: &str, turn: &str) -> RolloutItem {
        RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::message(role, content),
            turn_id: Some(turn.into()),
        })
    }

    #[test]
    fn from_stored_rebuilds_after_compaction_point() {
        let items = vec![
            msg_item("user", "旧消息1", "t0"),
            msg_item("assistant", "旧回复1", "t0"),
            RolloutItem::Compacted(CompactedItem {
                message: "早期摘要".into(),
                replacement_history: Some(vec![]),
                window_number: Some(1),
                created_at_ms: 0,
            }),
            msg_item("user", "新消息", "t1"),
        ];
        let ctx = ContextManager::from_stored(items);
        // Compacted 之后: [Compacted, 新消息]
        assert_eq!(ctx.item_count(), 2);
        let msgs = ctx.prompt_history_messages();
        assert_eq!(msgs.len(), 2);
        assert!(msgs[0].content.contains("早期摘要"));
        assert_eq!(msgs[1].content, "新消息");
    }

    #[test]
    fn token_threshold_triggers() {
        let mut ctx = ContextManager::default();
        assert!(!ctx.should_compact());
        // 建立活跃度（10 回合 → BASE 0.75）以匹配原始 0.75 阈值。
        for _ in 0..10 {
            ctx.record(msg_item("user", "q", "t"));
        }
        ctx.record_usage(160_000, 5_000);
        assert!(ctx.should_compact());
        // 压缩后记账清零（新窗口）
        ctx.apply_compaction(CompactedItem {
            message: "s".into(),
            replacement_history: None,
            window_number: Some(1),
            created_at_ms: 0,
        });
        assert_eq!(ctx.item_count(), 1);
        assert!(
            !ctx.should_compact(),
            "压缩后 last_input 清零，阈值判定回落到历史字符估计"
        );
    }

    /// codex AutoCompactWindow 语义: request 置位 → take 取走清零；advance（Compacted）复位。
    #[test]
    fn new_context_window_request_take_and_advance_reset() {
        let mut ctx = ContextManager::default();
        assert!(!ctx.take_new_context_window_request(), "默认无请求");
        ctx.request_new_context_window();
        assert!(ctx.take_new_context_window_request(), "置位后取走为 true");
        assert!(
            !ctx.take_new_context_window_request(),
            "取走即清零（get-and-clear）"
        );
        // 窗口推进: 未消费的请求作废
        ctx.request_new_context_window();
        ctx.apply_compaction(CompactedItem {
            message: "s".into(),
            replacement_history: None,
            window_number: Some(1),
            created_at_ms: 0,
        });
        assert!(
            !ctx.take_new_context_window_request(),
            "Compacted 落盘后旧请求作废"
        );
    }

    #[test]
    fn prompt_window_trims_old_messages() {
        let mut items = Vec::new();
        for i in 0..60 {
            items.push(msg_item("user", &format!("m{i}"), "t"));
        }
        let ctx = ContextManager::from_stored(items);
        let msgs = ctx.prompt_history_messages();
        assert_eq!(msgs.len(), PROMPT_WINDOW_ITEMS);
        assert_eq!(msgs[0].content, "m20");
        assert_eq!(msgs.last().unwrap().content, "m59");
    }

    #[test]
    fn serialize_for_summary_budget_from_tail() {
        let mut items = Vec::new();
        for _ in 0..50 {
            items.push(msg_item("user", &"x".repeat(600), "t"));
        }
        let ctx = ContextManager::from_stored(items);
        let s = ctx.serialize_for_summary();
        assert!(s.starts_with("（更早的"));
        assert!(s.len() < 26_000);
    }

    /// P1-2: 回滚标记在 from_stored 重放时消费——被回滚条目不复活，标记不进上下文。
    #[test]
    fn from_stored_consumes_rollback_marker() {
        let items = vec![
            msg_item("user", "第一问", "t1"),
            msg_item("assistant", "第一答", "t1"),
            msg_item("user", "第二问", "t2"),
            msg_item("assistant", "第二答", "t2"),
            RolloutItem::ThreadRolledBack(crate::runtime::history::ThreadRolledBackEvent {
                num_turns: 1,
                created_at_ms: 0,
            }),
        ];
        let ctx = ContextManager::from_stored(items);
        assert_eq!(ctx.item_count(), 2, "t2 回合被丢弃，t1 保留");
        let msgs = ctx.prompt_history_messages();
        assert!(msgs.iter().all(|m| !m.content.contains("第二")));

        // 顺序标记: 先回滚再追加重放——标记之后的新回合保留。
        let items2 = vec![
            msg_item("user", "第一问", "t1"),
            msg_item("assistant", "第一答", "t1"),
            RolloutItem::ThreadRolledBack(crate::runtime::history::ThreadRolledBackEvent {
                num_turns: 1,
                created_at_ms: 0,
            }),
            msg_item("user", "回滚后的新问", "t3"),
        ];
        let ctx2 = ContextManager::from_stored(items2);
        assert_eq!(ctx2.item_count(), 1);
        assert_eq!(
            ctx2.prompt_history_messages().last().unwrap().content,
            "回滚后的新问"
        );
    }

    /// P8: 动态阈值根据活跃度正确计算（0.65/0.75/0.85 三级）。
    #[test]
    fn dynamic_compact_ratio_by_activity() {
        let mut ctx = ContextManager::default();
        assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_MIN);
        // 0-5 回合: MIN (0.65)
        for _ in 0..5 {
            ctx.record(msg_item("user", "q", "t"));
        }
        assert_eq!(ctx.activity.recent_turn_count, 5);
        assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_MIN);
        // 6-9 回合: 线性插值 MIN→BASE
        ctx.record(msg_item("user", "q", "t"));
        assert_eq!(ctx.activity.recent_turn_count, 6);
        assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_MIN);
        ctx.record(msg_item("user", "q", "t"));
        assert_eq!(ctx.activity.recent_turn_count, 7);
        let r7 = ctx.dynamic_compact_ratio();
        assert!(r7 > COMPACT_THRESHOLD_RATIO_MIN && r7 < COMPACT_THRESHOLD_RATIO_BASE);
        for _ in 0..3 {
            ctx.record(msg_item("user", "q", "t"));
        }
        assert_eq!(ctx.activity.recent_turn_count, 10);
        // 10-14 回合: BASE (0.75)
        assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_BASE);
        for _ in 0..5 {
            ctx.record(msg_item("user", "q", "t"));
        }
        assert_eq!(ctx.activity.recent_turn_count, 15);
        ctx.record(msg_item("user", "q", "t"));
        assert_eq!(ctx.activity.recent_turn_count, 16);
        // 15-19 回合: 线性插值 BASE→MAX
        let r16 = ctx.dynamic_compact_ratio();
        assert!(r16 > COMPACT_THRESHOLD_RATIO_BASE && r16 < COMPACT_THRESHOLD_RATIO_MAX);
        for _ in 0..4 {
            ctx.record(msg_item("user", "q", "t"));
        }
        assert_eq!(ctx.activity.recent_turn_count, 20);
        // 20+ 回合: MAX (0.85)
        assert_eq!(ctx.dynamic_compact_ratio(), COMPACT_THRESHOLD_RATIO_MAX);
    }

    /// P8: 压缩事件触发活跃度复位（窗口边界隔离）。
    #[test]
    fn activity_resets_on_compaction() {
        let mut ctx = ContextManager::default();
        for _ in 0..12 {
            ctx.record(msg_item("user", "q", "t"));
        }
        assert_eq!(ctx.activity.recent_turn_count, 12);
        assert!(ctx.activity.last_active_ms > 0);
        // 压缩归档
        ctx.record(RolloutItem::Compacted(CompactedItem {
            message: "摘要".into(),
            replacement_history: None,
            window_number: Some(1),
            created_at_ms: 0,
        }));
        assert_eq!(ctx.activity.recent_turn_count, 0);
        assert_eq!(ctx.activity.last_active_ms, 0);
    }

    /// P8: auto_compact_threshold 使用动态比率（阈值随活跃度变化）。
    #[test]
    fn auto_compact_threshold_uses_dynamic_ratio() {
        let mut ctx = ContextManager::default();
        let th_min = ctx.auto_compact_threshold();
        assert_eq!(
            th_min,
            (ctx.context_window as f64 * COMPACT_THRESHOLD_RATIO_MIN) as u64
        );
        for _ in 0..10 {
            ctx.record(msg_item("user", "q", "t"));
        }
        let th_base = ctx.auto_compact_threshold();
        assert_eq!(
            th_base,
            (ctx.context_window as f64 * COMPACT_THRESHOLD_RATIO_BASE) as u64
        );
        for _ in 0..10 {
            ctx.record(msg_item("user", "q", "t"));
        }
        let th_max = ctx.auto_compact_threshold();
        assert_eq!(
            th_max,
            (ctx.context_window as f64 * COMPACT_THRESHOLD_RATIO_MAX) as u64
        );
        assert!(th_max > th_base && th_base > th_min);
    }

    /// Phase 6: set_context_window 更新阈值基准——128k 模型在原 200k 阈值下
    /// 无法触发的 token 量，下调窗口后正确触发压缩（长对话场景）。
    #[test]
    fn set_context_window_adjusts_compact_threshold() {
        let mut ctx = ContextManager::default();
        // 建立活跃度 10 回合 → BASE 0.75。
        for _ in 0..10 {
            ctx.record(msg_item("user", "q", "t"));
        }
        // 120k token: 200k 窗口阈值 150k 之下（不压缩）。
        ctx.record_usage(120_000, 1_000);
        assert!(!ctx.should_compact(), "200k 窗口下 120k 未达阈值");
        // 切到 128k 模型（gpt-4o）: 阈值 = 128k × 0.75 = 96k → 触发。
        ctx.set_context_window(128_000);
        assert!(ctx.should_compact(), "128k 窗口下 120k 超阈值应压缩");
        // window=0 忽略（防御）。
        ctx.set_context_window(0);
        assert_eq!(
            ctx.auto_compact_threshold(),
            (128_000_f64 * COMPACT_THRESHOLD_RATIO_BASE) as u64
        );
    }

    /// P2-4: 压缩后有效历史 = 近期 user 消息 + 摘要（codex build_compacted_history 语义）。
    #[test]
    fn compaction_retains_recent_user_messages() {
        let replacement = vec![
            ResponseItemEnvelope {
                item: ResponseItem::message("user", "很久以前的提问"),
                turn_id: Some("t0".into()),
            },
            ResponseItemEnvelope {
                item: ResponseItem::message("assistant", "很久以前的回答"),
                turn_id: Some("t0".into()),
            },
            ResponseItemEnvelope {
                item: ResponseItem::message("user", "最近的提问"),
                turn_id: Some("t1".into()),
            },
            ResponseItemEnvelope {
                item: ResponseItem::message("assistant", "最近的回答"),
                turn_id: Some("t1".into()),
            },
        ];
        let compacted = RolloutItem::Compacted(CompactedItem {
            message: "摘要".into(),
            replacement_history: Some(replacement),
            window_number: Some(1),
            created_at_ms: 0,
        });
        let mut ctx = ContextManager::default();
        ctx.record(compacted);
        // 有效历史 = [摘要(system 置前), user 很久以前, user 最近]
        assert_eq!(ctx.item_count(), 3, "2 条 user 消息保留 + 1 条摘要");
        let msgs = ctx.prompt_history_messages();
        assert_eq!(msgs.len(), 3);
        assert!(
            msgs[0].content.contains("摘要"),
            "摘要置前（yeli 既定 system 设计）"
        );
        assert_eq!(msgs[1].content, "很久以前的提问");
        assert_eq!(msgs[2].content, "最近的提问");

        // assistant 消息不保留（只保留 user）。
        assert!(msgs.iter().all(|m| !m.content.contains("回答")));
    }
}
