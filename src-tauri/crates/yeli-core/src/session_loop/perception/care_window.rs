// L3 Agent 核心层 — 关怀批窗等待（可提前唤醒、可立即响应停机）
//
// 职责：`care_runner::run_loop` 被唤醒后要给同伴一点时间攒进来（批窗）。此前是无条件
//       `sleep(batch_window_secs)`（默认 60s）——强时效事件、已攒满的一批、进程在关机，
//       都得死等满窗。本模块把它换成一个**可中断**的等待，并把「为什么结束」返回给调用方。
//
// 结束原因（`WindowEnd`）：
//   - `Elapsed`  批窗走满（普通事件的常态：窗长就是"最迟多久必须处理"的上界）
//   - `Urgent`   等到强时效规则事件（`is_urgent_rule`）→ 立即处理
//   - `Full`     持久化队列里待处理条数已达上限（再等也塞不进这一批）→ 立即处理
//   - `Shutdown` `anima_running` 置 false（周期检查，最迟一个 `SHUTDOWN_POLL` 后发现）
//   - `Closed`   发送端全部 drop = 进程在关机（立即发现）
//   后两者调用方应直接退出循环：队列是持久化的真相源，没处理的行下次启动会被捞起来。
//
// 通道里传的是**规则名**（`CareHandle::submit` 落库后发 `event.rule`），所以不必为判强时效
// 再回库读事件；队列条数才需要读库，由调用方以闭包注入（本模块因此不依赖 DB，可确定性单测）。
//
// 规则：R12（无 unwrap）、R15（锁不跨 await）、R16（后台任务可取消）

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{interval, sleep_until, Instant, MissedTickBehavior};

/// 停机标志的检查周期：`anima_running` 是原子量、没有唤醒机制，只能周期看。
/// 1s 对"关机不浪费时间"足够，且批窗内总共才 ~60 次原子读。
pub const SHUTDOWN_POLL: Duration = Duration::from_secs(1);

/// 强时效规则：值得**不等批窗**立刻进入分析的事件。
///
/// 注意与 `care_runner::expires_fast_rule`（"越晚越没用"：`late_night` / `focus_streak`）
/// 是**两个不同的维度**：那个管"过期就别说了"（决定投递/延迟），这个管"别再攒了，现在就分析"
/// （决定要不要等批窗）。两个集合当前不相交，勿合并。
pub fn is_urgent_rule(rule: &str) -> bool {
    matches!(rule, "long_session_end" | "away_return" | "screen_unlock")
}

/// 批窗等待的结束原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowEnd {
    Elapsed,
    Urgent,
    Full,
    Shutdown,
    Closed,
}

impl WindowEnd {
    /// 调用方是否应直接退出循环（不再处理这一批）。
    pub fn should_exit(self) -> bool {
        matches!(self, WindowEnd::Shutdown | WindowEnd::Closed)
    }
}

/// 等一个批窗，除非被提前唤醒。
///
/// - `first_rule`：把本轮从空队列唤醒的那条事件的规则名（它自己可能就是强时效的）
/// - `queue_len`：当前持久化队列待处理条数（每收到一个信号查一次，不轮询）
/// - 取消安全：`UnboundedReceiver::recv` 与定时器都是取消安全的，被 drop 不丢信号
pub async fn wait_batch_window(
    rx: &mut UnboundedReceiver<String>,
    first_rule: &str,
    window: Duration,
    max_events: i64,
    running: &AtomicBool,
    queue_len: impl Fn() -> i64,
) -> WindowEnd {
    if !running.load(Ordering::Relaxed) {
        return WindowEnd::Shutdown;
    }
    if is_urgent_rule(first_rule) {
        return WindowEnd::Urgent;
    }
    if queue_len() >= max_events {
        return WindowEnd::Full;
    }
    let deadline = Instant::now() + window;
    let mut poll = interval(SHUTDOWN_POLL);
    poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = sleep_until(deadline) => return WindowEnd::Elapsed,
            _ = poll.tick() => {
                if !running.load(Ordering::Relaxed) {
                    return WindowEnd::Shutdown;
                }
            }
            msg = rx.recv() => match msg {
                None => return WindowEnd::Closed,
                Some(rule) => {
                    if is_urgent_rule(&rule) {
                        return WindowEnd::Urgent;
                    }
                    if queue_len() >= max_events {
                        return WindowEnd::Full;
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI64;
    use std::sync::Arc;
    use tokio::sync::mpsc::unbounded_channel;

    const WINDOW: Duration = Duration::from_secs(60);
    const MAX: i64 = 8;

    fn secs(since: Instant) -> u64 {
        since.elapsed().as_secs()
    }

    #[test]
    fn urgent_rule_membership_is_disjoint_from_expires_fast() {
        for r in ["long_session_end", "away_return", "screen_unlock"] {
            assert!(is_urgent_rule(r), "{r}");
        }
        for r in [
            "late_night",
            "focus_streak",
            "battery_unplug",
            "",
            "late_night_work",
        ] {
            assert!(!is_urgent_rule(r), "{r}");
        }
        for r in ["late_night", "focus_streak"] {
            assert!(super::super::care_runner::expires_fast_rule(r));
        }
        for r in ["long_session_end", "away_return", "screen_unlock"] {
            assert!(!super::super::care_runner::expires_fast_rule(r), "{r}");
        }
    }

    /// 路径 1：普通事件、队列没攒满、没人关机 → 老老实实等满整个窗。
    #[tokio::test(start_paused = true)]
    async fn ordinary_event_waits_the_full_window() {
        let (_tx, mut rx) = unbounded_channel::<String>();
        let running = AtomicBool::new(true);
        let t0 = Instant::now();
        let end = wait_batch_window(&mut rx, "focus_streak", WINDOW, MAX, &running, || 1).await;
        assert_eq!(end, WindowEnd::Elapsed);
        assert_eq!(secs(t0), 60, "普通事件必须等满批窗");
    }

    /// 窗内到达的普通事件不会提前结束，也不会重置窗（窗长是最迟处理的上界）。
    #[tokio::test(start_paused = true)]
    async fn ordinary_arrivals_inside_the_window_neither_end_nor_extend_it() {
        let (tx, mut rx) = unbounded_channel::<String>();
        let running = AtomicBool::new(true);
        tokio::spawn(async move {
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let _ = tx.send("focus_streak".to_string());
            }
            tokio::time::sleep(Duration::from_secs(600)).await; // 保持发送端存活
        });
        let t0 = Instant::now();
        let end = wait_batch_window(&mut rx, "late_night", WINDOW, MAX, &running, || 3).await;
        assert_eq!(end, WindowEnd::Elapsed);
        assert_eq!(secs(t0), 60);
    }

    /// 路径 2a：唤醒本身就是强时效事件 → 一秒都不等。
    #[tokio::test(start_paused = true)]
    async fn urgent_first_event_returns_immediately() {
        for rule in ["long_session_end", "away_return", "screen_unlock"] {
            let (_tx, mut rx) = unbounded_channel::<String>();
            let running = AtomicBool::new(true);
            let t0 = Instant::now();
            let end = wait_batch_window(&mut rx, rule, WINDOW, MAX, &running, || 1).await;
            assert_eq!(end, WindowEnd::Urgent, "{rule}");
            assert_eq!(secs(t0), 0, "{rule}");
        }
    }

    /// 路径 2b：窗内才到达强时效事件 → 在它到达的那一刻结束；之前的普通事件不影响。
    #[tokio::test(start_paused = true)]
    async fn urgent_event_arriving_mid_window_ends_it_early() {
        let (tx, mut rx) = unbounded_channel::<String>();
        let running = AtomicBool::new(true);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let _ = tx.send("focus_streak".to_string());
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = tx.send("away_return".to_string());
            tokio::time::sleep(Duration::from_secs(600)).await;
        });
        let t0 = Instant::now();
        let end = wait_batch_window(&mut rx, "late_night", WINDOW, MAX, &running, || 2).await;
        assert_eq!(end, WindowEnd::Urgent);
        assert_eq!(
            secs(t0),
            5,
            "应在强时效事件到达时（第 5 秒）结束，而不是第 60 秒"
        );
    }

    /// 路径 2c：队列在窗内攒满 → 提前结束；一开始就满则不进窗。
    #[tokio::test(start_paused = true)]
    async fn full_queue_ends_the_window_early() {
        let running = AtomicBool::new(true);
        // 一开始就满
        let (_tx, mut rx) = unbounded_channel::<String>();
        let t0 = Instant::now();
        let end = wait_batch_window(&mut rx, "late_night", WINDOW, MAX, &running, || MAX).await;
        assert_eq!((end, secs(t0)), (WindowEnd::Full, 0));

        // 窗内攒满：每个信号都会重新数一次队列
        let depth = Arc::new(AtomicI64::new(1));
        let (tx, mut rx) = unbounded_channel::<String>();
        let d = depth.clone();
        tokio::spawn(async move {
            for n in 2..=MAX {
                tokio::time::sleep(Duration::from_secs(1)).await;
                d.store(n, Ordering::SeqCst);
                let _ = tx.send("focus_streak".to_string());
            }
            tokio::time::sleep(Duration::from_secs(600)).await;
        });
        let d = depth.clone();
        let t0 = Instant::now();
        let end = wait_batch_window(&mut rx, "late_night", WINDOW, MAX, &running, move || {
            d.load(Ordering::SeqCst)
        })
        .await;
        assert_eq!(end, WindowEnd::Full);
        assert_eq!(secs(t0), 7, "第 7 秒队列到 8 条，立刻结束");
    }

    /// 路径 3a：发送端全部 drop（关机）→ 立即 Closed，不等窗。
    #[tokio::test(start_paused = true)]
    async fn closed_channel_exits_immediately() {
        let running = AtomicBool::new(true);
        let (tx, mut rx) = unbounded_channel::<String>();
        drop(tx);
        let t0 = Instant::now();
        let end = wait_batch_window(&mut rx, "late_night", WINDOW, MAX, &running, || 1).await;
        assert_eq!((end, secs(t0)), (WindowEnd::Closed, 0));
        assert!(end.should_exit());

        // 窗中途关闭
        let (tx, mut rx) = unbounded_channel::<String>();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            drop(tx);
        });
        let t0 = Instant::now();
        let end = wait_batch_window(&mut rx, "late_night", WINDOW, MAX, &running, || 1).await;
        assert_eq!((end, secs(t0)), (WindowEnd::Closed, 4));
    }

    /// 路径 3b：`anima_running` 置 false → 最迟一个 `SHUTDOWN_POLL` 内退出；一开始就关则立即。
    #[tokio::test(start_paused = true)]
    async fn shutdown_flag_exits_within_one_poll() {
        let (_tx, mut rx) = unbounded_channel::<String>();
        let off = AtomicBool::new(false);
        let t0 = Instant::now();
        let end = wait_batch_window(&mut rx, "long_session_end", WINDOW, MAX, &off, || 1).await;
        assert_eq!(
            (end, secs(t0)),
            (WindowEnd::Shutdown, 0),
            "停机优先于强时效"
        );
        assert!(end.should_exit());

        let running = Arc::new(AtomicBool::new(true));
        let r = running.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(3500)).await;
            r.store(false, Ordering::Relaxed);
        });
        let t0 = Instant::now();
        let end = wait_batch_window(&mut rx, "late_night", WINDOW, MAX, &running, || 1).await;
        assert_eq!(end, WindowEnd::Shutdown);
        let waited = t0.elapsed();
        assert!(
            waited >= Duration::from_millis(3500) && waited <= Duration::from_millis(4500),
            "应在置位后一个检查周期内退出，实际 {waited:?}"
        );
        assert!(!WindowEnd::Elapsed.should_exit() && !WindowEnd::Urgent.should_exit());
    }
}
