//! L2 授权、新鲜度与异步边界回归；不依赖真实桌面或外部 provider。

use super::*;

fn screen_snap() -> EnvSnapshot {
    EnvSnapshot {
        fg_app: Some("Code.exe".into()),
        locked: Some(false),
        ..Default::default()
    }
}

fn screen_cfg() -> PerceptionConfig {
    PerceptionConfig {
        enabled: true,
        fg_enabled: false,
        title_mode: TitleMode::AppOnly,
        blocklist: vec!["secret".into()],
        proactive: false,
        quiet_hours: true,
        quiet_start: None,
        quiet_end: None,
        mood_link: false,
        screen_enabled: true,
        screen_interval_secs: 300,
        activity_min_session_secs: 60,
        activity_min_switch_secs: 5,
        activity_idle_pause_secs: 120,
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

#[test]
fn store_sample_inherits_and_preserves_summary() {
    let now = Instant::now();
    let (cache, ticket) = screen_cache(now);
    assert!(cache
        .merge_screen_summary_at(&ticket, "在写代码".into(), now)
        .is_some());
    let mut next = screen_snap();
    next.idle_secs = Some(20);
    next.sampled_at = 130;
    assert!(cache
        .store_sample_at(
            next,
            Some(ticket.context),
            cache.screen_generation(),
            now + Duration::from_secs(30),
            now + Duration::from_secs(30),
        )
        .is_none());
    assert_eq!(
        cache
            .snapshot_at(now + Duration::from_secs(30))
            .unwrap()
            .screen_summary
            .as_deref(),
        Some("在写代码")
    );
    assert!(cache
        .store_sample_at(
            screen_snap(),
            None,
            cache.screen_generation(),
            now + Duration::from_secs(60),
            now + Duration::from_secs(60),
        )
        .unwrap()
        .screen_summary
        .is_none());
}

#[test]
fn screen_summary_switching_windows_or_processes_rejects_old_results() {
    let now = Instant::now();
    // 同进程的两窗口，或 HWND 被另一进程复用；两者标题均隐藏且应用名完全相同。
    for context in [
        ScreenContext { hwnd: 11, pid: 20 },
        ScreenContext { hwnd: 10, pid: 21 },
    ] {
        let (cache, old) = screen_cache(now);
        cache
            .merge_screen_summary_at(&old, "旧窗口".into(), now)
            .unwrap();
        assert!(cache
            .store_sample_at(
                screen_snap(),
                Some(context),
                cache.screen_generation(),
                now,
                now
            )
            .unwrap()
            .screen_summary
            .is_none());
        assert!(cache
            .merge_screen_summary_at(&old, "迟到".into(), now)
            .is_none());
        let current = cache.screen_ticket(now).unwrap();
        cache
            .merge_screen_summary_at(&current, "新窗口".into(), now)
            .unwrap();
        // 切回原窗口仍不能接受原代次。
        cache.store_sample_at(
            screen_snap(),
            Some(old.context),
            cache.screen_generation(),
            now,
            now,
        );
        assert!(cache
            .merge_screen_summary_at(&old, "更迟到".into(), now)
            .is_none());
    }
}

#[test]
fn screen_summary_config_events_revoke_even_when_off_on_happens_between_ticks() {
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let now = Instant::now();
    for key in [
        "*",
        "perception",
        "perception.enabled",
        "perception.screen.enabled",
        "perception.foreground_window.blocklist",
    ] {
        let (cache, old) = screen_cache(now);
        let listener = cache.listen_screen_config(app.handle());
        cache
            .merge_screen_summary_at(&old, "旧授权".into(), now)
            .unwrap();
        // 真实监听路径；配置事件只含 key，即使读取配置时已重新打开也必须换代。
        for _ in 0..2 {
            app.emit(EVENT_CONFIG_CHANGED, serde_json::json!({ "key": key }))
                .unwrap();
        }
        assert!(cache.screen_ticket(now).is_none());
        assert!(cache.snapshot_at(now).unwrap().screen_summary.is_none());
        cache.store_sample_at(
            screen_snap(),
            Some(old.context),
            cache.screen_generation(),
            now,
            now,
        );
        assert!(cache
            .merge_screen_summary_at(&old, "撤权前任务".into(), now)
            .is_none());
        let fresh = cache.screen_ticket(now).unwrap();
        cache
            .merge_screen_summary_at(&fresh, "重新授权".into(), now)
            .unwrap();
        drop(listener);
        app.emit(EVENT_CONFIG_CHANGED, serde_json::json!({ "key": key }))
            .unwrap();
        assert!(
            cache.screen_ticket_current(&fresh, now),
            "worker 退出须注销监听"
        );
    }
    assert!(!screen_config_changed(r#"{"key":"audio.volume"}"#));
    assert!(screen_config_changed("{}"));
}

#[test]
fn screen_summary_stale_sample_cannot_restore_revoked_authorization() {
    let now = Instant::now();
    let (cache, old) = screen_cache(now);
    let generation_before_sampling = cache.screen_generation();
    cache.invalidate_screen();
    cache.store_sample_at(
        screen_snap(),
        Some(old.context),
        generation_before_sampling,
        now,
        now,
    );
    assert!(cache.screen_ticket(now).is_none());
    assert!(cache
        .merge_screen_summary_at(&old, "迟到".into(), now)
        .is_none());
}

#[test]
fn screen_summary_event_generation_preserves_worker_wake_reasons() {
    use win_events::flags::*;
    let now = Instant::now();
    for flag in [FOREGROUND, NAME, DESTROY, MINIMIZE, SESSION, POWER, SUSPEND] {
        let (cache, old) = screen_cache(now);
        cache
            .merge_screen_summary_at(&old, "旧观察".into(), now)
            .unwrap();
        cache.snapshot.lock().unwrap().observe_wake(flag);
        assert!(cache.screen_ticket(now).is_none());
        assert_eq!(cache.take_wake_flags(), flag);
        assert_eq!(cache.take_wake_flags(), 0);
        // 最后 HWND 未变也须换代（覆盖 A→B→A、锁→解锁及标题事件）。
        cache.store_sample_at(
            screen_snap(),
            Some(old.context),
            cache.screen_generation(),
            now,
            now,
        );
        assert!(cache
            .merge_screen_summary_at(&old, "迟到".into(), now)
            .is_none());
    }
    let (cache, ticket) = screen_cache(now);
    cache.snapshot.lock().unwrap().observe_wake(HEARTBEAT);
    assert!(cache.screen_ticket_current(&ticket, now));
}

#[test]
fn screen_summary_snapshot_safety_denies_inheritance_and_merge() {
    let now = Instant::now();
    for unsafe_snap in [
        EnvSnapshot {
            locked: Some(true),
            ..screen_snap()
        },
        EnvSnapshot {
            locked: None,
            ..screen_snap()
        },
        EnvSnapshot {
            fg_sensitive: true,
            ..screen_snap()
        },
        EnvSnapshot {
            blocked: true,
            ..screen_snap()
        },
    ] {
        let (cache, old) = screen_cache(now);
        cache
            .merge_screen_summary_at(&old, "旧观察".into(), now)
            .unwrap();
        let stored = cache
            .store_sample_at(
                unsafe_snap,
                Some(old.context),
                cache.screen_generation(),
                now,
                now,
            )
            .unwrap();
        assert!(stored.screen_summary.is_none());
        assert!(cache.screen_ticket(now).is_none());
        assert!(cache
            .merge_screen_summary_at(&old, "迟到".into(), now)
            .is_none());
    }
}

#[test]
fn screen_summary_live_gate_checks_switches_privacy_lock_and_all_blockers() {
    use crate::session_loop::perception::types::Blocker;
    let mut cfg = screen_cfg();
    let basics = ForegroundBasics {
        app: Some("Code.exe".into()),
        hwnd: 10,
        pid: 20,
        fullscreen_ratio: 0.0,
    };
    let hard = blockers::HardState::default();
    let context =
        authorized_screen_context(&cfg, &basics, Some("safe"), Some(false), hard).unwrap();
    // L1 关、标题默认隐藏不影响 L2 独立授权，但不可绕过敏感检查。
    let mut denied = Vec::new();
    for title in [Some("a SECRET document"), None] {
        denied.push(authorized_screen_context(
            &cfg,
            &basics,
            title,
            Some(false),
            hard,
        ));
    }
    for locked in [Some(true), None] {
        denied.push(authorized_screen_context(
            &cfg,
            &basics,
            Some("safe"),
            locked,
            hard,
        ));
    }
    denied.push(authorized_screen_context(
        &cfg,
        &basics,
        Some("safe"),
        Some(false),
        blockers::HardState {
            not_present: true,
            ..hard
        },
    ));
    for blocker in Blocker::ALL {
        denied.push(authorized_screen_context(
            &cfg,
            &basics,
            Some("safe"),
            Some(false),
            blockers::HardState {
                blockers: Blockers::NONE.with(blocker),
                ..hard
            },
        ));
    }
    cfg.enabled = false;
    denied.push(authorized_screen_context(
        &cfg,
        &basics,
        Some("safe"),
        Some(false),
        hard,
    ));
    cfg.enabled = true;
    cfg.screen_enabled = false;
    denied.push(authorized_screen_context(
        &cfg,
        &basics,
        Some("safe"),
        Some(false),
        hard,
    ));
    cfg.screen_enabled = true;
    cfg.blocklist = vec!["code.exe".into()];
    denied.push(authorized_screen_context(
        &cfg,
        &basics,
        Some("safe"),
        Some(false),
        hard,
    ));
    let now = Instant::now();
    for denied_context in denied {
        assert!(denied_context.is_none());
        let (cache, ticket) = screen_cache(now);
        assert!(cache.validate_screen_context(&ticket, Some(context), now));
        assert!(!cache.validate_screen_context(&ticket, denied_context, now));
        assert!(cache
            .merge_screen_summary_at(&ticket, "迟到".into(), now)
            .is_none());
    }
}

#[test]
fn screen_summary_ttl_expires_on_read_inheritance_and_late_completion() {
    let now = Instant::now();
    let (cache, old) = screen_cache(now);
    let before_expiry = now + SCREEN_SUMMARY_TTL - Duration::from_nanos(1);
    cache
        .merge_screen_summary_at(&old, "很慢的响应".into(), before_expiry)
        .unwrap();
    cache.store_sample_at(
        screen_snap(),
        Some(old.context),
        cache.screen_generation(),
        before_expiry,
        before_expiry,
    );
    assert!(cache
        .snapshot_at(before_expiry)
        .unwrap()
        .screen_summary
        .is_some());
    let expiry = now + SCREEN_SUMMARY_TTL;
    assert!(
        cache.snapshot_at(expiry).unwrap().screen_summary.is_none(),
        "读缓存即清除，回写不续期"
    );
    // 读取时已清理也不能吞掉 worker 下一轮的清除广播。
    assert!(cache
        .store_sample_at(
            screen_snap(),
            Some(old.context),
            cache.screen_generation(),
            expiry,
            expiry,
        )
        .is_some());
    assert!(cache
        .merge_screen_summary_at(&old, "超过 TTL".into(), expiry)
        .is_none());
    let fresh = cache.screen_ticket(expiry).unwrap();
    cache
        .merge_screen_summary_at(&fresh, "新采样".into(), expiry)
        .unwrap();

    let (cache, old) = screen_cache(now);
    cache
        .merge_screen_summary_at(&old, "不能永续继承".into(), now)
        .unwrap();
    assert!(cache
        .store_sample_at(
            screen_snap(),
            Some(old.context),
            cache.screen_generation(),
            expiry,
            expiry,
        )
        .unwrap()
        .screen_summary
        .is_none());
    assert!(
        !old.fresh_at(now - Duration::from_secs(1)),
        "逆序时间 fail-closed"
    );
}

#[test]
fn screen_summary_slow_sample_uses_write_time_for_ttl() {
    let now = Instant::now();
    let (cache, ticket) = screen_cache(now);
    cache
        .merge_screen_summary_at(&ticket, "旧摘要".into(), now)
        .unwrap();
    let expiry = now + SCREEN_SUMMARY_TTL;
    // 样本在 TTL 前取得，但 worker 到 TTL 时才从 DB/活动处理中返回。
    let stored = cache
        .store_sample_at(
            screen_snap(),
            Some(ticket.context),
            cache.screen_generation(),
            expiry - Duration::from_secs(1),
            expiry,
        )
        .unwrap();
    assert!(stored.screen_summary.is_none());
    assert!(cache.screen_ticket(expiry).is_some(), "新样本本身仍新鲜");

    let (cache, ticket) = screen_cache(now);
    cache.store_sample_at(
        screen_snap(),
        Some(ticket.context),
        cache.screen_generation(),
        now,
        expiry,
    );
    assert!(
        cache.screen_ticket(expiry).is_none(),
        "采样本身过期也不能重新授权"
    );
}

#[test]
fn screen_summary_read_rechecks_identity_without_pump_events() {
    let now = Instant::now();
    for live in [
        None,
        Some(ScreenContext { hwnd: 11, pid: 20 }),
        Some(ScreenContext { hwnd: 10, pid: 21 }),
    ] {
        let (cache, ticket) = screen_cache(now);
        cache
            .merge_screen_summary_at(&ticket, "旧窗口".into(), now)
            .unwrap();
        assert!(cache
            .snapshot_with_context(now, || live)
            .unwrap()
            .screen_summary
            .is_none());
        assert!(!cache.screen_ticket_current(&ticket, now));
        assert!(cache
            .merge_screen_summary_at(&ticket, "迟到".into(), now)
            .is_none());
    }
    let (cache, ticket) = screen_cache(now);
    cache
        .merge_screen_summary_at(&ticket, "同窗".into(), now)
        .unwrap();
    assert!(cache
        .snapshot_with_context(now, || Some(ticket.context))
        .unwrap()
        .screen_summary
        .is_some());
}

#[test]
fn screen_summary_read_cannot_relabel_a_cloned_summary_after_switch() {
    let now = Instant::now();
    let (cache, old) = screen_cache(now);
    cache
        .merge_screen_summary_at(&old, "A".into(), now)
        .unwrap();
    let other = ScreenContext { hwnd: 11, pid: 20 };
    let read = cache
        .snapshot_with_context(now, || {
            cache.store_sample_at(
                screen_snap(),
                Some(other),
                cache.screen_generation(),
                now,
                now,
            );
            let fresh = cache.screen_ticket(now).unwrap();
            cache
                .merge_screen_summary_at(&fresh, "B".into(), now)
                .unwrap();
            Some(other)
        })
        .unwrap();
    assert!(
        read.screen_summary.is_none(),
        "不能用当前 B 的身份给克隆的 A 放行"
    );
    assert_eq!(
        cache.snapshot_at(now).unwrap().screen_summary.as_deref(),
        Some("B")
    );
}

#[tokio::test]
async fn screen_summary_rechecks_each_async_resume_before_retry_or_egress() {
    use std::cell::Cell;
    use std::task::{Context, Poll, Waker};
    // None 模拟新观测为锁屏/敏感/blocked；另一身份模拟未投递泵事件的切窗。
    for changed in [None, Some(ScreenContext { hwnd: 11, pid: 20 })] {
        let (cache, ticket) = screen_cache(Instant::now());
        let live = Cell::new(Some(ticket.context));
        let sends = Cell::new(0);
        let inflight = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let guard = ScreenSummaryFlightGuard(inflight.clone());
        let work = async {
            let _guard = guard;
            std::future::poll_fn(|_| {
                sends.set(sends.get() + 1);
                if sends.get() == 1 {
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
            .await;
        };
        let checked = while_screen_authorized(
            &cache,
            &ticket,
            || cache.validate_screen_context(&ticket, live.get(), Instant::now()),
            work,
        );
        tokio::pin!(checked);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(std::future::Future::poll(checked.as_mut(), &mut cx).is_pending());
        live.set(changed);
        assert_eq!(
            std::future::Future::poll(checked.as_mut(), &mut cx),
            Poll::Ready(None)
        );
        assert_eq!(sends.get(), 1, "恢复后的 provider 重试不得获得第二次 poll");
        assert!(
            !inflight.load(std::sync::atomic::Ordering::Relaxed),
            "取消须释放在飞标记"
        );
        assert!(cache
            .merge_screen_summary_at(&ticket, "旧响应".into(), Instant::now())
            .is_none());
    }
}

#[tokio::test]
async fn screen_summary_config_off_on_cancels_pending_future_and_releases_flight() {
    use std::task::{Context, Poll, Waker};
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let (cache, old) = screen_cache(Instant::now());
    let _listener = cache.listen_screen_config(app.handle());
    let inflight = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let guard = ScreenSummaryFlightGuard(inflight.clone());
    let work = async {
        let _guard = guard;
        std::future::pending::<()>().await;
    };
    let checked = while_screen_authorized(&cache, &old, || true, work);
    tokio::pin!(checked);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(std::future::Future::poll(checked.as_mut(), &mut cx).is_pending());
    for value in [false, true] {
        app.emit(
            EVENT_CONFIG_CHANGED,
            serde_json::json!({ "key": "perception.screen.enabled", "value": value }),
        )
        .unwrap();
    }
    let now = Instant::now();
    cache.store_sample_at(
        screen_snap(),
        Some(old.context),
        cache.screen_generation(),
        now,
        now,
    );
    assert_eq!(
        std::future::Future::poll(checked.as_mut(), &mut cx),
        Poll::Ready(None)
    );
    assert!(!inflight.load(std::sync::atomic::Ordering::Relaxed));
    assert!(cache
        .merge_screen_summary_at(&old, "关闭前的任务".into(), now)
        .is_none());
    let fresh = cache.screen_ticket(now).unwrap();
    assert!(cache
        .merge_screen_summary_at(&fresh, "新任务".into(), now)
        .is_some());
}

#[tokio::test]
async fn screen_summary_revoked_or_expired_before_first_poll_never_runs_work() {
    use std::cell::Cell;
    for expired in [false, true] {
        let now = Instant::now();
        let sampled = if expired {
            now - SCREEN_SUMMARY_TTL
        } else {
            now
        };
        let (cache, ticket) = screen_cache(sampled);
        if !expired {
            cache.invalidate_screen();
        }
        let ran = Cell::new(false);
        let result = while_screen_authorized(&cache, &ticket, || true, async {
            ran.set(true);
        })
        .await;
        assert_eq!(result, None);
        assert!(!ran.get(), "注册通知前已撤权也必须拒绝，不能只靠 Notify");
    }
}

#[tokio::test]
async fn screen_summary_authorized_future_completes_and_merges() {
    let (cache, ticket) = screen_cache(Instant::now());
    let result = while_screen_authorized(&cache, &ticket, || true, async { "新摘要" }).await;
    assert_eq!(result, Some("新摘要"));
    assert!(cache
        .merge_screen_summary_at(&ticket, result.unwrap().into(), Instant::now())
        .is_some());
}

#[tokio::test]
async fn screen_summary_stop_cancels_pending_work() {
    use std::task::{Context, Poll, Waker};
    let (cache, ticket) = screen_cache(Instant::now());
    let checked = while_screen_authorized(&cache, &ticket, || true, std::future::pending::<()>());
    tokio::pin!(checked);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(std::future::Future::poll(checked.as_mut(), &mut cx).is_pending());
    cache.stop();
    assert_eq!(
        std::future::Future::poll(checked.as_mut(), &mut cx),
        Poll::Ready(None)
    );
    assert!(cache.snapshot_at(Instant::now()).is_none());
}

#[tokio::test]
async fn screen_summary_missing_config_exits_before_capture_or_provider() {
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let (cache, ticket) = screen_cache(Instant::now());
    cache
        .running
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        run_screen_summary(app.handle(), &cache, &ticket)
            .await
            .unwrap(),
        None
    );
    assert!(cache.screen_ticket(Instant::now()).is_none());
}
