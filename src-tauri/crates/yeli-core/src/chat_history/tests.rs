use super::*;

/// mock app + 隔离 app_data_dir（沿用 anima e2e 的 `isolated_mock_context`，
/// 避免写进用户真实 Roaming 根）。串行化 store 文件访问。
fn mock_handle() -> tauri::AppHandle<tauri::test::MockRuntime> {
    use tauri::Manager;
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    // `Connection::open` 不会创建父目录 —— data/ 缺失时落库会静默返回 None
    let dir = handle.path().app_data_dir().expect("app_data_dir");
    std::fs::create_dir_all(dir.join("data")).expect("create data dir");
    handle
}

/// T9｜`persist_turn_history` 必须写 `turn_id` 与 `meta`（2026-09-23 裁决 D6-(d)/(d2)）。
///
/// 此前 assistant 行 `turn_id` 恒 NULL ⇒ 会话分叉的 `through_turn`/`before_turn`
/// 边界对 assistant 行恒真（会把 T 之后的助手回复也复制进去）。
#[tokio::test]
async fn test_persist_turn_history_writes_turn_id_and_meta() {
    let _store_lock = crate::config::test_store_lock();
    let handle = mock_handle();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let sid = format!("t9_s_{nonce}");

    let rowid = persist_turn_history(
        &handle,
        &sid,
        "local",
        "这是助手的一条回复",
        None,
        Some("turn-abc".to_string()),
        Some(r#"{"model":"m","provider":"p","turn_kind":"normal","status":"ok"}"#.to_string()),
    )
    .await;
    assert!(rowid.is_some(), "非空回复必须落库");

    let dir = handle.path().app_data_dir().expect("app_data_dir");
    let conn = Connection::open(dir.join("data").join("yeli.db")).expect("open");
    let (turn_id, meta): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT turn_id, meta FROM chat_history WHERE id = ?1",
            [rowid.unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("row");
    assert_eq!(turn_id.as_deref(), Some("turn-abc"));
    let meta = meta.expect("meta 非空");
    let v: serde_json::Value = serde_json::from_str(&meta).expect("meta 必须合法 JSON");
    assert_eq!(v["turn_kind"], "normal");
    assert!(!meta.contains("sk-"), "meta 不得带密钥: {meta}");
}

/// T10｜失败回合的 partial 落库：走**真实落库路径**写 `status=failed`，
/// 且该行**可被全量记录检索命中**（索引与持久化端到端接通）。
#[tokio::test]
async fn test_failed_turn_partial_is_persisted_and_searchable() {
    let _store_lock = crate::config::test_store_lock();
    let handle = mock_handle();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let sid = format!("t10_s_{nonce}");

    let partial = format!("超时前已经生成的那半句话{nonce}美式咖啡");
    let rowid = persist_turn_history(
        &handle,
        &sid,
        "local",
        &partial,
        None,
        Some(format!("turn-{nonce}")),
        Some(r#"{"turn_kind":"normal","status":"failed"}"#.to_string()),
    )
    .await
    .expect("失败回合的 partial 必须落库");

    // ① 行确实在，且状态是 failed
    let dir = handle.path().app_data_dir().expect("app_data_dir");
    let conn = Connection::open(dir.join("data").join("yeli.db")).expect("open");
    let meta: String = conn
        .query_row(
            "SELECT meta FROM chat_history WHERE id = ?1",
            [rowid],
            |r| r.get(0),
        )
        .expect("row");
    assert!(meta.contains("\"failed\""), "状态应为 failed: {meta}");

    // ② 端到端：该行能经 FTS 索引被检索到（触发器在 persist 路径已被 ensure）
    let hits =
        crate::chat_index::archive_search(&conn, &crate::chat_index::ChatQuery::new("美式咖啡"))
            .expect("archive search");
    assert_eq!(hits.len(), 1, "失败回合的原文也必须可检索: {hits:?}");
    assert!(hits[0].by_fts, "应走 FTS（说明触发器随 persist 路径就位）");
    assert_eq!(hits[0].session_id, sid);
}

/// 真实注册表 → 持久化 JSON；同时覆盖 ASCII、多字节及纯空白正文段。
#[test]
fn test_registry_order() {
    use crate::session_loop::types::TurnPartsRegistry;
    for (text_a, text_b) in [("textA", "textB"), ("中é𐍈", "e\u{301}尾\n"), (" \n", "\t ")] {
        let reg = TurnPartsRegistry::default();
        reg.start_reasoning("turn");
        reg.add_reasoning("turn", "思考");
        reg.add_reasoning("turn", "一");
        reg.add_text("turn", text_a);
        reg.mark_tool("turn", "c1", "read", "{}");
        reg.finish_tool("turn", "c1", "done", "ok");
        reg.add_reasoning("turn", "思考二");
        reg.add_text("turn", text_b);
        let parts = reg.read_clear("turn").expect("collected parts");
        assert_eq!(parts.text_len, text_a.len() + text_b.len());
        assert_eq!(
            parts
                .reasoning
                .iter()
                .map(|r| (r.text.as_str(), r.offset, r.tools_before))
                .collect::<Vec<_>>(),
            vec![("思考一", 0, 0), ("思考二", text_a.len(), 1)]
        );
        let json = rebuild_parts_json(&format!("{text_a}{text_b}"), &parts).expect("parts");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value,
            serde_json::json!([
                { "kind": "reasoning", "text": "思考一" },
                { "kind": "text", "text": text_a },
                { "kind": "tool", "tool": {
                    "id": "c1", "name": "read", "argsBrief": "{}", "args": "{}",
                    "status": "done", "detail": "ok"
                } },
                { "kind": "reasoning", "text": "思考二" },
                { "kind": "text", "text": text_b }
            ])
        );
        assert!(reg.read_clear("turn").is_none());
    }
}

#[test]
fn test_registry_same_offset() {
    use crate::session_loop::types::TurnPartsRegistry;
    let reg = TurnPartsRegistry::default();
    reg.add_reasoning("turn", "工具前");
    reg.mark_tool("turn", "c1", "read", "{}");
    reg.finish_tool("turn", "c1", "done", "ok");
    reg.add_reasoning("turn", "完成工具后");
    reg.mark_tool("turn", "running", "read", "{}");
    reg.add_reasoning("turn", "运行工具后");
    reg.mark_tool("turn", "c3", "read", "{}");
    reg.finish_tool("turn", "c3", "failed", "error");
    reg.add_reasoning("turn", "最后工具后");
    let parts = reg.read_clear("turn").expect("collected parts");
    assert!(parts.reasoning.iter().all(|r| r.offset == 0));
    assert_eq!(
        parts
            .reasoning
            .iter()
            .map(|r| r.tools_before)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    let json = rebuild_parts_json("", &parts).expect("parts");
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let arr = value.as_array().unwrap();
    assert_eq!(
        arr.iter()
            .map(|p| p["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            "reasoning",
            "tool",
            "reasoning",
            "reasoning",
            "tool",
            "reasoning"
        ]
    );
    assert_eq!(arr[0]["text"], "工具前");
    assert_eq!(arr[1]["tool"]["id"], "c1");
    assert_eq!(arr[2]["text"], "完成工具后");
    assert_eq!(arr[3]["text"], "运行工具后");
    assert_eq!(arr[4]["tool"]["id"], "c3");
    assert_eq!(arr[4]["tool"]["status"], "failed");
    assert_eq!(arr[5]["text"], "最后工具后");
    assert!(!json.contains("running"));
}

#[test]
fn test_registry_starts() {
    use crate::session_loop::types::TurnPartsRegistry;
    let reg = TurnPartsRegistry::default();
    reg.start_reasoning("turn"); // 空 Start/End，可省略
    reg.start_reasoning("turn");
    reg.add_reasoning("turn", "第一段");
    // End 无素材；下一次 Start 必须隔开相同 offset/tools_before 的两段。
    reg.start_reasoning("turn");
    reg.add_reasoning("turn", "第二");
    reg.add_reasoning("turn", "段");
    reg.add_text("turn", " \n");
    reg.add_reasoning("turn", "正文后"); // 缺 Start 时，offset 变化也应新建段
    reg.add_text("turn", "\t");
    reg.start_reasoning("turn"); // 尾部空段不能吞掉正文
    let parts = reg.read_clear("turn").expect("collected parts");
    let json = rebuild_parts_json(" \n\t", &parts).expect("parts");
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        value,
        serde_json::json!([
            { "kind": "reasoning", "text": "第一段" },
            { "kind": "reasoning", "text": "第二段" },
            { "kind": "text", "text": " \n" },
            { "kind": "reasoning", "text": "正文后" },
            { "kind": "text", "text": "\t" }
        ])
    );
}

#[test]
fn test_registry_utf8() {
    use crate::session_loop::types::TurnPartsRegistry;
    let reg = TurnPartsRegistry::default();
    reg.add_text("turn", "中");
    reg.add_reasoning("turn", "一");
    reg.mark_tool("turn", "c1", "read", "{}");
    reg.finish_tool("turn", "c1", "done", "ok");
    reg.add_text("turn", "é");
    reg.add_reasoning("turn", "二");
    reg.add_text("turn", "𐍈");
    reg.add_reasoning("turn", "三");
    reg.add_text("turn", "尾 \n");
    reg.add_reasoning("turn", "四");
    let mut parts = reg.read_clear("turn").expect("collected parts");
    // 在真实素材上注入坏 offset，验证 UTF-8 floor、越界 clamp、游标不回退。
    parts.reasoning[0].offset = 4; // é 中间，floor → 3
    parts.marks[0].offset = 6; // 四字节字符中间，floor → 5
    parts.reasoning[1].offset = 1; // 中 中间，floor → 0，不回退
    parts.reasoning[2].offset = usize::MAX;
    parts.reasoning[3].offset = 10; // 尾 中间，不回退
    let text = "中é𐍈尾 \n";
    let json = rebuild_parts_json(text, &parts).expect("parts");
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let arr = value.as_array().unwrap();
    assert_eq!(arr[0]["text"], "中");
    assert_eq!(arr[2]["text"], "é");
    assert_eq!(arr[5]["text"], "𐍈尾 \n");
    let body: String = arr
        .iter()
        .filter(|p| p["kind"] == "text")
        .map(|p| p["text"].as_str().unwrap())
        .collect();
    assert_eq!(body, text, "正文逐字无损");
    let reasoning: String = arr
        .iter()
        .filter(|p| p["kind"] == "reasoning")
        .map(|p| p["text"].as_str().unwrap())
        .collect();
    assert_eq!(reasoning, "一二三四");
}

#[tokio::test]
async fn test_registry_reasoning_only() {
    use crate::session_loop::types::TurnPartsRegistry;
    let _store_lock = crate::config::test_store_lock();
    let handle = mock_handle();
    let reg = TurnPartsRegistry::default();
    reg.start_reasoning("empty");
    let empty = reg.read_clear("empty").expect("empty start");
    assert!(rebuild_parts_json("", &empty).is_none());
    assert!(persist_turn_history(
        &handle,
        "reasoning-only",
        "local",
        "",
        Some(empty),
        None,
        None
    )
    .await
    .is_none());

    reg.start_reasoning("turn");
    reg.add_reasoning("turn", "只有思考");
    let parts = reg.read_clear("turn").expect("collected parts");
    let expected = serde_json::json!([{ "kind": "reasoning", "text": "只有思考" }]);
    let json = rebuild_parts_json("", &parts).expect("reasoning parts");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).unwrap(),
        expected
    );
    let rowid = persist_turn_history(
        &handle,
        "reasoning-only",
        "local",
        "",
        Some(parts),
        Some("turn".into()),
        None,
    )
    .await
    .expect("纯思考必须落库");
    let dir = handle.path().app_data_dir().expect("app_data_dir");
    let conn = Connection::open(dir.join("data").join("yeli.db")).expect("open isolated db");
    let (content, json): (String, String) = conn
        .query_row(
            "SELECT content, parts FROM chat_history WHERE id = ?1",
            [rowid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("persisted row");
    assert!(content.is_empty());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).unwrap(),
        expected
    );
}

fn mk_parts() -> TurnParts {
    TurnParts {
        text_len: 30,
        reasoning: vec![crate::session_loop::types::ReasoningMark {
            text: "让我想想".into(),
            offset: 0,
            tools_before: 0,
        }],
        marks: vec![
            crate::session_loop::types::ToolMark {
                id: "c1".into(),
                name: "read".into(),
                args: "{\"path\":\"a.txt\"}".into(),
                offset: 10,
                status: "done".into(),
                detail: "内容".into(),
            },
            crate::session_loop::types::ToolMark {
                id: "c2".into(),
                name: "write".into(),
                args: "{}".into(),
                offset: 25,
                status: "failed".into(),
                detail: "权限不足".into(),
            },
            crate::session_loop::types::ToolMark {
                id: "c3".into(),
                name: "bash".into(),
                args: "{}".into(),
                offset: 30,
                status: "running".into(),
                detail: String::new(),
            },
        ],
    }
}

#[test]
fn test_rebuild_parts_json_slices_by_offset() {
    // 10 字符文本 + read(10) + 15 字符文本 + write(25) + 尾文本；running 工具不落库
    let text = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"; // 36 chars
    let json = rebuild_parts_json(text, &mk_parts()).expect("parts");
    let v: serde_json::Value = serde_json::from_str(&json).expect("valid json");
    let arr = v.as_array().expect("array");
    let kinds: Vec<&str> = arr.iter().map(|x| x["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        vec!["reasoning", "text", "tool", "text", "tool", "text"]
    );
    // reasoning 开头
    assert_eq!(arr[0]["text"], "让我想想");
    // text 段切分（offset 10 → 前 10 字符；offset 25 → 10..25；25.. 尾段）
    assert_eq!(arr[1]["text"], "0123456789");
    assert_eq!(arr[2]["tool"]["name"], "read");
    assert_eq!(arr[3]["text"], "ABCDEFGHIJKLMNO");
    assert_eq!(arr[4]["tool"]["status"], "failed");
    assert_eq!(arr[5]["text"], "PQRSTUVWXYZ");
    // 工具参数：argsBrief（120 字，前端渲染用）与 args（全文，归档用）都落库
    assert_eq!(arr[2]["tool"]["argsBrief"], "{\"path\":\"a.txt\"}");
    assert_eq!(arr[2]["tool"]["args"], "{\"path\":\"a.txt\"}");
    // running 工具（c3）不落库
    assert!(!json.contains("bash"));
}

/// 工具参数不再只留 120 字开头（2026-09-23 裁决 D6-(b)）：`args` 必须带全文。
#[test]
fn test_rebuild_parts_json_keeps_full_tool_args() {
    let long_args = format!("{{\"content\":\"{}\"}}", "很长的参数内容".repeat(200));
    let p = TurnParts {
        text_len: 4,
        marks: vec![crate::session_loop::types::ToolMark {
            id: "c1".into(),
            name: "write".into(),
            args: long_args.clone(),
            offset: 4,
            status: "done".into(),
            detail: "ok".into(),
        }],
        ..Default::default()
    };
    let json = rebuild_parts_json("结果文本", &p).expect("parts");
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let tool = v
        .as_array()
        .and_then(|a| a.iter().find(|x| x["kind"] == "tool"))
        .expect("应有 tool 段");
    assert_eq!(
        tool["tool"]["argsBrief"].as_str().unwrap().chars().count(),
        120,
        "argsBrief 保持 120 字截断（前端既有契约）"
    );
    assert_eq!(
        tool["tool"]["args"].as_str().unwrap(),
        long_args,
        "args 必须保留工具参数全文"
    );
}

/// 超长参数仍要有个上限（8192 字符），避免归档被单条巨型参数撑爆。
#[test]
fn test_rebuild_parts_json_caps_absurdly_long_args() {
    let huge = "字".repeat(MAX_TOOL_ARGS_CHARS + 500);
    let p = TurnParts {
        text_len: 3,
        marks: vec![crate::session_loop::types::ToolMark {
            id: "c1".into(),
            name: "write".into(),
            args: huge,
            offset: 3, // 「结」占 0..3，3 是字符边界 → 前段「结」+ tool + 尾段
            status: "done".into(),
            detail: "ok".into(),
        }],
        ..Default::default()
    };
    let json = rebuild_parts_json("结果文本", &p).expect("parts");
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let tool = v
        .as_array()
        .and_then(|a| a.iter().find(|x| x["kind"] == "tool"))
        .expect("应有 tool 段");
    assert_eq!(
        tool["tool"]["args"].as_str().unwrap().chars().count(),
        MAX_TOOL_ARGS_CHARS
    );
}

#[test]
fn test_rebuild_parts_json_no_tools_single_text() {
    let p = TurnParts::default();
    let json = rebuild_parts_json("你好世界", &p).expect("parts");
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v[0]["kind"], "text");
    assert_eq!(v[0]["text"], "你好世界");
}

#[test]
fn test_rebuild_parts_json_empty_returns_none() {
    // 无文本无工具 → None（空回合不落库）
    assert!(rebuild_parts_json("", &TurnParts::default()).is_none());
    // 无文本但有工具（纯工具回合）→ Some（tool parts 是消息内容，必须落库）
    let json = rebuild_parts_json("", &mk_parts()).expect("纯工具回合应有 parts");
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let arr = v.as_array().unwrap();
    let kinds: Vec<&str> = arr.iter().map(|x| x["kind"].as_str().unwrap()).collect();
    // reasoning + 2 个 tool（running 不落库），无 text
    assert_eq!(kinds, vec!["reasoning", "tool", "tool"]);
}

/// e2e 实测 panic 回归：offset 落在多字节字符中间（字节 529 在「的」内）→
/// 旧实现 reply_text[cursor..off] 直接 panic；新实现 floor 到字符边界安全切片。
#[test]
fn test_rebuild_parts_json_offset_inside_multibyte_char_no_panic() {
    let text = "夜璃的思考与工作过程汇报文本内容比较长的时候会被切分";
    let p = TurnParts {
        text_len: text.len(),
        marks: vec![crate::session_loop::types::ToolMark {
            id: "c1".into(),
            name: "todo".into(),
            args: "{}".into(),
            offset: 529, // 故意落在字符中间（text 长度不足时先 clamp）
            status: "done".into(),
            detail: "ok".into(),
        }],
        ..Default::default()
    };
    // clamp 到 len + floor 边界 → 不 panic；offset=len → 整段文本 + 工具在后
    let json = rebuild_parts_json(text, &p).expect("parts");
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v[0]["kind"], "text");
    assert_eq!(v[0]["text"], text);
    assert_eq!(v[1]["kind"], "tool");

    // 真实场景：短中文文本 + 字节 offset 落字符中间
    let text2 = "你好世界的前半段"; // 每字 3 字节
    let p2 = TurnParts {
        text_len: text2.len(),
        marks: vec![crate::session_loop::types::ToolMark {
            id: "c2".into(),
            name: "todo".into(),
            args: "{}".into(),
            offset: 7, // 「世」(6..9) 中间
            status: "done".into(),
            detail: "ok".into(),
        }],
        ..Default::default()
    };
    let json2 = rebuild_parts_json(text2, &p2).expect("parts");
    let v2: serde_json::Value = serde_json::from_str(&json2).unwrap();
    // floor(7) → 6：前段完整切片「你好」
    assert_eq!(v2[0]["kind"], "text");
    assert_eq!(v2[0]["text"], "你好");
    assert_eq!(v2[1]["tool"]["name"], "todo");
    assert_eq!(v2[2]["text"], "世界的前半段");
}

/// 增长采样按 **DATETIME 文本**算龄，不是整数 epoch。
///
/// 后半段是**负向对照**：同一批数据用 `created_at < ?整数epoch` 去查会得到 0——
/// SQLite 里 INTEGER 恒小于 TEXT，那条"清理"写了等于没写。把这半边也写进断言，
/// 是为了让下一个改这里的人看见坑的形状，而不是只看见我的写法通过了。
#[test]
fn test_growth_sample_counts_by_datetime_not_epoch() {
    let conn = Connection::open_in_memory().unwrap();
    ensure_chat_history_schema(&conn).unwrap();
    let marker = "不得出现在采样里的原文内容";
    for age in [45i64, 2] {
        conn.execute(
            "INSERT INTO chat_history (role, content, created_at) \
             VALUES ('user', ?1, datetime('now', ?2))",
            rusqlite::params![marker, format!("-{age} day")],
        )
        .unwrap();
    }
    let s = growth_sample(&conn).expect("有表有行就该采到");
    assert_eq!(s.rows, 2);
    assert_eq!(
        s.rows_over_probe, 1,
        "45 天前那行该落进 {GROWTH_PROBE_DAYS} 天窗口，2 天前的那行不该"
    );
    assert!(
        s.span_days >= 43,
        "跨度算错（实测 {} 天）——julianday 没吃到 DATETIME 文本？",
        s.span_days
    );

    // 负向对照：整数 epoch 口径恒不命中
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let naive: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM chat_history WHERE created_at < ?1",
            [now_secs - 30 * 86_400],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        naive, 0,
        "整数 epoch 对照失效——本表的 created_at 不再是 datetime 文本了？"
    );

    // 隐私：采样文本里不许出现任何行内容（本表是全文对话原文）
    let line = s.line();
    assert!(
        !line.contains(marker) && !line.contains("不得出现"),
        "采样文本泄漏了行内容: {line}"
    );
}

/// 表还不存在 ⇒ 不打采样（宁缺不假 0）
#[test]
fn test_growth_sample_absent_table_returns_none() {
    let conn = Connection::open_in_memory().unwrap();
    assert!(growth_sample(&conn).is_none());
}

/// 包一层真路径的运行时证据：`log_growth_sample` 打开的必须就是 app_data_dir 下
/// 那个 `data/yeli.db`。这条不是摆设——路径写错（少一层 `data/`、或写成别的文件名）
/// 时函数**什么都不打**也**什么都不报**，"没接通"与"接通了但库里确实没逾期行"
/// 在日志里长得一模一样。返回样本就是为了这里能断言。
#[test]
fn test_log_growth_sample_reads_the_app_db() {
    let _store_lock = crate::config::test_store_lock();
    let handle = mock_handle(); // 已建好 data/
    let dir = handle.path().app_data_dir().expect("app_data_dir");
    let db_path = dir.join("data").join("yeli.db");

    // 先按生产路径建表并塞一条 45 天前的行
    {
        let conn = Connection::open(&db_path).expect("open app db");
        ensure_chat_history_schema(&conn).expect("ensure schema");
        conn.execute(
            "INSERT INTO chat_history (role, content, created_at) \
             VALUES ('user', 'growth-probe 行', datetime('now','-45 day'))",
            [],
        )
        .expect("insert");
    }

    let s = log_growth_sample(&handle).expect("按 app 路径应当采到样本");
    assert!(s.db_kb > 0, "库体积为 0 ⇒ PRAGMA 没读到东西");
    assert!(
        s.rows_over_probe >= 1,
        "刚插入的 45 天前的行该被探针数到（实得 {}）",
        s.rows_over_probe
    );
    // 与"自己打开同一个文件再查"逐字相等 ⇒ 它读的确实是这个库
    let direct = {
        let conn = Connection::open(&db_path).expect("reopen");
        growth_sample(&conn).expect("direct sample")
    };
    assert_eq!(s.rows, direct.rows);
    assert_eq!(s.db_kb, direct.db_kb);
}
