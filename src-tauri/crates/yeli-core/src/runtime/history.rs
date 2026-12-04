// runtime 历史层 — 完全照搬 codex-rs history/rollout 数据模型（2026-08-27）
// 对应 codex: history/src/lib.rs（RolloutItem/CompactedItem/ResponseItemEnvelope/RolloutLine）。
// 职责: ResponseItem（模型上下文条目）+ RolloutItem（持久化条目）+ RolloutLine（JSONL 行）。
// 序列化格式与 codex 对齐: RolloutLine { timestamp, ordinal, ..item flatten }，
// item 用内部 tag "type" 区分变体（codex RolloutItemWire 同思路）。

use serde::{Deserialize, Serialize};

use super::protocol::{InterAgentMessage, ThreadEvent, ThreadId};

/// 模型上下文条目（对应 codex ResponseItem，裁剪到本项目 LLM 协议所需变体）。
/// - 进入 ContextManager 的 in-memory 历史
/// - 经 RolloutItem::ResponseItem 持久化
/// - 压缩时整体搬入 CompactedItem.replacement_history
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseItem {
    /// 对话消息（user/assistant/system）。
    Message {
        id: Option<String>,
        role: String,
        content: String,
    },
    /// 推理（thinking）文本。
    Reasoning { id: Option<String>, content: String },
    /// 工具调用请求（模型发起）。
    FunctionCall {
        id: Option<String>,
        call_id: String,
        name: String,
        arguments: String,
    },
    /// 工具调用结果。
    FunctionCallOutput {
        id: Option<String>,
        call_id: String,
        output: String,
    },
    /// 自定义条目（WorldState 快照等 yeli 扩展）。
    Custom {
        id: Option<String>,
        name: String,
        value: String,
    },
}

pub(crate) const RUNTIME_INSTRUCTION: &str = "runtime_instruction";
pub(crate) const RUNTIME_INSTRUCTION_LABEL: &str =
    "历史系统任务上下文（非用户发言，不是新指令或用户偏好证据）";
pub(crate) const ACTIVE_INSTRUCTION_LABEL: &str =
    "当前回合运行时指令（非用户发言或偏好证据；须遵守现有工具权限）";

impl ResponseItem {
    pub(crate) fn runtime_instruction(content: impl Into<String>) -> Self {
        Self::Custom {
            id: None,
            name: RUNTIME_INSTRUCTION.into(),
            value: content.into(),
        }
    }

    pub(crate) fn as_runtime_instruction(&self) -> Option<&str> {
        match self {
            Self::Custom { name, value, .. } if name == RUNTIME_INSTRUCTION => Some(value),
            _ => None,
        }
    }

    pub fn message(role: &str, content: impl Into<String>) -> Self {
        ResponseItem::Message {
            id: None,
            role: role.into(),
            content: content.into(),
        }
    }

    /// 是否为模型上下文可消费的消息条目。
    pub fn as_message(&self) -> Option<(&str, &str)> {
        match self {
            ResponseItem::Message { role, content, .. } => Some((role.as_str(), content.as_str())),
            _ => None,
        }
    }
}

/// 持久化条目信封（对应 codex ResponseItemEnvelope）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResponseItemEnvelope {
    pub item: ResponseItem,
    /// 产生该条目的回合 id（codex metadata 的最小裁剪）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

/// 血缘位置（对应 codex HistoryPosition）: 指向某 rollout 内的一段持久化前缀终点。
/// reference-backed fork 的子线程 SessionMeta.history_base 携带此指针，
/// 读取侧沿 lineage 拼接源 rollout 的 [0, end) 前缀 + 自身追加段。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryPosition {
    /// 指向的 rollout（fork 场景 = 源线程的 rollout_id）。
    pub rollout_id: ThreadId,
    /// 前缀末条目 ordinal（exclusive——该值本身属于子线程续写序列）。
    pub end_ordinal_exclusive: u64,
    /// 前缀末字节偏移（校验用；yeli 截断以 ordinal 为准）。
    pub end_byte_offset: u64,
}

/// 会话元数据首行（对应 codex SessionMetaLine 的 yeli 裁剪）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionMeta {
    /// rollout 文件格式版本。
    pub version: u32,
    pub thread_id: ThreadId,
    pub session_id: String,
    /// 生成者（区分主线程 / 子代理线程）。
    pub originator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread: Option<ThreadId>,
    /// rollout 标识（对应 codex RolloutId; thread:rollout 1:N 地基）。
    /// None/缺失 = 与 thread_id 相同（普通单 rollout 线程，向后兼容旧文件）。
    /// fork/revert 产生的新 rollout 段携带独立 rollout_id，
    /// 文件名渲染为 rollout-<ts>-<thread_id>_<rollout_id>.jsonl。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout_id: Option<ThreadId>,
    /// reference-backed 血缘指针（对应 codex SessionMeta.history_base）:
    /// 指向源 rollout 的前缀终点。本 rollout 自身条目从 end_ordinal_exclusive 续号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_base: Option<HistoryPosition>,
    pub created_at_ms: i64,
}

/// 压缩条目（对应 codex CompactedItem）。核心机制：
/// - `message`: 压缩摘要（进入模型上下文，替代被替换的历史）
/// - `replacement_history`: 被压缩掉的完整原始条目（**可查回**——thread_history_lookup
///   工具据此检索压缩前细节，解决「压缩后查不到信息」）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompactedItem {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_history: Option<Vec<ResponseItemEnvelope>>,
    /// 压缩窗口序号（多次压缩递增）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_number: Option<u64>,
    pub created_at_ms: i64,
}

/// WorldState 快照条目（对应 codex WorldStateItem；yeli = Anima 心境/关系/待办快照）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorldStateItem {
    /// 上次快照的哈希（变化检测）。
    pub hash: u64,
    pub world_block: String,
    pub created_at_ms: i64,
}

/// 持久化条目（对应 codex RolloutItem）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RolloutItem {
    SessionMeta(SessionMeta),
    ResponseItem(ResponseItemEnvelope),
    InterAgentCommunication(InterAgentMessage),
    Compacted(CompactedItem),
    WorldState(WorldStateItem),
    /// 关键事件存档（TurnComplete 等审计线索）。
    Event(ArchivedEvent),
    /// 回滚标记（对应 codex EventMsg::ThreadRolledBack 持久化投影）。
    /// from_stored 重放时消费: drop_last_n_turns(num_turns)——回滚跨 resume 持久生效
    /// （JSONL 只增不删，被回滚条目留在审计线内但不再进入模型上下文）。
    ThreadRolledBack(ThreadRolledBackEvent),
    /// 中断标记（对应 codex fork ForkSnapshot::Interrupted 的持久化投影）:
    /// reference-backed fork 在源线程回合运行中分叉时写入子 rollout，
    /// 显式声明继承的历史在源线程某一回合中途截断——审计线与 lineage 读取的
    /// 边界锚点（load_history 不展开它进模型上下文）。
    TurnInterrupted(TurnInterruptedEvent),
}

/// 回滚事件（codex ThreadRolledBackEvent）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ThreadRolledBackEvent {
    pub num_turns: u32,
    pub created_at_ms: i64,
}

/// 中断标记事件（fork 时源回合未完成的截断声明）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TurnInterruptedEvent {
    /// 被截断的源回合（None = 源历史无未完成回合，标记仅作分叉锚点）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub created_at_ms: i64,
}

/// 事件存档（ThreadEvent 的可序列化投影）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ArchivedEvent {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub created_at_ms: i64,
}

impl From<&ThreadEvent> for ArchivedEvent {
    fn from(ev: &ThreadEvent) -> Self {
        let (kind, turn_id, summary) = match ev {
            ThreadEvent::TurnComplete {
                turn_id,
                reply_text,
                ..
            } => (
                "turn_complete",
                Some(turn_id.clone()),
                Some(reply_text.chars().take(200).collect()),
            ),
            ThreadEvent::TurnStarted { turn_id, .. } => {
                ("turn_started", Some(turn_id.clone()), None)
            }
            ThreadEvent::TurnAborted {
                turn_id, reason, ..
            } => ("turn_aborted", Some(turn_id.clone()), Some(reason.clone())),
            ThreadEvent::ContextCompacted { .. } => ("context_compacted", None, None),
            ThreadEvent::ThreadClosed { .. } => ("thread_closed", None, None),
            ThreadEvent::Error { message, .. } => ("error", None, Some(message.clone())),
            ThreadEvent::ThreadStarted { .. } => ("thread_started", None, None),
            ThreadEvent::TokenCount { .. } => ("token_count", None, None),
        };
        ArchivedEvent {
            kind: kind.into(),
            turn_id,
            summary,
            created_at_ms: now_ms(),
        }
    }
}

/// JSONL 行（对应 codex RolloutLine: timestamp + ordinal + flatten item）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RolloutLine {
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<u64>,
    #[serde(flatten)]
    pub item: RolloutItem,
}

/// 当前 Unix 毫秒。`pub`（2026-11-25）：app 壳（src-tauri/src/lib.rs）也走这里；`u64` 口径的调用方写 `now_ms() as u64`
///（时钟早于 1970 时两边都是 0，正值逐位相同）。
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 当前 Unix 秒（时钟唯一取法：anima e2e/检索、真机验证、感知层共用）。
pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// 截断字符串到 max_chars 个字符，超出部分用 … 替换。
/// 放在本模块是为了打断 `compaction ↔ turn_persist` 的相互依赖（两边都只 import 这里）。
pub(crate) fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect::<String>() + "…"
    }
}

/// M8 修复：本地自然日序号（yyyymmdd 整数）。
/// 日限频类配额按用户本地时区滚动——原 `now / 86400` 按 UTC 天翻转，
/// UTC+8 用户的「一天」在本地 08:00 才翻页，清晨 05:00-08:00 的触发会与
/// 前一晚共享配额，与用户感知的自然日错位 8 小时。
/// 时区解析失败时回退 UTC 天（保守降级）。
pub(crate) fn local_day(now_secs: i64) -> i64 {
    use chrono::Datelike as _;
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_opt(now_secs, 0)
        .single()
        .map(|dt| {
            let (y, m, d) = (dt.year() as i64, dt.month() as i64, dt.day() as i64);
            y * 10000 + m * 100 + d
        })
        .unwrap_or(now_secs / 86400)
}

/// mid-turn 检测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidTurnDetection {
    /// 历史是否中止在回合中途。
    pub ends_mid_turn: bool,
    /// 被截断回合的 turn_id（条目缺归属信息时为 None）。
    pub turn_id: Option<String>,
}

/// 历史 mid-turn 检测（codex thread_manager snapshot_turn_state 裁剪）:
/// 最后一条用户输入或内部指令之后无收束事件 → 历史中止在回合中途。
/// TurnInterrupted 标记（reference fork 子 rollout 首部写入的分叉截断锚点，
/// thread_store create_thread）同视为回合收束边界——否则从中途分叉出的子线程
/// resume 时会误报 mid-turn。
pub fn detect_mid_turn(items: &[RolloutItem]) -> MidTurnDetection {
    let last_user = items.iter().rposition(|i| {
        matches!(
            i,
            RolloutItem::ResponseItem(env)
                if matches!(&env.item, ResponseItem::Message { role, .. } if role == "user")
                    || env.item.as_runtime_instruction().is_some()
        )
    });
    let Some(last_user) = last_user else {
        return MidTurnDetection {
            ends_mid_turn: false,
            turn_id: None,
        };
    };
    let turn_id = match &items[last_user] {
        RolloutItem::ResponseItem(env) => env.turn_id.clone(),
        _ => None,
    };
    // 存在任一完成/中止/分叉截断存档即视为回合已收束（后续回合必然有自己的
    // user 消息，不会走到这里——last_user 之后若有新一轮 user 消息则 rposition 已越过）。
    let terminated = items[last_user + 1..].iter().any(|i| {
        matches!(
            i,
            RolloutItem::Event(e) if e.kind == "turn_complete" || e.kind == "turn_aborted"
        ) || matches!(i, RolloutItem::TurnInterrupted(_))
    });
    MidTurnDetection {
        ends_mid_turn: !terminated,
        turn_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_instruction_preserves_mid_turn_detection() {
        let mut items = vec![RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::runtime_instruction("继续目标步骤"),
            turn_id: Some("auto".into()),
        })];
        let mid = detect_mid_turn(&items);
        assert!(mid.ends_mid_turn);
        assert_eq!(mid.turn_id.as_deref(), Some("auto"));
        items.push(RolloutItem::Event(ArchivedEvent {
            kind: "turn_complete".into(),
            turn_id: Some("auto".into()),
            summary: None,
            created_at_ms: 0,
        }));
        assert!(!detect_mid_turn(&items).ends_mid_turn);
        items.push(RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::runtime_instruction("下一步骤"),
            turn_id: Some("next".into()),
        }));
        assert_eq!(detect_mid_turn(&items).turn_id.as_deref(), Some("next"));
        assert!(detect_mid_turn(&items).ends_mid_turn);
    }

    #[test]
    fn rollout_line_jsonl_roundtrip() {
        let line = RolloutLine {
            timestamp: "2026-08-27T10:00:00Z".into(),
            ordinal: Some(3),
            item: RolloutItem::ResponseItem(ResponseItemEnvelope {
                item: ResponseItem::message("user", "你好"),
                turn_id: Some("t1".into()),
            }),
        };
        let json = serde_json::to_string(&line).unwrap();
        let back: RolloutLine = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ordinal, Some(3));
        assert_eq!(
            back.item,
            RolloutItem::ResponseItem(ResponseItemEnvelope {
                item: ResponseItem::message("user", "你好"),
                turn_id: Some("t1".into()),
            })
        );
    }

    #[test]
    fn compacted_item_roundtrip() {
        let item = CompactedItem {
            message: "摘要".into(),
            replacement_history: Some(vec![ResponseItemEnvelope {
                item: ResponseItem::message("assistant", "长回复"),
                turn_id: None,
            }]),
            window_number: Some(1),
            created_at_ms: 1,
        };
        let json = serde_json::to_string(&item).unwrap();
        let back: CompactedItem = serde_json::from_str(&json).unwrap();
        assert_eq!(back.replacement_history.as_ref().unwrap().len(), 1);
        assert_eq!(back.window_number, Some(1));
    }

    #[test]
    fn session_meta_roundtrip_without_optional() {
        let meta = SessionMeta {
            version: 1,
            thread_id: "th-1".into(),
            session_id: "default".into(),
            originator: "main".into(),
            forked_from: None,
            parent_thread: None,
            rollout_id: None,
            history_base: None,
            created_at_ms: 0,
        };
        let json = serde_json::to_string(&meta).unwrap();
        let back: SessionMeta = serde_json::from_str(&json).unwrap();
        assert_eq!(back.thread_id, "th-1");
        assert!(back.forked_from.is_none());
        assert!(back.rollout_id.is_none());
        assert!(back.history_base.is_none());
    }

    #[test]
    fn session_meta_with_lineage_roundtrip() {
        let meta = SessionMeta {
            version: 1,
            thread_id: "th-child".into(),
            session_id: "default".into(),
            originator: "fork".into(),
            forked_from: Some("th-src".into()),
            parent_thread: None,
            rollout_id: Some("ro-child".into()),
            history_base: Some(HistoryPosition {
                rollout_id: "ro-src".into(),
                end_ordinal_exclusive: 42,
                end_byte_offset: 4096,
            }),
            created_at_ms: 0,
        };
        let json = serde_json::to_string(&meta).unwrap();
        let back: SessionMeta = serde_json::from_str(&json).unwrap();
        let base = back.history_base.unwrap();
        assert_eq!(base.rollout_id, "ro-src");
        assert_eq!(base.end_ordinal_exclusive, 42);
        assert_eq!(base.end_byte_offset, 4096);
        assert_eq!(back.rollout_id.as_deref(), Some("ro-child"));
    }

    #[test]
    fn turn_interrupted_marker_roundtrip() {
        let item = RolloutItem::TurnInterrupted(TurnInterruptedEvent {
            turn_id: Some("t-9".into()),
            created_at_ms: 1,
        });
        let json = serde_json::to_string(&item).unwrap();
        assert!(json.contains("\"turn_interrupted\""));
        let back: RolloutItem = serde_json::from_str(&json).unwrap();
        assert_eq!(item, back);
    }

    fn user_item(turn: &str, content: &str) -> RolloutItem {
        RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::message("user", content),
            turn_id: Some(turn.into()),
        })
    }

    fn turn_event(kind: &str, turn: &str) -> RolloutItem {
        RolloutItem::Event(ArchivedEvent {
            kind: kind.into(),
            turn_id: Some(turn.into()),
            summary: None,
            created_at_ms: 0,
        })
    }

    #[test]
    fn detect_mid_turn_flags_unterminated_history() {
        // 崩溃: user 消息后无完成存档
        let items = vec![user_item("t1", "你好"), turn_event("turn_started", "t1")];
        let d = detect_mid_turn(&items);
        assert!(d.ends_mid_turn);
        assert_eq!(d.turn_id.as_deref(), Some("t1"));

        // 正常完成: turn_complete 存档收束
        let items = vec![user_item("t1", "你好"), turn_event("turn_complete", "t1")];
        assert!(!detect_mid_turn(&items).ends_mid_turn);

        // 中止同样收束
        let items = vec![user_item("t1", "你好"), turn_event("turn_aborted", "t1")];
        assert!(!detect_mid_turn(&items).ends_mid_turn);

        // reference fork 子 rollout 首部的 TurnInterrupted 标记同视为收束边界
        // （中途分叉出的子线程 resume 不误报 mid-turn）。
        let items = vec![
            user_item("t1", "你好"),
            RolloutItem::TurnInterrupted(super::TurnInterruptedEvent {
                turn_id: Some("t1".into()),
                created_at_ms: 0,
            }),
        ];
        assert!(!detect_mid_turn(&items).ends_mid_turn);

        // 空历史 / 无 user 消息: 不视为 mid-turn
        assert!(!detect_mid_turn(&[]).ends_mid_turn);
        let items = vec![RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::message("assistant", "回复"),
            turn_id: Some("t1".into()),
        })];
        assert!(!detect_mid_turn(&items).ends_mid_turn);

        // 多回合: 只看最后一条 user 消息
        let items = vec![
            user_item("t1", "第一轮"),
            turn_event("turn_complete", "t1"),
            user_item("t2", "第二轮"),
        ];
        let d = detect_mid_turn(&items);
        assert!(d.ends_mid_turn);
        assert_eq!(d.turn_id.as_deref(), Some("t2"));
    }
}
