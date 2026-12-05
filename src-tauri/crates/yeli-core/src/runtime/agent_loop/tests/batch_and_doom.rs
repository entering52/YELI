//! agent_loop 测试 · batch_and_doom（自原 `agent_loop.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

/// D8 现状锁定（2026-09-17）：**链② 的语义是「只累计、从不清零」**——与本仓库另一条
/// 「连续失败」链（`track_tool_failure` 的 map，**任一工具成功即清零**）不是同一条。
///
/// 为什么必须钉住：链② 驱动 `GoalStep → 回合级 Err`（决定 GoalEngine 是否判该步骤失败），
/// 而它此前**零测试覆盖**。最危险的改法是把链① 合并进来——触发条件会从「累计 3」变成
/// 「连续 3」，**且不会让任何测试变红**。本测试用「中间插一个空批」把语义锁死。
#[test]
fn test_turn_failure_chain_accumulates_without_reset() {
    let mut chain = TurnFailureChain::new();
    assert!(!chain.record(vec!["e1".into()]), "第 1 批失败不达阈值");
    assert!(!chain.record(Vec::new()), "空批（本批无失败）不得触发升级");
    assert_eq!(
        chain.errors().len(),
        1,
        "空批不得清空累计——「本批没失败」≠「失败链中断」"
    );
    assert!(!chain.record(vec!["e2".into()]), "累计 2 < 阈值 3");
    assert_eq!(
        chain.errors()[0],
        "e1",
        "既有条目必须仍在（若改成「成功即清零」，此处会丢）"
    );
    assert!(
        chain.record(vec!["e3".into()]),
        "累计 3 达阈值 → 触发模板汇报兜底与 GoalStep 升级"
    );
    assert_eq!(chain.errors().len(), 3);
    assert_eq!(
        TOOL_ERROR_REPORT_THRESHOLD, 3,
        "阈值锁定：改它必须是有意的（链② 的触发条件 = 本回合累计失败数）"
    );
}

// ---------- Y13：dispatch 失败契约（3 连败汇报的数据源） ----------

/// dispatch 失败 → **不中断本批**（Y12），失败文本经 `BatchOutcome.tool_errors`
/// 上浮给调用方累计（调用方据阈值生成汇报文本）。
///
/// 2026-09-19 刀 1：靶心从 `execute_tool_loop` **下沉到 `execute_tool_batch`**——
/// 本测试断言的全部是**批内**契约（失败不中断、errors 供累计、ToolError 事件），
/// 与轮次预算 / 反馈轮无关，故不经整个循环触发。
#[tokio::test]
async fn test_execute_tool_batch_returns_tool_error_on_dispatch_failure() {
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_STREAM, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let request = make_request(vec![tool_def("rm_evil", DangerLevel::Forbidden)]);
    let calls: Vec<(&str, &str, &str)> = vec![("call-1", "rm_evil", "{}")];
    let batch = execute_tool_batch::<tauri::test::MockRuntime>(
        &handle,
        &request,
        &calls,
        &CancelToken::new(),
    )
    .await;

    let err = batch
        .tool_errors
        .first()
        .expect("应携带 tool_errors 供调用方累计");
    assert!(err.contains("禁止执行"), "err={err}");
    // 前端仍收到 ToolError 事件（Y12 通知语义保留）
    let payload = rx.try_recv().expect("应收到 ToolError 事件");
    assert!(payload.contains("ToolError"), "payload={payload}");
}

// ---------- 未执行调用补合成结果（2026-08-22 对齐 dsh appendSkippedToolCall） ----------

/// Y13b 三连败中断：第 4 个未执行调用应有合成 skipped 结果——
/// assistant_msg 携带全部 tool_calls，反馈轮必须每个 id 都有配对 tool 消息（协议有效性），
/// 且前端/registry 条目必须终态化（不再永远 running）。
///
/// 2026-09-19 刀 1：靶心下沉到 `execute_tool_batch`（Y13b 是**批内**中断）。
#[tokio::test]
async fn test_y13b_stop_gives_skipped_calls_synthetic_results() {
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_STREAM, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    // 4 个 Forbidden 工具（未知工具 → 非并发安全 → 串行）：前 3 连败触发 Y13b，
    // 第 4 个未启动。request_id 唯一化隔离全局失败计数器（并行测试不互踩）。
    let mut request = make_request(vec![
        tool_def("rm_a", DangerLevel::Forbidden),
        tool_def("rm_b", DangerLevel::Forbidden),
        tool_def("rm_c", DangerLevel::Forbidden),
        tool_def("rm_d", DangerLevel::Forbidden),
    ]);
    request.request_id = "test-y13b-synth".into();
    let calls: Vec<(&str, &str, &str)> = vec![
        ("call-a", "rm_a", "{}"),
        ("call-b", "rm_b", "{}"),
        ("call-c", "rm_c", "{}"),
        ("call-d", "rm_d", "{}"),
    ];
    let batch = execute_tool_batch::<tauri::test::MockRuntime>(
        &handle,
        &request,
        &calls,
        &CancelToken::new(),
    )
    .await;

    let mut payloads = Vec::new();
    while let Ok(p) = rx.try_recv() {
        payloads.push(p);
    }
    // 3 个真实失败 + 1 个合成 skipped = 4 个 tool_call_id 全部终态化
    let errors = payloads.iter().filter(|p| p.contains("ToolError")).count();
    assert_eq!(errors, 4, "每个 tool_call_id 都应有终态事件: {payloads:?}");
    let skipped = payloads
        .iter()
        .filter(|p| p.contains("tool call skipped"))
        .count();
    assert_eq!(
        skipped, 1,
        "未执行的 call-d 应有 1 条合成 skipped 结果: {payloads:?}"
    );
    // 合成结果不计入 tool_errors（Y12 汇报阈值语义不变——skipped 不是 dispatch 失败）
    assert_eq!(
        batch.tool_errors.len(),
        3,
        "tool_errors 只含 3 个真实失败: {:?}",
        batch.tool_errors
    );
}

/// 用户取消合成结果（emit_aborted_skips）的靶心测试已随函数迁至
/// `runtime/cancel_repair.rs`（2026-11-02 修复1，断言逐字未改）。

// ---------- 批内去重 + doom-loop 检测（2026-08-21 调优） ----------

/// canonical_args：JSON 键序无关（BTreeMap 重序列化），解析失败退回原始串。
#[test]
fn test_canonical_args_key_order_insensitive() {
    let a = canonical_args(r#"{"path":"a.txt","offset":10}"#);
    let b = canonical_args(r#"{"offset":10,"path":"a.txt"}"#);
    assert_eq!(a, b, "键序不同的等价 JSON 应产生相同签名");
    // 非 JSON 原样返回（字节级比较）
    assert_eq!(canonical_args("not json"), "not json");
    assert_eq!(canonical_args(""), "");
}

/// record_doom_signatures：同一签名累计第 3 次起返回警告（QwenPaw window=3），
/// 不同签名不累计；clear 后重新计数；空 request_id 不跟踪。
#[test]
fn test_record_doom_signatures_threshold_and_cleanup() {
    let req_id = "doom-test-req-1";
    let calls = [("id-1", "read", r#"{"path":"a.txt"}"#)];
    assert!(
        record_doom_signatures(req_id, &calls).is_none(),
        "第 1 次不触发"
    );
    assert!(
        record_doom_signatures(req_id, &calls).is_none(),
        "第 2 次不触发"
    );
    let note = record_doom_signatures(req_id, &calls).expect("第 3 次应返回 doom 警告");
    assert!(note.contains("read"), "警告应包含工具名: {note}");
    assert!(note.contains("3"), "警告应包含次数: {note}");
    // 第 4 次仍触发（持续警告）
    assert!(record_doom_signatures(req_id, &calls).is_some());
    // 不同签名不受影响
    let other = [("id-2", "read", r#"{"path":"b.txt"}"#)];
    assert!(record_doom_signatures(req_id, &other).is_none());
    // 清理后重新计数
    clear_doom_call_counts(req_id);
    assert!(
        record_doom_signatures(req_id, &calls).is_none(),
        "清理后从零开始"
    );
    clear_doom_call_counts(req_id);
    // 空 request_id 不跟踪（旧测试路径）
    assert!(record_doom_signatures("", &calls).is_none());
}

/// D2 观测：`canonical_targets` 表驱动用例（含对抗输入与多目标展开）。
#[test]
fn test_canonical_targets_mapping() {
    let cases: &[(&str, &str, &[&str])] = &[
        ("read", r#"{"path":"src/a.rs","offset":0}"#, &["src/a.rs"]),
        ("read", r#"{"offset":0,"path":"src/a.rs"}"#, &["src/a.rs"]), // 键序无关
        ("write", r#"{"path":"a.txt","content":"x"}"#, &["a.txt"]),
        ("edit", r#"{"path":"a.txt"}"#, &["a.txt"]),
        ("delete_file", r#"{"path":"src/a.rs"}"#, &["src/a.rs"]),
        ("list_files", r#"{"path":"src"}"#, &["src"]),
        ("glob", r#"{"pattern":"**/*.rs","path":"src"}"#, &["src"]),
        ("grep", r#"{"pattern":"x","path":"src"}"#, &["src"]),
        ("bash", r#"{"command":"cargo test --lib"}"#, &["cargo"]),
        ("bash", r#"{"command":"cargo.exe test"}"#, &["cargo"]),
        // 大小写不敏感去 `.exe`（D-b 修复：`FOO.EXE` 与 `foo` 必须是同一 target）
        ("bash", r#"{"command":"FOO.EXE run"}"#, &["foo"]),
        // 通用启动器（D2 裁定 R1-1）：不承载"目标"语义 → 返空，不进账本
        ("bash", r#"{"command":"cd /d D:/x && cargo test"}"#, &[]),
        ("shell", r#"{"command":"npx some-tool --flag"}"#, &[]),
        ("shell", r#"{"command":"powershell -c ls"}"#, &[]),
        ("bash", r#"{"command":"C:/tools/node.exe -v"}"#, &[]),
        // 带空格的引号路径（首 token 启发式会取到 `"C:/Program` —— 必须先剥引号段）
        (
            "shell",
            r#"{"command":"\"C:/Program Files/Git/bin/git.exe\" status"}"#,
            &["git"],
        ),
        (
            "webfetch",
            r#"{"url":"https://a.com/x"}"#,
            &["https://a.com/x"],
        ),
        ("websearch", r#"{"query":"rust"}"#, &["rust"]),
        ("task_get", r#"{"task_id":"t-1"}"#, &["t-1"]),
        ("task_stop", r#"{"task_id":"t-1"}"#, &["t-1"]),
        // 多目标：**展开为集合**（不拼复合串 → 无分隔符碰撞/长度问题）；
        // `source ∪ target`（D2 裁定 R2-2：`move=true` 时被销毁的是 source）
        (
            "copy_files",
            r#"{"items":[{"source":"a","target":"b"},{"source":"c","target":"d"}]}"#,
            &["a", "b", "c", "d"],
        ),
        (
            "copy_files",
            r#"{"items":[{"source":"c","target":"d"},{"source":"a","target":"b"}]}"#,
            &["a", "b", "c", "d"], // 顺序无关（集合天然有序化）
        ),
        (
            "task_wait",
            r#"{"task_ids":["t2","t1","t2"]}"#,
            &["t1", "t2"],
        ),
        // ── 认不出 → 空（不 fallback 到原始串）──
        ("read", r#"{"path":""}"#, &[]),
        ("read", r#"{"path":"   "}"#, &[]),
        ("read", r#"{"nope":1}"#, &[]),
        ("read", "not json", &[]),
        ("read", r#"{"path":123}"#, &[]),
        // 非对象 JSON（对象字段访问天然返回 None，但要钉住）
        ("read", "null", &[]),
        ("read", "[]", &[]),
        ("read", r#""str""#, &[]),
        ("read", "123", &[]),
        // 命令只有引号 / 空白 → 空（否则 key 会塌缩成 `bash|`）
        ("bash", r#"{"command":""}"#, &[]),
        ("bash", r#"{"command":"   "}"#, &[]),
        ("bash", r#"{"command":"\"\""}"#, &[]),
        // 未纳入映射 / 有意不映射
        ("memory", r#"{"query":"x"}"#, &[]),
        ("apply_patch", r#"{"patch":"x"}"#, &[]),
        ("task_create", r#"{"title":"x"}"#, &[]),
        ("task_list", r#"{}"#, &[]),
        ("copy_files", r#"{"items":[]}"#, &[]),
        ("task_wait", r#"{"task_ids":[]}"#, &[]),
    ];
    for (tool, args, want) in cases {
        assert_eq!(
            canonical_targets(tool, args),
            want.to_vec(),
            "tool={tool} args={args}"
        );
    }
}

/// D2 观测回归锚（子 agent 裁定 R1/F2）：**批内先对 (tool, target) 去重 → 每批每 target 最多 +1**。
/// 若不按批去重，同一响应里对同一文件的多个不同参数调用会让 target 第一批就跨阈值——
/// 那是**正常的多操作**，不是循环，会假性抬高 D2 的收益。
#[test]
fn test_observe_doom_targets_counts_per_batch_not_per_call() {
    let req = "d2-obs-per-batch";
    // 同一批（一次 unique_calls 调用）里对同一 target 的 3 个不同参数调用
    let same_batch = [
        ("id1", "read", r#"{"path":"a.rs","offset":0}"#),
        ("id2", "read", r#"{"path":"a.rs","offset":10}"#),
        ("id3", "read", r#"{"path":"a.rs","offset":20}"#),
    ];
    record_doom_signatures(req, &same_batch);
    let lines = observe_doom_targets(req, &same_batch);
    assert!(
        lines.is_empty(),
        "同一批内的多次调用不得跨阈值（批内按 target 去重）: {lines:?}"
    );
    // 三批（各含一次该 target 的调用）→ 第 3 批跨越阈值，恰好 1 行
    let mut got: Vec<String> = Vec::new();
    for args in [
        r#"{"path":"a.rs","offset":0}"#,
        r#"{"path":"a.rs","offset":10}"#,
        r#"{"path":"a.rs","offset":20}"#,
    ] {
        let c = [("id", "read", args)];
        record_doom_signatures(req, &c);
        got.extend(observe_doom_targets(req, &c));
    }
    assert_eq!(got.len(), 1, "应恰在跨过阈值那一次产出观测行: {got:?}");
    assert!(
        got[0].starts_with("D2OBS "),
        "观测行需带稳定前缀: {}",
        got[0]
    );
    assert!(got[0].contains("n=3"), "{}", got[0]);
    assert!(
        got[0].contains("legacy_reached=false"),
        "arg 级签名各自只 1 次 → 现状不会报警（= 改键的增益）: {}",
        got[0]
    );
    // 跨阈值只记一次（第 4 批不再记）
    let c4 = [("id", "read", r#"{"path":"a.rs","offset":99}"#)];
    record_doom_signatures(req, &c4);
    assert!(
        observe_doom_targets(req, &c4).is_empty(),
        "同一 key 每回合只在跨阈值那一次记"
    );
    // 汇总：crossings=1 gains=1
    let sum = take_doom_target_summary(req).expect("应有汇总行");
    assert!(
        sum.contains("crossings=1") && sum.contains("gains=1"),
        "{sum}"
    );
    // 清理同点生效（行为断言做不到，用测试专用访问器）
    clear_doom_call_counts(req);
    assert_eq!(doom_target_debug_len(req), 0, "清理后观测账本应为空");
    assert!(take_doom_target_summary(req).is_none(), "汇总也应被清掉");
}

/// D2 观测：**完全相同的 args** 时 target 与 legacy 同时达阈值 → 仍记一行（口径：所有跨越都记）
/// 但 `legacy_reached=true`（= 现状也会报警，不计入增益）；未映射工具永不记。
#[test]
fn test_observe_doom_targets_logs_all_crossings_and_skips_unmapped() {
    let req = "d2-obs-identical";
    let same = [("id", "write", r#"{"path":"b.rs","content":"x"}"#)];
    let mut lines: Vec<String> = Vec::new();
    for _ in 0..4 {
        record_doom_signatures(req, &same);
        lines.extend(observe_doom_targets(req, &same));
    }
    assert_eq!(lines.len(), 1, "越过阈值恰一次 → 一行: {lines:?}");
    assert!(
        lines[0].contains("legacy_reached=true"),
        "legacy 也已达阈值 → 现状就会报警，不算增益: {}",
        lines[0]
    );
    let sum = take_doom_target_summary(req).expect("汇总");
    assert!(
        sum.contains("crossings=1") && sum.contains("gains=0"),
        "重叠不应计入 gains: {sum}"
    );
    clear_doom_call_counts(req);

    // 未映射工具（无 target）→ 永不记
    let req2 = "d2-obs-unmapped";
    let unmapped = [("id", "memory", r#"{"query":"x"}"#)];
    let mut l2: Vec<String> = Vec::new();
    for _ in 0..5 {
        l2.extend(observe_doom_targets(req2, &unmapped));
    }
    assert!(l2.is_empty(), "无 target 的工具不应产观测行: {l2:?}");
    assert!(take_doom_target_summary(req2).is_none(), "无跨越不应有汇总");
    clear_doom_call_counts(req2);

    // 空 request_id 不跟踪
    assert!(observe_doom_targets("", &same).is_empty());
}

/// D2 观测回归锚（子 agent 裁定 **D-a**）：`legacy_reached` 必须是**按 target** 判定——
/// 同一回合同一工具若有 ≥2 个 target，其中一个触发 legacy 不得把另一个的跨越误判成"重叠"
/// （旧实现按 `{name}:` 前缀匹配，会把 b.rs 的增益算成重叠 → 低估 gains → 判据可能假"不做"）。
#[test]
fn test_observe_doom_targets_legacy_reached_is_per_target() {
    let req = "d2-obs-da-per-target";
    let a = [("id", "read", r#"{"path":"a.rs"}"#)];
    let b1 = [("id", "read", r#"{"path":"b.rs","offset":0}"#)];
    let b2 = [("id", "read", r#"{"path":"b.rs","offset":1}"#)];
    let b3 = [("id", "read", r#"{"path":"b.rs","offset":2}"#)];
    let mut lines: Vec<String> = Vec::new();
    let mut step = |calls: &[(&str, &str, &str)]| {
        record_doom_signatures(req, calls);
        lines.extend(observe_doom_targets(req, calls));
    };
    // a.rs 用完全相同 args ×3 → legacy 在 read 工具下达阈值（重叠侧）
    step(&a);
    step(&b1);
    step(&a);
    step(&b2);
    step(&a); // a.rs 第 3 次 → 跨越，legacy_reached=true
    step(&b3); // b.rs 第 3 次（各 args 不同）→ 跨越，**必须是 false**
    let b_line = lines
        .iter()
        .find(|l| l.contains("target=b.rs"))
        .unwrap_or_else(|| panic!("应有 b.rs 的观测行: {lines:?}"));
    assert!(
        b_line.contains("legacy_reached=false"),
        "同一工具下别的 target 触发 legacy 不得污染本 target 的判定: {b_line}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("target=a.rs") && l.contains("legacy_reached=true")),
        "a.rs 自身 legacy 达阈值 → true: {lines:?}"
    );
    let sum = take_doom_target_summary(req).expect("汇总");
    assert!(
        sum.contains("crossings=2") && sum.contains("gains=1"),
        "crossings=2（a.rs+b.rs）、gains=1（只有 b.rs）: {sum}"
    );
    clear_doom_call_counts(req);
}

/// D2 观测（子 agent 裁定 R6）：**legacy 判定逐字不变**——观测开关不改变
/// `record_doom_signatures` 的返回值（golden 串对照 + 观测函数不写 legacy 账本）。
#[test]
fn test_observe_does_not_change_legacy_doom_judgment() {
    let req = "d2-obs-no-behavior-change";
    let calls = [("id", "read", r#"{"path":"a.rs"}"#)];
    let n1 = record_doom_signatures(req, &calls);
    let _ = observe_doom_targets(req, &calls); // 观测不得影响 legacy 计数
    let n2 = record_doom_signatures(req, &calls);
    let n3 = record_doom_signatures(req, &calls).expect("第 3 次仍应报警");
    assert!(
        n1.is_none() && n2.is_none(),
        "观测不得让 legacy 提前/延后触发"
    );
    assert!(
        n3.contains("read") && n3.contains("3"),
        "警告文案不变: {n3}"
    );
    clear_doom_call_counts(req);
}

/// 批内去重：相同 (name, args) 的多个 tool_call_id 只执行一次——
/// 3 个重复 Forbidden 调用只产生 1 条 tool_errors（旧逻辑会是 3 条且触发
/// Y13b 三连败注入「停止重试」提示）；扇出层为重复 id 补 ToolError 事件。
///
/// 2026-09-19 刀 1：靶心下沉到 `execute_tool_batch`（去重是**批内**语义）。
#[tokio::test]
async fn test_batch_dedups_identical_calls() {
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_STREAM, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let request = make_request(vec![tool_def("rm_evil", DangerLevel::Forbidden)]);
    // 键序不同但语义相同 → 同签名，一并去重
    let calls: Vec<(&str, &str, &str)> = vec![
        ("call-1", "rm_evil", r#"{"path":"x"}"#),
        ("call-2", "rm_evil", r#"{"path":"x"}"#),
        ("call-3", "rm_evil", r#"{ "path" : "x" }"#),
    ];
    let batch = execute_tool_batch::<tauri::test::MockRuntime>(
        &handle,
        &request,
        &calls,
        &CancelToken::new(),
    )
    .await;

    assert_eq!(
        batch.tool_errors.len(),
        1,
        "重复调用只执行一次：errors={:?}",
        batch.tool_errors
    );
    assert!(
        !batch.tool_errors[0].contains("连续第"),
        "单次失败不应触发 Y13b 三连败提示（证明只 dispatch 了一次）"
    );
    // 扇出：每个 tool_call_id 都有自己的 ToolError 事件（3 个 id 共 3 条事件）
    let mut tool_error_events = 0;
    while let Ok(payload) = rx.try_recv() {
        if payload.contains("ToolError") {
            tool_error_events += 1;
        }
    }
    assert_eq!(
        tool_error_events, 3,
        "扇出层为每个重复 id 补发 ToolError 事件"
    );
}

/// 去重不过度：不同 args 的同名调用各自执行（2 条 errors）。
///
/// 2026-09-19 刀 1：靶心下沉到 `execute_tool_batch`。
#[tokio::test]
async fn test_batch_keeps_distinct_calls() {
    let (_app, handle, _store_lock) = mock_app();
    let request = make_request(vec![tool_def("rm_evil", DangerLevel::Forbidden)]);
    let calls: Vec<(&str, &str, &str)> = vec![
        ("call-1", "rm_evil", r#"{"path":"x"}"#),
        ("call-2", "rm_evil", r#"{"path":"y"}"#),
    ];
    let batch = execute_tool_batch::<tauri::test::MockRuntime>(
        &handle,
        &request,
        &calls,
        &CancelToken::new(),
    )
    .await;
    assert_eq!(batch.tool_errors.len(), 2, "不同 args 各自执行");
}
