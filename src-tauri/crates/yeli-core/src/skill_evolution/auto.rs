// skill_evolution/auto.rs — 进化循环自动运行（2026-11-27）
//
// 此前循环只能在 Agent 空间「历史」页手点 ⇒ 从没跑过（evolution_library.json 不存在）。现在后台每 10 分钟
// 检查一次，四个条件同时满足才跑一轮（就是面板按钮那个 evolution_run_cycle，产出照样只进 staging，
// 采纳仍由主人决定——见 offer.rs）：
// 1. `evolution.auto.enabled`（默认开；ConfigManager 不可用按关）；
// 2. 未消费证据 ≥ MIN_EVIDENCE（不足时循环自己也会拒绝，这里提前判免得白记一次「今天跑过」）；
// 3. 距上一次**自动**尝试 ≥ 24h（时刻落盘在 evolution_auto.json，跨重启；失败也算一次，不重试轰炸）；
// 4. 主人不在用电脑：锁屏，或键鼠空闲 ≥ 5 分钟。感知关闭（拿不到空闲数据）时视为满足——
//    这件事不打扰人，只是占模型配额。
use std::time::Duration;

use tauri::Manager;

use super::EvolutionStore;

pub(crate) const CFG_AUTO_ENABLED: &str = "evolution.auto.enabled";
const FIRST_DELAY: Duration = Duration::from_secs(5 * 60);
const TICK: Duration = Duration::from_secs(10 * 60);
const MIN_GAP_MS: u64 = 24 * 3600 * 1000;
const IDLE_MIN_SECS: u64 = 5 * 60;
const STATE_FILE: &str = "evolution_auto.json";

/// 是否该自动跑一轮（纯函数）。`last_run_ms = 0` = 从没自动跑过。
pub(super) fn due(
    enabled: bool,
    unconsumed: usize,
    last_run_ms: u64,
    now_ms: u64,
    idle_secs: Option<u64>,
    locked: Option<bool>,
) -> bool {
    let gap_ok = last_run_ms == 0 || now_ms.saturating_sub(last_run_ms) >= MIN_GAP_MS;
    let away = locked == Some(true) || idle_secs.is_none_or(|s| s >= IDLE_MIN_SECS);
    enabled && unconsumed >= super::MIN_EVIDENCE && gap_ok && away
}

/// 启动后台检查（`skill_evolution::install` 调一次，随应用常驻）。
pub(super) fn spawn<R: tauri::Runtime>(app: tauri::AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_DELAY).await;
        loop {
            tick(&app).await;
            tokio::time::sleep(TICK).await;
        }
    });
}

async fn tick<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let Some(unconsumed) = app
        .try_state::<EvolutionStore>()
        .map(|s| s.unconsumed_count())
    else {
        return;
    };
    let enabled = app
        .try_state::<crate::config::ConfigManager<R>>()
        .map(|cm| cm.get::<bool>(CFG_AUTO_ENABLED).unwrap_or(true))
        .unwrap_or(false);
    let dir = super::data_dir(app);
    let last = dir.as_deref().map(load_last).unwrap_or(0);
    let (idle, locked) = app
        .try_state::<crate::session_loop::perception::snapshot::EnvSnapshotCache>()
        .and_then(|c| c.snapshot())
        .map(|s| (s.idle_secs, s.locked))
        .unwrap_or((None, None));
    let now = super::now_ms();
    if !due(enabled, unconsumed, last, now, idle, locked) {
        return;
    }
    // 先记再跑：本轮失败（provider 报错等）也要等满 24h，不在每个 tick 重试
    if let Some(d) = &dir {
        save_last(d, now);
    }
    let report = super::evolution_run_cycle(app.clone()).await;
    match &report.error {
        Some(e) => tracing::warn!(target: "SkillEvolution", "自动进化循环未完成：{e}"),
        None => tracing::info!(
            target: "SkillEvolution",
            "自动进化循环完成：{} 条证据 → {} 个提案进入待审",
            report.harvested,
            report.accepted
        ),
    }
}

fn load_last(dir: &std::path::Path) -> u64 {
    match std::fs::read_to_string(dir.join(STATE_FILE)) {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v["lastRunAt"].as_u64())
            .unwrap_or(0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => {
            tracing::warn!(target: "SkillEvolution", "{STATE_FILE} 读不出来 ⇒ 按从没自动跑过处理: {e}");
            0
        }
    }
}

fn save_last(dir: &std::path::Path, now_ms: u64) {
    let text = serde_json::json!({ "lastRunAt": now_ms }).to_string();
    if let Err(e) = std::fs::write(dir.join(STATE_FILE), text) {
        tracing::warn!(target: "SkillEvolution", "{STATE_FILE} 写失败 ⇒ 重启后可能当天再跑一轮: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000_000;

    #[test]
    fn due_requires_all_four_conditions() {
        let ok = |e, n, last, idle, locked| due(e, n, last, NOW, idle, locked);
        assert!(ok(true, 3, 0, Some(600), None), "全满足");
        assert!(!ok(false, 3, 0, Some(600), None), "开关关");
        assert!(!ok(true, 2, 0, Some(600), None), "证据不足");
        assert!(
            !ok(true, 3, NOW - MIN_GAP_MS + 1, Some(600), None),
            "24h 内跑过"
        );
        assert!(ok(true, 3, NOW - MIN_GAP_MS, Some(600), None), "刚满 24h");
        assert!(!ok(true, 3, 0, Some(60), Some(false)), "主人正在用电脑");
        assert!(ok(true, 3, 0, Some(60), Some(true)), "锁屏算不在");
        assert!(ok(true, 3, 0, None, None), "感知关闭视为满足");
    }

    #[test]
    fn last_run_roundtrips_and_missing_file_is_zero() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_last(dir.path()), 0);
        save_last(dir.path(), NOW);
        assert_eq!(load_last(dir.path()), NOW);
    }
}
