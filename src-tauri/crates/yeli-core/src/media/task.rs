// 媒体生成 — 异步任务生命周期（视频）
//
// 三件事：状态机 + 退避 + 持久化。**都是纯逻辑或近似纯逻辑**，可脱离网络判定，
// 因为真机侧目前无法验证（Agnes 视频队列从 2026-09-21 到 2026-09-24 持续
// 503 video_queue_full，没有 task id 就取不到成功体）。
//
// 生命周期沿用项目既有的「前台预算转后台」（bash/shell 同族，见 exec_runtime/executor.rs 的 `TimeoutBackgrounded`）：
//   ① 建任务（秒级）→ ② 前台预算内轮询（默认 90s）→ 预算内完成就**当轮出结果**；
//   超预算则 ③ 返回「已转后台」+ task_id，后台继续轮 → 终态经 EVENT_TASK_STATUS
//   投递给 NotificationDrainer，合成一个隐藏汇报回合（session_loop/notification_drainer.rs:106）。
//
// ⚠️ 设计稿 §4.3 说「照抄 Hermes 五态 done/failed/error/expired/cancelled」，本实现
//   落成四终态：`error` 与 `failed` 在**我们的处置上完全一致**（都停止轮询、都回注
//   一个失败回合、都带原因），多一态只会多一条永远不会被走的分支。
//   传输层错误另有归宿：它不进终态，而是**触发退避重试**，超上限后才降级为 Failed
//   并把最后一次真实错误带进去（见 advance / TransportExhausted）。

use serde::{Deserialize, Serialize};

use super::types::TaskPoll;
use super::types::{MediaCapability, TaskPhase};

/// 任务的持久化终/非终态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum TaskStatus {
    /// 已建任务，对面还没开始跑
    Queued,
    /// 生成中
    Running,
    /// 完成且**资产已落盘**（落盘失败不得置本态）
    Done,
    /// 失败：对面判失败，或我方重试耗尽
    Failed,
    /// 资产过期（第三方链接失效且未能及时下载）
    Expired,
    /// 用户取消（或关机取消）
    Cancelled,
}

impl TaskStatus {
    /// **全部**变体（唯一一份可迭代的清单，供台账清理的机械闸用）。
    /// 加新变体时必须同时加到这里——`test_live_status_sql_list_matches_is_terminal`
    /// 会拿源码里的变体行数与本数组长度对账，漏加即红。
    pub const ALL: &'static [TaskStatus] = &[
        TaskStatus::Queued,
        TaskStatus::Running,
        TaskStatus::Done,
        TaskStatus::Failed,
        TaskStatus::Expired,
        TaskStatus::Cancelled,
    ];

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Failed | Self::Expired | Self::Cancelled
        )
    }

    /// 投递给 NotificationDrainer 的状态字符串。
    ///
    /// ⚠️ 必须是 `completed / failed / cancelled / timeout` 之一 ——
    /// `notification_drainer.rs:185-222` 的 match 对未知串走 `_ => return None`，
    /// 也就是**静默不生成汇报回合**。设计稿要复用的 `expired` 一态在那里根本不存在，
    /// 直接投 "expired" 会让一个用户可见的任务永远不回话。
    /// → 过期映射为 `failed` 并把原因带进 summary。
    pub fn drainer_status(self) -> &'static str {
        match self {
            Self::Done => "completed",
            Self::Failed | Self::Expired => "failed",
            // 用户主动取消由 should_notify（notification_drainer.rs:36）按
            // cancel_source=="user" 过滤掉；这里只区分「是不是终态回注」
            Self::Cancelled => "cancelled",
            Self::Queued | Self::Running => "in_progress",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
        }
    }
}

/// 台账里「仍在跑」的 SQL 字面量清单，供三处查询共用：冷启动恢复、前端补账、超期清理。
///
/// 同一个集合此前在 `video.rs` 里被抄了两遍（两条独立查询各一份），改名/加态只会漏一处。
/// **清单与 `TaskStatus::is_terminal` 的一致性由
/// `tests::test_live_status_sql_list_matches_is_terminal` 逐变体核对**（含"新增变体必须
/// 显式归类"这条），所以这里只有一份真相 + 一道机械闸。
///
/// ⚠️ 只允许用于**拼 IN 清单**，绝不能拼进任何来自用户/模型的值。
pub const LIVE_STATUS_SQL_LIST: &str = "'queued','running'";

/// 一条媒体任务的完整事实。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MediaTask {
    /// 我方 id（给模型与前端用，稳定且唯一）
    pub task_id: String,
    /// 对面返回的 id（可能是 `task_xxx`，也可能带 query 语义）
    pub vendor_task_id: Option<String>,
    pub capability: String,
    pub model: String,
    pub spec_id: String,
    pub session_id: String,
    pub prompt: String,
    pub status: TaskStatus,
    /// 0-100；对面不给就是 None（UI 显示不确定态，不假装 0%）
    pub progress: Option<u8>,
    /// 连续传输层失败次数（退避与上限判定用）
    pub transport_failures: u32,
    /// Unix 秒。`ts(type)` 覆盖 ts-rs 的 i64→bigint 默认：wire 上就是 JSON number，
    /// 声明成 bigint 会让前端既拿错类型又做不了算术（`ActiveTurnSnapshot` 同法）。
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
    pub error: Option<String>,
    /// 已落盘资产的 `sha256:…` 引用
    pub asset_ids: Vec<String>,
}

/// 状态机的一次推进动作。分开返回「新状态」与「要不要继续轮」是因为调用方
/// 只在非终态时安排下一次轮询，而**取消**是外部注入的、不由 poll 决定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Advance {
    /// 继续轮询（含未知 status —— 宁等不判死）
    KeepPolling,
    /// 进入终态，附带状态
    Settled(TaskStatus),
    /// 传输层又错了一次，未超上限：退避后重试
    BackoffRetry,
    /// 传输层错误连发到上限：降级 Failed
    TransportExhausted,
}

/// 轮询上限的默认值。为什么要有上限而不是纯按总超时：真机实测轮询端点**自己会
/// 429**（修订稿 V13 `too many video status queries`），一路重试只会把限流打得更死。
pub const MAX_TRANSPORT_FAILURES: u32 = 6;

/// 把一帧 poll 结果推进到任务状态。
///
/// `failures` 是**进入本次调用时**已连续失败次数；返回 `BackoffRetry` 时调用方 +1。
/// 这样本函数保持纯函数，测试可以直接给任意计数。
pub fn advance(poll: &TaskPoll, failures: u32) -> Advance {
    match poll.status {
        TaskPhase::Completed => Advance::Settled(TaskStatus::Done),
        TaskPhase::Failed => Advance::Settled(TaskStatus::Failed),
        TaskPhase::Expired => Advance::Settled(TaskStatus::Expired),
        TaskPhase::Queued | TaskPhase::Running => {
            if poll.transport_error {
                if failures + 1 >= MAX_TRANSPORT_FAILURES {
                    return Advance::TransportExhausted;
                }
                return Advance::BackoffRetry;
            }
            Advance::KeepPolling
        }
    }
}

/// 指数退避：`base * 2^attempt`，封顶 `max`。
///
/// 为什么必须封顶且必须单调：真机 V13 证明**轮询本身有限流**，间隔越拉越长是
/// 让对面喘气；而不封顶的 2^n 会在长时间排队后出现「下一次在任务其实早就结束后
/// 五分钟才来」。
pub fn next_delay_secs(attempt: u32, base: u64, cap: u64) -> u64 {
    let factor = 1u64.checked_shl(attempt.min(16)).unwrap_or(u64::MAX);
    base.saturating_mul(factor).min(cap).max(base)
}

/// 前台预算的默认值（设计稿 R13：留 30s 余量给 LLM_TOTAL_TIMEOUT_SECS=120 与
/// TOOL_TIMEOUT_SLOW_SECS=120 两道墙）。
pub const DEFAULT_FOREGROUND_BUDGET_SECS: u64 = 90;
/// 后台总超时：超过即置 Expired 并停轮（第三方资产会先到期）。
pub const DEFAULT_TASK_TIMEOUT_SECS: i64 = 15 * 60;

/// 是否该在冷启动时重新挂上轮询。
///
/// 只看「非终态」不够：一个昨天崩溃前在跑、今天早已超过总超时的任务，重挂上去
/// 只会立刻打一轮无效请求。所以两个条件都要满足（验收 C2c 的可判定形态）。
pub fn should_reattach(task: &MediaTask, now: i64, timeout_secs: i64) -> bool {
    !task.status.is_terminal() && now - task.created_at <= timeout_secs
}

/// 冷启动时把过期未决任务直接结算掉，避免它们永远躺在表里假装在跑。
pub fn settle_stale(task: &MediaTask, now: i64, timeout_secs: i64) -> Option<TaskStatus> {
    (!task.status.is_terminal() && now - task.created_at > timeout_secs)
        .then_some(TaskStatus::Expired)
}

/// 任务行 ↔ SQLite 的序列化形态（表结构见 media/db.rs 的 media_tasks 迁移，2026-12-02 从 anima/db.rs 搬迁）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaTaskRow {
    pub task_id: String,
    pub vendor_task_id: Option<String>,
    pub capability: String,
    pub model: String,
    pub spec_id: String,
    pub session_id: String,
    pub prompt: String,
    pub status: String,
    pub progress: Option<i64>,
    pub transport_failures: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub expires_at: Option<i64>,
    pub error: Option<String>,
    /// JSON 数组字符串
    pub asset_ids: String,
}

impl MediaTask {
    pub fn new(
        task_id: impl Into<String>,
        capability: MediaCapability,
        model: impl Into<String>,
        spec_id: impl Into<String>,
        session_id: impl Into<String>,
        prompt: impl Into<String>,
        now: i64,
    ) -> Self {
        let task_id = task_id.into();
        Self {
            task_id: task_id.clone(),
            vendor_task_id: Some(task_id),
            capability: capability.as_str().to_string(),
            model: model.into(),
            spec_id: spec_id.into(),
            session_id: session_id.into(),
            prompt: prompt.into(),
            status: TaskStatus::Queued,
            progress: None,
            transport_failures: 0,
            created_at: now,
            updated_at: now,
            error: None,
            asset_ids: Vec::new(),
        }
    }

    /// 转成持久化行。`asset_ids` 用 JSON 数组而不是逗号串：引用里虽不含逗号，
    /// 但自定义分隔符是那种「今天省事、明年考古」的债。
    pub fn to_row(&self) -> MediaTaskRow {
        MediaTaskRow {
            task_id: self.task_id.clone(),
            vendor_task_id: self.vendor_task_id.clone(),
            capability: self.capability.clone(),
            model: self.model.clone(),
            spec_id: self.spec_id.clone(),
            session_id: self.session_id.clone(),
            prompt: self.prompt.clone(),
            status: self.status.as_str().to_string(),
            progress: self.progress.map(i64::from),
            transport_failures: i64::from(self.transport_failures),
            created_at: self.created_at,
            updated_at: self.updated_at,
            expires_at: None,
            error: self.error.clone(),
            asset_ids: serde_json::json!(self.asset_ids).to_string(),
        }
    }

    /// 应用一帧轮询。返回是否需要继续轮询。
    pub fn apply_poll(&mut self, poll: TaskPoll, now: i64) -> bool {
        match advance(&poll, self.transport_failures) {
            Advance::KeepPolling => {
                // 进度只前进不回退：供应商偶发的倒退不该让 UI 的条往回走
                self.progress = match (self.progress, poll.progress) {
                    (Some(have), Some(new)) => Some(have.max(new)),
                    (None, Some(new)) => Some(new),
                    (have, _) => have,
                };
                if poll.status == TaskPhase::Running && self.status == TaskStatus::Queued {
                    self.status = TaskStatus::Running;
                }
                self.updated_at = now;
                true
            }
            Advance::BackoffRetry => {
                self.transport_failures += 1;
                self.updated_at = now;
                true
            }
            Advance::TransportExhausted => {
                self.status = TaskStatus::Failed;
                self.error = Some(
                    poll.error
                        .clone()
                        .unwrap_or_else(|| "连续多次无法查询任务状态".to_string()),
                );
                self.updated_at = now;
                false
            }
            Advance::Settled(s) => {
                self.status = s;
                self.progress = Some(100);
                if s == TaskStatus::Failed {
                    self.error = poll
                        .error
                        .clone()
                        .or_else(|| Some("供应商未给出失败原因".into()));
                }
                if s == TaskStatus::Expired {
                    self.error = Some("生成结果已过期，未能及时取回".to_string());
                }
                self.updated_at = now;
                false
            }
        }
    }

    /// 用户取消：置终态 + 带原因。已终态的任务不被取消覆盖（幂等，见测试）。
    pub fn cancel(&mut self, reason: Option<&str>, now: i64) -> bool {
        if self.status.is_terminal() {
            return false;
        }
        self.status = TaskStatus::Cancelled;
        self.error = reason.map(str::to_string);
        self.updated_at = now;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::types::{AssetKind, AssetOrigin, MediaAsset};

    fn poll(status: TaskPhase, progress: Option<u8>) -> TaskPoll {
        TaskPoll {
            status,
            progress,
            assets: Vec::new(),
            error: None,
            transport_error: false,
        }
    }

    fn task() -> MediaTask {
        MediaTask::new(
            "t1",
            MediaCapability::TextToVideo,
            "m",
            "agnes",
            "s1",
            "p",
            1000,
        )
    }

    // ── 状态机 ──

    #[test]
    fn settled_statuses_map_onto_the_four_terminals() {
        assert_eq!(
            advance(&poll(TaskPhase::Completed, None), 0),
            Advance::Settled(TaskStatus::Done)
        );
        assert_eq!(
            advance(&poll(TaskPhase::Failed, None), 0),
            Advance::Settled(TaskStatus::Failed)
        );
        assert_eq!(
            advance(&poll(TaskPhase::Expired, None), 0),
            Advance::Settled(TaskStatus::Expired)
        );
    }

    /// 未知/中间态一律「继续等」。供应商加一个 warming_up 就打断用户任务，
    /// 是比多等三十秒严重得多的错误。
    #[test]
    fn in_flight_states_keep_polling() {
        for phase in [TaskPhase::Queued, TaskPhase::Running] {
            assert_eq!(advance(&poll(phase, Some(10)), 0), Advance::KeepPolling);
        }
    }

    #[test]
    fn transport_errors_back_off_then_give_up_at_the_cap() {
        let mut f = TaskPoll {
            transport_error: true,
            ..poll(TaskPhase::Running, None)
        };
        for attempt in 0..(MAX_TRANSPORT_FAILURES - 1) {
            assert_eq!(
                advance(&f, attempt),
                Advance::BackoffRetry,
                "第 {attempt} 次应退避重试"
            );
        }
        assert_eq!(
            advance(&f, MAX_TRANSPORT_FAILURES - 1),
            Advance::TransportExhausted
        );
        f.transport_error = false;
        assert_eq!(
            advance(&f, MAX_TRANSPORT_FAILURES),
            Advance::KeepPolling,
            "恢复后计数不该继续判死"
        );
    }

    #[test]
    fn apply_poll_walks_the_whole_story() {
        let mut t = task();
        assert!(t.apply_poll(poll(TaskPhase::Queued, Some(0)), 1001));
        assert_eq!(t.status, TaskStatus::Queued);
        assert!(t.apply_poll(poll(TaskPhase::Running, Some(40)), 1002));
        assert_eq!((t.status, t.progress), (TaskStatus::Running, Some(40)));
        // 对面回退进度时不覆盖已有值（UI 不该看到倒着走的条）
        assert!(t.apply_poll(poll(TaskPhase::Running, Some(20)), 1003));
        assert_eq!(t.progress, Some(40));
        assert!(!t.apply_poll(poll(TaskPhase::Completed, None), 1004));
        assert_eq!(
            (t.status, t.progress, t.updated_at),
            (TaskStatus::Done, Some(100), 1004)
        );
    }

    #[test]
    fn failure_keeps_the_vendors_reason() {
        let mut t = task();
        let mut p = poll(TaskPhase::Failed, None);
        p.error = Some("safety blocked".to_string());
        assert!(!t.apply_poll(p, 1002));
        assert_eq!(t.status, TaskStatus::Failed);
        assert_eq!(t.error.as_deref(), Some("safety blocked"));
    }

    #[test]
    fn expiry_is_reported_as_such_not_as_a_generic_failure() {
        let mut t = task();
        assert!(!t.apply_poll(poll(TaskPhase::Expired, None), 1002));
        assert_eq!(t.status, TaskStatus::Expired);
        assert!(t.error.as_deref().unwrap().contains("过期"));
    }

    // ── 取消（验收 C4 的状态机半边）──

    #[test]
    fn cancel_settles_once_and_is_idempotent() {
        let mut t = task();
        assert!(t.cancel(Some("用户取消"), 1001));
        assert_eq!(t.status, TaskStatus::Cancelled);
        assert_eq!(t.error.as_deref(), Some("用户取消"));
        // 二次取消不得改写状态与时间，也不得「复活」
        assert!(!t.cancel(Some("再来一次"), 1002));
        assert_eq!((t.status, t.updated_at), (TaskStatus::Cancelled, 1001));
        // 已完成的任务更不能被取消覆盖
        let mut done = task();
        done.apply_poll(poll(TaskPhase::Completed, None), 1002);
        assert!(!done.cancel(None, 1003));
        assert_eq!(done.status, TaskStatus::Done);
    }

    // ── 退避 ──

    #[test]
    fn backoff_grows_monotonically_and_caps() {
        assert_eq!(next_delay_secs(0, 3, 15), 3);
        assert_eq!(next_delay_secs(1, 3, 15), 6);
        assert_eq!(next_delay_secs(2, 3, 15), 12);
        assert_eq!(next_delay_secs(3, 3, 15), 15, "封顶");
        assert_eq!(next_delay_secs(30, 3, 15), 15, "巨大的 attempt 不得溢出");
        let seq: Vec<u64> = (0..8).map(|a| next_delay_secs(a, 3, 30)).collect();
        assert!(
            seq.windows(2).all(|w| w[0] <= w[1]),
            "退避必须单调不减: {seq:?}"
        );
    }

    #[test]
    fn backoff_never_goes_below_the_base() {
        for a in 0..20 {
            assert!(next_delay_secs(a, 5, 60) >= 5);
        }
    }

    // ── 冷启动恢复（验收 C2c）──

    #[test]
    fn only_live_unfinished_tasks_get_reattached() {
        let mut t = task();
        t.created_at = 1_000;
        let timeout = DEFAULT_TASK_TIMEOUT_SECS;
        assert!(should_reattach(&t, 1_000 + timeout - 1, timeout));
        assert!(
            !should_reattach(&t, 1_000 + timeout + 1, timeout),
            "已过总超时的不该重挂"
        );
        t.status = TaskStatus::Done;
        assert!(!should_reattach(&t, 1_001, timeout), "终态不该重挂");
        t.status = TaskStatus::Cancelled;
        assert!(!should_reattach(&t, 1_001, timeout));
    }

    #[test]
    fn stale_tasks_are_settled_instead_of_lingering() {
        let mut t = task();
        t.created_at = 0;
        assert_eq!(settle_stale(&t, 10_000, 1_000), Some(TaskStatus::Expired));
        assert_eq!(settle_stale(&t, 500, 1_000), None, "没超时的不动");
        t.status = TaskStatus::Done;
        assert_eq!(settle_stale(&t, 10_000, 1_000), None, "已终态的不改写");
    }

    // ── 与 NotificationDrainer 的契约 ──

    /// 这条断言防的是一个**静默失效**：notification_drainer.rs:185-222 的 match
    /// 只认 completed/failed/cancelled/timeout，投别的字符串会被 `_ => return None`
    /// 吃掉 —— 任务默默结束、用户永远等不到回话，且不报错。
    #[test]
    fn every_terminal_status_maps_to_a_string_the_drainer_understands() {
        const RECOGNISED: &[&str] = &["completed", "failed", "cancelled", "timeout"];
        for s in [
            TaskStatus::Done,
            TaskStatus::Failed,
            TaskStatus::Expired,
            TaskStatus::Cancelled,
        ] {
            assert!(
                RECOGNISED.contains(&s.drainer_status()),
                "{s:?} 映射成 {:?}，drainer 不认这个终态",
                s.drainer_status()
            );
        }
        // 非终态不得被当成终态投递
        for s in [TaskStatus::Queued, TaskStatus::Running] {
            assert!(!RECOGNISED.contains(&s.drainer_status()));
        }
    }

    #[test]
    fn expired_and_failed_both_reach_the_user_even_though_named_differently() {
        // 内部两态、对外同为 failed：差异在 error 文案里，而不是在「有没有人回话」上
        assert_eq!(
            TaskStatus::Expired.drainer_status(),
            TaskStatus::Failed.drainer_status()
        );
        assert_ne!(TaskStatus::Expired.as_str(), TaskStatus::Failed.as_str());
    }

    // ── 持久化行 ──

    #[test]
    fn row_roundtrip_preserves_status_and_assets() {
        let mut t = task();
        t.status = TaskStatus::Running;
        t.progress = Some(35);
        t.asset_ids = vec![format!("sha256:{}", "a".repeat(64))];
        let row = t.to_row();
        assert_eq!(row.status, "running");
        assert_eq!(row.progress, Some(35));
        let parsed: Vec<String> = serde_json::from_str(&row.asset_ids).unwrap();
        assert_eq!(parsed, t.asset_ids);
    }

    #[test]
    fn status_strings_are_stable_for_the_frontend_and_the_table() {
        // 表里存的是这个串，前端 media part 读的也是它；改名是数据迁移，不是重构
        let cases = [
            (TaskStatus::Queued, "queued"),
            (TaskStatus::Running, "running"),
            (TaskStatus::Done, "done"),
            (TaskStatus::Failed, "failed"),
            (TaskStatus::Expired, "expired"),
            (TaskStatus::Cancelled, "cancelled"),
        ];
        for (s, want) in cases {
            assert_eq!(s.as_str(), want);
            assert!(
                !s.is_terminal()
                    || matches!(
                        s,
                        TaskStatus::Done
                            | TaskStatus::Failed
                            | TaskStatus::Expired
                            | TaskStatus::Cancelled
                    )
            );
        }
    }

    #[test]
    fn assets_carry_their_kind_through_to_video_tasks() {
        // 任务成功后落盘的是视频引用；这里钉的是 MediaAsset 形状不因视频而缺字段
        let a = MediaAsset {
            kind: AssetKind::Video,
            origin: AssetOrigin::RemoteUrl("https://x/y.mp4".into()),
            expires_at: None,
        };
        assert_eq!(a.kind, AssetKind::Video);
    }

    /// 机械闸：`LIVE_STATUS_SQL_LIST` 必须恰好是「非终态」那批 `as_str()`，
    /// 且 `TaskStatus::ALL` 真的含枚举全部变体（拿源码对账）。
    ///
    /// 为什么要对源码数变体：`ALL` 本身是手写的，若将来加变体只改了 enum 没改 `ALL`，
    /// "逐变体核对"就变成对着半份清单自证。本仓库已有同款先例
    /// （工具名单快照守卫、`test_prod_src_actually_truncates`）。
    ///
    /// 与隔壁 `status_strings_are_stable_for_the_frontend_and_the_table` 分工：那条钉
    /// **落库字符串本身**（改名 = 数据迁移），本条钉**集合归类**（哪个态算"仍在跑"）。
    ///
    /// 变异自证（逐个注入，两条都实测会拦）：从 `ALL` 里删一个变体 → ①红并报出源码变体清单；
    /// 往 SQL 清单里塞一个终态 → ②红并打印两侧差集（那正是"在跑的任务被清理掉"的形态）。
    #[test]
    fn test_live_status_sql_list_matches_is_terminal() {
        // ① ALL 完整性：从 `pub enum TaskStatus {` 数到它在第 0 列闭合为止，
        //    其间形如 `Name,` 的行即变体（`///` 文档注释与空行不算）。
        let src = include_str!("task.rs");
        let body = src
            .split("pub enum TaskStatus {")
            .nth(1)
            .expect("task.rs 应有 `pub enum TaskStatus {`")
            .split("\n}")
            .next()
            .expect("enum 体应有第 0 列的闭合花括号");
        let variants = body
            .lines()
            .map(str::trim)
            .filter(|l| {
                l.len() > 1
                    && l.ends_with(',')
                    && l.starts_with(char::is_uppercase)
                    && l[..l.len() - 1]
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
            .collect::<Vec<_>>();
        assert_eq!(
            variants.len(),
            TaskStatus::ALL.len(),
            "`TaskStatus::ALL` 与枚举变体数不一致——漏归类的新变体会让台账清理静默漏删/误删。源码变体: {variants:?}"
        );

        // ② SQL 清单 == 非终态集合（顺序无关：拼进 IN 清单不需要顺序）
        let mut expected: Vec<String> = TaskStatus::ALL
            .iter()
            .filter(|s| !s.is_terminal())
            .map(|s| format!("'{}'", s.as_str()))
            .collect();
        let mut actual: Vec<String> = LIVE_STATUS_SQL_LIST
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        expected.sort();
        actual.sort();
        assert_eq!(
            actual, expected,
            "LIVE_STATUS_SQL_LIST 必须恰好是「仍在跑」的状态集合"
        );

        // ③ 反向：终态一个都不许混进清单（混进去 = 在跑的任务被清理掉）
        for s in TaskStatus::ALL.iter().filter(|s| s.is_terminal()) {
            assert!(
                !LIVE_STATUS_SQL_LIST.contains(s.as_str()),
                "终态 {} 不得出现在「仍在跑」清单里",
                s.as_str()
            );
        }
    }
}
