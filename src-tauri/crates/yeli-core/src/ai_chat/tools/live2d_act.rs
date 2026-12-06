// live2d_act Agent Tool — LLM 主动驱动 Live2D 身体表达（动作 / 表情 / 情绪 / 能力回读）
// 架构：LLM（选 action + 目标）→ Rust（参数校验 + 情绪词表归一化）→ 全局事件 `agent://body-act`
//       → 前端 `useBodyAct`（挂在 useEmotionExpression.init 内，hub / deskpet 两窗口一致）
//       → Live2DManager（playSpecificMotion / setExpressionPreset / applyEmotionToModel）。
// 约束：
//   - 后端不持有模型：动作/表情清单只存在于前端 manager，故 `list` 经既有
//     `motion://request-current` ↔ `motion://reply-current` 往返读回（HubView 应答），
//     超时则只回静态的 8 个 canonical 情绪并注明——绝不编造动作名。
//   - 事件 fire-and-forget：返回值只表示「已下发」，不代表模型已落地（前端可能无模型 / 被高优先级动作压制）。
//   - 原始参数控制（action=parameter，2026-10-14 实现）：{id, value∈[-1,1] 归一化, duration_ms≤10000}，
//     Rust 只做格式钳制 + 静态拒绝（头发/胸部物理参数），**是否存在/是否被占用由前端按当前模型判定**——
//     经与 list 同一条 request-current ↔ reply-current 往返取回前端的 parameters / blocked 清单
//     （前端 PoseLayer.getCatalog，判据单一事实源 src/live2d/param-policy.ts），被拒时把原因原样回给模型；
//     通过则以 `ParamActPayload` 下发同一个 body-act 事件（kind=parameter），前端缓入缓出叠加、到时自动释放。
//   - 情绪词表：与 `src/live2d/emotion.ts` 的 8 个 canonical 值同源（改一处必须改另一处，测试锁定）。

use serde_json::Value;
use std::time::Duration;
use tauri::{Emitter, Listener};

use crate::ai_chat::types::{DangerLevel, ToolDefinition};
use crate::events::{EVENT_BODY_ACT, EVENT_REPLY_CURRENT_MOTIONS, EVENT_REQUEST_CURRENT_MOTIONS};

/// R3.5.2 封闭情绪枚举（镜像 `src/live2d/emotion.ts::CANONICAL_EMOTIONS`）
pub const CANONICAL_EMOTIONS: [&str; 8] = [
    "neutral",
    "happy",
    "sad",
    "angry",
    "surprised",
    "shy",
    "thinking",
    "sleepy",
];

/// `list` 等前端应答的上限（超时则退化为静态清单）
const LIST_REPLY_TIMEOUT_MS: u64 = 1500;
/// 动作 / 表情名长度上限（防 LLM 灌入超长串进事件）
const NAME_MAX_CHARS: usize = 64;

pub(super) const META: super::ToolMeta = super::ToolMeta {
    name: "live2d_act",
    danger: DangerLevel::Safe,
    concurrent: false,
    report_safe: false,
    minimal: false,
    builtin: true,
    timeout_secs: super::TOOL_TIMEOUT_FAST_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

/// parameter 直驱的钳制范围（与前端 `src/live2d/param-direct-drive.ts` 的 DRIVE_* 同值）
pub(crate) const PARAM_MIN_MS: u32 = 200;
pub(crate) const PARAM_MAX_MS: u32 = 10_000;
pub(crate) const PARAM_DEFAULT_MS: u32 = 1_500;
/// `list` 回读参数清单时的行数上限（与前端目录上限同量级；防 200+ 参数的模型撑爆上下文）
const LIST_PARAM_LINES_MAX: usize = 160;
const LIST_BLOCKED_LINES_MAX: usize = 60;

/// 下发给前端的 body-act 载荷（camelCase；TS 镜像在 `src/composables/useBodyAct.ts`）
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyActPayload {
    /// motion | expression | emotion | speak
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emotion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// parameter 直驱载荷：与 `BodyActPayload` 共用 `agent://body-act` 事件（前端按 kind 分流）。
/// 单独成体而不是给 BodyActPayload 加字段——后者在 speak / 感知投递处有字面量构造，加字段会连带改动它们。
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamActPayload {
    /// 恒为 "parameter"
    pub kind: &'static str,
    pub id: String,
    /// 已钳制到 [-1,1]
    pub value: f64,
    /// 已钳制到 [PARAM_MIN_MS, PARAM_MAX_MS]
    pub duration_ms: u32,
}

/// 解析后的动作请求
#[derive(Debug, PartialEq)]
pub(crate) enum BodyAct {
    List,
    Motion {
        group: Option<String>,
        name: Option<String>,
        index: Option<u32>,
    },
    Expression {
        name: String,
    },
    Emotion {
        emotion: &'static str,
    },
    /// 原始 Live2D 参数直驱（value/duration 已钳制）
    Parameter {
        id: String,
        value: f64,
        duration_ms: u32,
    },
}

/// 头发/胸部类参数 id 判据：物理（physics3.json）驱动，程序写入会与物理打架。
/// 镜像 `src/live2d/param-policy.ts::PHYSICS_PATTERN`（测试锁定）。
pub(crate) fn static_param_refusal(id: &str) -> Option<String> {
    let l = id.to_ascii_lowercase();
    if l.starts_with("paramhair") || l.starts_with("parambust") {
        return Some(format!(
            "{id} 属头发/胸部类，由模型物理（physics3.json）驱动，程序写入会与物理打架"
        ));
    }
    None
}

/// 参数 id 字符集：字母/数字/下划线/点/连字符，≤64（含 @ 的 id 会让动态无法导出）
fn valid_param_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= NAME_MAX_CHARS
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// 用前端 `list` 应答里的 parameters / blocked 清单核对参数：Ok = 可驱动；Err = 给模型看的拒绝原因
pub(crate) fn check_param_against_catalog(id: &str, reply: Option<&Value>) -> Result<(), String> {
    let Some(r) = reply else {
        return Err("无法确认模型参数（前端无响应或模型未加载），本次不下发".into());
    };
    let Some(params) = r.get("parameters").and_then(Value::as_array) else {
        return Err("当前模型不支持参数直驱（Cubism 2 模型，或模型参数表不可得）".into());
    };
    if params
        .iter()
        .any(|p| p.get("id").and_then(Value::as_str) == Some(id))
    {
        return Ok(());
    }
    if let Some(reason) = r
        .get("blocked")
        .and_then(Value::as_array)
        .and_then(|b| {
            b.iter()
                .find(|e| e.get("id").and_then(Value::as_str) == Some(id))
        })
        .and_then(|e| e.get("reason").and_then(Value::as_str))
    {
        return Err(reason.to_string());
    }
    Err(format!(
        "当前模型没有参数 {id}（用 list 查看 parameters 清单）"
    ))
}

/// 情绪串 → canonical（与 emotion.ts 别名表同口径；未知 → None，不二次猜测）
pub(crate) fn normalize_emotion(raw: &str) -> Option<&'static str> {
    let k = raw.trim().to_lowercase();
    Some(match k.as_str() {
        "neutral" | "平静" | "中性" | "自然" => "neutral",
        "happy" | "laugh" | "开心" | "高兴" | "快乐" | "兴奋" => "happy",
        "sad" | "难过" | "伤心" | "悲伤" => "sad",
        "angry" | "disgusted" | "厌恶" | "生气" | "愤怒" => "angry",
        "surprised" | "fearful" | "害怕" | "恐惧" | "惊讶" | "惊喜" => "surprised",
        "shy" | "害羞" | "脸红" => "shy",
        "thinking" | "思考" => "thinking",
        "sleepy" | "困" | "困倦" | "睡" => "sleepy",
        _ => return None,
    })
}

fn opt_name(v: &Value, key: &str) -> Result<Option<String>, String> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                return Ok(None);
            }
            if t.chars().count() > NAME_MAX_CHARS {
                return Err(format!("{key} 过长（上限 {NAME_MAX_CHARS} 字符）"));
            }
            Ok(Some(t.to_string()))
        }
        Some(_) => Err(format!("{key} 必须为字符串")),
    }
}

/// 纯函数：args JSON → BodyAct（所有校验在此，便于穷举测试）
pub(crate) fn parse_args(args: &str) -> Result<BodyAct, String> {
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
    let action = v
        .get("action")
        .and_then(Value::as_str)
        .ok_or("action 必须为字符串（motion/expression/emotion/list）")?;
    match action {
        "list" => Ok(BodyAct::List),
        "parameter" => {
            let id = opt_name(&v, "id")?
                .ok_or("parameter 需要 id（参数 ID，取自 list 的 parameters）")?;
            if !valid_param_id(&id) {
                return Err(format!(
                    "id 非法（仅允许字母/数字/下划线/点/连字符，≤{NAME_MAX_CHARS} 字符）：{id}"
                ));
            }
            let value = v
                .get("value")
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite())
                .ok_or("value 必须为数字（归一化目标 [-1,1]，超出会被钳制）")?
                .clamp(-1.0, 1.0);
            let duration_ms = match v.get("duration_ms") {
                None | Some(Value::Null) => PARAM_DEFAULT_MS,
                Some(d) => d
                    .as_f64()
                    .filter(|x| x.is_finite())
                    .map(|x| x.clamp(f64::from(PARAM_MIN_MS), f64::from(PARAM_MAX_MS)) as u32)
                    .ok_or("duration_ms 必须为数字（毫秒，≤10000，超出会被钳制）")?,
            };
            Ok(BodyAct::Parameter {
                id,
                value,
                duration_ms,
            })
        }
        "motion" => {
            let name = opt_name(&v, "name")?;
            let group = opt_name(&v, "group")?;
            let index = match v.get("index") {
                None | Some(Value::Null) => None,
                Some(i) => {
                    let n = i
                        .as_u64()
                        .filter(|n| *n <= 9999)
                        .ok_or("index 必须为 0–9999 的整数")?;
                    Some(n as u32)
                }
            };
            if index.is_some() && group.is_none() {
                return Err("index 需要配合 group 使用".into());
            }
            if name.is_none() && group.is_none() {
                return Err("motion 需要 name（动作名）或 group（+index）".into());
            }
            Ok(BodyAct::Motion { group, name, index })
        }
        "expression" => {
            let name = opt_name(&v, "name")?
                .ok_or("expression 需要非空 name（表情名，可用 list 查询）")?;
            Ok(BodyAct::Expression { name })
        }
        "emotion" => {
            let raw = opt_name(&v, "emotion")?.ok_or("emotion 必须为非空字符串")?;
            let e = normalize_emotion(&raw).ok_or_else(|| {
                format!(
                    "emotion 无法识别：{raw}。合法值：{}",
                    CANONICAL_EMOTIONS.join("/")
                )
            })?;
            Ok(BodyAct::Emotion { emotion: e })
        }
        other => Err(format!(
            "action 不支持：{other}（仅 motion/expression/emotion/list/parameter）"
        )),
    }
}

/// `list` 的返回文本：静态情绪表 + 前端应答的动作/表情清单（None = 未取得）
pub(crate) fn format_list(reply: Option<&Value>) -> String {
    let mut out = serde_json::json!({ "emotions": CANONICAL_EMOTIONS });
    match reply {
        Some(r) => {
            out["motions"] = r.get("motions").cloned().unwrap_or(Value::Null);
            out["expressions"] = r.get("expressions").cloned().unwrap_or(Value::Null);
            out["aliases"] = r.get("aliases").cloned().unwrap_or(Value::Null);
            // 参数直驱可用清单（来自 PoseLayer 目录；无则不造字段——Cubism 2 / 旧前端 / 无模型）
            if let Some(params) = r.get("parameters").and_then(Value::as_array) {
                let lines: Vec<Value> = params
                    .iter()
                    .take(LIST_PARAM_LINES_MAX)
                    .filter_map(param_line)
                    .map(Value::String)
                    .collect();
                out["parameters"] = Value::Array(lines);
                out["parameterNote"] = "parameter 动作：id 取自上表；value ∈ [-1,1]（相对该模型该参数的实际范围，+ 方向见标准参数表，如 ParamAngleY +抬头、ParamMouthForm +笑）；duration_ms ≤ 10000，缓入缓出后自动回落。叠加在当前动作/表情之上，不会覆盖".into();
            }
            if let Some(blocked) = r.get("blocked").and_then(Value::as_array) {
                let lines: Vec<Value> = blocked
                    .iter()
                    .take(LIST_BLOCKED_LINES_MAX)
                    .filter_map(|b| {
                        Some(format!(
                            "{}: {}",
                            b.get("id")?.as_str()?,
                            b.get("reason")?.as_str()?
                        ))
                    })
                    .map(Value::String)
                    .collect();
                if !lines.is_empty() {
                    out["blockedParameters"] = Value::Array(lines);
                }
            }
        }
        None => {
            out["motions"] = Value::Null;
            out["note"] = "未取得动作/表情清单（前端无响应或模型未加载）；仅 emotions 可用".into();
        }
    }
    out.to_string()
}

/// 参数清单的一行：`id（可读名） [min,max]`（无 .cdi3.json 名则只有 id）
fn param_line(p: &Value) -> Option<String> {
    let id = p.get("id")?.as_str()?;
    let name = p
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty());
    let (min, max) = (p.get("min")?.as_f64()?, p.get("max")?.as_f64()?);
    Some(match name {
        Some(n) => format!("{id}（{n}） [{min},{max}]"),
        None => format!("{id} [{min},{max}]"),
    })
}

pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "live2d_act".into(),
        description: "驱动 Live2D 形象的身体表达。日常情绪由回复开头的情绪前缀自动驱动表情，不必为此调用本工具；仅在想做具体的动作或表情时才用。action: motion 播放动作（name 动作名，或 group+index）/ expression 切换表情（name）/ emotion 按情绪表达（8 个标准情绪，自动带表情与动作）/ list 回读当前模型可用的动作、表情与情绪。parameter 直驱单个标准参数（id 取自 list 返回的 parameters；value ∈ [-1,1]，相对该模型实际范围；duration_ms ≤ 10000，缓入缓出后自动回落）——头发/胸部物理参数、被自动眨眼/口型/当前动作曲线/表情 Overwrite 占用的参数会被拒绝并说明原因（返回 refused）。优先用 motion/expression/emotion，parameter 仅用于微调。仅下发指令，不保证模型已落地（无模型或被更高优先级动作压制时静默忽略）；不要连续高频调用，先 list 再选名".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "action":{"type":"string","enum":["motion","expression","emotion","list","parameter"]},
            "name":{"type":"string","description":"动作名或表情名（以 list 返回为准）"},
            "group":{"type":"string","description":"动作组名（motion 时可与 index 配合）"},
            "index":{"type":"integer","minimum":0,"description":"组内动作序号，需配合 group"},
            "emotion":{"type":"string","enum":CANONICAL_EMOTIONS,"description":"action=emotion 时的标准情绪"},
            "id":{"type":"string","description":"action=parameter 时的参数 ID（取自 list 的 parameters，如 ParamAngleX）"},
            "value":{"type":"number","minimum":-1,"maximum":1,"description":"action=parameter 时的归一化目标 [-1,1]（相对该参数在模型中的实际范围）"},
            "duration_ms":{"type":"integer","minimum":200,"maximum":10000,"description":"action=parameter 持续毫秒（≤10000，缺省 1500），到时自动缓出回落"}
        },"required":["action"]}),
        output_schema: None,
        danger_level: DangerLevel::Safe,
    }
}

async fn fetch_catalog<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<Value> {
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    app.once(EVENT_REPLY_CURRENT_MOTIONS, move |e| {
        let _ = tx.send(e.payload().to_string());
    });
    let _ = app.emit(EVENT_REQUEST_CURRENT_MOTIONS, ());
    let raw = tokio::time::timeout(Duration::from_millis(LIST_REPLY_TIMEOUT_MS), rx)
        .await
        .ok()?
        .ok()?;
    serde_json::from_str(&raw).ok()
}

pub(crate) async fn execute_live2d_act_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let payload = match parse_args(args)? {
        BodyAct::List => {
            let reply = fetch_catalog(app).await;
            return Ok(format_list(reply.as_ref()));
        }
        BodyAct::Parameter {
            id,
            value,
            duration_ms,
        } => {
            if let Some(reason) = static_param_refusal(&id) {
                return Ok(format!("refused: {reason}"));
            }
            // 前端按当前模型判定（存在性 / 眨眼·口型·动作曲线·表情占用 / Cubism 2），原因原样回给模型
            let reply = fetch_catalog(app).await;
            if let Err(reason) = check_param_against_catalog(&id, reply.as_ref()) {
                return Ok(format!("refused: {reason}"));
            }
            let payload = ParamActPayload {
                kind: "parameter",
                id: id.clone(),
                value,
                duration_ms,
            };
            app.emit(EVENT_BODY_ACT, payload)
                .map_err(|e| format!("事件下发失败: {e}"))?;
            return Ok(format!(
                "sent: parameter {id}={value} 持续 {duration_ms}ms 已下发（入参已按 value∈[-1,1]、duration_ms∈[{PARAM_MIN_MS},{PARAM_MAX_MS}] 钳制；缓入缓出后自动回落，不保证模型已落地）"
            ));
        }
        BodyAct::Motion { group, name, index } => BodyActPayload {
            kind: "motion",
            group,
            index,
            name,
            emotion: None,
            text: None,
        },
        BodyAct::Expression { name } => BodyActPayload {
            kind: "expression",
            group: None,
            index: None,
            name: Some(name),
            emotion: None,
            text: None,
        },
        BodyAct::Emotion { emotion } => BodyActPayload {
            kind: "emotion",
            group: None,
            index: None,
            name: None,
            emotion: Some(emotion.into()),
            text: None,
        },
    };
    let kind = payload.kind;
    app.emit(EVENT_BODY_ACT, payload)
        .map_err(|e| format!("事件下发失败: {e}"))?;
    Ok(format!(
        "sent: {kind} 指令已下发（不保证模型已落地；可用 list 查询可用名称）"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(v: serde_json::Value) -> Result<BodyAct, String> {
        parse_args(&v.to_string())
    }

    #[test]
    fn canonical_emotions_mirror_frontend_source() {
        // 单一事实源在 src/live2d/emotion.ts；此处锁定两边 8 个值一致
        let ts = include_str!("../../../../../../src/live2d/emotion.ts");
        for e in CANONICAL_EMOTIONS {
            assert!(
                ts.contains(&format!("'{e}',")),
                "emotion.ts 缺 canonical 值 {e}"
            );
        }
        assert_eq!(CANONICAL_EMOTIONS.len(), 8);
    }

    #[test]
    fn normalize_emotion_canonical_alias_and_unknown() {
        for e in CANONICAL_EMOTIONS {
            assert_eq!(normalize_emotion(e), Some(e));
        }
        assert_eq!(normalize_emotion("  HAPPY "), Some("happy"));
        assert_eq!(normalize_emotion("laugh"), Some("happy"));
        assert_eq!(normalize_emotion("害羞"), Some("shy"));
        assert_eq!(normalize_emotion("normal"), None); // 无情绪标记
        assert_eq!(normalize_emotion("ecstatic"), None);
        assert_eq!(normalize_emotion(""), None);
    }

    #[test]
    fn parse_list_action() {
        assert_eq!(
            parse(serde_json::json!({"action":"list"})),
            Ok(BodyAct::List)
        );
    }

    #[test]
    fn parse_motion_variants() {
        assert_eq!(
            parse(serde_json::json!({"action":"motion","name":"wave"})),
            Ok(BodyAct::Motion {
                group: None,
                name: Some("wave".into()),
                index: None
            })
        );
        assert_eq!(
            parse(serde_json::json!({"action":"motion","group":"Tap","index":2})),
            Ok(BodyAct::Motion {
                group: Some("Tap".into()),
                name: None,
                index: Some(2)
            })
        );
        // group 无 index → 缺省 None（前端按 0 处理）
        assert_eq!(
            parse(serde_json::json!({"action":"motion","group":"Tap"})),
            Ok(BodyAct::Motion {
                group: Some("Tap".into()),
                name: None,
                index: None
            })
        );
    }

    #[test]
    fn parse_expression_and_emotion() {
        assert_eq!(
            parse(serde_json::json!({"action":"expression","name":"smile"})),
            Ok(BodyAct::Expression {
                name: "smile".into()
            })
        );
        assert_eq!(
            parse(serde_json::json!({"action":"emotion","emotion":"开心"})),
            Ok(BodyAct::Emotion { emotion: "happy" })
        );
    }

    #[test]
    fn parse_negatives() {
        let bad = [
            ("not json", "参数解析失败"),
            ("[]", "action"),
            ("{}", "action"),
            (r#"{"action":"dance"}"#, "action"),
            (r#"{"action":"motion"}"#, "name"),
            (r#"{"action":"motion","name":"  "}"#, "name"),
            (r#"{"action":"motion","index":1}"#, "group"), // index 无 group 无意义
            (r#"{"action":"motion","group":"Tap","index":-1}"#, "index"),
            (r#"{"action":"motion","group":"Tap","index":1.5}"#, "index"),
            (
                r#"{"action":"motion","group":"Tap","index":100000}"#,
                "index",
            ),
            (r#"{"action":"expression"}"#, "name"),
            (r#"{"action":"expression","name":42}"#, "name"),
            (r#"{"action":"emotion"}"#, "emotion"),
            (r#"{"action":"emotion","emotion":"ecstatic"}"#, "neutral"), // 报错须列出合法值
            (r#"{"action":"emotion","emotion":"normal"}"#, "emotion"),
        ];
        for (input, needle) in bad {
            let err = parse_args(input).expect_err(input);
            assert!(err.contains(needle), "{input} -> {err}（应含 {needle}）");
        }
        let long = "x".repeat(NAME_MAX_CHARS + 1);
        assert!(parse(serde_json::json!({"action":"expression","name":long})).is_err());
    }

    #[test]
    fn schema_is_consistent_with_parser() {
        let d = tool_definition();
        assert_eq!(d.name, "live2d_act");
        assert_eq!(d.danger_level, DangerLevel::Safe);
        assert!(!d.description.is_empty());
        let s = &d.input_schema;
        assert_eq!(s["required"], serde_json::json!(["action"]));
        let actions: Vec<&str> = s["properties"]["action"]["enum"]
            .as_array()
            .expect("action enum")
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            actions,
            ["motion", "expression", "emotion", "list", "parameter"]
        );
        let emo: Vec<&str> = s["properties"]["emotion"]["enum"]
            .as_array()
            .expect("emotion enum")
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(emo, CANONICAL_EMOTIONS);
        // schema 声明的每个 action 都必须被解析器接受或明确拒绝（不 panic）
        for a in actions {
            let _ = parse(serde_json::json!({"action": a}));
        }
    }

    #[tokio::test]
    async fn execute_emits_body_act_for_emotion_only() {
        use std::sync::{Arc, Mutex};
        let app = tauri::test::mock_app();
        let got: Arc<Mutex<Vec<String>>> = Arc::default();
        let g = got.clone();
        app.listen(EVENT_BODY_ACT, move |e| {
            g.lock().unwrap().push(e.payload().to_string())
        });
        let out = execute_live2d_act_tool(app.handle(), r#"{"action":"emotion","emotion":"害羞"}"#)
            .await
            .unwrap();
        assert!(out.starts_with("sent"), "{out}");
        // parameter 缺 id/value 属参数错误（不再是预留的 not_supported）
        assert!(
            execute_live2d_act_tool(app.handle(), r#"{"action":"parameter"}"#)
                .await
                .is_err()
        );
        assert!(
            execute_live2d_act_tool(app.handle(), r#"{"action":"motion"}"#)
                .await
                .is_err()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        let evs = got.lock().unwrap();
        assert_eq!(evs.len(), 1, "仅 emotion 下发事件: {evs:?}");
        assert!(evs[0].contains(r#""emotion":"shy""#) && evs[0].contains(r#""kind":"emotion""#));
    }

    // ── parameter 直驱（2026-10-14）──

    fn parse_ok(v: serde_json::Value) -> BodyAct {
        parse(v).expect("应解析成功")
    }

    #[test]
    fn parse_parameter_valid_and_clamps() {
        assert_eq!(
            parse_ok(
                serde_json::json!({"action":"parameter","id":"ParamAngleX","value":0.5,"duration_ms":1500})
            ),
            BodyAct::Parameter {
                id: "ParamAngleX".into(),
                value: 0.5,
                duration_ms: 1500
            }
        );
        // value 越界 → 钳到 [-1,1]；duration 越界 → 钳到 [200, 10000]；缺省 duration → 默认 1500
        assert_eq!(
            parse_ok(
                serde_json::json!({"action":"parameter","id":"ParamAngleX","value":5,"duration_ms":99999})
            ),
            BodyAct::Parameter {
                id: "ParamAngleX".into(),
                value: 1.0,
                duration_ms: PARAM_MAX_MS
            }
        );
        assert_eq!(
            parse_ok(
                serde_json::json!({"action":"parameter","id":"ParamAngleX","value":-5,"duration_ms":1})
            ),
            BodyAct::Parameter {
                id: "ParamAngleX".into(),
                value: -1.0,
                duration_ms: PARAM_MIN_MS
            }
        );
        assert_eq!(
            parse_ok(serde_json::json!({"action":"parameter","id":"ParamCheek","value":0.3})),
            BodyAct::Parameter {
                id: "ParamCheek".into(),
                value: 0.3,
                duration_ms: PARAM_DEFAULT_MS
            }
        );
        assert_eq!(PARAM_MAX_MS, 10_000);
    }

    #[test]
    fn parse_parameter_negatives() {
        let bad = [
            (r#"{"action":"parameter"}"#, "id"),
            (r#"{"action":"parameter","value":0.5}"#, "id"),
            (r#"{"action":"parameter","id":"ParamAngleX"}"#, "value"),
            (
                r#"{"action":"parameter","id":"ParamAngleX","value":"0.5"}"#,
                "value",
            ),
            (
                r#"{"action":"parameter","id":"ParamAngleX","value":0.5,"duration_ms":"long"}"#,
                "duration_ms",
            ),
            (r#"{"action":"parameter","id":42,"value":0.5}"#, "id"),
            (
                r#"{"action":"parameter","id":"Param@Angle","value":0.5}"#,
                "id",
            ),
            (
                r#"{"action":"parameter","id":"Param Angle","value":0.5}"#,
                "id",
            ),
        ];
        for (input, needle) in bad {
            let err = parse_args(input).expect_err(input);
            assert!(err.contains(needle), "{input} -> {err}（应含 {needle}）");
        }
    }

    #[test]
    fn static_refusal_covers_physics_hair_and_bust_only() {
        for id in [
            "ParamHairFront",
            "ParamHairSideL",
            "ParamBustY",
            "paramhairback",
            "ParamBustX",
        ] {
            let r = static_param_refusal(id).unwrap_or_else(|| panic!("{id} 应被拒绝"));
            assert!(r.contains("物理"), "{r}");
        }
        for id in [
            "ParamAngleX",
            "ParamBreath",
            "ParamEyeLOpen",
            "ParamMouthOpenY",
            "ParamCheek",
        ] {
            assert!(
                static_param_refusal(id).is_none(),
                "{id} 不应被静态拒绝（交给前端按模型判定）"
            );
        }
    }

    #[test]
    fn physics_pattern_mirrors_frontend_policy() {
        // 单一事实源在 src/live2d/param-policy.ts；此处锁定两边都是 Hair|Bust
        let ts = include_str!("../../../../../../src/live2d/param-policy.ts");
        assert!(
            ts.contains("PHYSICS_PATTERN = /^Param(Hair|Bust)/i"),
            "前端物理参数判据被改动，Rust 静态拒绝需同步"
        );
    }

    fn catalog() -> Value {
        serde_json::json!({
            "motions": {}, "expressions": [],
            "parameters": [
                {"id":"ParamAngleX","name":"角度 X","min":-30,"max":30},
                {"id":"ParamCheek","min":0,"max":1}
            ],
            "blocked": [
                {"id":"ParamEyeLOpen","reason":"ParamEyeLOpen 由模型声明的自动眨眼（Groups.EyeBlink）掌管，不可手动写入"}
            ]
        })
    }

    #[test]
    fn catalog_check_allows_listed_and_explains_every_refusal() {
        let c = catalog();
        assert_eq!(check_param_against_catalog("ParamAngleX", Some(&c)), Ok(()));
        // 前端判为被禁：原因原样带回（含「眨眼」）
        let e = check_param_against_catalog("ParamEyeLOpen", Some(&c)).unwrap_err();
        assert!(e.contains("眨眼"), "{e}");
        // 模型没有该参数
        let e = check_param_against_catalog("ParamArmLA", Some(&c)).unwrap_err();
        assert!(e.contains("没有参数") && e.contains("list"), "{e}");
        // 没有前端应答（无窗口/无模型/超时）
        let e = check_param_against_catalog("ParamAngleX", None).unwrap_err();
        assert!(e.contains("无法确认"), "{e}");
        // 有应答但没有 parameters 键（Cubism 2 / 参数表不可得 / 旧前端）
        let no_params = serde_json::json!({"motions":{}, "expressions":[]});
        let e = check_param_against_catalog("ParamAngleX", Some(&no_params)).unwrap_err();
        assert!(e.contains("Cubism 2") || e.contains("不支持"), "{e}");
    }

    #[test]
    fn param_payload_serializes_camel_case() {
        let p = ParamActPayload {
            kind: "parameter",
            id: "ParamAngleX".into(),
            value: -0.5,
            duration_ms: 2000,
        };
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({"kind":"parameter","id":"ParamAngleX","value":-0.5,"durationMs":2000})
        );
    }

    #[test]
    fn format_list_includes_readable_parameters_and_blocked() {
        let v: Value = serde_json::from_str(&format_list(Some(&catalog()))).unwrap();
        let params = v["parameters"].as_array().expect("parameters");
        // 有 .cdi3.json 可读名则带名，否则只有 id；范围取模型实际值
        assert_eq!(params[0], "ParamAngleX（角度 X） [-30,30]");
        assert_eq!(params[1], "ParamCheek [0,1]");
        let blocked = v["blockedParameters"]
            .as_array()
            .expect("blockedParameters");
        assert!(blocked[0].as_str().unwrap().starts_with("ParamEyeLOpen"));
        assert!(v["parameterNote"].as_str().unwrap().contains("10000"));
        // 无 parameters 的应答：不凭空造字段
        let plain = serde_json::json!({"motions":{"Tap":["wave"]},"aliases":{},"expressions":[]});
        let v: Value = serde_json::from_str(&format_list(Some(&plain))).unwrap();
        assert!(v.get("parameters").is_none() && v.get("blockedParameters").is_none());
    }

    #[tokio::test]
    async fn execute_parameter_refuses_hair_without_roundtrip_or_event() {
        use std::sync::{Arc, Mutex};
        let app = tauri::test::mock_app();
        let got: Arc<Mutex<Vec<String>>> = Arc::default();
        let requests: Arc<Mutex<u32>> = Arc::default();
        let (g, r) = (got.clone(), requests.clone());
        app.listen(EVENT_BODY_ACT, move |e| {
            g.lock().unwrap().push(e.payload().to_string())
        });
        app.listen(EVENT_REQUEST_CURRENT_MOTIONS, move |_| {
            *r.lock().unwrap() += 1
        });
        let out = execute_live2d_act_tool(
            app.handle(),
            r#"{"action":"parameter","id":"ParamHairFront","value":1,"duration_ms":1000}"#,
        )
        .await
        .unwrap();
        assert!(out.starts_with("refused") && out.contains("物理"), "{out}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(got.lock().unwrap().is_empty(), "被拒绝的参数不得下发事件");
        assert_eq!(*requests.lock().unwrap(), 0, "静态拒绝不应触发前端往返");
    }

    #[tokio::test]
    async fn execute_parameter_without_frontend_reply_is_refused_not_sent() {
        use std::sync::{Arc, Mutex};
        let app = tauri::test::mock_app();
        let got: Arc<Mutex<Vec<String>>> = Arc::default();
        let g = got.clone();
        app.listen(EVENT_BODY_ACT, move |e| {
            g.lock().unwrap().push(e.payload().to_string())
        });
        // mock 没有前端应答 ⇒ 1.5s 超时 ⇒ 无法确认参数存在 ⇒ 拒绝（不盲发）
        let out = execute_live2d_act_tool(
            app.handle(),
            r#"{"action":"parameter","id":"ParamAngleX","value":0.5}"#,
        )
        .await
        .unwrap();
        assert!(
            out.starts_with("refused") && out.contains("无法确认"),
            "{out}"
        );
        assert!(got.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn execute_parameter_sends_clamped_payload_when_catalog_confirms() {
        use std::sync::{Arc, Mutex};
        let app = tauri::test::mock_app();
        let handle = app.handle().clone();
        // 模拟 HubView 应答：收到 request-current 即回 catalog
        let reply_handle = handle.clone();
        app.listen(EVENT_REQUEST_CURRENT_MOTIONS, move |_| {
            let _ = reply_handle.emit(EVENT_REPLY_CURRENT_MOTIONS, catalog());
        });
        let got: Arc<Mutex<Vec<String>>> = Arc::default();
        let g = got.clone();
        app.listen(EVENT_BODY_ACT, move |e| {
            g.lock().unwrap().push(e.payload().to_string())
        });
        let out = execute_live2d_act_tool(
            &handle,
            r#"{"action":"parameter","id":"ParamAngleX","value":9,"duration_ms":99999}"#,
        )
        .await
        .unwrap();
        assert!(out.starts_with("sent"), "{out}");
        assert!(out.contains("钳制"), "钳制过的入参要如实告知模型: {out}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        let evs = got.lock().unwrap();
        assert_eq!(evs.len(), 1, "{evs:?}");
        let v: Value = serde_json::from_str(&evs[0]).unwrap();
        assert_eq!(v["kind"], "parameter");
        assert_eq!(v["id"], "ParamAngleX");
        assert_eq!(v["value"], 1.0);
        assert_eq!(v["durationMs"], 10_000);
        // 前端判为被占用的参数：带原因拒绝，且不再多发事件
        drop(evs);
        let out = execute_live2d_act_tool(
            &handle,
            r#"{"action":"parameter","id":"ParamEyeLOpen","value":-1}"#,
        )
        .await
        .unwrap();
        assert!(out.starts_with("refused") && out.contains("眨眼"), "{out}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(got.lock().unwrap().len(), 1);
    }

    #[test]
    fn payload_serializes_camel_case_and_skips_none() {
        let p = BodyActPayload {
            kind: "motion",
            group: Some("Tap".into()),
            index: Some(1),
            name: None,
            emotion: None,
            text: None,
        };
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({"kind":"motion","group":"Tap","index":1})
        );
    }

    #[test]
    fn format_list_with_and_without_frontend_reply() {
        let none = format_list(None);
        let v: Value = serde_json::from_str(&none).unwrap();
        assert_eq!(v["emotions"].as_array().unwrap().len(), 8);
        assert!(v["motions"].is_null());
        assert!(v["note"].as_str().unwrap().contains("未取得"));

        let reply = serde_json::json!({
            "motions": {"Tap": ["wave"]}, "aliases": {"wave": "挥手"}, "expressions": ["smile"]
        });
        let v: Value = serde_json::from_str(&format_list(Some(&reply))).unwrap();
        assert_eq!(v["motions"]["Tap"][0], "wave");
        assert_eq!(v["expressions"][0], "smile");
        assert_eq!(v["aliases"]["wave"], "挥手");
        assert!(v["note"].is_null());
    }
}
