// L3 Agent 核心层 — 主动屏幕弹窗的全局最小冷却（跨通道）
//
// 职责：把「系统主动往用户屏幕上弹东西」的所有出口收进同一个最小间隔。
//       此前两条独立链路各管各的：规则引擎的轻气泡（`ProactiveEngine` → `dispatch_hit`，有自己的
//       规则级冷却/日限）与关怀 LLM 链（`delivery::deliver_channels`，有门/日限/最小间隔）。
//       各自都合规，叠在一起就是「刚弹完一个提醒，三十秒后关怀又弹一个」的连击。
//
// 范围（刻意窄）：只管**主动**的 Float / Bubble 屏幕弹窗——
//   ✓ `dispatch_hit` 弹 `RuleHit::float_notice`
//   ✓ `deliver_channels` 的 `CareChannel::Float` / `CareChannel::Bubble`
//   ✗ 纯记忆写入、延迟入池、Act / Tts 通道（不是「弹窗」）
//   ✗ 用户主动对话触发的 `FloatWindow` 工具（用户要的东西不该被系统冷却拦下）
//
// 语义：**先占位后弹窗，弹失败则回滚**。`try_acquire` 原子地检查并写入时间戳（同一 tick 内两个
// 并发弹窗任务不会双双通过）；真正弹出失败（被门/5s 限流拦下）用 `rollback` 还回去——
// 否则一次没弹出的尝试也会吃掉整整 180s 的名额，让用户什么都没看到却被静默 3 分钟。
//
// 状态挂在 `AppHandle` 的 managed state 上（生产里一个进程一个 App ⇒ 即「进程级」），而不是
// 全局 static：mock-app 测试各有各的 App，互不污染，无需靠串行锁规避。
//
// 规则：R12（无 unwrap）、R73（文件头注释）

use std::sync::atomic::{AtomicI64, Ordering};

use tauri::Manager;

use crate::session_loop::perception::store;

/// 两次主动屏幕弹窗之间的最小间隔（秒）。
pub const PROACTIVE_UI_COOLDOWN_SECS: i64 = 180;

/// 「从未弹过」的哨兵（`saturating_sub` 后恒大于冷却，天然放行）。
const NEVER: i64 = i64::MIN;

/// 上一次主动弹窗的 epoch 秒。
#[derive(Debug)]
pub struct UiCooldown {
    last: AtomicI64,
}

impl Default for UiCooldown {
    fn default() -> Self {
        Self {
            last: AtomicI64::new(NEVER),
        }
    }
}

impl UiCooldown {
    /// 冷却内返回 `None`；否则原子占位（写入 `now`）并返回**占位前**的时间戳（供回滚）。
    /// 时钟回拨（`now < last`）按「冷却已过」处理，避免名额卡死到时钟追上。
    pub fn try_acquire(&self, now: i64) -> Option<i64> {
        let mut last = self.last.load(Ordering::Acquire);
        loop {
            if (0..PROACTIVE_UI_COOLDOWN_SECS).contains(&now.saturating_sub(last)) {
                return None;
            }
            match self
                .last
                .compare_exchange(last, now, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Some(last),
                Err(cur) => last = cur,
            }
        }
    }

    /// 弹窗没真的弹出 → 把占位还回去。仅当戳仍是自己写的 `now` 才回滚（期间别人占了位就不动）。
    pub fn rollback(&self, now: i64, prev: i64) {
        let _ = self
            .last
            .compare_exchange(now, prev, Ordering::AcqRel, Ordering::Acquire);
    }

    /// 距冷却结束还剩几秒（0 = 已可弹）。仅供日志。
    pub fn remaining(&self, now: i64) -> i64 {
        let since = now.saturating_sub(self.last.load(Ordering::Acquire));
        if (0..PROACTIVE_UI_COOLDOWN_SECS).contains(&since) {
            PROACTIVE_UI_COOLDOWN_SECS - since
        } else {
            0
        }
    }
}

/// 取（必要时惰性挂上）本 App 的冷却状态。`manage` 对已存在的类型返回 false 且不覆盖。
fn cooldown<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::State<'_, UiCooldown> {
    app.manage(UiCooldown::default());
    app.state::<UiCooldown>()
}

/// 带全局冷却的 `show_float`：主动弹窗的**唯一入口**（`dispatch_hit` 与 `deliver_channels` 共用）。
/// 返回 `true` = 真的弹出了。冷却内 / 被门或 5s·3 次限流拦下 = `false`。
pub(crate) async fn show_float_cooled<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> bool {
    let now = store::now_epoch();
    let cd = cooldown(app);
    let Some(prev) = cd.try_acquire(now) else {
        crate::emit_log(
            app,
            "debug",
            "Perception",
            &format!(
                "主动弹窗冷却中（还剩 {}s / 共 {PROACTIVE_UI_COOLDOWN_SECS}s），本次不弹",
                cd.remaining(now)
            ),
        );
        return false;
    };
    let shown = crate::ai_chat::tools::float_window::show_float_tool_best_effort(app, args).await;
    if !shown {
        cd.rollback(now, prev);
    }
    shown
}

/// 测试专用：清掉本 App 的冷却（用于同一个 App 里连续多次投递、又不想被冷却拦住的用例）。
#[cfg(test)]
pub(crate) fn reset_for_test<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    cooldown(app).last.store(NEVER, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_000_000;

    #[test]
    fn first_acquire_passes_then_cooldown_blocks_until_expiry() {
        let cd = UiCooldown::default();
        assert_eq!(cd.try_acquire(T0), Some(NEVER), "从未弹过 → 放行");
        for dt in [0, 1, 90, PROACTIVE_UI_COOLDOWN_SECS - 1] {
            assert_eq!(cd.try_acquire(T0 + dt), None, "dt={dt} 冷却内必须拦下");
        }
        assert_eq!(cd.remaining(T0 + 100), PROACTIVE_UI_COOLDOWN_SECS - 100);
        // 恰到期 → 放行，并以新时间戳重新计时
        let t1 = T0 + PROACTIVE_UI_COOLDOWN_SECS;
        assert_eq!(cd.try_acquire(t1), Some(T0));
        assert_eq!(cd.try_acquire(t1 + 1), None);
        assert_eq!(cd.remaining(t1 + PROACTIVE_UI_COOLDOWN_SECS), 0);
    }

    #[test]
    fn rollback_returns_the_slot_only_when_it_is_still_ours() {
        let cd = UiCooldown::default();
        let prev = cd.try_acquire(T0).expect("放行");
        cd.rollback(T0, prev);
        assert!(cd.try_acquire(T0 + 1).is_some(), "回滚后名额应还回来");

        // 期间被别人占位（时间戳已不是我的）→ 回滚不动它
        let cd = UiCooldown::default();
        let prev_a = cd.try_acquire(T0).expect("放行");
        let _ = cd
            .try_acquire(T0 + PROACTIVE_UI_COOLDOWN_SECS)
            .expect("别人占位");
        cd.rollback(T0, prev_a);
        assert_eq!(
            cd.try_acquire(T0 + PROACTIVE_UI_COOLDOWN_SECS + 1),
            None,
            "别人的占位不得被我的回滚抹掉"
        );
    }

    #[test]
    fn clock_going_backwards_does_not_wedge_the_slot() {
        let cd = UiCooldown::default();
        assert!(cd.try_acquire(T0).is_some());
        assert!(
            cd.try_acquire(T0 - 500).is_some(),
            "now < last 视为冷却已过"
        );
    }
}
