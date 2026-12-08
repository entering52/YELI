//! `screen_diff` 回归：dHash 指纹、静止跳过判定、TTL 不续期、切窗 settle 防抖的取消路径。
//! 纯内存像素 + 注入时钟，不依赖真实桌面、provider 或 GDI。

use super::super::*;
use std::cell::Cell;

// ── 夹具 ──────────────────────────────────────────────────────────────────

const W: i32 = 640;
const H: i32 = 360;

fn rgba_from(w: i32, h: i32, f: impl Fn(i32, i32) -> u8) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let g = f(x, y);
            v.extend_from_slice(&[g, g, g, 255]);
        }
    }
    v
}

/// 确定性「窗口布局」：80×45 的色块，相邻块亮度差 37（mod 256），dHash 结构丰富且稳定。
fn layout(x: i32, y: i32) -> u8 {
    (((x / 80) + (y / 45) * 3) * 37 % 256) as u8
}

fn base() -> Vec<u8> {
    rgba_from(W, H, layout)
}

fn fp(rgba: &[u8]) -> ScreenFingerprint {
    ScreenFingerprint::of_rgba(rgba, W, H).expect("指纹")
}

fn screen_snap() -> EnvSnapshot {
    EnvSnapshot {
        fg_app: Some("Code.exe".into()),
        locked: Some(false),
        ..Default::default()
    }
}

fn screen_cache(now: Instant) -> (EnvSnapshotCache, ScreenSummaryTicket) {
    let cache = EnvSnapshotCache::new();
    let context = ScreenContext { hwnd: 10, pid: 20 };
    assert!(cache
        .store_sample_at(
            screen_snap(),
            Some(context),
            cache.screen_generation(),
            now,
            now
        )
        .is_some());
    let ticket = cache.screen_ticket(now).expect("安全采样应能取得票据");
    (cache, ticket)
}

// ── dHash ────────────────────────────────────────────────────────────────

#[test]
fn hamming_distance_counts_differing_bits() {
    assert_eq!(hamming_distance(0, 0), 0);
    assert_eq!(hamming_distance(u64::MAX, 0), 64);
    assert_eq!(hamming_distance(0b1011, 0b0001), 2);
}

#[test]
fn identical_frames_have_zero_distance_and_are_static() {
    let a = fp(&base());
    let b = fp(&base());
    assert_eq!(a, b);
    assert_eq!(hamming_distance(a.hash, b.hash), 0);
    assert!(a.is_static_vs(&b));
    assert_ne!(a.hash, 0, "夹具必须有结构，否则这条测试空转");
}

#[test]
fn small_edits_stay_within_the_static_threshold() {
    // 光标/时钟/角标级的小改动：在 80×45 色块里改一小块 + 几个散点
    let mut img = base();
    for y in 100..106 {
        for x in 200..206 {
            let i = ((y * W + x) * 4) as usize;
            img[i] = img[i].wrapping_add(40);
            img[i + 1] = img[i + 1].wrapping_add(40);
            img[i + 2] = img[i + 2].wrapping_add(40);
        }
    }
    let (a, b) = (fp(&base()), fp(&img));
    let d = hamming_distance(a.hash, b.hash);
    assert!(d <= DHASH_STATIC_MAX_DISTANCE, "微调图距离应很小：{d}");
    assert!(b.is_static_vs(&a));
}

#[test]
fn clearly_different_frames_have_large_distance() {
    let a = fp(&base());
    // 亮度反相：每一对相邻格的大小关系整体翻转
    let inverted = rgba_from(W, H, |x, y| 255 - layout(x, y));
    let b = fp(&inverted);
    let d = hamming_distance(a.hash, b.hash);
    assert!(d > 16, "明显不同的画面距离应很大：{d}");
    assert!(!b.is_static_vs(&a));
    // 换成另一种布局（横向渐变）也不是静止
    let ramp = rgba_from(W, H, |x, _| (x * 255 / W) as u8);
    assert!(!fp(&ramp).is_static_vs(&a));
}

/// dHash 对纯色盲（黑屏/白屏 hash 都是 0）——靠均亮度补上，整屏明暗翻转不得被当成静止。
#[test]
fn flat_black_vs_white_is_not_static_despite_equal_hashes() {
    let black = fp(&rgba_from(W, H, |_, _| 0));
    let white = fp(&rgba_from(W, H, |_, _| 255));
    assert_eq!(black.hash, white.hash);
    assert!(!white.is_static_vs(&black));
    // 近似同亮度的纯色仍算静止
    let grey = fp(&rgba_from(W, H, |_, _| 120));
    let grey2 = fp(&rgba_from(W, H, |_, _| 124));
    assert!(grey2.is_static_vs(&grey));
}

#[test]
fn of_rgba_rejects_bad_input_and_survives_tiny_frames() {
    let img = base();
    assert!(ScreenFingerprint::of_rgba(&img, 0, H).is_none());
    assert!(ScreenFingerprint::of_rgba(&img, W, 0).is_none());
    assert!(ScreenFingerprint::of_rgba(&img, -1, H).is_none());
    assert!(
        ScreenFingerprint::of_rgba(&img[..img.len() - 1], W, H).is_none(),
        "缓冲区不足"
    );
    assert!(
        ScreenFingerprint::of_rgba(&img, i32::MAX, i32::MAX).is_none(),
        "乘法溢出"
    );
    // 比网格还小的画面也不得 panic
    for (w, h) in [(1, 1), (3, 2), (8, 7), (9, 8), (10, 9)] {
        let tiny = rgba_from(w, h, |x, y| ((x * 31 + y * 17) % 256) as u8);
        assert!(ScreenFingerprint::of_rgba(&tiny, w, h).is_some(), "{w}x{h}");
    }
}

// ── 状态：记录、命中静止跳过、不同窗口不复用、TTL 不续期 ─────────────────────

#[test]
fn static_frame_with_live_same_context_summary_is_skipped() {
    let now = Instant::now();
    let (cache, ticket) = screen_cache(now);
    let shot = fp(&base());
    // 尚无摘要：不得跳过
    assert!(!cache.should_skip_static_shot(&ticket, &shot, now));
    cache
        .merge_screen_summary_fp_at(&ticket, "在写代码".into(), Some(shot), now)
        .unwrap();
    // 同上下文 + 同画面 + 摘要仍活 → 跳过
    let later = now + Duration::from_secs(60);
    assert!(cache.should_skip_static_shot(&ticket, &shot, later));
    // 实质变化 → 不跳过
    let changed = fp(&rgba_from(W, H, |x, y| 255 - layout(x, y)));
    assert!(!cache.should_skip_static_shot(&ticket, &changed, later));
    // 跳过是只读判定：摘要原样还在，且未被改写
    assert_eq!(
        cache.snapshot_at(later).unwrap().screen_summary.as_deref(),
        Some("在写代码")
    );
}

#[test]
fn summary_without_fingerprint_never_skips() {
    let now = Instant::now();
    let (cache, ticket) = screen_cache(now);
    cache
        .merge_screen_summary_at(&ticket, "无指纹".into(), now)
        .unwrap();
    assert!(!cache.should_skip_static_shot(&ticket, &fp(&base()), now));
}

#[test]
fn different_window_never_reuses_the_previous_shot() {
    let now = Instant::now();
    let shot = fp(&base());
    // ① 真实换窗：新上下文采样 → 旧摘要与指纹一并作废
    let (cache, old) = screen_cache(now);
    cache
        .merge_screen_summary_fp_at(&old, "旧窗口".into(), Some(shot), now)
        .unwrap();
    for other in [
        ScreenContext { hwnd: 11, pid: 20 },
        ScreenContext { hwnd: 10, pid: 21 },
    ] {
        let generation = cache.screen_generation();
        let _ = cache.store_sample_at(screen_snap(), Some(other), generation, now, now);
        let ticket = cache.screen_ticket(now).expect("新窗口票据");
        assert_eq!(ticket.context, other);
        assert!(
            !cache.should_skip_static_shot(&ticket, &shot, now),
            "{other:?}：同画面也不得复用别的窗口的摘要"
        );
    }
    // ② 防御：即便状态里残留了别的上下文的指纹，也因上下文不等而不跳过
    let (cache, ticket) = screen_cache(now);
    cache
        .merge_screen_summary_fp_at(&ticket, "A".into(), Some(shot), now)
        .unwrap();
    cache
        .snapshot
        .lock()
        .unwrap()
        .last_shot
        .as_mut()
        .unwrap()
        .context = ScreenContext { hwnd: 99, pid: 20 };
    assert!(!cache.should_skip_static_shot(&ticket, &shot, now));
}

#[test]
fn skipping_never_renews_the_summary_ttl() {
    let now = Instant::now();
    let (cache, ticket) = screen_cache(now);
    let shot = fp(&base());
    cache
        .merge_screen_summary_fp_at(&ticket, "旧摘要".into(), Some(shot), now)
        .unwrap();
    // TTL 内反复命中静止跳过——每次都是纯读，不得改 summary_ticket
    for secs in [1, 100, 200, 299] {
        assert!(
            cache.should_skip_static_shot(&ticket, &shot, now + Duration::from_secs(secs)),
            "{secs}s"
        );
    }
    // 恰到 TTL：摘要被清、指纹同灭 → 不再跳过，必须重新调用
    let expiry = now + SCREEN_SUMMARY_TTL;
    assert!(!cache.should_skip_static_shot(&ticket, &shot, expiry));
    assert!(cache.snapshot_at(expiry).unwrap().screen_summary.is_none());
    assert!(cache.snapshot.lock().unwrap().last_shot.is_none());
    // 之后新采样拿到新票据，画面依旧静止，也因没有有效摘要而不跳过
    let generation = cache.screen_generation();
    let _ = cache.store_sample_at(
        screen_snap(),
        Some(ticket.context),
        generation,
        expiry,
        expiry,
    );
    let fresh = cache.screen_ticket(expiry).unwrap();
    assert!(!cache.should_skip_static_shot(&fresh, &shot, expiry));
}

#[test]
fn invalidation_drops_the_fingerprint_together_with_the_summary() {
    let now = Instant::now();
    let (cache, ticket) = screen_cache(now);
    let shot = fp(&base());
    cache
        .merge_screen_summary_fp_at(&ticket, "s".into(), Some(shot), now)
        .unwrap();
    assert!(cache.snapshot.lock().unwrap().last_shot.is_some());
    cache.invalidate_screen();
    assert!(cache.snapshot.lock().unwrap().last_shot.is_none());
    assert!(!cache.should_skip_static_shot(&ticket, &shot, now));
}

#[test]
fn rejected_merge_does_not_record_a_fingerprint() {
    let now = Instant::now();
    let (cache, old) = screen_cache(now);
    cache.invalidate_screen();
    assert!(cache
        .merge_screen_summary_fp_at(&old, "迟到".into(), Some(fp(&base())), now)
        .is_none());
    assert!(cache.snapshot.lock().unwrap().last_shot.is_none());
}

// ── 切窗 settle 防抖 ──────────────────────────────────────────────────────

/// 无干扰：等满 `SCREEN_SETTLE` 才返回，返回的是等满后的授权结论。
#[tokio::test(start_paused = true)]
async fn settle_waits_the_full_debounce_then_rechecks() {
    let (cache, ticket) = screen_cache(Instant::now());
    let t0 = tokio::time::Instant::now();
    let r = while_screen_authorized(
        &cache,
        &ticket,
        || true,
        settle_then_recheck(SCREEN_SETTLE, || true),
    )
    .await;
    assert_eq!(r, Some(true));
    assert_eq!(t0.elapsed(), SCREEN_SETTLE);

    // 等满后授权已失效（过渡期内换了窗）→ 结论为 false，调用方据此不截屏
    let r = while_screen_authorized(
        &cache,
        &ticket,
        || true,
        settle_then_recheck(SCREEN_SETTLE, || false),
    )
    .await;
    assert_eq!(r, Some(false));
}

/// 防抖期间再次切窗/撤权 → 立即取消，不等满、不继续往下截屏。
#[tokio::test(start_paused = true)]
async fn settle_is_cancelled_immediately_by_invalidation() {
    let (cache, ticket) = screen_cache(Instant::now());
    let reached_capture = Cell::new(false);
    let t0 = tokio::time::Instant::now();
    let (result, _) = tokio::join!(
        while_screen_authorized(&cache, &ticket, || true, async {
            settle_then_recheck(SCREEN_SETTLE, || true).await;
            reached_capture.set(true);
        }),
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            cache.invalidate_screen();
        }
    );
    assert_eq!(result, None);
    assert!(!reached_capture.get(), "防抖期间被撤权，不得走到截屏");
    assert_eq!(
        t0.elapsed(),
        Duration::from_millis(500),
        "应在撤权那一刻取消，而不是等满 1.5s"
    );
}

/// 停机（`stop`）同样立即取消防抖。
#[tokio::test(start_paused = true)]
async fn settle_is_cancelled_by_shutdown() {
    let (cache, ticket) = screen_cache(Instant::now());
    cache
        .running
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (result, _) = tokio::join!(
        while_screen_authorized(
            &cache,
            &ticket,
            || true,
            settle_then_recheck(SCREEN_SETTLE, || true)
        ),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cache.stop();
        }
    );
    assert_eq!(result, None);
}

#[test]
fn constants_match_the_agreed_policy() {
    assert_eq!(SCREEN_SETTLE, Duration::from_millis(1500));
    assert_eq!(DHASH_STATIC_MAX_DISTANCE, 4);
}
