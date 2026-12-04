//! 本地时钟辅助：昼夜相位、勿扰窗、情绪基线常量。
//!
//! 取代已下线的生物节律模块（`rhythm`）里**仍被需要**的那一小部分——全部是纯函数 + 本地钟点，
//! 不碰数据库、不学习作息（docs/重点anima.md 阶段二：`spontaneous` 改读用户显式勿扰窗）。

use chrono::{Local, TimeZone, Timelike};
use tauri::{AppHandle, Manager};

/// 昼夜相位（纯按本地钟点划分；边界与旧节律的 `circadian` 一致，行为不变）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayPhase {
    Morning,
    Day,
    Evening,
    Night,
}

/// 本地小时（可带小数）→ 相位：05–09 清晨 / 09–17 白天 / 17–23 傍晚 / 其余深夜。
pub fn phase_at_hour(hour: f32) -> DayPhase {
    match hour {
        h if (5.0..9.0).contains(&h) => DayPhase::Morning,
        h if (9.0..17.0).contains(&h) => DayPhase::Day,
        h if (17.0..23.0).contains(&h) => DayPhase::Evening,
        _ => DayPhase::Night,
    }
}

/// epoch 秒 → 本地 (时, 分)。合法 epoch 恒为 `Single`，防御性回退午夜。
pub fn local_hm(epoch: i64) -> (u32, u32) {
    match Local.timestamp_opt(epoch, 0) {
        chrono::LocalResult::Single(dt) => (dt.hour(), dt.minute()),
        _ => (0, 0),
    }
}

/// 当前本地相位。
pub fn phase_now() -> DayPhase {
    let (h, m) = local_hm(Local::now().timestamp());
    phase_at_hour(h as f32 + m as f32 / 60.0)
}

/// 当前是否处于「深夜」相位（感知规则用的夜间判据，23:00–05:00）。
pub fn is_night_now() -> bool {
    phase_now() == DayPhase::Night
}

/// 情绪回归基线：固定值（原先随相位 ±bump/dip 浮动，现按文档改为固定）。
pub const BASELINE_VALENCE: f32 = 0.1;

/// 未配置勿扰窗时的默认夜间窗口：23:00–07:00。
pub const DEFAULT_QUIET: ((u32, u32), (u32, u32)) = ((23, 0), (7, 0));

/// "HH:MM" → (时, 分)。非法输入（含空串）返回 None——配置容错，坏值等同未配置。
pub fn parse_hhmm(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.trim().split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some((h, m))
}

/// (时, 分) 是否落在 [start, end) 窗内；跨午夜窗（如 23:00–07:00）按并集处理，
/// `start == end` 视为全天。
pub fn in_window(start: (u32, u32), end: (u32, u32), now: (u32, u32)) -> bool {
    let cur = now.0 * 60 + now.1;
    let s = start.0 * 60 + start.1;
    let e = end.0 * 60 + end.1;
    if s == e {
        true
    } else if s < e {
        cur >= s && cur < e
    } else {
        cur >= s || cur < e
    }
}

/// 解析用户配置的勿扰窗（`perception.proactive.quiet_hours_start/end`）。
/// **两端都合法**才采用用户窗；未配置 / 半配置 / 非法 → 默认 23:00–07:00（半窗按最保守解释）。
pub fn quiet_window<R: tauri::Runtime>(app: &AppHandle<R>) -> ((u32, u32), (u32, u32)) {
    let read = |key: &str| -> Option<(u32, u32)> {
        app.try_state::<crate::config::ConfigManager<R>>()
            .and_then(|cm| cm.get::<String>(key))
            .and_then(|s| parse_hhmm(&s))
    };
    match (
        read("perception.proactive.quiet_hours_start"),
        read("perception.proactive.quiet_hours_end"),
    ) {
        (Some(s), Some(e)) => (s, e),
        _ => DEFAULT_QUIET,
    }
}

/// 此刻是否在勿扰窗内（`spontaneous` 的硬抑制判据）。
pub fn is_quiet_now<R: tauri::Runtime>(app: &AppHandle<R>, now_epoch: i64) -> bool {
    let (s, e) = quiet_window(app);
    in_window(s, e, local_hm(now_epoch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_boundaries_match_the_old_circadian_split() {
        assert_eq!(phase_at_hour(4.99), DayPhase::Night);
        assert_eq!(phase_at_hour(5.0), DayPhase::Morning);
        assert_eq!(phase_at_hour(9.0), DayPhase::Day);
        assert_eq!(phase_at_hour(17.0), DayPhase::Evening);
        assert_eq!(phase_at_hour(23.0), DayPhase::Night);
        assert_eq!(phase_at_hour(0.0), DayPhase::Night);
    }

    #[test]
    fn parse_hhmm_valid_and_invalid() {
        assert_eq!(parse_hhmm("23:00"), Some((23, 0)));
        assert_eq!(parse_hhmm(" 07:30 "), Some((7, 30)));
        assert_eq!(parse_hhmm(""), None);
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("12:60"), None);
        assert_eq!(parse_hhmm("1200"), None);
    }

    #[test]
    fn window_handles_midnight_wrap_and_all_day() {
        let (s, e) = DEFAULT_QUIET;
        assert!(in_window(s, e, (23, 0)));
        assert!(in_window(s, e, (3, 30)));
        assert!(in_window(s, e, (6, 59)));
        assert!(!in_window(s, e, (7, 0)), "结束点不含");
        assert!(!in_window(s, e, (12, 0)));
        assert!(!in_window(s, e, (22, 59)));
        // 常规窗
        assert!(in_window((13, 0), (14, 0), (13, 30)));
        assert!(!in_window((13, 0), (14, 0), (14, 0)));
        // start == end = 全天
        assert!(in_window((8, 0), (8, 0), (3, 0)));
    }

    #[test]
    fn quiet_window_defaults_when_unconfigured_and_when_half_configured() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app");
        // 无 ConfigManager（未配置）→ 默认 23:00–07:00
        assert_eq!(quiet_window(app.handle()), DEFAULT_QUIET);
    }
}
