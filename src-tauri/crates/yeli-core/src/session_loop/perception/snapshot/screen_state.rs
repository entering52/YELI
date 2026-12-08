//! L2 授权代次、来源票据与摘要缓存；同步短锁不跨 await。

use super::*;

/// 摘要的硬新鲜度上限，从来源采样时刻算起；重采样/回写均不续期。
/// 独立于用户的采样间隔：长间隔宁可暂时没有摘要，也不把旧内容当成当前事实。
pub(super) const SCREEN_SUMMARY_TTL: Duration = Duration::from_secs(300);

/// 仅内存比较，不序列化、不记日志；不依赖隐藏/截断后的窗口标题。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScreenContext {
    pub(super) hwnd: isize,
    pub(super) pid: u32,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ScreenSummaryTicket {
    pub(super) generation: u64,
    pub(super) context: ScreenContext,
    pub(super) sampled_at: Instant,
}

impl ScreenSummaryTicket {
    pub(super) fn fresh_at(&self, now: Instant) -> bool {
        now.checked_duration_since(self.sampled_at)
            .is_some_and(|age| age < SCREEN_SUMMARY_TTL)
    }
}

/// 快照与 L2 元数据同锁；view 独立，绝不嵌套获取两把锁。
#[derive(Default)]
pub(super) struct SnapshotState {
    pub(super) snapshot: Option<EnvSnapshot>,
    pub(super) generation: u64,
    pub(super) context: Option<ScreenContext>,
    pub(super) sampled_at: Option<Instant>,
    pub(super) summary_ticket: Option<ScreenSummaryTicket>,
    /// 上次摘要成功回写时的（上下文, 画面指纹）；与摘要同生同灭（`clear_summary` 一并清）。
    pub(super) last_shot: Option<SummarizedShot>,
    pub(super) summary_dirty: bool,
    pub(super) invalidated: Arc<tokio::sync::Notify>,
    // L2 边界也可取泵的原因位，但必须留给 worker 的活动语义消费。
    pub(super) wake_flags: u8,
}

impl SnapshotState {
    pub(super) fn clear_summary(&mut self) {
        self.summary_ticket = None;
        self.last_shot = None;
        if let Some(snap) = &mut self.snapshot {
            self.summary_dirty |= snap.screen_summary.take().is_some();
        }
    }

    pub(super) fn invalidate_screen(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.invalidated.notify_waiters();
        self.context = None;
        self.sampled_at = None;
        self.clear_summary();
    }

    pub(super) fn observe_wake(&mut self, flags: u8) {
        use win_events::flags::*;
        if flags & (FOREGROUND | NAME | DESTROY | MINIMIZE | SESSION | POWER | SUSPEND) != 0 {
            // 连续 A→B→A 或锁→解锁也必须换代，不能仅比较最后一帧的 HWND。
            self.invalidate_screen();
        }
        self.wake_flags |= flags;
    }

    pub(super) fn expire_summary(&mut self, now: Instant) {
        if self
            .summary_ticket
            .is_none_or(|ticket| !ticket.fresh_at(now))
        {
            self.clear_summary();
        }
    }

    pub(super) fn accepts(&self, ticket: &ScreenSummaryTicket, now: Instant) -> bool {
        self.generation == ticket.generation
            && self.context == Some(ticket.context)
            && ticket.fresh_at(now)
            && self.snapshot.as_ref().is_some_and(screen_snapshot_safe)
    }
}

fn screen_snapshot_safe(snap: &EnvSnapshot) -> bool {
    snap.locked == Some(false) && !snap.fg_sensitive && !snap.blocked
}

/// 配置事件不读取配置/不采样，只换代。关→开即使发生在两个 tick 之间也不可复用任务。
pub(super) fn screen_config_changed(payload: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|v| v.get("key").and_then(|k| k.as_str()).map(str::to_owned))
        .is_none_or(|key| key == "*" || key == "perception" || key.starts_with("perception."))
}

pub(super) struct ScreenConfigListener<R: tauri::Runtime> {
    app: AppHandle<R>,
    id: tauri::EventId,
}

impl<R: tauri::Runtime> Drop for ScreenConfigListener<R> {
    fn drop(&mut self) {
        self.app.unlisten(self.id);
    }
}

impl EnvSnapshotCache {
    /// 读缓存也核验真实 HWND+PID；不依赖泵（它刻意跳过本进程窗口事件）。
    /// OS 查询在锁外，随后用克隆时的票据核验，不能把并发的新窗口当成旧摘要的来源。
    pub(super) fn snapshot_with_context(
        &self,
        now: Instant,
        probe: impl FnOnce() -> Option<ScreenContext>,
    ) -> Option<EnvSnapshot> {
        let (mut snap, ticket) = {
            let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            state.observe_wake(self.pump_ctrl.take_flags());
            state.expire_summary(now);
            (state.snapshot.clone()?, state.summary_ticket)
        };
        if snap.screen_summary.is_some()
            && ticket.is_none_or(|t| !self.validate_screen_context(&t, probe(), Instant::now()))
        {
            snap.screen_summary = None;
        }
        Some(snap)
    }

    #[cfg(test)]
    pub(super) fn snapshot_at(&self, now: Instant) -> Option<EnvSnapshot> {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        state.observe_wake(self.pump_ctrl.take_flags());
        state.expire_summary(now);
        state.snapshot.clone()
    }

    pub(super) fn store(&self, snap: Option<EnvSnapshot>) {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        state.invalidate_screen();
        state.snapshot = snap;
        state.clear_summary();
    }

    pub(super) fn screen_generation(&self) -> u64 {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        state.observe_wake(self.pump_ctrl.take_flags());
        state.generation
    }

    pub(super) fn take_wake_flags(&self) -> u8 {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        state.observe_wake(self.pump_ctrl.take_flags());
        std::mem::take(&mut state.wake_flags)
    }

    pub(super) fn invalidate_screen(&self) -> Option<EnvSnapshot> {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let changed = state
            .snapshot
            .as_ref()
            .is_some_and(|s| s.screen_summary.is_some());
        state.invalidate_screen();
        changed.then(|| state.snapshot.clone()).flatten()
    }

    pub(super) fn listen_screen_config<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
    ) -> ScreenConfigListener<R> {
        let cache = self.clone();
        let emitter = app.clone();
        let id = app.listen(EVENT_CONFIG_CHANGED, move |event| {
            if screen_config_changed(event.payload()) {
                if let Some(snap) = cache.invalidate_screen() {
                    let _ = emitter.emit(EVENT_ENV_CHANGED, snap);
                }
            }
        });
        ScreenConfigListener {
            app: app.clone(),
            id,
        }
    }

    pub(super) fn screen_ticket(&self, now: Instant) -> Option<ScreenSummaryTicket> {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        state.observe_wake(self.pump_ctrl.take_flags());
        let ticket = ScreenSummaryTicket {
            generation: state.generation,
            context: state.context?,
            sampled_at: state.sampled_at?,
        };
        state.accepts(&ticket, now).then_some(ticket)
    }

    pub(super) fn screen_ticket_current(&self, ticket: &ScreenSummaryTicket, now: Instant) -> bool {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        state.observe_wake(self.pump_ctrl.take_flags());
        state.expire_summary(now);
        state.accepts(ticket, now)
    }

    pub(super) fn validate_screen_context(
        &self,
        ticket: &ScreenSummaryTicket,
        context: Option<ScreenContext>,
        now: Instant,
    ) -> bool {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        state.observe_wake(self.pump_ctrl.take_flags());
        state.expire_summary(now);
        if !state.accepts(ticket, now) {
            return false;
        }
        if context != Some(ticket.context) {
            state.invalidate_screen();
            return false;
        }
        true
    }

    /// 继承、换代、TTL、diff、覆盖同锁；采样过程中发生撤权/切窗则不得重新授权旧样本。
    /// 返回 Some = 稳定字段变化；None 仍更新瞬时字段，但不广播。
    pub(super) fn store_sample(
        &self,
        snap: EnvSnapshot,
        context: Option<ScreenContext>,
        generation: u64,
        sampled_at: Instant,
    ) -> Option<EnvSnapshot> {
        self.store_sample_at(snap, context, generation, sampled_at, Instant::now())
    }

    pub(super) fn store_sample_at(
        &self,
        mut snap: EnvSnapshot,
        context: Option<ScreenContext>,
        generation: u64,
        sampled_at: Instant,
        now: Instant,
    ) -> Option<EnvSnapshot> {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let previous = state.snapshot.clone();
        state.observe_wake(self.pump_ctrl.take_flags());
        let context = context.filter(|context| {
            generation == state.generation
                && screen_snapshot_safe(&snap)
                && ScreenSummaryTicket {
                    generation,
                    context: *context,
                    sampled_at,
                }
                .fresh_at(now)
        });
        if state.context != context {
            state.invalidate_screen();
        }
        state.context = context;
        state.sampled_at = context.map(|_| sampled_at);
        // worker 可在采样后等 DB/活动处理；继承必须按实际写入时刻判 TTL。
        state.expire_summary(now);
        // 输入快照永远不能自行注入摘要，只有已核验且未过期的缓存摘要可继承。
        snap.screen_summary = if context.is_some() {
            state
                .snapshot
                .as_ref()
                .and_then(|p| p.screen_summary.clone())
        } else {
            state.clear_summary();
            None
        };
        let dirty = std::mem::take(&mut state.summary_dirty);
        let changed = dirty || previous.as_ref().is_none_or(|p| !stable_eq(p, &snap));
        state.snapshot = Some(snap.clone());
        changed.then_some(snap)
    }

    /// L2 结果只能携来源票据回写；回写前再次实时核验，锁内再验代次/TTL。
    pub(super) fn merge_screen_summary<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        ticket: &ScreenSummaryTicket,
        out: L2Summary,
    ) {
        if !screen_summary_authorized(app, self, ticket) {
            return;
        }
        if let Some(snap) =
            self.merge_screen_summary_fp_at(ticket, out.text, Some(out.shot), Instant::now())
        {
            let _ = app.emit(EVENT_ENV_CHANGED, snap);
        }
    }

    /// 不带画面指纹的回写（无指纹 = 不参与静止跳过）。生产路径走 `merge_screen_summary_fp_at`，
    /// 这里仅给不关心指纹的授权/TTL 回归用例用。
    #[cfg(test)]
    pub(super) fn merge_screen_summary_at(
        &self,
        ticket: &ScreenSummaryTicket,
        summary: String,
        now: Instant,
    ) -> Option<EnvSnapshot> {
        self.merge_screen_summary_fp_at(ticket, summary, None, now)
    }

    pub(super) fn merge_screen_summary_fp_at(
        &self,
        ticket: &ScreenSummaryTicket,
        summary: String,
        shot: Option<ScreenFingerprint>,
        now: Instant,
    ) -> Option<EnvSnapshot> {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        state.observe_wake(self.pump_ctrl.take_flags());
        state.expire_summary(now);
        if !state.accepts(ticket, now) {
            return None;
        }
        state.summary_ticket = Some(*ticket);
        state.last_shot = shot.map(|fp| SummarizedShot {
            context: ticket.context,
            fp,
        });
        let dirty = std::mem::take(&mut state.summary_dirty);
        let snap = state.snapshot.as_mut()?;
        let changed = dirty || snap.screen_summary.as_ref() != Some(&summary);
        snap.screen_summary = Some(summary);
        changed.then(|| snap.clone())
    }
}
