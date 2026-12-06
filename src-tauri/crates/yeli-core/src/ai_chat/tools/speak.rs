// speak Agent Tool — 让夜璃「开口说话」（TTS 朗读一段文本）
// 架构：LLM（text + 可选 emotion）→ Rust（参数校验 + 静音/开关检查 + 沉浸态硬否决 + 防洪）
//       → 全局事件 `agent://body-act`（kind=speak）→ 前端 useBodyAct → useTTS.speakSentence
//       → `tts_synthesize`（tts.rs / sherpa.rs，音频与口型音量均在前端播放链路完成）。
// 约束（与 show_float 同构）：
//   - 沉浸态（全屏游戏/演示/会议/影音全屏）一律 blocked：门 `perception::gate::evaluate`
//     是唯一出口，判据在 `perception::blockers`，本文件不自带；LLM 无权覆盖。
//   - 静音：`tts.enabled=false`（设置页语音开关）即视为静音，直接 blocked，不下发事件。
//   - 防洪：最小间隔 3s，60s 内最多 5 次（与 float_window 的 5s/3 次是各自独立水位）。
//   - 事件 fire-and-forget：返回 queued 只代表已下发，不代表已出声。

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use tauri::{Emitter, Manager};

use super::live2d_act::{normalize_emotion, BodyActPayload, CANONICAL_EMOTIONS};
use crate::ai_chat::types::{DangerLevel, ToolDefinition};
use crate::events::EVENT_BODY_ACT;
use crate::session_loop::perception::blockers;
use crate::session_loop::perception::gate::{self, GateInput, GateVerdict, Purpose};
use crate::session_loop::perception::snapshot::EnvSnapshotCache;

const MIN_GAP_MS: u64 = 3_000;
const RATE_WINDOW_MS: u64 = 60_000;
const MAX_PER_WINDOW: usize = 5;
/// 单次朗读文本上限（字符）：超长朗读既打扰又占 TTS 队列
pub(crate) const TEXT_MAX_CHARS: usize = 300;

pub(super) const META: super::ToolMeta = super::ToolMeta {
    name: "speak",
    danger: DangerLevel::Safe,
    concurrent: false,
    report_safe: false,
    minimal: false,
    builtin: true,
    timeout_secs: super::TOOL_TIMEOUT_FAST_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

static SPEAK_HISTORY: LazyLock<Mutex<VecDeque<u64>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

/// 纯函数防洪检查：通过则记录本次并返回 Ok
fn flood_check(hist: &mut VecDeque<u64>, now_ms: u64) -> Result<(), String> {
    while let Some(&oldest) = hist.front() {
        if now_ms.saturating_sub(oldest) > RATE_WINDOW_MS {
            hist.pop_front();
        } else {
            break;
        }
    }
    if let Some(&last) = hist.back() {
        if now_ms.saturating_sub(last) < MIN_GAP_MS {
            return Err(format!("距上次朗读不足 {}s", MIN_GAP_MS / 1000));
        }
    }
    if hist.len() >= MAX_PER_WINDOW {
        return Err(format!(
            "最近 {}s 内已朗读 {} 次（上限 {}）",
            RATE_WINDOW_MS / 1000,
            hist.len(),
            MAX_PER_WINDOW
        ));
    }
    hist.push_back(now_ms);
    Ok(())
}

/// 解析后的朗读请求
#[derive(Debug, PartialEq)]
pub(crate) struct SpeakReq {
    pub text: String,
    pub emotion: Option<&'static str>,
}

pub(crate) fn parse_args(args: &str) -> Result<SpeakReq, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
    let text = v
        .get("text")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("text 必须为非空字符串")?;
    if text.chars().count() > TEXT_MAX_CHARS {
        return Err(format!(
            "text 过长（上限 {TEXT_MAX_CHARS} 字符），请拆短或改在对话里直接说"
        ));
    }
    let emotion = match v.get("emotion") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(e)) if e.trim().is_empty() => None,
        Some(serde_json::Value::String(e)) => Some(normalize_emotion(e).ok_or_else(|| {
            format!(
                "emotion 无法识别：{e}。合法值：{}",
                CANONICAL_EMOTIONS.join("/")
            )
        })?),
        Some(_) => return Err("emotion 必须为字符串".into()),
    };
    Ok(SpeakReq {
        text: text.to_string(),
        emotion,
    })
}

pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "speak".into(),
        description: "让夜璃用语音朗读一段话（本地 TTS，带口型）。仅在确实适合出声时使用（如用户明确要求读出来、语音互动场景）；语音开关关闭（静音）、全屏/会议等沉浸状态、或调用过于频繁时会被拒绝并返回 blocked 及原因，此时请改为文字回复，不要重试。朗读不是文字回复的替代，文字回复照常给出。text 为要朗读的内容（≤300 字，口语化）；emotion 可选，8 个标准情绪之一，用于朗读时的表情；返回 queued 仅表示已排入朗读队列".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "text":{"type":"string","description":"要朗读的文本（≤300 字）"},
            "emotion":{"type":"string","enum":CANONICAL_EMOTIONS,"description":"朗读时的情绪（可选）"}
        },"required":["text"]}),
        output_schema: None,
        danger_level: DangerLevel::Safe,
    }
}

/// 语音开关（`tts.enabled`）：缺 ConfigManager（或键缺失）按关闭处理，宁可不出声。
/// `speak` 工具与关怀 Tts 通道共用这一个判定点。
pub(crate) fn tts_enabled<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    app.try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<bool>("tts.enabled"))
        .unwrap_or(false)
}

pub(crate) async fn execute_speak_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let req = parse_args(args)?;

    // 静音 / 语音开关
    if !tts_enabled(app) {
        return Ok(
            "blocked: 语音已关闭（静音）。请改为文字回复，或提示用户在 设置 → 语音 中开启。".into(),
        );
    }

    // 沉浸态硬否决：与 show_float 同一扇门（朗读同样是「往用户感官里放东西」）
    let now = chrono::Utc::now().timestamp();
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let hard = blockers::detect_live();
    let snap = app
        .try_state::<EnvSnapshotCache>()
        .and_then(|c| c.snapshot());
    let gate_input = GateInput {
        purpose: Purpose::FloatWindow,
        now,
        fail_closed: false,
        channel_enabled: true,
        context_kind: blockers::viewer_context(snap.as_ref(), hard.not_present),
        blockers: hard.blockers,
        user_chatting: false,
        quiet_hours: false,
        quiet_hours_exempt: false,
        last_delivery_at: None,
        cooldown_secs: 0,
        delivered_today: 0,
        daily_limit: u32::MAX,
        delivered_today_total: 0,
        global_daily_limit: u32::MAX,
    };
    if let GateVerdict::Deny(reason) = gate::evaluate(&gate_input) {
        return Ok(format!(
            "blocked: 检测到沉浸状态或用户不在场（{}），为避免打扰已禁止朗读。请改为文字回复。",
            reason.detail()
        ));
    }

    {
        let mut hist = SPEAK_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(r) = flood_check(&mut hist, now_ms) {
            return Ok(format!(
                "blocked: 触发频率限制（{r}）。请合并为一次朗读或稍后再试。"
            ));
        }
    }

    let payload = BodyActPayload {
        kind: "speak",
        group: None,
        index: None,
        name: None,
        emotion: req.emotion.map(str::to_string),
        text: Some(req.text),
    };
    app.emit(EVENT_BODY_ACT, payload)
        .map_err(|e| format!("事件下发失败: {e}"))?;
    Ok("queued: 已排入朗读队列（是否出声取决于前端 TTS 引擎状态）".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flood_gap_and_window_cap() {
        let mut h = VecDeque::new();
        assert!(flood_check(&mut h, 1000).is_ok());
        assert!(flood_check(&mut h, 2000).is_err()); // <3s
        for t in [5000, 9000, 13000, 17000] {
            assert!(flood_check(&mut h, t).is_ok(), "t={t}");
        }
        assert!(flood_check(&mut h, 21000).is_err()); // 窗口内已 5 次
        assert!(flood_check(&mut h, 62000).is_ok()); // 滑出窗口
    }

    #[test]
    fn parse_ok_and_emotion_normalized() {
        assert_eq!(
            parse_args(r#"{"text":" 你好 ","emotion":"开心"}"#),
            Ok(SpeakReq {
                text: "你好".into(),
                emotion: Some("happy")
            })
        );
        assert_eq!(
            parse_args(r#"{"text":"hi"}"#),
            Ok(SpeakReq {
                text: "hi".into(),
                emotion: None
            })
        );
        assert_eq!(
            parse_args(r#"{"text":"hi","emotion":""}"#).unwrap().emotion,
            None
        );
    }

    #[test]
    fn parse_negatives() {
        let long = format!(r#"{{"text":"{}"}}"#, "字".repeat(TEXT_MAX_CHARS + 1));
        let bad: Vec<(String, &str)> = vec![
            ("oops".into(), "参数解析失败"),
            ("{}".into(), "text"),
            (r#"{"text":"   "}"#.into(), "text"),
            (r#"{"text":5}"#.into(), "text"),
            (long, "过长"),
            (r#"{"text":"hi","emotion":"ecstatic"}"#.into(), "neutral"),
            (r#"{"text":"hi","emotion":3}"#.into(), "emotion"),
        ];
        for (input, needle) in bad {
            let err = parse_args(&input).expect_err(&input);
            assert!(err.contains(needle), "{input} -> {err}");
        }
        // 恰好上限不拒
        let edge = format!(r#"{{"text":"{}"}}"#, "字".repeat(TEXT_MAX_CHARS));
        assert!(parse_args(&edge).is_ok());
    }

    #[test]
    fn schema_shape() {
        let d = tool_definition();
        assert_eq!(d.name, "speak");
        assert_eq!(d.danger_level, DangerLevel::Safe);
        assert_eq!(d.input_schema["required"], serde_json::json!(["text"]));
        assert_eq!(
            d.input_schema["properties"]["emotion"]["enum"],
            serde_json::json!(CANONICAL_EMOTIONS)
        );
    }

    /// mock app 无 ConfigManager → 按静音处理：不得 panic、不得下发事件
    #[tokio::test]
    async fn muted_without_config_is_blocked() {
        let app = tauri::test::mock_app();
        let out = execute_speak_tool(app.handle(), r#"{"text":"hi"}"#)
            .await
            .unwrap();
        assert!(out.starts_with("blocked"), "{out}");
        // 参数错误仍优先报错
        assert!(execute_speak_tool(app.handle(), "{}").await.is_err());
    }
}
