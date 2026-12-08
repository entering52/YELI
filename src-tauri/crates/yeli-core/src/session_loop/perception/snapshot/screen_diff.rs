//! L2 画面差分：内存 RGBA → 64 位 dHash（+ 均亮度）→ 判定「画面基本静止」。
//!
//! 为什么要有它：L2 到点后不管画面变没变都会 PNG 编码 + admit + 调 VLM。静态画面（用户在读
//! 长文、看视频暂停、离开前的锁屏前一刻）每个周期都白花一次 VLM 额度。本模块在**编码之前**用
//! 内存像素做一个几十微秒级的指纹比较：画面没变、缓存里的同上下文摘要还活着，就整条跳过。
//!
//! 约束：
//! - 纯 Rust、零新依赖；只算 9×8 灰度网格，不保存任何像素、指纹只在内存（64 位哈希 + 1 字节均值）。
//! - **不续期**：跳过只是「这次不再调 VLM」，既不改 `summary_ticket` 也不改 300s 的来源采样 TTL；
//!   摘要过期后（`expire_summary` 清掉它与指纹）下一次一定重新调。
//! - 指纹随**摘要成功回写**一起落（`merge_screen_summary_fp_at`），回写被拒则不落；
//!   静止比较的基准是「上次真正摘要时的画面」，跳过不更新它（否则每次 ≤4 位的漂移会累积成大变化）。
//! - dHash 对纯色/低对比画面不敏感（黑屏与白屏的 hash 都是 0），所以额外比较均亮度。

use super::*;

/// 切窗 settle 防抖：真正截屏前先静候这么久，让过渡动画/窗口重绘稳定，避免截到半帧。
/// 等待发生在 `while_screen_authorized` 内：期间再次切窗/撤权/停机会立即取消整个任务。
pub(super) const SCREEN_SETTLE: Duration = Duration::from_millis(1500);

/// 汉明距离 ≤ 该值视为「画面基本静止」（64 位里至多 4 位不同）。
pub(super) const DHASH_STATIC_MAX_DISTANCE: u32 = 4;

/// 均亮度（0..=255）差 ≤ 该值才算静止（≈3%）：补 dHash 对整屏明暗翻转的盲区。
pub(super) const MEAN_LUMA_STATIC_MAX_DELTA: u8 = 8;

const GRID_W: usize = 9;
const GRID_H: usize = 8;
/// 每个网格单元每轴最多采样点数：封顶像素读取量（4K 屏也只读 ~72×32×32 个像素）。
const MAX_SAMPLES_PER_CELL_AXIS: usize = 32;

/// 一帧画面的指纹。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScreenFingerprint {
    pub(super) hash: u64,
    pub(super) mean: u8,
}

/// L2 一次成功产出：摘要文本 + 产出它的那一帧的指纹（回写时一并落入 `SnapshotState`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct L2Summary {
    pub(super) text: String,
    pub(super) shot: ScreenFingerprint,
}

/// 上次成功回写摘要时的（上下文, 画面指纹）。
#[derive(Clone, Copy, Debug)]
pub(super) struct SummarizedShot {
    pub(super) context: ScreenContext,
    pub(super) fp: ScreenFingerprint,
}

pub(super) fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// 整数亮度（Rec.601 近似：0.30R + 0.59G + 0.11B）。
fn luma(r: u8, g: u8, b: u8) -> u32 {
    (77 * r as u32 + 150 * g as u32 + 29 * b as u32) >> 8
}

impl ScreenFingerprint {
    /// RGBA（行优先、4 字节/像素）→ 指纹。尺寸为 0 / 缓冲区不足 / 乘法溢出 → None。
    pub(super) fn of_rgba(rgba: &[u8], width: i32, height: i32) -> Option<Self> {
        let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
        if w == 0 || h == 0 || rgba.len() < w.checked_mul(h)?.checked_mul(4)? {
            return None;
        }
        let mut grid = [[0u8; GRID_W]; GRID_H];
        let mut total = 0u32;
        for (gy, row) in grid.iter_mut().enumerate() {
            let y0 = gy * h / GRID_H;
            let y1 = ((gy + 1) * h / GRID_H).max(y0 + 1).min(h);
            let step_y = ((y1 - y0) / MAX_SAMPLES_PER_CELL_AXIS).max(1);
            for (gx, cell) in row.iter_mut().enumerate() {
                let x0 = gx * w / GRID_W;
                let x1 = ((gx + 1) * w / GRID_W).max(x0 + 1).min(w);
                let step_x = ((x1 - x0) / MAX_SAMPLES_PER_CELL_AXIS).max(1);
                let (mut sum, mut n) = (0u64, 0u64);
                for y in (y0..y1).step_by(step_y) {
                    for x in (x0..x1).step_by(step_x) {
                        let i = (y * w + x) * 4;
                        sum += luma(rgba[i], rgba[i + 1], rgba[i + 2]) as u64;
                        n += 1;
                    }
                }
                *cell = (sum / n.max(1)) as u8;
                total += *cell as u32;
            }
        }
        // 相邻像素亮度比较：每行 9 格得 8 位，共 64 位
        let mut hash = 0u64;
        for row in &grid {
            for x in 0..GRID_W - 1 {
                hash = (hash << 1) | u64::from(row[x] > row[x + 1]);
            }
        }
        Some(Self {
            hash,
            mean: (total / (GRID_W * GRID_H) as u32) as u8,
        })
    }

    /// 与上次摘要时的画面相比是否「基本静止」。
    pub(super) fn is_static_vs(&self, prev: &Self) -> bool {
        hamming_distance(self.hash, prev.hash) <= DHASH_STATIC_MAX_DISTANCE
            && self.mean.abs_diff(prev.mean) <= MEAN_LUMA_STATIC_MAX_DELTA
    }
}

impl SnapshotState {
    /// 静止跳过判定（纯状态，调用方已在锁内做过 `observe_wake` + `expire_summary`）。
    /// 全部成立才跳：同一 `(hwnd, pid)` 上下文 ∧ 代次一致 ∧ 缓存里仍有同上下文且**未过期**的摘要
    /// ∧ 画面相对「上次摘要时」基本静止。任何一条不成立都走完整 VLM 流程。
    pub(super) fn can_skip_static(
        &self,
        ticket: &ScreenSummaryTicket,
        fp: &ScreenFingerprint,
        now: Instant,
    ) -> bool {
        let Some(last) = self.last_shot else {
            return false;
        };
        last.context == ticket.context
            && self.context == Some(ticket.context)
            && self.generation == ticket.generation
            && self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.screen_summary.is_some())
            && self
                .summary_ticket
                .is_some_and(|t| t.context == ticket.context && t.fresh_at(now))
            && fp.is_static_vs(&last.fp)
    }
}

#[cfg(test)]
#[path = "screen_diff_tests.rs"]
mod tests;

impl EnvSnapshotCache {
    /// 本帧能否跳过（编码 / admit / VLM 全省）。只读：**不续期**摘要与 TTL。
    pub(super) fn should_skip_static_shot(
        &self,
        ticket: &ScreenSummaryTicket,
        fp: &ScreenFingerprint,
        now: Instant,
    ) -> bool {
        let mut state = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        state.observe_wake(self.pump_ctrl.take_flags());
        state.expire_summary(now);
        state.can_skip_static(ticket, fp, now)
    }
}
