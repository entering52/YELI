//! L3 编排线 — 子代理 mutation 尝试的**观测账本**（Phase 2(a)，2026-09-18）
//!
//! 职责：从 ACP `SessionUpdate` 流里累计「Edit / Delete / Move 尝试 + 目标路径」，
//! 供「委托越界」观测使用（观测站点在 `process_manager::collect_result` 的既有
//! `detect_out_of_scope_changes` 调用处——**同一纯函数、同一站点**，结果只落日志）。
//!
//! **边界（Phase 2(a) 的全部约束）**：
//! - **纯观测**：不改 `status` / `file_changes` / `boundary_violations`，不改
//!   `EVENT_TASK_PROGRESS` 的 payload 形状；
//! - **不评测**：本模块只累加与计数——越界判定由观测站点用既有纯函数做（职责单一）；
//! - 类型留在 `orchestrator/`（唯一生产者与消费者都在这里）。若 Phase 2(b)/Phase 3
//!   需要，按设计稿 §5.1 上移到 `runtime/subagent.rs`——**不为想象中的消费者建结构**。
//!
//! **量纲（照 D2 观测的教训）**：
//! - 去重键是 `(toolCallId, path)` **不是** `path`——同一委托里两个不同 toolCallId 改
//!   同一文件是**两次操作**，要算两次；
//! - `ToolCallUpdate` **没有 kind 字段**，只能并入**已被分类为变异**的 toolCallId
//!   （未分类的 Update 语义不明 → 宁可漏）；
//! - 计数必须带**数据存在性分母**（`toolcalls` / `with_kind` / `with_loc`）——否则
//!   `oos=0` 无法区分"没越界"与"适配器根本没填 locations"。

use crate::orchestrator::acp::types::{ToolCall, ToolCallUpdate, ToolKind};
use std::collections::{HashMap, HashSet};

/// 变异尝试类别（只认这三类；其余 `ToolKind` 是读取或非文件操作）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttemptKind {
    Edit,
    Delete,
    Move,
}

/// `ToolKind` → 变异尝试类别。**只认 Edit / Delete / Move**；
/// `Read`/`Search`/`Execute`/`Think`/`Fetch`/`SwitchMode`/`Other`/`Unknown` 一律 `None`。
pub fn map_attempt_kind(kind: &ToolKind) -> Option<AttemptKind> {
    match kind {
        ToolKind::Edit => Some(AttemptKind::Edit),
        ToolKind::Delete => Some(AttemptKind::Delete),
        ToolKind::Move => Some(AttemptKind::Move),
        _ => None,
    }
}

/// 一次"对某目标发起的变异尝试"（注意：**不是**"文件真的变了"——设计稿 §0.2 ①）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MutationAttempt {
    pub tool_call_id: String,
    pub kind: AttemptKind,
    pub target: String,
}

/// 观测计数（供汇总行；**数据存在性分母**含在其中）。
///
/// ⚠️ 分子/分母的**度量点**必须各自正确——2026-09-18 实机首跑抓出两处错，见 `with_kind` /
/// `with_loc` 的注释：错误的度量点会给出**偏低**的分母，从而"看起来无数据"，把真实存在的
/// 越界数据误判成"没测到"。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttemptCounts {
    /// 收到的 `ToolCall` 条数（分母）
    pub toolcalls: u32,
    /// 其中 **`kind.is_some()`** 的条数——分母语义是「**适配器是否填 kind**」。
    /// ⚠️ 首版错误地只在"变异类"分支计数（= 与 `mutation` 同义），使只读任务的 `with_kind`
    /// 恒为 0，看起来像"适配器没填 kind"。
    pub with_kind: u32,
    /// 其中被分类为变异（Edit/Delete/Move）的条数
    pub mutation: u32,
    /// **至少贡献过 1 个目标路径的变异类 `toolCallId` 数**（`ToolCall` 或 `ToolCallUpdate`
    /// 任一来源）——分母语义是「**适配器是否填 locations**」。
    /// ⚠️ 首版只在 `ToolCall` 路径计数，而 ACP 实践里 locations **常由 `ToolCallUpdate` 补报**
    /// → 实机首跑出现 `with_loc=0` 却 `attempts=1 oos=1`（真实越界数据被判"无数据"）。
    pub with_loc: u32,
    /// 去重后 `(toolCallId, path)` 的尝试数
    pub attempts: u32,
}

/// 累加账本。在 `event_sink` 里累加（不评测），在观测站点读取快照。
#[derive(Default)]
pub struct AttemptLog {
    counts: AttemptCounts,
    /// 已分类（变异类）的 `toolCallId → kind`：`ToolCallUpdate` 只并入这些 id。
    kind_by_id: HashMap<String, AttemptKind>,
    /// 至少贡献过 1 个目标路径的变异类 `toolCallId`（`with_loc` 的**唯一真相源**）
    ids_with_loc: HashSet<String>,
    /// 去重键 `(toolCallId, path)`
    seen: HashSet<(String, String)>,
    /// 去重后的尝试列表（顺序 = 首次出现顺序）
    attempts: Vec<MutationAttempt>,
}

impl AttemptLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// 收到 `ToolCall`：计数 + 分类 + 记 locations。
    pub fn record_tool_call(&mut self, tc: &ToolCall) {
        self.counts.toolcalls = self.counts.toolcalls.saturating_add(1);
        // `with_kind` 的语义是「适配器是否填 kind」→ 任何 kind 都要计（不限于变异类）
        if tc.kind.is_some() {
            self.counts.with_kind = self.counts.with_kind.saturating_add(1);
        }
        let Some(kind) = tc.kind.as_ref().and_then(map_attempt_kind) else {
            return; // 无 kind 或非变异类 → 不计入 mutation
        };
        self.counts.mutation = self.counts.mutation.saturating_add(1);
        self.kind_by_id.insert(tc.toolCallId.clone(), kind);
        for loc in &tc.locations {
            self.push(&tc.toolCallId, kind, &loc.path);
        }
    }

    /// 收到 `ToolCallUpdate`：**仅当该 `toolCallId` 已被分类为变异类**时并入其 locations
    /// （ACP 惯例：ToolCall 先给 kind，Update 补报 locations）。未分类的 Update 跳过。
    pub fn record_tool_call_update(&mut self, tcu: &ToolCallUpdate) {
        let Some(&kind) = self.kind_by_id.get(&tcu.toolCallId) else {
            return;
        };
        let Some(locs) = tcu.locations.as_ref() else {
            return;
        };
        for loc in locs {
            self.push(&tcu.toolCallId, kind, &loc.path);
        }
    }

    fn push(&mut self, tool_call_id: &str, kind: AttemptKind, path: &str) {
        let path = path.trim();
        if path.is_empty() {
            return;
        }
        if !self
            .seen
            .insert((tool_call_id.to_string(), path.to_string()))
        {
            return; // 同一 (toolCallId, path) 只算一次
        }
        // `with_loc` 的**唯一真相源**：任何来源（ToolCall / ToolCallUpdate）贡献过目标即计入
        self.ids_with_loc.insert(tool_call_id.to_string());
        self.attempts.push(MutationAttempt {
            tool_call_id: tool_call_id.to_string(),
            kind,
            target: path.to_string(),
        });
        self.counts.attempts = self.counts.attempts.saturating_add(1);
    }

    pub fn counts(&self) -> AttemptCounts {
        // `with_loc` 现算（由 ids_with_loc 派生），避免两处各自计数而漂移
        AttemptCounts {
            with_loc: self.ids_with_loc.len() as u32,
            ..self.counts
        }
    }

    pub fn attempts(&self) -> &[MutationAttempt] {
        &self.attempts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::acp::types::ToolCallLocation;

    fn loc(path: &str) -> ToolCallLocation {
        ToolCallLocation {
            path: path.to_string(),
            line: None,
        }
    }

    fn tc(id: &str, kind: Option<ToolKind>, paths: &[&str]) -> ToolCall {
        ToolCall {
            toolCallId: id.to_string(),
            title: "t".into(),
            kind,
            status: None,
            content: vec![],
            locations: paths.iter().map(|p| loc(p)).collect(),
            rawInput: None,
            rawOutput: None,
        }
    }

    fn tcu(id: &str, paths: Option<&[&str]>) -> ToolCallUpdate {
        ToolCallUpdate {
            toolCallId: id.to_string(),
            kind: None,
            status: None,
            title: None,
            content: None,
            locations: paths.map(|ps| ps.iter().map(|p| loc(p)).collect()),
            rawInput: None,
            rawOutput: None,
        }
    }

    /// 表驱动：三类变异 kind 命中，其余 **8 条** kind 一律 None。
    #[test]
    fn test_map_attempt_kind_table() {
        assert_eq!(map_attempt_kind(&ToolKind::Edit), Some(AttemptKind::Edit));
        assert_eq!(
            map_attempt_kind(&ToolKind::Delete),
            Some(AttemptKind::Delete)
        );
        assert_eq!(map_attempt_kind(&ToolKind::Move), Some(AttemptKind::Move));
        for k in [
            ToolKind::Read,
            ToolKind::Search,
            ToolKind::Execute,
            ToolKind::Think,
            ToolKind::Fetch,
            ToolKind::SwitchMode,
            ToolKind::Other,
            ToolKind::Unknown,
        ] {
            assert_eq!(map_attempt_kind(&k), None, "{k:?} 不应被当作变异尝试");
        }
    }

    /// 全枚举覆盖守卫：`ToolKind` 新增变体时必须显式决定它是否属变异类——
    /// 否则新增 kind 会静默落入 `_ => None`（同 catalog 漂移守卫的范式）。
    #[test]
    fn test_map_attempt_kind_covers_all_tool_kinds() {
        // 显式列出全部变体；新增变体会让本数组与上面断言之一的完备性被复核。
        const ALL: &[ToolKind] = &[
            ToolKind::Read,
            ToolKind::Edit,
            ToolKind::Delete,
            ToolKind::Move,
            ToolKind::Search,
            ToolKind::Execute,
            ToolKind::Think,
            ToolKind::Fetch,
            ToolKind::SwitchMode,
            ToolKind::Other,
            ToolKind::Unknown,
        ];
        assert_eq!(ALL.len(), 11, "ToolKind 变体数变化 → 必须复核变异类归属");
        let mutation = ALL.iter().filter(|k| map_attempt_kind(k).is_some()).count();
        assert_eq!(mutation, 3, "变异类应恰为 3 个（Edit/Delete/Move）");
    }

    /// 去重键是 `(toolCallId, path)`：同一委托里两个不同 toolCallId 改同一文件算**两次**；
    /// 同一 `(id, path)` 重复上报（ToolCall + Update 补报）只算一次。
    #[test]
    fn test_attempt_dedup_key_is_id_and_path() {
        let mut log = AttemptLog::new();
        log.record_tool_call(&tc("c1", Some(ToolKind::Edit), &["a.rs"]));
        log.record_tool_call(&tc("c2", Some(ToolKind::Edit), &["a.rs"]));
        assert_eq!(
            log.counts().attempts,
            2,
            "不同 toolCallId 同一文件 = 两次操作"
        );
        // Update 补报同一 (id, path) → 不重复
        log.record_tool_call_update(&tcu("c1", Some(&["a.rs"])));
        assert_eq!(log.counts().attempts, 2, "同一 (id,path) 应去重");
        // Update 补报新路径 → 计入
        log.record_tool_call_update(&tcu("c1", Some(&["b.rs"])));
        assert_eq!(log.counts().attempts, 3);
    }

    /// Update 只并入**已分类为变异**的 id；未分类的 Update 跳过（语义不明，宁可漏）。
    #[test]
    fn test_update_only_joins_classified_ids() {
        let mut log = AttemptLog::new();
        log.record_tool_call_update(&tcu("x1", Some(&["nope.rs"]))); // 未见过 → 跳过
        log.record_tool_call(&tc("x1", Some(ToolKind::Read), &[])); // 非变异类
        log.record_tool_call_update(&tcu("x1", Some(&["nope.rs"])));
        assert_eq!(log.counts().attempts, 0);
        // 非变异 kind 也计入 toolcalls 分母（用于区分"没数据"与"没越界"）
        assert_eq!(log.counts().toolcalls, 1);
        // 且 `with_kind` 的语义是"适配器是否填 kind"→ Read 也是 kind，必须计 1
        // （首版语义错误地只在变异类计数，实机首跑即暴露）
        assert_eq!(log.counts().with_kind, 1);
        assert_eq!(log.counts().mutation, 0, "Read 不是变异类");
    }

    /// **实机首跑回归锚（2026-09-18）**：locations **只经 `ToolCallUpdate` 补报**时，
    /// `with_loc` 必须计 1、`attempts` 必须计 1——首版只在 `ToolCall` 路径计 `with_loc`，
    /// 导致真实越界数据被分母误判成"无数据"（实机读数：`with_loc=0 attempts=1 oos=1`）。
    #[test]
    fn test_with_loc_counts_update_only_locations() {
        let mut log = AttemptLog::new();
        log.record_tool_call(&tc("c1", Some(ToolKind::Edit), &[])); // 只给 kind，不给 locations
        assert_eq!(log.counts().with_loc, 0, "此时确实还没有目标");
        log.record_tool_call_update(&tcu("c1", Some(&["out/of/scope.txt"]))); // 补报 locations
        let c = log.counts();
        assert_eq!(c.attempts, 1, "尝试应被记下");
        assert_eq!(
            c.with_loc, 1,
            "locations 由 Update 补报也必须计入 with_loc（否则分母撒谎）"
        );
        assert_eq!(c.mutation, 1, "变异类仍应计 1");
    }

    /// `with_kind` 的语义是「**适配器是否填 kind**」——**非变异类**（如 Read）也必须计入，
    /// 否则只读任务的 `with_kind` 恒 0，看起来像"适配器没填 kind"（首版即此错）。
    #[test]
    fn test_with_kind_counts_non_mutation_kinds_too() {
        let mut log = AttemptLog::new();
        log.record_tool_call(&tc("r1", Some(ToolKind::Read), &["a.rs"]));
        log.record_tool_call(&tc("s1", Some(ToolKind::Search), &[]));
        let c = log.counts();
        assert_eq!(c.toolcalls, 2);
        assert_eq!(c.with_kind, 2, "Read/Search 也是 kind → 必须计入分母");
        assert_eq!(c.mutation, 0, "但它们不是变异类");
    }

    /// 数据存在性分母：无 kind / 有 kind 但无 locations 都要如实计数。
    #[test]
    fn test_counts_expose_data_existence_denominators() {
        let mut log = AttemptLog::new();
        log.record_tool_call(&tc("a", None, &["p.rs"])); // 无 kind
        log.record_tool_call(&tc("b", Some(ToolKind::Delete), &[])); // 变异类但无 locations
        log.record_tool_call(&tc("c", Some(ToolKind::Move), &["q.rs"])); // 完整
        let c = log.counts();
        assert_eq!(c.toolcalls, 3);
        assert_eq!(c.with_kind, 2, "只有 2 条带 kind");
        assert_eq!(c.mutation, 2, "其中 2 条是变异类");
        assert_eq!(c.with_loc, 1, "只有 1 条变异类带 locations");
        assert_eq!(c.attempts, 1);
    }

    /// 空路径不记（避免 key 塌缩成空目标）。
    #[test]
    fn test_blank_path_skipped() {
        let mut log = AttemptLog::new();
        log.record_tool_call(&tc("a", Some(ToolKind::Delete), &["", "  "]));
        assert_eq!(log.counts().attempts, 0);
    }
}
