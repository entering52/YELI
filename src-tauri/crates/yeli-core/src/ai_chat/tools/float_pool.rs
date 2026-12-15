//! show_float 多浮窗实例池（2026-12-15）：
//! 最多 8 个槽位（0 号 = `float-overlay`，i>=1 = `float-overlay-{i}`）。
//! 每个槽位独立维护 pending / ready / last_size / hide_epoch / active_until_ms /
//! shown_at_ms / last_rect；旧的单窗全局状态（PENDING_FLOAT / FLOAT_READY /
//! LAST_FLOAT_SIZE / HIDE_EPOCH）已移除。

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use tauri::Manager;

use super::float_window::{FloatShowPayload, FLOAT_WINDOW_LABEL};

pub(crate) const MAX_FLOAT_WINDOWS: usize = 8;
pub(crate) const DEFAULT_FLOAT_WINDOWS: usize = 4;
pub(crate) const MAX_WINDOWS_CONFIG_KEY: &str = "float_window.max_windows";
/// 暂存载荷保鲜期（ms）：正常 webview 首载远短于此；超期视为幽灵载荷
pub(crate) const PENDING_FRESH_MS: u64 = 120_000;

/// 浮窗窗口矩形（屏幕逻辑坐标）
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FloatRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl FloatRect {
    pub(crate) fn overlap_area(&self, other: &FloatRect) -> f64 {
        let ix = (self.x + self.w).min(other.x + other.w) - self.x.max(other.x);
        let iy = (self.y + self.h).min(other.y + other.h) - self.y.max(other.y);
        if ix > 0.0 && iy > 0.0 {
            ix * iy
        } else {
            0.0
        }
    }

    pub(crate) fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// 单个浮窗槽位的独立状态
#[derive(Clone, Default)]
pub(crate) struct SlotState {
    pub pending: Option<(FloatShowPayload, u64)>,
    pub ready: bool,
    pub last_size: Option<(f64, f64)>,
    pub hide_epoch: u64,
    pub active_until_ms: u64,
    pub shown_at_ms: u64,
    pub last_rect: Option<FloatRect>,
}

struct FloatPool {
    slots: [SlotState; MAX_FLOAT_WINDOWS],
    /// 单调递增的兜底隐藏代数（不随测试重置回退，旧定时任务不会与新槽位碰撞）
    next_hide_epoch: u64,
}

static FLOAT_POOL: LazyLock<Mutex<FloatPool>> = LazyLock::new(|| {
    Mutex::new(FloatPool {
        slots: std::array::from_fn(|_| SlotState::default()),
        next_hide_epoch: 0,
    })
});

fn lock_pool() -> std::sync::MutexGuard<'static, FloatPool> {
    FLOAT_POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// 第 `index` 号槽位窗口 label：0 号沿用 `float-overlay`，其余 `float-overlay-{index}`。
pub(crate) fn slot_label(index: usize) -> String {
    if index == 0 {
        FLOAT_WINDOW_LABEL.to_string()
    } else {
        format!("{FLOAT_WINDOW_LABEL}-{index}")
    }
}

/// 窗口 label → 槽位下标（仅接受本池会生成的名字，非法返回 None）
pub(crate) fn parse_slot_label(label: &str) -> Option<usize> {
    if label == FLOAT_WINDOW_LABEL {
        return Some(0);
    }
    let prefix = format!("{FLOAT_WINDOW_LABEL}-");
    let suffix = label.strip_prefix(&prefix)?;
    if suffix.is_empty() || suffix.starts_with('0') || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let index: usize = suffix.parse().ok()?;
    (1..MAX_FLOAT_WINDOWS).contains(&index).then_some(index)
}

/// 读取 `float_window.max_windows`（未配置 / 无 ConfigManager 默认 4，钳制到 1..=8）。
pub(crate) fn max_windows<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> usize {
    app.try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get_raw(MAX_WINDOWS_CONFIG_KEY).as_i64())
        .map(|n| n.clamp(1, MAX_FLOAT_WINDOWS as i64) as usize)
        .unwrap_or(DEFAULT_FLOAT_WINDOWS)
}

/// 槽位分配结果
pub(crate) struct AllocatedSlot {
    pub index: usize,
    pub label: String,
    /// 除目标槽位外，当前仍活跃浮窗的矩形（auto 位置避让用）
    pub active_rects: Vec<FloatRect>,
}

/// 选槽：0..max 内优先空闲槽（now_ms >= active_until_ms），空闲中优先 ready，
/// 其次已建窗，其次最小下标；全部活跃则淘汰 shown_at_ms 最早的槽位。
fn choose_slot_index(
    slots: &[SlotState],
    max_windows: usize,
    now_ms: u64,
    has_window: &[bool],
) -> (usize, bool) {
    let n = max_windows.clamp(1, MAX_FLOAT_WINDOWS);
    let free: Vec<usize> = (0..n)
        .filter(|&i| now_ms >= slots[i].active_until_ms)
        .collect();
    if !free.is_empty() {
        if let Some(&i) = free.iter().find(|&&i| slots[i].ready) {
            return (i, false);
        }
        if let Some(&i) = free.iter().find(|&&i| has_window[i]) {
            return (i, false);
        }
        return (free[0], false);
    }
    let oldest = (0..n)
        .min_by_key(|&i| (slots[i].shown_at_ms, i))
        .unwrap_or(0);
    (oldest, true)
}

/// 分配并占用一个槽位（更新 shown_at_ms / active_until_ms），同时采集其他活跃槽位的矩形。
pub(crate) fn allocate_slot<F: Fn(&str) -> bool>(
    max_windows: usize,
    now_ms: u64,
    duration_secs: u64,
    has_window: F,
) -> AllocatedSlot {
    let n = max_windows.clamp(1, MAX_FLOAT_WINDOWS);
    let labels: Vec<String> = (0..n).map(slot_label).collect();
    let flags: Vec<bool> = labels.iter().map(|label| has_window(label)).collect();
    let mut pool = lock_pool();
    let (index, evicted) = choose_slot_index(&pool.slots, n, now_ms, &flags);
    let active_rects: Vec<FloatRect> = (0..n)
        .filter(|&i| i != index && pool.slots[i].active_until_ms > now_ms)
        .filter_map(|i| pool.slots[i].last_rect)
        .collect();
    let slot = &mut pool.slots[index];
    slot.active_until_ms = now_ms.saturating_add(duration_secs.saturating_mul(1000));
    slot.shown_at_ms = now_ms;
    if evicted {
        slot.pending = None;
    }
    AllocatedSlot {
        index,
        label: labels[index].clone(),
        active_rects,
    }
}

/// 建窗失败时撤销占用。
pub(crate) fn release_slot_claim(index: usize) {
    let mut pool = lock_pool();
    if let Some(slot) = pool.slots.get_mut(index) {
        slot.active_until_ms = 0;
        slot.shown_at_ms = 0;
    }
}

/// 新窗口创建完成：尺寸已由 `inner_size` 定下，握手标记置回 false。
pub(crate) fn on_window_created(index: usize, size: (f64, f64)) {
    let mut pool = lock_pool();
    if let Some(slot) = pool.slots.get_mut(index) {
        slot.ready = false;
        slot.last_size = Some(size);
        slot.pending = None;
    }
}

pub(crate) fn slot_ready(index: usize) -> bool {
    lock_pool().slots.get(index).is_some_and(|slot| slot.ready)
}

pub(crate) fn slot_last_size(index: usize) -> Option<(f64, f64)> {
    lock_pool().slots.get(index).and_then(|slot| slot.last_size)
}

pub(crate) fn set_slot_last_size(index: usize, size: (f64, f64)) {
    let mut pool = lock_pool();
    if let Some(slot) = pool.slots.get_mut(index) {
        slot.last_size = Some(size);
    }
}

pub(crate) fn set_slot_rect(index: usize, rect: FloatRect) {
    let mut pool = lock_pool();
    if let Some(slot) = pool.slots.get_mut(index) {
        slot.last_rect = Some(rect);
    }
}

pub(crate) fn set_slot_pending(index: usize, pending: Option<(FloatShowPayload, u64)>) {
    let mut pool = lock_pool();
    if let Some(slot) = pool.slots.get_mut(index) {
        slot.pending = pending;
    }
}

/// 前端挂载握手：置该槽位 ready，取出其 pending（过期丢弃）；取到载荷时从实际显示时刻重排截止时间。
pub(crate) fn handshake_and_take_pending(index: usize, now_ms: u64) -> Option<FloatShowPayload> {
    let mut pool = lock_pool();
    let slot = pool.slots.get_mut(index)?;
    slot.ready = true;
    let pending = slot
        .pending
        .take()
        .filter(|(_, ts)| now_ms.saturating_sub(*ts) < PENDING_FRESH_MS);
    if let Some((payload, _)) = &pending {
        slot.active_until_ms = now_ms.saturating_add(payload.duration_secs.saturating_mul(1000));
    }
    pending.map(|(payload, _)| payload)
}

/// 为该槽位分配新的兜底隐藏代数（旧任务醒来发现自己代数已变则放弃隐藏）。
pub(crate) fn next_hide_epoch(index: usize) -> u64 {
    let mut pool = lock_pool();
    pool.next_hide_epoch = pool.next_hide_epoch.saturating_add(1);
    let epoch = pool.next_hide_epoch;
    if let Some(slot) = pool.slots.get_mut(index) {
        slot.hide_epoch = epoch;
    }
    epoch
}

pub(crate) fn hide_epoch_matches(index: usize, epoch: u64) -> bool {
    lock_pool()
        .slots
        .get(index)
        .is_some_and(|slot| slot.hide_epoch == epoch)
}

/// 重置所有槽位状态（测试用；next_hide_epoch 不回退）。
#[cfg(test)]
pub(crate) fn reset_all() {
    let mut pool = lock_pool();
    for slot in &mut pool.slots {
        *slot = SlotState::default();
    }
}

#[cfg(test)]
pub(crate) fn snapshot(index: usize) -> Option<SlotState> {
    lock_pool().slots.get(index).cloned()
}

// ── 近期实际弹出的浮窗记录（供下一回合对话注入上下文） ──────────────────

/// 近期实际弹出的浮窗（供下一回合对话注入上下文，避免「浮窗提醒后夜璃认不得」）。
/// 进程级有界队列：最多保留 RECENT_FLOAT_LIMIT 条，查询只看 RECENT_FLOAT_TTL_SECS 内。
#[derive(Clone, Debug)]
pub(crate) struct RecentFloat {
    pub(crate) shown_at_secs: i64,
    pub(crate) time_hhmm: String,
    pub(crate) style: String,
    pub(crate) content: String,
}

pub(crate) const RECENT_FLOAT_LIMIT: usize = 10;
pub(crate) const RECENT_FLOAT_TTL_SECS: i64 = 30 * 60;
static RECENT_SHOWN_FLOATS: LazyLock<Mutex<VecDeque<RecentFloat>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

pub(crate) fn record_shown_float(
    shown_at_secs: i64,
    time_hhmm: String,
    style: &str,
    content: &str,
) {
    let mut queue = RECENT_SHOWN_FLOATS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let cutoff = shown_at_secs.saturating_sub(RECENT_FLOAT_TTL_SECS);
    queue.retain(|f| f.shown_at_secs >= cutoff);
    queue.push_back(RecentFloat {
        shown_at_secs,
        time_hhmm,
        style: style.to_string(),
        content: content.to_string(),
    });
    while queue.len() > RECENT_FLOAT_LIMIT {
        queue.pop_front();
    }
}

/// 最近 `limit` 条 30 分钟内的浮窗记录（按时间正序）。
pub(crate) fn recent_shown_floats(now_secs: i64, limit: usize) -> Vec<RecentFloat> {
    if limit == 0 {
        return Vec::new();
    }
    let queue = RECENT_SHOWN_FLOATS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let cutoff = now_secs.saturating_sub(RECENT_FLOAT_TTL_SECS);
    let mut recent: Vec<RecentFloat> = queue
        .iter()
        .filter(|f| f.shown_at_secs >= cutoff)
        .cloned()
        .collect();
    if recent.len() > limit {
        recent.drain(..recent.len() - limit);
    }
    recent
}

#[cfg(test)]
pub(crate) fn clear_recent_floats() {
    RECENT_SHOWN_FLOATS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}
