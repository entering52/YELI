// L3 Agent 核心 — 工具参数门（args guard，2026-10-24）
// 职责：dispatch 前统一校验/修复模型发出的工具 arguments（JSON 字符串）。
//
// 动机（真机回归四起：memory_type 自造值 / cua 猜参数 / mcp 说明查询死胡同 /
// media 未启用白调——见 wiki/fn/02-ai-chat.md 2026-10-23 行）：此前
// ToolAccumulator 只做 text delta 拼接，参数零校验零修复；坏 JSON 或越界
// 枚举值要等各执行器 `serde_json::from_str` / `v["x"].as_str()` 兜底报错，
// 错误文案弱（「参数解析失败: xxx」/「缺少 path 参数」），模型要靠
// 往返试错才能猜对。业界同型做法（jsonrepair 三段式）：validate → 尝试
// repair → 仍失败才标记 Invalid 并带 ValidationError 回传（opencode
// issue #18108：参数级错误反馈模糊会直接喂出 doom loop）。
//
// 边界（有意，勿越）：
// - **只验自家契约**：schema 校验仅覆盖 `builtin_tool_definitions()` 里的
//   内置工具（我们的单一真相源）。MCP/插件/dynamic/回忆（memory、history）
//   工具只做 JSON 格式修复、不验 schema——别人的 schema 不是我们维护的，
//   手写校验器对高级关键字误报只会把能用的调用拦死。
// - **修复只做确定性变换**：trim / 空 → `{}` / 剥代码围栏 / 字符串字面量内
//   裸控制字符转义。**不做**截断 JSON 的补全（猜测性拼接可能造出语义错误
//   的参数，宁可报错让模型重发）；**不做** Python 字面量（True/None）替换
//   （字符串内容里合法出现这些词时会被误伤）。
// - **permissive 校验器**：只实现 type/enum/required/properties/items 五个
//   关键字，未认识的关键字一律放行，多余属性放行（additionalProperties 不
//   强制）——目标是把「必挂的调用」提前拦下并给出可行动的纠错信息，
//   不是完整 JSON Schema 实现。
// - 修复发生在 dedup（execute_tool_batch 签名 = name:canonical(args)）之后：
//   围栏包裹的同参调用字节级不同 → 不去重 → 各执行一次。可接受的边角
//   （同参重复本身已有 doom-loop 检测兜底）。
//
// 接线点：runtime/agent_loop.rs::dispatch_tool 第一行（有 include_str!
// 自扫描锚钉住——见本文件测试 `production_dispatch_wired_to_args_guard`）。
// 错误回传路径复用既有约定：Err → handle_tool_outcome 包成
// `【工具执行失败】\n【参数无效】…` 作为 role="tool" 消息，计入 Y13b
// 连续失败计数（三连败升级为「停止重试并汇报」——参数错本就该停）。

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::Value;

/// 校验器单条错误的上限：防超长枚举值列表把错误文本撑爆
/// MAX_TOOL_RESULT_BYTES 截断窗（截头部 1/3，首条错误必须完整可见）。
const MAX_ENUM_DISPLAY: usize = 8;
/// 展示违规值时的字符上限（防模型塞超长字符串反噬反馈轮）。
const MAX_VALUE_DISPLAY: usize = 80;

/// 内置工具 input_schema 只读缓存（定义是纯静态数据，进程内不变）。
/// dispatch 是每轮多次调用的路径，不做缓存会每次重建 44 份 ToolDefinition
/// （约 100KB 分配——MAX_TOOL_ROUNDS=500 的长任务里纯浪费）。
fn builtin_input_schema(name: &str) -> Option<&'static Value> {
    static SCHEMAS: OnceLock<HashMap<String, Value>> = OnceLock::new();
    SCHEMAS
        .get_or_init(|| {
            super::builtin_tool_definitions()
                .into_iter()
                .map(|d| (d.name, d.input_schema))
                .collect::<HashMap<_, _>>()
        })
        .get(name)
}

/// 工具参数门主入口：修复格式 →（内置工具）schema 校验 → 规范化 JSON 串。
///
/// 返回 Ok(canonical) 时调用方应**用返回值替代原始 args**（下游 path_gate /
/// 确认门 / 执行器全部消费修复后的串）；返回 Err 时错误文案面向模型、可行动
/// （列出全部违规 + 允许值/期望类型 + 纠错指引）。
pub fn guard_tool_args(name: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    // ── 修复 1：空参数 → 空对象（模型对无参工具常发 ""，执行器 from_str("") 直接 EOF）──
    if trimmed.is_empty() {
        return if builtin_input_schema(name).is_some() {
            Ok("{}".to_string())
        } else {
            // 非内置工具：不做假设（插件可能合法收非对象串），原样放行
            Ok(raw.to_string())
        };
    }
    // ── 修复 2：剥代码围栏（```json … ``` 包裹——部分模型把 arguments 当正文 dump）──
    let unfenced = strip_code_fence(trimmed);
    // ── 解析（失败 → 修复 3：字符串字面量内裸控制字符转义，再试一次）──
    let value = match serde_json::from_str::<Value>(unfenced) {
        Ok(v) => v,
        Err(first_err) => {
            let escaped = escape_raw_control_chars(unfenced);
            if escaped != unfenced {
                if let Ok(v) = serde_json::from_str::<Value>(&escaped) {
                    v
                } else {
                    return unparseable(name, raw, &first_err);
                }
            } else {
                return unparseable(name, raw, &first_err);
            }
        }
    };

    let schema = builtin_input_schema(name);
    if schema.is_none() {
        // 非内置（MCP/插件/动态/回忆/委托）：修复完的 JSON 原样规范化返回，
        // 不验 schema（见模块注释「只验自家契约」）。非 JSON 串已在
        // unparseable 分支原样放行。
        return serde_json::to_string(&value).map_err(|e| e.to_string());
    }
    // ── 内置工具：必须是对象（执行器一律按 v["key"] 取参，非对象必挂）──
    let Some(obj) = value.as_object() else {
        return Err(format!(
            "【参数无效】工具 {name} 的 arguments 必须是 JSON 对象（{{\"参数名\": 值}} 形式），\
             当前解析结果却是 {actual}。请改为对象后重新调用。",
            actual = type_name_of(&value)
        ));
    };
    // ── schema 校验（一次列出全部违规——逐条往返会把 3 次反馈轮烧在试错上）──
    let mut errs: Vec<String> = Vec::new();
    if let Some(schema_obj) = schema.and_then(Value::as_object) {
        validate_object("", obj, schema_obj, &mut errs);
    }
    if !errs.is_empty() {
        let mut msg = format!(
            "【参数无效】工具 {name} 的参数未通过校验（共 {} 处）：",
            errs.len()
        );
        for (i, e) in errs.iter().enumerate() {
            msg.push_str(&format!("\n{}. {}", i + 1, e));
        }
        msg.push_str("\n请按上述约束修正参数后重新调用；枚举值与类型以工具定义为准，不要自造值，拿不准的参数直接省略。");
        return Err(msg);
    }
    // ── 规范化输出（键序无关的重序列化；下游 from_str 全部等价接受）──
    serde_json::to_string(&value).map_err(|e| e.to_string())
}

/// 非法 JSON 的出口：内置工具报可行动错误（含截断提示——opencode #18108
/// 的教训：截断被当普通 invalid 报，模型无从知道要缩短参数）；非内置原样
/// 放行（插件/委托工具的契约不归我们管，可能合法收非 JSON 串）。
fn unparseable(name: &str, raw: &str, err: &serde_json::Error) -> Result<String, String> {
    if builtin_input_schema(name).is_some() {
        Err(format!(
            "【参数无效】工具 {name} 的 arguments 不是合法 JSON（{err}）。\
             请重发完整、未截断的 JSON 对象；若上一次调用因输出长度限制被截断，\
             请精简参数内容（如缩短文件内容、分多次提交）后重试。"
        ))
    } else {
        Ok(raw.to_string())
    }
}

/// 剥代码围栏：首行以 ``` 开头且末行是 ``` 时去掉这两行（```json 等语言
/// 标记随意）。单行 ``` 包裹（```{...}```）同样处理。
fn strip_code_fence(s: &str) -> &str {
    let t = s.trim();
    let Some(after_open) = t.strip_prefix("```") else {
        return t;
    };
    // 吃掉 ```json / ```JSON 等语言标记行
    let body = match after_open.find('\n') {
        Some(nl) => &after_open[nl + 1..],
        // ```{...} 单行包裹：剥掉开头标记后继续按闭合围栏剥
        None => after_open,
    };
    let body = body.trim();
    let body = body.strip_suffix("```").unwrap_or(body);
    body.trim()
}

/// 字符串字面量内的裸控制字符（\n \r \t 及 <0x20）转义。
/// 背景：部分 OpenAI 兼容网关/本地模型把 tool_call 参数按 text delta 切块
/// 回传时，字符串内的换行**未转义**直接进流（合法 JSON 不允许），拼接后
/// 整串解析必挂。只改字符串内部（双引号配对之间），字符串外的控制字符
/// 本就是非法 JSON，转义了也救不回、留着让错误信息如实反映。
fn escape_raw_control_chars(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut in_string = false;
    let mut escaped = false; // 前一字符是否为未消费的反斜杠
    for ch in s.chars() {
        if in_string && !escaped {
            match ch {
                '\n' => {
                    out.push_str("\\n");
                    continue;
                }
                '\r' => {
                    out.push_str("\\r");
                    continue;
                }
                '\t' => {
                    out.push_str("\\t");
                    continue;
                }
                c if (c as u32) < 0x20 => {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                    continue;
                }
                _ => {}
            }
        }
        if ch == '"' && !escaped {
            in_string = !in_string;
        }
        escaped = ch == '\\' && !escaped;
        out.push(ch);
    }
    out
}

/// 对象级校验：required 缺失 + 逐已知属性递归。路径为空串表示根（子属性
/// 显示为裸键名，不带前导点）。
fn validate_object(
    path: &str,
    obj: &serde_json::Map<String, Value>,
    schema: &serde_json::Map<String, Value>,
    errs: &mut Vec<String>,
) {
    if let Some(Value::Array(required)) = schema.get("required") {
        for key in required.iter().filter_map(Value::as_str) {
            if !obj.contains_key(key) {
                let expected = schema
                    .get("properties")
                    .and_then(|p| p.get(key))
                    .and_then(|p| p.get("type"))
                    .map(type_names_of)
                    .unwrap_or_default();
                errs.push(format!("缺少必填参数 {path}{key}{expected}"));
            }
        }
    }
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    for (key, val) in obj {
        let Some(prop_schema) = props.get(key) else {
            continue; // 未知属性放行（见模块注释 permissive 边界）
        };
        let child_path = if path.is_empty() {
            key.clone()
        } else {
            format!("{path}.{key}")
        };
        validate_value(&child_path, val, prop_schema, errs);
    }
}

fn validate_value(path: &str, val: &Value, schema: &Value, errs: &mut Vec<String>) {
    let Some(schema_obj) = schema.as_object() else {
        return; // schema 不是对象（少见）→ 无从校验，放行
    };
    // enum 优先：命中即通过本层（type 检查对枚举值冗余）
    if let Some(Value::Array(allowed)) = schema_obj.get("enum") {
        if !allowed.contains(val) {
            errs.push(format!(
                "{path}：值 {} 不在允许的枚举值范围内；允许值：{}",
                preview_value(val),
                allowed
                    .iter()
                    .take(MAX_ENUM_DISPLAY)
                    .map(preview_value)
                    .collect::<Vec<_>>()
                    .join(" / ")
            ));
            return;
        }
    }
    // type：字符串或数组（["string","null"] 可空写法）
    if let Some(types) = schema_obj.get("type") {
        let expected: Vec<String> = match types {
            Value::String(t) => vec![t.clone()],
            Value::Array(a) => a
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            _ => Vec::new(),
        };
        if !expected.is_empty() && !expected.iter().any(|t| value_matches_type(val, t)) {
            errs.push(format!(
                "{path}：类型应为 {}，实际为 {}",
                expected.join(" 或 "),
                type_name_of(val)
            ));
            return;
        }
    }
    match val {
        Value::Object(o) => validate_object(path, o, schema_obj, errs),
        Value::Array(a) => {
            if let Some(items) = schema_obj.get("items") {
                for (i, el) in a.iter().enumerate() {
                    validate_value(&format!("{path}[{i}]"), el, items, errs);
                }
            }
        }
        _ => {}
    }
}

/// JSON 类型匹配（integer 宽容浮点整数值：3.0 是合法 integer——模型侧
/// number/integer 边界不可靠，执行器 as_u64 也接受）。
fn value_matches_type(v: &Value, t: &str) -> bool {
    match t {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "number" => v.is_number(),
        "integer" => {
            v.as_i64().is_some()
                || v.as_u64().is_some()
                || v.as_f64().is_some_and(|f| f.fract() == 0.0)
        }
        _ => true, // 未认识的类型名：放行（permissive）
    }
}

fn type_name_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "布尔值",
        Value::Number(_) => "数字",
        Value::String(_) => "字符串",
        Value::Array(_) => "数组",
        Value::Object(_) => "对象",
    }
}

/// 必填缺失时附带的期望类型提示（「（应为 string）」）。
fn type_names_of(t: &Value) -> String {
    match t {
        Value::String(s) => format!("（应为 {s}）"),
        Value::Array(a) => {
            let names: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            if names.is_empty() {
                String::new()
            } else {
                format!("（应为 {}）", names.join(" 或 "))
            }
        }
        _ => String::new(),
    }
}

/// 违规值预览（字符串加引号；超长截中间——首尾信息定位价值最高）。
fn preview_value(v: &Value) -> String {
    let s = match v {
        Value::String(s) => format!("\"{}\"", s),
        other => other.to_string(),
    };
    if s.chars().count() <= MAX_VALUE_DISPLAY {
        return s;
    }
    let chars: Vec<char> = s.chars().collect();
    let head: String = chars[..MAX_VALUE_DISPLAY / 2].iter().collect();
    let tail: String = chars[chars.len() - MAX_VALUE_DISPLAY / 2..]
        .iter()
        .collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── 修复面 ──

    #[test]
    fn empty_args_become_empty_object_for_builtin() {
        // 无 required 的内置工具：空 / 纯空白 → `{}`
        assert_eq!(guard_tool_args("context_fold", "").unwrap(), "{}");
        assert_eq!(guard_tool_args("context_fold", "   \n\t ").unwrap(), "{}");
    }

    #[test]
    fn exec_job_action_enum_is_enforced_by_the_guard() {
        // 越界枚举在参数门就被拦（不到执行器）；合法值原样通过
        assert!(guard_tool_args("exec_job", r#"{"action":"purge"}"#).is_err());
        assert!(guard_tool_args("exec_job", r#"{"action":"list"}"#).is_ok());
    }

    #[test]
    fn empty_args_pass_through_for_non_builtin() {
        // 插件/委托工具不做「空 = 空对象」假设
        assert_eq!(guard_tool_args("delegate_to_foo", "").unwrap(), "");
    }

    #[test]
    fn code_fence_stripped_and_parsed() {
        let fenced = "```json\n{\"command\":\"git status\"}\n```";
        assert_eq!(
            guard_tool_args("bash", fenced).unwrap(),
            r#"{"command":"git status"}"#
        );
        // 单行围栏 + 无语言标记
        assert_eq!(
            guard_tool_args("bash", "```{\"command\":\"ls\"}```").unwrap(),
            r#"{"command":"ls"}"#
        );
    }

    #[test]
    fn raw_newline_inside_string_is_escaped_and_repaired() {
        // 部分 OpenAI 兼容网关回传 delta 时字符串内换行未转义 → 拼接后必挂
        let raw = "{\"command\":\"echo a\nb\"}";
        assert!(
            serde_json::from_str::<Value>(raw).is_err(),
            "夹具前提：裸换行确实非法"
        );
        assert_eq!(
            guard_tool_args("bash", raw).unwrap(),
            r#"{"command":"echo a\nb"}"#
        );
    }

    #[test]
    fn control_char_escape_only_touches_string_literals() {
        // 字符串外的裸换行（结构性非法）不修——错误应如实反映，不猜
        let raw = "{\n\"a\":1}";
        assert!(serde_json::from_str::<Value>(raw).is_ok()); // 结构换行本身合法
        let out = guard_tool_args("read", "{\"path\":\"x\"}").unwrap();
        assert!(serde_json::from_str::<Value>(&out).is_ok());
        // escaped \n 已在字符串里（模型转义正确）不被重复转义
        let good = r#"{"command":"echo \n hi"}"#;
        assert_eq!(guard_tool_args("bash", good).unwrap(), good);
    }

    // ── 校验面：真实内置 schema（memory_type 真机回归的原始案例）──

    #[test]
    fn memory_type_invented_value_lists_all_four_enums() {
        // 2026-10-23 真机回归：模型自造 memory_type:"user_profile" 被执行器拒后
        // 重试才成功。守卫的价值 = 第一跳就给出完整枚举清单。
        let err = guard_tool_args(
            "memory_write",
            r#"{"content":"x","memory_type":"user_profile"}"#,
        )
        .unwrap_err();
        assert!(err.contains("【参数无效】"), "err={err}");
        assert!(err.contains("user_profile"), "应点名违规值: {err}");
        for legal in ["episodic", "semantic", "procedural", "dream"] {
            assert!(err.contains(legal), "应列出合法值 {legal}: {err}");
        }
    }

    #[test]
    fn valid_memory_write_passes() {
        assert_eq!(
            guard_tool_args(
                "memory_write",
                r#"{"content":"用户喜欢猫","memory_type":"semantic"}"#
            )
            .unwrap(),
            r#"{"content":"用户喜欢猫","memory_type":"semantic"}"#
        );
    }

    #[test]
    fn all_violations_listed_not_just_first() {
        // 判据关于「多错误并列」：夹具 3 处违规、类型各异（枚举/类型/类型），
        // 全部一次报出（逐条往返 = 烧 3 次反馈轮在试错上）
        let args = r#"{"content":"x","memory_type":"fact","valence":"high","tags":"not-an-array"}"#;
        let err = guard_tool_args("memory_write", args).unwrap_err();
        assert!(err.contains("共 3 处"), "应统计全部违规: {err}");
        assert!(err.contains("memory_type"), "枚举违规应点名: {err}");
        assert!(err.contains("valence"), "err={err}");
        assert!(err.contains("tags"), "err={err}");
    }

    #[test]
    fn required_missing_reported_with_type_hint() {
        let err = guard_tool_args("read", r#"{"offset":0}"#).unwrap_err();
        assert!(err.contains("缺少必填参数 path"), "err={err}");
        assert!(err.contains("应为 string"), "应附期望类型: {err}");
    }

    #[test]
    fn type_mismatch_reported() {
        let err = guard_tool_args("read", r#"{"path":123}"#).unwrap_err();
        assert!(
            err.contains("path：类型应为 string，实际为 数字"),
            "err={err}"
        );
    }

    #[test]
    fn enum_violation_on_todo_action() {
        let err = guard_tool_args("todo", r#"{"action":"finish"}"#).unwrap_err();
        assert!(err.contains("finish"), "err={err}");
        assert!(
            err.contains(
                "\"add\" / \"complete\" / \"update\" / \"delete\" / \"clear_completed\" / \"list\""
            ),
            "err={err}"
        );
    }

    #[test]
    fn truncated_json_error_mentions_shortening_params() {
        let err = guard_tool_args("write", r#"{"path":"a.txt","content":"trunc"#).unwrap_err();
        assert!(err.contains("不是合法 JSON"), "err={err}");
        assert!(
            err.contains("截断"),
            "应给截断指引（opencode #18108）: {err}"
        );
    }

    #[test]
    fn non_object_rejected_for_builtin() {
        for bad in ["\"hello\"", "[1,2]", "42", "true"] {
            let err = guard_tool_args("read", bad).unwrap_err();
            assert!(err.contains("必须是 JSON 对象"), "args={bad} err={err}");
        }
    }

    // ── 校验器语义边界 ──

    #[test]
    fn integer_accepts_whole_float_but_rejects_fraction() {
        let schema = serde_json::json!({"type":"object","properties":{"n":{"type":"integer"}}});
        let mut errs = Vec::new();
        validate_value(
            "n",
            &serde_json::json!(3.0),
            &schema["properties"]["n"],
            &mut errs,
        );
        assert!(errs.is_empty(), "3.0 应被 integer 接受: {errs:?}");
        validate_value(
            "n",
            &serde_json::json!(3.5),
            &schema["properties"]["n"],
            &mut errs,
        );
        assert_eq!(errs.len(), 1, "3.5 应被 integer 拒绝");
    }

    #[test]
    fn nullable_type_array_accepted() {
        let schema =
            serde_json::json!({"type":"object","properties":{"s":{"type":["string","null"]}}});
        let mut errs = Vec::new();
        validate_value("s", &Value::Null, &schema["properties"]["s"], &mut errs);
        validate_value(
            "s",
            &serde_json::json!("x"),
            &schema["properties"]["s"],
            &mut errs,
        );
        validate_value(
            "s",
            &serde_json::json!(1),
            &schema["properties"]["s"],
            &mut errs,
        );
        assert_eq!(errs.len(), 1, "只有数字应被拒: {errs:?}");
    }

    #[test]
    fn unknown_properties_and_keywords_pass() {
        // additionalProperties 不强制 + 未认识的关键字放行
        let out =
            guard_tool_args("read", r#"{"path":"x","extra_context":"模型自加的上下文"}"#).unwrap();
        assert!(out.contains("extra_context"), "多余属性应保留: {out}");
    }

    #[test]
    fn array_items_validated_with_index_path() {
        let schema = serde_json::json!({"type":"object","properties":{"tags":{"type":"array","items":{"type":"string"}}}});
        let mut errs = Vec::new();
        let val = serde_json::json!({"tags": ["a", 1, "b"]});
        validate_value(
            "tags",
            &val["tags"],
            &schema["properties"]["tags"],
            &mut errs,
        );
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("tags[1]"), "应带下标定位: {}", errs[0]);
    }

    #[test]
    fn non_builtin_invalid_json_passes_through_untouched() {
        // 插件/委托/回忆工具的契约不归守卫管：非 JSON 原样放行
        let raw = "some freeform payload";
        assert_eq!(guard_tool_args("delegate_to_research", raw).unwrap(), raw);
        // 合法 JSON 则规范化（MCP server 收 canonical 形态无害）
        assert_eq!(
            guard_tool_args("some_mcp_tool", " {\"a\": 1} ").unwrap(),
            r#"{"a":1}"#
        );
    }

    #[test]
    fn guard_output_always_reparses() {
        for (name, args) in [
            ("read", r#"{"path":"x"}"#),
            ("bash", "```json\n{\"command\":\"ls\"}\n```"),
            ("memory_write", "{\"content\":\"多行\n内容\"}"),
        ] {
            let out = guard_tool_args(name, args).unwrap();
            assert!(
                serde_json::from_str::<Value>(&out).is_ok(),
                "{name} 守卫输出必须可再解析: {out}"
            );
        }
    }

    // ── 接线锚（include_str! 自扫描，对齐 agent_loop.rs prod_src 惯例）──

    /// 切生产段：首个「#[cfg(test)] + mod 」处截断（FN-02 纪律：裸
    /// #[cfg(test)] 可能修饰函数；必须找「且下一行 mod」的切点）。
    fn prod_src(full: &str) -> &str {
        let mut cut = full.len();
        let mut lines = full.lines().peekable();
        let mut offset = 0usize;
        while let Some(line) = lines.next() {
            if line.trim() == "#[cfg(test)]"
                && lines
                    .peek()
                    .is_some_and(|n| n.trim_start().starts_with("mod "))
            {
                cut = offset;
                break;
            }
            offset += line.len() + 1; // +1 = 换行
        }
        &full[..cut]
    }

    /// 切法自检（纪律：新增自扫描锚必须连带一条「切法自检」锚）。
    #[test]
    fn prod_src_split_selfcheck() {
        let full = include_str!("../../runtime/agent_loop.rs");
        let own = prod_src(full);
        assert!(own.len() < full.len(), "未切掉测试模块");
        assert!(
            own.contains("async fn dispatch_tool"),
            "切片必须覆盖 dispatch_tool"
        );
        assert!(
            !own.contains("fn test_prod_src_actually_truncates"),
            "测试段不得混入"
        );
    }

    /// 接线锚：dispatch_tool 生产段必须调用 args_guard——防止将来重构
    /// 把门拆掉而单测全绿（这类「写了没接」是本仓已两次踩中的形状）。
    /// 同时钉住次序：**report 收窄之后、危险等级判定之前**——被禁工具必须
    /// 拿到终局「禁用」信号（对被禁工具报「修参数」会诱发无意义的重发），
    /// 而非法参数必须先于确认门/越界门（不消耗弹窗与路径授权）。
    #[test]
    fn production_dispatch_wired_to_args_guard() {
        let full = include_str!("../../runtime/agent_loop.rs");
        let own = prod_src(full);
        // 限定在 dispatch_tool 函数体内（粗界：从函数签名到下一个顶层 fn）
        let start = own
            .find("async fn dispatch_tool")
            .expect("dispatch_tool 不见了");
        let body = &own[start..];
        let end = body
            .find("\nfn tool_danger_level")
            .or_else(|| body.find("\nasync fn "))
            .unwrap_or(body.len());
        let fbody = &body[..end];
        let guard_pos = fbody
            .find("args_guard::guard_tool_args(name, args)")
            .expect("dispatch_tool 未接线参数门");
        let report_pos = fbody
            .find("在隐藏汇报回合中禁用")
            .expect("report 收窄段不见了");
        let danger_pos = fbody
            .find("let danger = match meta")
            .expect("danger 判定不见了");
        assert!(
            report_pos < guard_pos && guard_pos < danger_pos,
            "参数门次序漂移：需在 report 收窄（{report_pos}）之后、danger 判定（{danger_pos}）之前，实际在 {guard_pos}"
        );
    }
}
