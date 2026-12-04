//! L3 Agent 核心层 — 姿态事件（心境 → Live2D 姿态层的数据源，`anima://posture`）
//! 职责: 低频（5s 采样、变化或 15s 心跳才广播，**绝不逐帧**）把 `<world>` 块已有的
//!       心境 valence/arousal、与本地用户的亲密度、精力（1 − 疲劳）打包成一个小载荷，
//!       前端 `src/live2d/posture-map.ts` 据此映射成标准参数的微小偏移。
//! 复用而非重算: 心境 = `AnimaState.mood.current()`；疲劳 = 恒 0（节律模块已下线）；
//!       亲密度 = `world_state::owner_relation_row`（与 `<world>` 同一口径、同一 SQL）。
//! 规则: 后台任务可取消（`anima_running` 在关机路径翻转）；读库走 spawn_blocking、锁短临界区；
//!       任何一次采样失败只跳过本拍，不 panic、不阻塞回合。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};

use crate::anima::commands::AnimaState;
use crate::anima::model::Mood;
use crate::events::{PosturePayload, EVENT_ANIMA_POSTURE};
use crate::session_loop::world_state::owner_relation_row;

/// 采样间隔（秒）：心境是内存 EMA、疲劳/亲密度是单行查询，5s 一拍成本可忽略
pub const POSTURE_TICK_SECS: u64 = 5;
/// 无变化时的心跳间隔（秒）：让后开的窗口（hub / 桌宠）在 ≤15s 内拿到当前姿态
pub const POSTURE_HEARTBEAT_SECS: u64 = 15;
/// 四个量任一变化超过该阈值才算「变化」（载荷已量化到 0.01，阈值取 3 个量化格）
pub const POSTURE_EPSILON: f32 = 0.03;

fn q(x: f32) -> f32 {
    (x * 100.0).round() / 100.0
}

/// 纯函数：原始读数 → 载荷。valence ∈ [-1,1]、其余 ∈ [0,1]，量化到 0.01；
/// 无关系行（尚未互动）亲密度取中性 0.5；NaN 一律按中性处理，不外泄到前端。
pub fn compute_payload(mood: Mood, fatigue: f32, intimacy: Option<f32>) -> PosturePayload {
    let fin = |x: f32, neutral: f32| if x.is_finite() { x } else { neutral };
    PosturePayload {
        valence: q(fin(mood.valence, 0.0).clamp(-1.0, 1.0)),
        arousal: q(fin(mood.arousal, 0.3).clamp(0.0, 1.0)),
        intimacy: q(fin(intimacy.unwrap_or(0.5), 0.5).clamp(0.0, 1.0)),
        energy: q(1.0 - fin(fatigue, 0.0).clamp(0.0, 1.0)),
    }
}

/// 纯函数：是否该广播。首拍必发；变化超阈值即发；否则仅在心跳到期时发。
pub fn should_emit(
    last: Option<&PosturePayload>,
    now: &PosturePayload,
    since_last: Duration,
) -> bool {
    let Some(prev) = last else { return true };
    let moved = (prev.valence - now.valence).abs() >= POSTURE_EPSILON
        || (prev.arousal - now.arousal).abs() >= POSTURE_EPSILON
        || (prev.intimacy - now.intimacy).abs() >= POSTURE_EPSILON
        || (prev.energy - now.energy).abs() >= POSTURE_EPSILON;
    moved || since_last >= Duration::from_secs(POSTURE_HEARTBEAT_SECS)
}

/// 读库部分（在 spawn_blocking 内调用）：`(fatigue, intimacy)`
pub(crate) fn read_vitals(conn: &rusqlite::Connection, _now_secs: i64) -> (f32, Option<f32>) {
    // 疲劳度随节律模块下线（docs/重点anima.md 阶段二）：恒 0.0 ⇒ energy 恒 1.0
    let fatigue = 0.0;
    let intimacy = owner_relation_row(conn).map(|(i, _, _, _)| i);
    (fatigue, intimacy)
}

/// 采一拍：`None` = 本拍无法采样（AnimaState 未就绪 / 读库任务失败）
async fn sample<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<PosturePayload> {
    let anima = app.try_state::<AnimaState>()?;
    let mood = anima.mood.current();
    let conn = anima.conn.clone();
    let (fatigue, intimacy) = tokio::task::spawn_blocking(move || {
        let now = crate::runtime::history::now_secs();
        let guard = conn.lock();
        read_vitals(&guard, now)
    })
    .await
    .ok()?;
    Some(compute_payload(mood, fatigue, intimacy))
}

/// 启动姿态广播循环（随应用常驻；取消只靠 `anima_running` 在关机路径翻转，与
/// spontaneous 同一退出条件）。
pub fn spawn_posture_emitter<R: tauri::Runtime>(
    app: AppHandle<R>,
    anima_running: Arc<AtomicBool>,
) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        let mut last: Option<(PosturePayload, Instant)> = None;
        let mut interval = tokio::time::interval(Duration::from_secs(POSTURE_TICK_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if !anima_running.load(Ordering::Relaxed) {
                break;
            }
            let Some(payload) = sample(&app).await else {
                continue;
            };
            let since = last.as_ref().map(|(_, t)| t.elapsed()).unwrap_or_default();
            if !should_emit(last.as_ref().map(|(p, _)| p), &payload, since) {
                continue;
            }
            match app.emit(EVENT_ANIMA_POSTURE, &payload) {
                Ok(()) => last = Some((payload, Instant::now())),
                Err(e) => tracing::warn!("姿态事件广播失败（下一拍重试）: {e}"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn mood(v: f32, a: f32) -> Mood {
        Mood {
            valence: v,
            arousal: a,
        }
    }

    #[test]
    fn compute_payload_clamps_quantizes_and_inverts_fatigue() {
        let p = compute_payload(mood(0.123456, 0.5678), 0.25, Some(0.8));
        assert_eq!(
            p,
            PosturePayload {
                valence: 0.12,
                arousal: 0.57,
                intimacy: 0.8,
                energy: 0.75
            }
        );
        // 越界一律钳制
        let p = compute_payload(mood(-3.0, 9.0), 7.0, Some(-1.0));
        assert_eq!(
            p,
            PosturePayload {
                valence: -1.0,
                arousal: 1.0,
                intimacy: 0.0,
                energy: 0.0
            }
        );
    }

    #[test]
    fn compute_payload_neutral_when_missing_or_nan() {
        // 尚无关系行 → 中性亲密度 0.5
        assert_eq!(compute_payload(mood(0.0, 0.3), 0.0, None).intimacy, 0.5);
        // NaN 不得外泄（前端写参数前虽有防御，这里是第一道）
        let p = compute_payload(mood(f32::NAN, f32::NAN), f32::NAN, Some(f32::NAN));
        assert_eq!((p.valence, p.intimacy, p.energy), (0.0, 0.5, 1.0));
        assert!(p.arousal.is_finite());
    }

    #[test]
    fn should_emit_first_change_and_heartbeat() {
        let base = compute_payload(mood(0.1, 0.3), 0.2, Some(0.5));
        let zero = Duration::ZERO;
        // 首拍必发
        assert!(should_emit(None, &base, zero));
        // 无变化 + 心跳未到 → 不发（不逐拍刷屏）
        assert!(!should_emit(
            Some(&base),
            &base,
            Duration::from_secs(POSTURE_HEARTBEAT_SECS - 1)
        ));
        // 无变化 + 心跳到期 → 发
        assert!(should_emit(
            Some(&base),
            &base,
            Duration::from_secs(POSTURE_HEARTBEAT_SECS)
        ));
        // 任一量变化超阈值 → 立即发（逐个量验，防只比了其中几个）
        for changed in [
            PosturePayload {
                valence: base.valence + 0.05,
                ..base.clone()
            },
            PosturePayload {
                arousal: base.arousal + 0.05,
                ..base.clone()
            },
            PosturePayload {
                intimacy: base.intimacy + 0.05,
                ..base.clone()
            },
            PosturePayload {
                energy: base.energy - 0.05,
                ..base.clone()
            },
        ] {
            assert!(should_emit(Some(&base), &changed, zero), "{changed:?}");
        }
        // 亚阈值抖动不算变化
        let jitter = PosturePayload {
            valence: base.valence + 0.01,
            ..base.clone()
        };
        assert!(!should_emit(Some(&base), &jitter, zero));
    }

    #[test]
    fn read_vitals_reuses_world_state_relation_row() {
        let conn = Connection::open_in_memory().unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        let now = 1_700_000_000_i64;
        // 无关系行 → intimacy None（compute_payload 再给中性值）
        assert_eq!(read_vitals(&conn, now).1, None);
        // 另一个 IM 渠道先互动（last_interaction 更近）+ 本地 owner：必须读到 owner 而非 IM 行
        let im =
            crate::anima::relations::ensure_relation(&conn, "qq", "someone", "路人", now + 100)
                .unwrap();
        crate::anima::relations::on_interaction(
            &conn,
            &im,
            1.0,
            true,
            now + 100,
            &crate::anima::relations::RelationsConfig::default(),
        )
        .unwrap();
        let me =
            crate::anima::relations::ensure_relation(&conn, "local", "owner", "我", now).unwrap();
        let owner = crate::anima::relations::on_interaction(
            &conn,
            &me,
            0.5,
            true,
            now,
            &crate::anima::relations::RelationsConfig::default(),
        )
        .unwrap();
        let (fatigue, intimacy) = read_vitals(&conn, now);
        assert_eq!(intimacy, Some(owner.intimacy));
        assert!((0.0..=1.0).contains(&fatigue));
    }
}
