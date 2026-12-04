// 媒体生成 — 响应取值路径
// 职责: 把「响应里资产在哪个字段」这件事从代码变成**数据**（点分/下标混合路径 + 有序候选）。
// 这是设计稿 §4.1 四处差异中的第 2 处（extract_result）。
//
// ⚠️ 本文件的核心约束是 `empty_is_miss`：见 lookup_str 文档。这不是防御性编程，
//    是真机实测逼出来的——见 docs/媒体生成真机二轮实测与验收修订_20260924.md V3。

use serde_json::Value;

/// 路径段：`.field` 或 `[i]`
enum Segment<'a> {
    Field(&'a str),
    Index(usize),
}

/// 解析 `data[0].url` / `data.0.url` / `error.message` 三种写法混合的路径。
/// 非法路径返回 None（调用方按「未命中」处理，而不是 panic）。
fn parse_path(path: &str) -> Option<Vec<Segment<'_>>> {
    if path.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    let mut rest = path;
    loop {
        if rest.is_empty() {
            break;
        }
        if let Some(after_dot) = rest.strip_prefix('.') {
            // 点后必须紧跟名字：`"a."` 与 `"a..b"` 都走这个 return
            if after_dot.is_empty() {
                return None;
            }
            rest = after_dot;
        }
        if let Some(inner) = rest.strip_prefix('[') {
            let close = inner.find(']')?;
            let num: usize = inner[..close].trim().parse().ok()?;
            out.push(Segment::Index(num));
            rest = &inner[close + 1..];
            continue;
        }
        let end = rest.find(['.', '[']).unwrap_or(rest.len());
        let field = &rest[..end];
        if field.is_empty() {
            return None;
        }
        // 纯数字段等价于下标（`data.0.url`）
        out.push(match field.parse::<usize>() {
            Ok(n) => Segment::Index(n),
            Err(_) => Segment::Field(field),
        });
        rest = &rest[end..];
    }
    (!out.is_empty()).then_some(out)
}

/// 按路径取一个 JSON 值。未命中/路径非法 → None。
pub fn lookup<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = v;
    for seg in parse_path(path)? {
        cur = match seg {
            Segment::Field(f) => cur.get(f)?,
            Segment::Index(i) => cur.as_array()?.get(i)?,
        };
    }
    Some(cur)
}

/// 取字符串，**空串与全空白视为未命中**。
///
/// 为什么这条不能省：Agnes 文生图在未指定 response_format 时返回
/// `{"data":[{"url":"https://…","b64_json":"","revised_prompt":""}]}`
/// —— 三个键**都在**，但只有 url 有值。若按「键存在即取到」实现，
/// 候选表里 b64_json 排在前面时就会拿到 `""`、判成功、然后**落盘一个 0 字节文件
/// 并向用户汇报生成成功**。实测修订稿验收 A13 锚的就是这件事。
pub fn lookup_str<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    match lookup(v, path)? {
        // 非字符串（数组/对象）不参与字符串候选
        Value::String(s) if !s.trim().is_empty() => Some(s.as_str()),
        _ => None,
    }
}

/// 有序候选取第一个命中的非空字符串。
pub fn first_str<'a>(v: &'a Value, candidates: &[&'static str]) -> Option<&'a str> {
    candidates.iter().find_map(|p| lookup_str(v, p))
}

/// 取整数（进度/宽高用）。`Value::Number` 与**数字字符串**都收——
/// 实测有供应商把 progress 写成 `"80"`，也有写成 `0.8`（0-1 域，换算见 spec）。
pub fn lookup_u64(v: &Value, path: &str) -> Option<u64> {
    match lookup(v, path)? {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn first_u64(v: &Value, candidates: &[&'static str]) -> Option<u64> {
    candidates.iter().find_map(|p| lookup_u64(v, p))
}

/// 取布尔（部分供应商用 `finished: true` 表达完成）。
pub fn lookup_bool(v: &Value, path: &str) -> Option<bool> {
    match lookup(v, path)? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Some(true),
            "false" | "no" | "0" => Some(false),
            _ => None,
        },
        Value::Number(n) => n.as_u64().map(|u| u != 0),
        _ => None,
    }
}

/// 取 code 类字段：既可能是字符串（`"invalid_request"`），也可能是数字（`404`），
/// 还可能**是空串**（实测 V14：`{"error":{"code":"","message":"Invalid token"}}`）。
/// 空串归一为 None，否则会把「无 code」渲染成 code=`""` 参与重试判定。
pub fn lookup_code(v: &Value, path: &str) -> Option<String> {
    match lookup(v, path)? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// V3 一手夹具：url 有值、b64_json 是空串。
    fn agnes_url_response() -> Value {
        json!({
            "data": [{ "url": "https://p-outputs.example/a.png", "b64_json": "", "revised_prompt": "" }],
            "created": 1790256207u64,
            "task_id": "task_M48gII"
        })
    }

    #[test]
    fn empty_string_is_a_miss_not_a_hit() {
        let v = agnes_url_response();
        // 候选表把 b64_json 放前面也必须回落到 url —— 这就是 A13。
        let got = first_str(&v, &["data[0].b64_json", "data[0].url"]);
        assert_eq!(got, Some("https://p-outputs.example/a.png"));
        assert_eq!(lookup_str(&v, "data[0].b64_json"), None);
        assert_eq!(lookup_str(&v, "data[0].revised_prompt"), None);
    }

    #[test]
    fn whitespace_only_counts_as_miss() {
        let v = json!({ "data": [{ "url": "   " }] });
        assert_eq!(first_str(&v, &["data[0].url"]), None);
    }

    #[test]
    fn all_three_path_spellings_work() {
        let v = json!({ "output": [{ "video": "u" }] });
        for p in ["output[0].video", "output.0.video"] {
            assert_eq!(lookup_str(&v, p), Some("u"), "{p} 应可用");
        }
        // 非字符串节点不参与字符串候选
        assert_eq!(lookup_str(&v, "output"), None);
    }

    #[test]
    fn malformed_paths_miss_instead_of_panicking() {
        let v = json!({ "a": { "b": 1 } });
        for bad in ["", ".", "a..b", "[", "a[]", "a[x]", "]a", "a.", "a.b."] {
            assert_eq!(
                lookup(&v, bad),
                None,
                "非法路径 {bad:?} 必须判未命中而不是 panic"
            );
        }
    }

    #[test]
    fn code_field_handles_string_number_and_empty() {
        // V9 形态：code 是字符串
        let a = json!({ "error": { "code": "invalid_request", "message": "m" } });
        assert_eq!(
            lookup_code(&a, "error.code").as_deref(),
            Some("invalid_request")
        );
        // V11 形态：code 是数字
        let b = json!({ "error": { "code": 404, "message": "task not found" } });
        assert_eq!(lookup_code(&b, "error.code").as_deref(), Some("404"));
        // V14 形态：code 是空串 → 必须归 None，不能变成 Some("")
        let c = json!({ "error": { "code": "", "message": "Invalid token" } });
        assert_eq!(lookup_code(&c, "error.code"), None);
        // V10 形态：顶层 code
        let d = json!({ "code": "video_queue_full", "message": "full", "data": null });
        assert_eq!(lookup_code(&d, "code").as_deref(), Some("video_queue_full"));
    }

    #[test]
    fn progress_accepts_number_numeric_string_and_fraction() {
        assert_eq!(
            first_u64(&json!({ "progress": 80 }), &["progress"]),
            Some(80)
        );
        assert_eq!(
            first_u64(&json!({ "progress": "80" }), &["progress"]),
            Some(80)
        );
        // 0-1 域在这里只会拿到 0（整数截断）——换算成百分比是 spec 的职责，不是本层。
        // 本层保证的是：不因类型而**漏掉**一个存在的值。
        assert_eq!(
            first_u64(&json!({ "a": { "b": 7 } }), &["missing", "a.b"]),
            Some(7)
        );
        assert_eq!(first_u64(&json!({}), &["progress"]), None);
    }

    #[test]
    fn bool_accepts_the_shapes_vendors_actually_send() {
        for (v, want) in [
            (json!({ "f": true }), true),
            (json!({ "f": "true" }), true),
            (json!({ "f": "YES" }), true),
            (json!({ "f": 1 }), true),
            (json!({ "f": 0 }), false),
            (json!({ "f": "no" }), false),
        ] {
            assert_eq!(lookup_bool(&v, "f"), Some(want), "{v}");
        }
        assert_eq!(lookup_bool(&json!({ "f": "maybe" }), "f"), None);
    }
}
