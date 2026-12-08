// L3 Agent 核心层 — 关怀多通道投递（gate 之后的扇出，不是第二个出口）
//
// 职责：把「门已放行的一条主动内容」按**通道决策值**扇出到 浮窗 / 轻气泡 / Live2D 动作 / TTS。
//       通道集合来自配置 `perception.care.channels`（枚举字符串数组），**不是 LLM 自由文本**：
//       `CareChannel::parse` 只认白名单，未知项丢弃，空集回落 `[bubble]`（与改造前行为一致）。
//
// 铁律（不变量 I-2 / I-3 保持）：
//   - **每个通道各自过一次 `gate::evaluate`**（`route_channels`）；被门拒绝的通道没有任何旁路。
//     扇出函数 `deliver_channels` 只对 `route_channels` 的返回值动手——类型上拿不到未放行的通道。
//   - 本模块不新增 `Purpose`、不读 HARD_BLOCK、不接受任何 LLM 产出类型：输入只有
//     `GateInput`（客观状态）与待投递文本。内容文本来自调用方，决不参与放行判断。
//   - 通道不改变门的严格度：关怀路径所有通道统一用调用方给的 `GateInput`（ProactiveBubble 语义）。
//
// 规则：R12（无 unwrap）、R73（文件头注释）

use tauri::{Emitter, Manager};

use crate::ai_chat::tools::live2d_act::{normalize_emotion, BodyActPayload};
use crate::ai_chat::tools::speak;
use crate::events::EVENT_BODY_ACT;
use crate::session_loop::perception::blockers;
use crate::session_loop::perception::care_runner::care_emotion_for_rule;
use crate::session_loop::perception::gate::{self, GateInput, GateVerdict, Purpose};
use crate::session_loop::perception::snapshot::EnvSnapshotCache;
use crate::session_loop::perception::ui_cooldown::show_float_cooled;

/// 配置键：通道集合（字符串数组）
pub const CHANNELS_KEY: &str = "perception.care.channels";
/// 默认关怀情绪（决策值，不取自 LLM 文本）。必须是 8 个 canonical 情绪之一——前端
/// `applyEmotionToModel` 只认 canonical（非法值归一成 null → 无表情无动作 → 通道静默失效），
/// `show_float` 对非法 `emotion` 直接报错（整条关怀丢失）。
/// 选 `happy`：主动关怀统一温柔。此前 Act 固定 `sad`、浮窗固定 `happy`，同一条关怀会出现
/// 「Live2D 悲伤 + 浮窗表情包开心」的分裂；现在 Act / Float / Bubble 共用
/// [`resolve_care_emotion`] 解出的**同一个值**，不再各自硬编码。
pub const DEFAULT_CARE_EMOTION: &str = "happy";

/// 本轮关怀的统一情绪：调用方给的语境情绪经 `normalize_emotion` 归一（别名 → canonical），
/// 缺省或不认识 → [`DEFAULT_CARE_EMOTION`]。扇出入口只调一次，保证各通道载荷逐字一致。
pub(crate) fn resolve_care_emotion(raw: Option<&str>) -> &'static str {
    raw.and_then(normalize_emotion)
        .unwrap_or(DEFAULT_CARE_EMOTION)
}

/// 投递通道。写成枚举而非字符串：决策值只能是这四个之一。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum CareChannel {
    /// 浮窗（conversation 样式，较大）
    Float,
    /// 轻气泡（notice 样式；改造前唯一通道）
    Bubble,
    /// Live2D 动作（emit `agent://body-act`，kind=emotion）
    Act,
    /// 语音（emit `agent://body-act`，kind=speak：与 `speak` 工具同一条前端朗读路径，仅 hub 窗口出声）
    Tts,
}

/// 默认通道 = 改造前的行为（只弹轻气泡）
pub const DEFAULT_CHANNELS: &[CareChannel] = &[CareChannel::Bubble];

impl CareChannel {
    pub const fn as_str(self) -> &'static str {
        match self {
            CareChannel::Float => "float",
            CareChannel::Bubble => "bubble",
            CareChannel::Act => "act",
            CareChannel::Tts => "tts",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "float" => Some(CareChannel::Float),
            "bubble" => Some(CareChannel::Bubble),
            "act" => Some(CareChannel::Act),
            "tts" => Some(CareChannel::Tts),
            _ => None,
        }
    }
}

/// 白名单解析：未知项丢弃、去重保序；结果为空 → 默认通道。
/// **float 与 bubble 二选一**：二者都走 `show_float` 落在同一个浮窗上，同时出现只会互相覆盖并
/// 触发 5s 限流；同时出现时只保留先出现的那个并记日志（老配置可能同时勾过两者）。
pub fn parse_channels(raw: &[String]) -> Vec<CareChannel> {
    let mut out: Vec<CareChannel> = Vec::new();
    for s in raw {
        if let Some(c) = CareChannel::parse(s) {
            if out.contains(&c) {
                continue;
            }
            let rival = match c {
                CareChannel::Float => Some(CareChannel::Bubble),
                CareChannel::Bubble => Some(CareChannel::Float),
                _ => None,
            };
            if rival.is_some_and(|r| out.contains(&r)) {
                tracing::warn!(
                    "perception.care.channels 同时含 float 与 bubble（二选一）：保留先出现的，丢弃 {}",
                    c.as_str()
                );
                continue;
            }
            out.push(c);
        }
    }
    if out.is_empty() {
        DEFAULT_CHANNELS.to_vec()
    } else {
        out
    }
}

/// 每个通道各过一次门；只返回放行的通道（保序）。**唯一的放行判定点**。
pub fn route_channels(channels: &[CareChannel], input: &GateInput) -> Vec<CareChannel> {
    channels
        .iter()
        .copied()
        .filter(|_| matches!(gate::evaluate(input), GateVerdict::Allow))
        .collect()
}

fn body_act(kind: &'static str, emotion: Option<&str>, text: Option<String>) -> BodyActPayload {
    BodyActPayload {
        kind,
        group: None,
        index: None,
        name: None,
        emotion: emotion.map(str::to_string),
        text,
    }
}

/// Act 通道的载荷（决策值，不含任何 LLM 文本；`emotion` 必须已经过 `resolve_care_emotion`）
fn act_payload(emotion: &str) -> BodyActPayload {
    body_act("emotion", Some(emotion), None)
}

/// Tts 通道的载荷：与 `speak` 工具同一事件、同一 `kind=speak`，前端 `useBodyAct` 只在 hub 窗口朗读。
/// 超长文本按 `speak` 工具同一上限截断（朗读不是长文本通道）。
fn tts_payload(content: &str) -> BodyActPayload {
    let text: String = content.chars().take(speak::TEXT_MAX_CHARS).collect();
    body_act("speak", None, Some(text))
}

/// 浮窗参数：`emotion` 必须已经过 `resolve_care_emotion`（show_float 据此挑猫娘表情配图，
/// 不走它的 neutral/happy 轮换默认值——轮换会让同一类关怀时而面无表情）。
fn float_args(content: &str, style: &str, emotion: &str) -> String {
    serde_json::json!({ "content": content, "style": style, "emotion": emotion }).to_string()
}

/// 规则引擎轻气泡（`RuleHit::float_notice`）的 `show_float` 参数：情绪由规则 id 经
/// `care_emotion_for_rule` → [`resolve_care_emotion`] 归一，与关怀 LLM 链同一张表、同一个回落值。
pub(crate) fn rule_notice_args(rule_id: &str, content: &str) -> String {
    float_args(
        content,
        "notice",
        resolve_care_emotion(care_emotion_for_rule(rule_id)),
    )
}

/// 弹规则引擎的轻气泡（`dispatch_hit` 的唯一弹窗调用）：带跨通道全局冷却，返回是否真的弹出。
pub(crate) async fn show_rule_notice<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    rule_id: &str,
    content: &str,
) -> bool {
    show_float_cooled(app, &rule_notice_args(rule_id, content)).await
}

/// 扇出：先 `route_channels`，再逐个放行通道投递。返回**实际投递**的通道
/// （Tts 在语音关闭 `tts.enabled=false` 时被静默跳过，不在返回值里）。
///
/// `emotion`：本轮关怀的语境情绪（`None` → [`DEFAULT_CARE_EMOTION`]；别名经 `normalize_emotion`
/// 归一，不认识的值同样回落）。**只解析一次**，Float / Bubble 的 show_float 参数与 Act 的
/// body-act 载荷用同一个 canonical 值。
pub async fn deliver_channels<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    channels: &[CareChannel],
    input: &GateInput,
    content: &str,
    emotion: Option<&str>,
) -> Vec<CareChannel> {
    let emotion = resolve_care_emotion(emotion);
    let allowed = route_channels(channels, input);
    let mut delivered = Vec::with_capacity(allowed.len());
    for ch in allowed {
        match ch {
            // 浮窗 / 气泡的「已送达」以 show_float 实际返回 shown 为准：被门或 5s·3 次限流拦下
            // （`Ok("blocked…")`）或跨通道 180s 全局冷却拦下的，不得计入返回值。
            CareChannel::Float => {
                if !show_float_cooled(app, &float_args(content, "conversation", emotion)).await {
                    continue;
                }
            }
            CareChannel::Bubble => {
                if !show_float_cooled(app, &float_args(content, "notice", emotion)).await {
                    continue;
                }
            }
            CareChannel::Act => {
                if let Err(e) = app.emit(EVENT_BODY_ACT, act_payload(emotion)) {
                    tracing::warn!("body-act(emotion) 事件发送失败：{e}");
                }
            }
            CareChannel::Tts => {
                if !speak::tts_enabled(app) {
                    continue;
                }
                if let Err(e) = app.emit(EVENT_BODY_ACT, tts_payload(content)) {
                    tracing::warn!("body-act(speak) 事件发送失败：{e}");
                }
            }
        }
        delivered.push(ch);
    }
    delivered
}

/// 读配置的通道集合并扇出（配置缺失/非法 → 默认通道）。`emotion` 语义见 [`deliver_channels`]。
pub async fn deliver<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    input: &GateInput,
    content: &str,
    emotion: Option<&str>,
) -> Vec<CareChannel> {
    let raw = app
        .try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<Vec<String>>(CHANNELS_KEY))
        .unwrap_or_else(|| vec!["bubble".to_string()]);
    deliver_channels(app, &parse_channels(&raw), input, content, emotion).await
}

/// 为「没有关怀事件上下文」的调用方（自发想念）现取客观状态组 `GateInput`。
/// 勿扰/冷却/日限由调用方自己的调度负责，这里按 `FloatWindow` 语义置不适用；
/// 硬否决与无人在屏仍由门判定（`detect_live` + 快照）。
pub fn live_gate_input<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    purpose: Purpose,
) -> GateInput {
    let hard = blockers::detect_live();
    let snap = app
        .try_state::<EnvSnapshotCache>()
        .and_then(|c| c.snapshot());
    GateInput {
        purpose,
        now: chrono::Utc::now().timestamp(),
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_loop::perception::types::{Blocker, Blockers, ContextKind};
    use std::sync::{Arc, Mutex};
    use tauri::Listener;

    fn open_input() -> GateInput {
        GateInput {
            purpose: Purpose::ProactiveBubble,
            now: 1_000_000,
            fail_closed: false,
            channel_enabled: true,
            context_kind: ContextKind::Idle,
            blockers: Blockers::NONE,
            user_chatting: false,
            quiet_hours: false,
            quiet_hours_exempt: false,
            last_delivery_at: None,
            cooldown_secs: 600,
            delivered_today: 0,
            daily_limit: 8,
            delivered_today_total: 0,
            global_daily_limit: 8,
        }
    }

    const ALL: [CareChannel; 4] = [
        CareChannel::Float,
        CareChannel::Bubble,
        CareChannel::Act,
        CareChannel::Tts,
    ];

    #[test]
    fn parse_whitelist_dedup_and_default() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_channels(&s(&["act", "TTS", "act", "rm -rf"])),
            vec![CareChannel::Act, CareChannel::Tts]
        );
        assert_eq!(parse_channels(&s(&["bogus"])), DEFAULT_CHANNELS.to_vec());
        assert_eq!(parse_channels(&[]), DEFAULT_CHANNELS.to_vec());
    }

    /// float 与 bubble 二选一：同时出现只保留先出现的；与 act/tts 的组合不受影响。
    #[test]
    fn parse_float_and_bubble_are_mutually_exclusive_first_wins() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_channels(&s(&["float", "bubble"])),
            vec![CareChannel::Float]
        );
        assert_eq!(
            parse_channels(&s(&["bubble", "float"])),
            vec![CareChannel::Bubble]
        );
        assert_eq!(
            parse_channels(&s(&["act", "bubble", "tts", "float"])),
            vec![CareChannel::Act, CareChannel::Bubble, CareChannel::Tts]
        );
        assert_eq!(
            parse_channels(&s(&["float", "float", "bubble"])),
            vec![CareChannel::Float]
        );
    }

    #[test]
    fn route_allows_every_channel_when_gate_open() {
        assert_eq!(route_channels(&ALL, &open_input()), ALL.to_vec());
    }

    /// 负向：门拒绝的输入（每个硬否决 / fail-closed / 关闭 / 会话中 / 勿扰）下，没有任何通道放行。
    #[test]
    fn blocked_input_routes_to_no_channel() {
        for b in Blocker::ALL {
            let i = GateInput {
                blockers: Blockers::NONE.with(b),
                ..open_input()
            };
            assert!(route_channels(&ALL, &i).is_empty(), "{b:?}");
        }
        for i in [
            GateInput {
                fail_closed: true,
                ..open_input()
            },
            GateInput {
                channel_enabled: false,
                ..open_input()
            },
            GateInput {
                user_chatting: true,
                ..open_input()
            },
            GateInput {
                quiet_hours: true,
                ..open_input()
            },
            GateInput {
                context_kind: ContextKind::Locked,
                ..open_input()
            },
        ] {
            assert!(route_channels(&ALL, &i).is_empty());
        }
    }

    type Events = Arc<Mutex<Vec<serde_json::Value>>>;

    fn collect(app: &tauri::AppHandle<tauri::test::MockRuntime>, ev: &str) -> Events {
        let got: Events = Arc::default();
        let g = got.clone();
        app.listen(ev, move |e| {
            if let Ok(v) = serde_json::from_str(e.payload()) {
                g.lock().unwrap().push(v);
            }
        });
        got
    }

    async fn settle() {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    /// 带真实 ConfigManager 的 mock app（读 `tts.enabled` / `perception.care.channels` 需要它）
    fn config_app() -> tauri::App<tauri::test::MockRuntime> {
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle();
        handle.manage(crate::config::ConfigManager::from_app(handle).expect("ConfigManager"));
        app
    }

    /// 负向端到端：被门拦下时 Act/Tts 事件一个都不发（即使语音已开启）。
    #[tokio::test]
    async fn blocked_input_emits_nothing() {
        let _store_lock = crate::config::test_store_lock();
        let app = config_app();
        let handle = app.handle().clone();
        let cm = handle.state::<crate::config::ConfigManager<tauri::test::MockRuntime>>();
        cm.set("tts.enabled", true).unwrap();
        let events = collect(&handle, EVENT_BODY_ACT);
        let blocked = GateInput {
            blockers: Blockers::NONE.with(Blocker::Fullscreen),
            ..open_input()
        };
        let got = deliver_channels(
            &handle,
            &[CareChannel::Act, CareChannel::Tts],
            &blocked,
            "hi",
            None,
        )
        .await;
        settle().await;
        assert!(got.is_empty());
        assert!(
            events.lock().unwrap().is_empty(),
            "门拒绝后不得有任何 body-act: {:?}",
            events.lock().unwrap()
        );
    }

    /// Act 通道的线格式必须是前端 `useBodyAct` 认的 `{kind:"emotion", emotion:<canonical>}`；
    /// 旧形态 `{action, emotion:"worried"}` 前端会判成 unknown kind 而静默不动。
    #[tokio::test]
    async fn act_emits_body_act_emotion_in_frontend_shape() {
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        let events = collect(&handle, EVENT_BODY_ACT);
        let got = deliver_channels(&handle, &[CareChannel::Act], &open_input(), "hi", None).await;
        settle().await;
        assert_eq!(got, vec![CareChannel::Act]);
        let evs = events.lock().unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(
            evs[0],
            serde_json::json!({"kind": "emotion", "emotion": DEFAULT_CARE_EMOTION})
        );
    }

    /// 默认关怀情绪必须是 8 个 canonical 之一（与 `src/live2d/emotion.ts` 同源；"worried" 之类
    /// 非 canonical 值会被前端 normalizeEmotion 归成 null ⇒ 通道静默失效）；解析函数对别名归一、
    /// 对缺省/不认识的值回落默认。
    #[test]
    fn default_care_emotion_is_canonical_and_resolution_falls_back() {
        use crate::ai_chat::tools::live2d_act::CANONICAL_EMOTIONS;
        assert!(
            CANONICAL_EMOTIONS.contains(&DEFAULT_CARE_EMOTION),
            "{DEFAULT_CARE_EMOTION} 不在 canonical 集合 {CANONICAL_EMOTIONS:?}"
        );
        assert_eq!(
            normalize_emotion(DEFAULT_CARE_EMOTION),
            Some(DEFAULT_CARE_EMOTION),
            "必须是归一化不动点，而不是靠别名表凑上的"
        );
        let ts = include_str!("../../../../../../src/live2d/emotion.ts");
        assert!(
            ts.contains(&format!("'{DEFAULT_CARE_EMOTION}',")),
            "emotion.ts 的 CANONICAL_EMOTIONS 里没有 {DEFAULT_CARE_EMOTION}"
        );
        assert_eq!(
            act_payload(DEFAULT_CARE_EMOTION).emotion.as_deref(),
            Some("happy")
        );

        // 解析：缺省 / 不认识 / 空串 → 默认；canonical 与别名 → canonical
        assert_eq!(resolve_care_emotion(None), DEFAULT_CARE_EMOTION);
        assert_eq!(resolve_care_emotion(Some("")), DEFAULT_CARE_EMOTION);
        assert_eq!(
            resolve_care_emotion(Some("worried")),
            DEFAULT_CARE_EMOTION,
            "反例：worried 不是 canonical，也不在别名表里 → 回落"
        );
        for e in CANONICAL_EMOTIONS {
            assert_eq!(resolve_care_emotion(Some(e)), e);
        }
        assert_eq!(resolve_care_emotion(Some(" SLEEPY ")), "sleepy");
        assert_eq!(resolve_care_emotion(Some("害羞")), "shy");
    }

    /// Tts 通道走 A 的前端朗读路径：同一事件 `agent://body-act`、`kind=speak`；
    /// `tts.enabled=false`（以及缺 ConfigManager）时不投递，且返回值里不含 Tts。
    #[tokio::test]
    async fn tts_goes_through_body_act_speak_and_respects_tts_enabled() {
        let _store_lock = crate::config::test_store_lock();
        let app = config_app();
        let handle = app.handle().clone();
        let cm = handle.state::<crate::config::ConfigManager<tauri::test::MockRuntime>>();
        let events = collect(&handle, EVENT_BODY_ACT);

        cm.set("tts.enabled", false).unwrap();
        let got = deliver_channels(&handle, &[CareChannel::Tts], &open_input(), "hi", None).await;
        settle().await;
        assert!(got.is_empty(), "语音关闭时 Tts 不算已投递");
        assert!(
            events.lock().unwrap().is_empty(),
            "语音关闭时不得下发朗读事件"
        );

        cm.set("tts.enabled", true).unwrap();
        let got = deliver_channels(
            &handle,
            &[CareChannel::Tts],
            &open_input(),
            "该休息一下了",
            None,
        )
        .await;
        settle().await;
        assert_eq!(got, vec![CareChannel::Tts]);
        let evs = events.lock().unwrap();
        assert_eq!(
            evs.as_slice(),
            &[serde_json::json!({"kind": "speak", "text": "该休息一下了"})]
        );
    }

    #[tokio::test]
    async fn tts_without_config_manager_is_muted_and_long_text_is_clipped() {
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        let events = collect(&handle, EVENT_BODY_ACT);
        let got = deliver_channels(&handle, &[CareChannel::Tts], &open_input(), "hi", None).await;
        settle().await;
        assert!(
            got.is_empty() && events.lock().unwrap().is_empty(),
            "缺 ConfigManager 按静音处理"
        );

        let long = "字".repeat(speak::TEXT_MAX_CHARS + 50);
        let p = serde_json::to_value(tts_payload(&long)).unwrap();
        assert_eq!(p["kind"], "speak");
        assert_eq!(
            p["text"].as_str().unwrap().chars().count(),
            speak::TEXT_MAX_CHARS
        );
    }

    /// `deliver` 从配置读通道集合；缺省回落 bubble（与前端/契约脚本抄的 `["bubble"]` 同值）。
    #[tokio::test]
    async fn deliver_reads_configured_channels() {
        let _store_lock = crate::config::test_store_lock();
        let app = config_app();
        let handle = app.handle().clone();
        let cm = handle.state::<crate::config::ConfigManager<tauri::test::MockRuntime>>();
        cm.set("tts.enabled", true).unwrap();
        cm.set(CHANNELS_KEY, vec!["act", "tts"]).unwrap();
        let got = deliver(&handle, &open_input(), "hi", None).await;
        assert_eq!(got, vec![CareChannel::Act, CareChannel::Tts]);
        assert_eq!(DEFAULT_CHANNELS, &[CareChannel::Bubble]);
    }

    /// 关怀浮窗（conversation / notice）都带规范情绪值：非法值会被 show_float 拒绝，整条关怀就丢了。
    #[test]
    fn float_args_carry_the_resolved_emotion() {
        for emotion in crate::ai_chat::tools::live2d_act::CANONICAL_EMOTIONS {
            for style in ["conversation", "notice"] {
                let v: serde_json::Value =
                    serde_json::from_str(&float_args("记得喝水", style, emotion)).unwrap();
                assert_eq!(v["style"], style);
                assert_eq!(v["content"], "记得喝水");
                assert_eq!(v["emotion"], emotion);
            }
        }
    }

    /// 同一轮扇出中，Act 的 body-act 情绪与浮窗配图表情的情绪完全一致，且均为 canonical：
    /// Float / Bubble × 缺省 / canonical / 别名 / 不认识的值（后两类回落或归一）。
    /// 浮窗侧经 `float://show` 的 `image` 反查内置表情目录的 emotion（show_float 按显式 emotion 选图）。
    #[tokio::test]
    async fn act_and_float_fan_out_with_one_identical_canonical_emotion() {
        use crate::ai_chat::tools::live2d_act::CANONICAL_EMOTIONS;
        use crate::ai_chat::tools::{float_window::reset_rate_limit_for_test, sticker};
        use crate::events::EVENT_FLOAT_SHOW;
        let _store_lock = crate::config::test_store_lock();
        let _live = blockers::pin_detect_live(blockers::HardState::default);
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        let acts = collect(&handle, EVENT_BODY_ACT);
        let floats = collect(&handle, EVENT_FLOAT_SHOW);

        let cases: [(Option<&str>, &str); 6] = [
            (None, "happy"),
            (Some("sleepy"), "sleepy"),
            (Some("sad"), "sad"),
            (Some("害羞"), "shy"),
            (Some("worried"), "happy"),
            (Some(""), "happy"),
        ];
        for ch in [CareChannel::Float, CareChannel::Bubble] {
            for (raw, want) in cases {
                reset_rate_limit_for_test();
                crate::session_loop::perception::ui_cooldown::reset_for_test(&handle);
                acts.lock().unwrap().clear();
                floats.lock().unwrap().clear();
                let got = deliver_channels(
                    &handle,
                    &[CareChannel::Act, ch],
                    &open_input(),
                    "记得喝水",
                    raw,
                )
                .await;
                settle().await;
                assert_eq!(got, vec![CareChannel::Act, ch], "{ch:?}/{raw:?}");

                let acts = acts.lock().unwrap();
                assert_eq!(acts.len(), 1, "{ch:?}/{raw:?}: {acts:?}");
                let act_emotion = acts[0]["emotion"].as_str().expect("act 带 emotion");

                let floats = floats.lock().unwrap();
                assert_eq!(floats.len(), 1, "{ch:?}/{raw:?}: {floats:?}");
                let image = floats[0]["image"].as_str().expect("浮窗应带表情配图");
                let file = image.strip_prefix("/stickers/").expect("内置表情路径");
                let float_emotion = sticker::catalog()
                    .iter()
                    .find(|s| s.file == file)
                    .map(|s| s.emotion.as_str())
                    .expect("配图应在内置目录里");

                assert_eq!(
                    act_emotion, float_emotion,
                    "{ch:?}/{raw:?}: Act 与浮窗情绪分裂"
                );
                assert_eq!(act_emotion, want, "{ch:?}/{raw:?}");
                assert!(CANONICAL_EMOTIONS.contains(&act_emotion));
            }
        }
        reset_rate_limit_for_test();
    }

    /// 规则轻气泡的 show_float 参数带规范情绪：规则 id → `care_emotion_for_rule` → 归一（缺省 happy）。
    #[test]
    fn rule_notice_args_carry_the_canonical_emotion() {
        for (rule, want) in [
            ("focus_streak", "happy"),
            ("late_night", "sleepy"),
            ("未知规则", "happy"),
        ] {
            let v: serde_json::Value =
                serde_json::from_str(&rule_notice_args(rule, "提醒")).unwrap();
            assert_eq!(v["style"], "notice", "{rule}");
            assert_eq!(v["content"], "提醒", "{rule}");
            assert_eq!(v["emotion"], want, "{rule}");
        }
    }

    /// 跨通道 180s 全局冷却：规则轻气泡与关怀 Float/Bubble 共用同一个名额。
    /// ① 规则气泡先弹 → 同窗内关怀气泡/浮窗被拦下、不计入已送达，而 Act 不受影响；
    /// ② 冷却过期后放行（过期语义由 `ui_cooldown` 的单元测试精确验证，这里用重置模拟）；
    /// ③ 没真弹出（被 5s 限流拦下）的尝试不消耗名额。
    #[tokio::test]
    async fn proactive_popups_share_one_cross_channel_cooldown() {
        use crate::ai_chat::tools::float_window::{
            reset_rate_limit_for_test, show_float_tool_best_effort,
        };
        use crate::events::EVENT_FLOAT_SHOW;
        let _store_lock = crate::config::test_store_lock();
        let _live = blockers::pin_detect_live(blockers::HardState::default);
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        let floats = collect(&handle, EVENT_FLOAT_SHOW);
        let acts = collect(&handle, EVENT_BODY_ACT);

        // ① 规则轻气泡先弹，占名额
        reset_rate_limit_for_test();
        assert!(show_rule_notice(&handle, "focus_streak", "连续专注了 45 分钟").await);
        // 排除 5s 限流干扰：下面被拦下的只能是 180s 冷却
        reset_rate_limit_for_test();
        for ch in [CareChannel::Bubble, CareChannel::Float] {
            let got = deliver_channels(
                &handle,
                &[CareChannel::Act, ch],
                &open_input(),
                "记得喝水",
                None,
            )
            .await;
            assert_eq!(
                got,
                vec![CareChannel::Act],
                "{ch:?} 冷却内不得弹、不得计入已送达，Act 照常"
            );
        }
        assert!(
            !show_rule_notice(&handle, "late_night", "该休息了").await,
            "规则气泡也在同一冷却内"
        );
        settle().await;
        assert_eq!(floats.lock().unwrap().len(), 1, "只有第一次真的弹出");
        assert_eq!(acts.lock().unwrap().len(), 2, "Act 不受冷却影响");

        // ② 冷却过期 → 放行
        crate::session_loop::perception::ui_cooldown::reset_for_test(&handle);
        reset_rate_limit_for_test();
        let got = deliver_channels(
            &handle,
            &[CareChannel::Bubble],
            &open_input(),
            "记得喝水",
            None,
        )
        .await;
        assert_eq!(got, vec![CareChannel::Bubble]);

        // ③ 没真弹出的尝试不吃名额：先用非冷却路径占满 5s 限流，再弹规则气泡
        crate::session_loop::perception::ui_cooldown::reset_for_test(&handle);
        reset_rate_limit_for_test();
        assert!(
            show_float_tool_best_effort(&handle, &rule_notice_args("focus_streak", "占位")).await
        );
        assert!(
            !show_rule_notice(&handle, "focus_streak", "被限流").await,
            "5s 限流内弹不出来"
        );
        reset_rate_limit_for_test();
        assert!(
            show_rule_notice(&handle, "focus_streak", "限流解除后").await,
            "上一次没弹出，名额必须已回滚"
        );
        reset_rate_limit_for_test();
    }
}
