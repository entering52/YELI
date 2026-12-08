// L3 Agent 核心层 — 延迟关怀素材的软消费（`anima_deferred_care` 注入侧）
//
// 问题：旧实现在 `<environment>` 块注入的那一刻就把素材永久核销。用户当轮若只是顺手问了个
//       具体问题（查报错），模型没顺带提起那条关怀，素材就永久丢了。
//
// 现在：注入 ≠ 核销。按素材 id 在**内存**里记 `(注入次数, 上次注入时刻)`：
//   - 重注冷却 `DEFERRED_REINJECT_COOLDOWN_SECS`：刚注入过的素材冷却期内不再进块
//     （避免连续两轮对话反复唠叨同一句）；
//   - 第 1 次注入只记数，**不动库**——这条关怀还留在池里，下一轮（过了冷却）还有机会被说出口；
//   - 第 `DEFERRED_MAX_INJECTIONS` 次注入后才 `consume_deferred` 永久核销；
//   - 一直没凑够次数的，由既有的过期清理（`purge_expired_deferred`）自然淘汰。
// 不改 SQLite 表结构（无迁移）；状态只在内存，重启后计数归零——最坏多说一次，不会丢。
//
// 结构上保住「渲染条数 == 标记条数」的不变量：冷却过滤发生在**视图层**
// （`view_for_injection` 返回一份已过滤的 `PerceptionView`），`build_environment_block` 与
// `injected_deferred_ids` 读的是同一份视图、各自 `.take(DEFERRED_BLOCK_MAX_ITEMS)`，
// 不可能一个按过滤前、一个按过滤后。
//
// 达到上限并核销成功后，计数条目**保留为墓碑**（不立刻删）：`view.deferred` 由 worker 每轮才
// 刷新（≤60s 的陈旧窗），刚核销的素材可能还在视图里，立刻删计数会让它被当作新素材再注入一轮。
// 墓碑在素材离开视图（核销后被 `list_active_deferred` 排除 / 过期被清）时由 `prune` 回收，
// 所以内存条目数以池大小为界。核销失败则退回「上限 − 1」，下次过冷却再试，不丢也不卡死。
//
// 规则：R12（无 unwrap）、R15（锁不跨 DB 调用）

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

use super::snapshot::{EnvSnapshotCache, PerceptionView};
use super::store::DeferredRow;

/// 一条素材最多被注入几次，第这么多次注入后永久核销。
pub const DEFERRED_MAX_INJECTIONS: u8 = 2;
/// 同一条素材两次注入之间的最短间隔（秒）。
pub const DEFERRED_REINJECT_COOLDOWN_SECS: i64 = 120;

/// 软消费状态：素材 id → `(已注入次数, 上次注入的 epoch 秒)`。
#[derive(Default, Debug)]
pub struct DeferredInjectState {
    seen: HashMap<String, (u8, i64)>,
}

impl DeferredInjectState {
    /// 是否应在本次注入中被跳过：已达上限（墓碑）或仍在重注冷却期内。
    /// 时钟回拨（`now < last`）按「冷却已过」处理，避免条目卡死到时钟追上。
    fn suppressed(&self, id: &str, now: i64) -> bool {
        match self.seen.get(id) {
            None => false,
            Some(&(count, _)) if count >= DEFERRED_MAX_INJECTIONS => true,
            Some(&(_, last)) => (0..DEFERRED_REINJECT_COOLDOWN_SECS).contains(&(now - last)),
        }
    }

    /// 回收已离开视图的条目（核销后被排除 / 过期被清）。
    fn prune(&mut self, deferred: &[DeferredRow]) {
        let live: HashSet<&str> = deferred.iter().map(|d| d.id.as_str()).collect();
        self.seen.retain(|id, _| live.contains(id.as_str()));
    }

    /// 记一次注入；返回**本次达到上限、该核销**的 id。
    fn record(&mut self, ids: &[String], now: i64) -> Vec<String> {
        let mut due = Vec::new();
        for id in ids {
            let e = self.seen.entry(id.clone()).or_insert((0, now));
            e.0 = e.0.saturating_add(1);
            e.1 = now;
            if e.0 >= DEFERRED_MAX_INJECTIONS {
                due.push(id.clone());
            }
        }
        due
    }

    /// 核销失败：退回「上限 − 1」，下次过冷却会再试一次注入 + 核销。
    fn revert_to_retry(&mut self, id: &str) {
        if let Some(e) = self.seen.get_mut(id) {
            e.0 = DEFERRED_MAX_INJECTIONS.saturating_sub(1);
        }
    }

    #[cfg(test)]
    fn count(&self, id: &str) -> Option<u8> {
        self.seen.get(id).map(|e| e.0)
    }
}

fn lock(m: &Mutex<DeferredInjectState>) -> MutexGuard<'_, DeferredInjectState> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl EnvSnapshotCache {
    /// 供 `<environment>` 注入用的视图：在 `view()` 基础上剔除冷却中/已满次数的延迟素材，
    /// 并顺手回收已离开视图的计数。`build_environment_block` 与 `injected_deferred_ids`
    /// 必须都读**这一份**。
    pub fn view_for_injection(&self, now: i64) -> PerceptionView {
        let mut view = self.view();
        let mut st = lock(&self.deferred_inject);
        st.prune(&view.deferred);
        view.deferred.retain(|d| !st.suppressed(&d.id, now));
        view
    }

    /// 记录一次注入（`ids` = `injected_deferred_ids` 的结果）。达到 `DEFERRED_MAX_INJECTIONS`
    /// 的素材交给 `consume`（落库核销，返回是否成功）；返回**已核销**的 id。
    /// 锁不跨 `consume`（它要拿 DB 锁）。
    pub fn commit_deferred_injection(
        &self,
        ids: &[String],
        now: i64,
        mut consume: impl FnMut(&str) -> bool,
    ) -> Vec<String> {
        let due = lock(&self.deferred_inject).record(ids, now);
        let mut done = Vec::new();
        for id in due {
            if consume(&id) {
                done.push(id);
            } else {
                lock(&self.deferred_inject).revert_to_retry(&id);
            }
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::super::snapshot::{build_environment_block, injected_deferred_ids, EnvSnapshot};
    use super::*;

    fn row(id: &str, payload: &str) -> DeferredRow {
        DeferredRow {
            id: id.into(),
            kind: "long_work_session".into(),
            payload: payload.into(),
            importance: 0.7,
            created_at: 0,
            expires_at: i64::MAX,
            preferred: "[]".into(),
        }
    }

    /// 造一个已装好视图的缓存（走 `store_view` 的同款写法：同模块树内可直接写字段）。
    fn cache_with(deferred: Vec<DeferredRow>) -> EnvSnapshotCache {
        let cache = EnvSnapshotCache::new();
        cache.store_view(PerceptionView {
            deferred,
            ..Default::default()
        });
        cache
    }

    /// 一轮对话的注入：取过滤视图 → 渲染 + 取 id → 记数/核销。返回（块文本, 本轮被核销的 id）。
    fn inject_turn(
        cache: &EnvSnapshotCache,
        now: i64,
        consumed_log: &mut Vec<String>,
    ) -> (String, Vec<String>) {
        let view = cache.view_for_injection(now);
        let block = build_environment_block(&EnvSnapshot::default(), &view);
        let ids = injected_deferred_ids(&view);
        let done = cache.commit_deferred_injection(&ids, now, |id| {
            consumed_log.push(id.to_string());
            true
        });
        (block, done)
    }

    /// 核心三步：第 1 次注入不核销；120s 冷却内不重复注入；过冷却第 2 次注入后核销。
    #[test]
    fn first_injection_keeps_cooldown_blocks_and_second_consumes() {
        let cache = cache_with(vec![row("a", "之前想提醒她休息")]);
        let mut consumed = Vec::new();
        let t0 = 10_000;

        // 第 1 次：进块、计数 1、**不核销**
        let (b, done) = inject_turn(&cache, t0, &mut consumed);
        assert!(b.contains("之前想提醒她休息"), "{b}");
        assert!(done.is_empty() && consumed.is_empty(), "第 1 次不得核销");
        assert_eq!(lock(&cache.deferred_inject).count("a"), Some(1));

        // 冷却期内（含最后一秒）：不进块、不计数、不核销
        for dt in [1, 60, DEFERRED_REINJECT_COOLDOWN_SECS - 1] {
            let (b, done) = inject_turn(&cache, t0 + dt, &mut consumed);
            assert!(!b.contains("之前想提醒她休息"), "dt={dt}: {b}");
            assert!(done.is_empty() && consumed.is_empty(), "dt={dt}");
            assert_eq!(lock(&cache.deferred_inject).count("a"), Some(1), "dt={dt}");
        }

        // 恰过冷却：第 2 次注入 → 达上限 → 核销
        let t1 = t0 + DEFERRED_REINJECT_COOLDOWN_SECS;
        let (b, done) = inject_turn(&cache, t1, &mut consumed);
        assert!(b.contains("之前想提醒她休息"), "{b}");
        assert_eq!(done, vec!["a".to_string()]);
        assert_eq!(consumed, vec!["a".to_string()]);

        // 库刷新前视图里还有它（陈旧窗）：墓碑拦住，不会被当新素材再注入
        let (b, done) = inject_turn(&cache, t1 + 500, &mut consumed);
        assert!(!b.contains("之前想提醒她休息"), "{b}");
        assert!(done.is_empty() && consumed.len() == 1);
    }

    /// 渲染条数与标记条数一致：冷却过滤后两边读同一份视图。
    #[test]
    fn rendered_and_marked_counts_agree_under_cooldown() {
        let cache = cache_with(vec![
            row("a", "素材甲"),
            row("b", "素材乙"),
            row("c", "素材丙"),
        ]);
        // 先让 a 进入冷却
        cache.commit_deferred_injection(&["a".to_string()], 1_000, |_| true);
        let view = cache.view_for_injection(1_010);
        let ids = injected_deferred_ids(&view);
        let block = build_environment_block(&EnvSnapshot::default(), &view);
        assert_eq!(
            ids,
            vec!["b".to_string(), "c".to_string()],
            "冷却中的 a 不在标记里"
        );
        for id in &ids {
            let payload = if id == "b" { "素材乙" } else { "素材丙" };
            assert!(block.contains(payload), "{block}");
        }
        assert!(!block.contains("素材甲"), "冷却中的 a 不得被渲染: {block}");
    }

    /// 离开视图（核销被排除 / 过期被清）后，计数条目被回收，内存不累积。
    #[test]
    fn state_is_pruned_when_items_leave_the_view() {
        let cache = cache_with(vec![row("a", "甲"), row("b", "乙")]);
        let mut consumed = Vec::new();
        inject_turn(&cache, 100, &mut consumed);
        assert_eq!(lock(&cache.deferred_inject).seen.len(), 2);
        // worker 刷新：a 被排除（过期/核销），只剩 b
        cache.store_view(PerceptionView {
            deferred: vec![row("b", "乙")],
            ..Default::default()
        });
        let _ = cache.view_for_injection(101);
        let st = lock(&cache.deferred_inject);
        assert_eq!(st.count("a"), None, "已离开视图的计数必须回收");
        assert_eq!(st.count("b"), Some(1));
    }

    /// 核销失败不丢也不卡死：退回上限 − 1，下次过冷却会再试。
    #[test]
    fn failed_consume_retries_after_cooldown() {
        let cache = cache_with(vec![row("a", "甲")]);
        cache.commit_deferred_injection(&["a".to_string()], 0, |_| true);
        let mut attempts = 0;
        let done = cache.commit_deferred_injection(
            &["a".to_string()],
            DEFERRED_REINJECT_COOLDOWN_SECS,
            |_| {
                attempts += 1;
                false
            },
        );
        assert!(done.is_empty() && attempts == 1);
        assert_eq!(
            lock(&cache.deferred_inject).count("a"),
            Some(DEFERRED_MAX_INJECTIONS - 1)
        );
        // 冷却内不再注入；过冷却后可再注入并这次核销成功
        let t = DEFERRED_REINJECT_COOLDOWN_SECS;
        assert!(cache.view_for_injection(t + 1).deferred.is_empty());
        let view = cache.view_for_injection(t + DEFERRED_REINJECT_COOLDOWN_SECS);
        assert_eq!(injected_deferred_ids(&view), vec!["a".to_string()]);
        let done = cache.commit_deferred_injection(
            &["a".to_string()],
            t + DEFERRED_REINJECT_COOLDOWN_SECS,
            |_| true,
        );
        assert_eq!(done, vec!["a".to_string()]);
    }

    /// 时钟回拨不卡死：`now < last` 视为冷却已过。
    #[test]
    fn clock_going_backwards_does_not_wedge_an_item() {
        let cache = cache_with(vec![row("a", "甲")]);
        cache.commit_deferred_injection(&["a".to_string()], 10_000, |_| true);
        assert_eq!(cache.view_for_injection(9_000).deferred.len(), 1);
    }

    /// 常量契约：两次注入、120s 冷却（用户裁决值，改动要连同文档一起改）。
    #[test]
    fn constants_match_the_agreed_policy() {
        assert_eq!(DEFERRED_MAX_INJECTIONS, 2);
        assert_eq!(DEFERRED_REINJECT_COOLDOWN_SECS, 120);
    }
}
