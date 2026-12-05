//! acl 测试 · 断言用例（自原 `acl.rs` 内联 `mod tests` 迁出，主体逐字未改）。

use super::*;

/// 矩阵内每个「窗口→命令」对都必须放行。
#[test]
fn test_matrix_all_allowed_pairs_are_granted() {
    for (cmd, allowed) in matrix() {
        for &label in allowed {
            assert!(
                window_allows_app_cmd(label, &cmd),
                "窗口 {label} 应被允许调用该命令（allowed_windows={:?}）",
                allowed_windows(&cmd)
            );
        }
    }
}

/// 矩阵外代表命令：每个窗口抽查一个不放行的命令（R4.4.1 最小授权）。
#[test]
fn test_representative_disallowed_per_window() {
    let settings_no = FrontendCmd::ExecuteMcpTool {
        tool_name: "t".into(),
        tool_args: "{}".into(),
        workspace_path: ".".into(),
    };
    assert!(
        !window_allows_app_cmd("settings", &settings_no),
        "settings 不得调 ExecuteMcpTool"
    );

    let chat_no = FrontendCmd::ClearAllData;
    assert!(
        !window_allows_app_cmd("chat-room", &chat_no),
        "chat-room 不得调 ClearAllData"
    );

    let console_no = FrontendCmd::ConfigSet {
        key: "x".into(),
        value: json!("v"),
    };
    assert!(
        !window_allows_app_cmd("console-room", &console_no),
        "console-room 不得调 ConfigSet"
    );

    let starmap_no = FrontendCmd::StartChatStream {
        request: chat_request(),
    };
    assert!(
        !window_allows_app_cmd("anima-starmap", &starmap_no),
        "anima-starmap 不得调 StartChatStream"
    );

    assert!(
        !window_allows_app_cmd("hub", &chat_no),
        "hub 不得调 settings 独占命令 ClearAllData"
    );

    let deskpet_no = FrontendCmd::CopyToAppData {
        source: "s".into(),
        filename: "f".into(),
    };
    assert!(
        !window_allows_app_cmd("deskpet", &deskpet_no),
        "deskpet 不得调 CopyToAppData"
    );

    let hub_no = FrontendCmd::ClearHubBackground {
        image_path: "x".into(),
    };
    assert!(
        !window_allows_app_cmd("hub", &hub_no),
        "hub 不得调 settings 独占命令 ClearHubBackground"
    );

    let hub_no2 = FrontendCmd::DeleteModelFolder {
        dir_name: "x".into(),
    };
    assert!(
        !window_allows_app_cmd("hub", &hub_no2),
        "hub 不得调 settings 独占命令 DeleteModelFolder"
    );

    let agent_no = FrontendCmd::ConfigSetProviders { providers: vec![] };
    assert!(
        !window_allows_app_cmd("agent-space", &agent_no),
        "agent-space 不得调 ConfigSetProviders"
    );

    let settings_confirm_no = FrontendCmd::SubmitToolConfirmation {
        tool_call_id: "t".into(),
        approved: true,
        remember_command: false,
        answers: None,
    };
    assert!(
        !window_allows_app_cmd("settings", &settings_confirm_no),
        "settings 不得调 SubmitToolConfirmation"
    );

    // 线程管理（2026-08-28）: fork 写类仅 chat-room; 只读观测不含 hub
    let fork_no = FrontendCmd::ForkSessionThread {
        source_session_id: "s1".into(),
        new_session_id: "s2".into(),
        boundary: None,
    };
    assert!(
        !window_allows_app_cmd("console-room", &fork_no),
        "console-room 不得调 ForkSessionThread"
    );
    assert!(
        !window_allows_app_cmd("hub", &fork_no),
        "hub 不得调 ForkSessionThread"
    );

    let list_no = FrontendCmd::ListThreads {
        include_archived: false,
    };
    assert!(
        !window_allows_app_cmd("hub", &list_no),
        "hub 不得调 ListThreads"
    );
}

/// 死代码命令（上面那条 `=> &[]` 的 arm 里的全部变体）对 `ALL_WINDOWS` 里每个窗口一律拒绝（fail-closed）。
/// （GetAllMcpTools 已复活为 hub/chat-room/deskpet 放行；
/// SubmitToolConfirmation 已复活为 hub/chat-room/deskpet 放行，见 matrix。）
#[test]
fn test_dead_commands_rejected_for_all_windows() {
    let dead: Vec<FrontendCmd> = vec![
        FrontendCmd::OrchestratorCleanupFinished,
        FrontendCmd::ActiveWriterCount,
        FrontendCmd::RunSimpleCommand {
            program: "p".into(),
            args: vec![],
            cwd: ".".into(),
            timeout_secs: None,
        },
        FrontendCmd::FileExists { path: "x".into() },
    ];
    for cmd in dead {
        for &label in &ALL_WINDOWS {
            assert!(
                !window_allows_app_cmd(label, &cmd),
                "死代码命令不得对窗口 {label} 放行"
            );
        }
    }
}

/// 未知窗口 label 与空 label 对任意命令一律拒绝（fail-closed）。
#[test]
fn test_unknown_and_empty_label_rejected() {
    let cmd = FrontendCmd::ConfigGet {
        key: "theme".into(),
    };
    assert!(!window_allows_app_cmd("evil", &cmd), "未知窗口必须拒绝");
    assert!(!window_allows_app_cmd("", &cmd), "空 label 必须拒绝");
}

/// forbidden() payload 形状 + R2.2.3：错误消息不含路径/密钥/URL 等内部细节。
#[test]
fn test_forbidden_payload_shape_and_sanitized_message() {
    let p = forbidden();
    assert_eq!(p.code, "FORBIDDEN");
    assert!(!p.retryable);
    assert!(!p.message.is_empty());
    assert!(!p.message.contains('\\'), "错误消息不得含路径分隔符");
    assert!(!p.message.contains("sk-"), "错误消息不得含密钥形态");
    assert!(!p.message.contains("://"), "错误消息不得含 URL");
}

/// serde 判别式名（`{"type":"<camelCase变体名>",...}`），用于变体集合比对
fn variant_name(cmd: &FrontendCmd) -> String {
    serde_json::to_value(cmd)
        .ok()
        .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(String::from))
        .unwrap_or_else(|| "<unknown>".into())
}

/// allowed_windows 与权威矩阵逐项强一致：改 allowed_windows 忘改矩阵（或反之）必红。
/// 同时校验窗口 label 合法性（拼写错误）与无重复。
#[test]
fn test_allowed_windows_matches_matrix_exactly() {
    let mut seen = std::collections::HashSet::new();
    for (cmd, allowed) in matrix() {
        let name = variant_name(&cmd);
        assert!(seen.insert(name.clone()), "矩阵包含重复变体: {name}");
        assert_eq!(
            allowed_windows(&cmd),
            allowed,
            "allowed_windows({name}) 与矩阵清单不一致"
        );
        let mut labels = std::collections::HashSet::new();
        for &label in allowed {
            assert!(
                ALL_WINDOWS.contains(&label),
                "变体 {name} 的窗口 label '{label}' 不在已知窗口集中（拼写错误?）"
            );
            assert!(
                labels.insert(label),
                "变体 {name} 的窗口 label '{label}' 重复"
            );
        }
    }
}

/// 拒绝方向穷举（fail-closed）：每个变体 × `ALL_WINDOWS` 全集，
/// 凡不在 allowed 列表的窗口一律必须拒绝 —— 覆盖原 3 个抽查测试的所有盲区。
#[test]
fn test_exhaustive_reject_for_every_non_allowed_window() {
    for (cmd, allowed) in matrix() {
        let name = variant_name(&cmd);
        for &label in &ALL_WINDOWS {
            let expect = allowed.contains(&label);
            assert_eq!(
                window_allows_app_cmd(label, &cmd),
                expect,
                "变体 {name} × 窗口 {label}：期望 {expect}（拒绝方向穷举）"
            );
        }
    }
}

/// 从 serde 的 "unknown variant" 报错文案里取出它列出的全部已知 tag。
/// 纯函数，便于用造好的字符串做夹具测试（不依赖本仓枚举）。
fn serde_expected_tags(err_msg: &str) -> Vec<String> {
    let tail = err_msg
        .split_once("expected one of")
        .expect("serde 的 unknown variant 文案变了，本采集器需同步（否则变体清单拿不到）")
        .1;
    let mut out = Vec::new();
    let mut chars = tail.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        if c != '`' {
            continue;
        }
        let start = chars.peek().map(|(i, _)| *i).unwrap_or(tail.len());
        let Some((end, _)) = chars.find(|(_, c)| *c == '`') else {
            break;
        };
        out.push(tail[start..end].to_string());
    }
    out
}

/// 夹具：采集器本身必须能解析任意输入形状，且拿不到清单时必须炸，
/// 不能返回空集合让上层断言"全绿"。
#[test]
fn test_serde_expected_tags_fixture() {
    let ok = "unknown variant `nope`, expected one of `startChatStream`, `cancelChatStream`, `x`";
    assert_eq!(
        serde_expected_tags(ok),
        vec!["startChatStream", "cancelChatStream", "x"]
    );
    // 文案漂移 ⇒ panic，而不是静默返回空表
    let r = std::panic::catch_unwind(|| serde_expected_tags("expected variant `a` or `b`"));
    assert!(r.is_err(), "缺 'expected one of' 的文案必须 panic");
}

/// matrix() 的完整性：serde 派生的反序列化器才是变体清单的权威来源。
/// 本模块 7 条测试里有 3 条（`test_matrix_all_allowed_pairs_are_granted` /
/// `test_allowed_windows_matches_matrix_exactly` /
/// `test_exhaustive_reject_for_every_non_allowed_window`）**整个由
/// matrix() 驱动**，其余各条要么手抄变体清单、要么手挑样本 —— 共同点是
/// "没被点名的变体不受任何断言约束"。实测（评审 §7.29，当时全模块共 7 条测试）：给 allowed_windows
/// 新增一个"对 `ALL_WINDOWS` 全窗口放行"的变体、matrix() 不写，那 7 条 ACL 测试**全绿**。
/// 本测试把 matrix() 与 serde 清单做双向比对，堵住这条提权静默通道。
#[test]
fn test_matrix_covers_every_frontend_cmd_variant() {
    // FrontendCmd 不派生 Debug，所以不用 expect_err（其签名要求 T: Debug）
    let err = match serde_json::from_str::<FrontendCmd>(r#"{"type":"__probe_not_a_variant__"}"#) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("探测用的 tag 竟然反序列化成功了，本测试失去意义"),
    };
    let tags: std::collections::HashSet<String> = serde_expected_tags(&err).into_iter().collect();
    // 采集器活性证明：矩阵里的每个 tag 都必须出现在 serde 清单中
    let matrix_tags: std::collections::HashSet<String> =
        matrix().iter().map(|(c, _)| variant_name(c)).collect();
    for name in &matrix_tags {
        assert!(
            tags.contains(name),
            "serde 清单里没有矩阵 tag {name} —— 采集器或 serde 文案坏了"
        );
    }
    let missing: Vec<&String> = tags.difference(&matrix_tags).collect();
    assert!(
        missing.is_empty(),
        "matrix() 漏掉变体 {missing:?}：不在矩阵里的变体不受任何 ACL 断言约束，\
         allowed_windows 给它放行任何窗口都测不出来（R4.4.1 每窗口最小授权）"
    );
}
