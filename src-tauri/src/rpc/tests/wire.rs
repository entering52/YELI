//! rpc 测试 · wire（自原 `rpc.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use crate::rpc::{FrontendCmd, PendingPayload};

// ---------- FrontendCmd wire 契约（tag + rename_all + rename_all_fields，镜像 src/api/*.ts）----------
// 回归：2026-08-13 用户真机报「missing field base_url」——enum 级 rename_all 只改变体名，
// 字段重命名必须靠 rename_all_fields（serde >= 1.0.172）。前端 39 处 invokeRpc 全发 camelCase。

#[test]
fn test_frontend_cmd_wire_camelcase_fields() {
    // 与 src/api/provider.ts providerTestConnection 完全一致的 wire（providerId 为新字段）
    let json = r#"{"type":"providerTestConnection","baseUrl":"https://api.openai.com/v1","apiKey":"sk-xxx","modelName":"gpt-4o","provider":"openai","providerId":"p1"}"#;
    let cmd: FrontendCmd = serde_json::from_str(json).expect("camelCase 字段应反序列化成功");
    match &cmd {
        FrontendCmd::ProviderTestConnection {
            base_url,
            api_key,
            model_name,
            provider,
            provider_id,
        } => {
            assert_eq!(base_url, "https://api.openai.com/v1");
            assert_eq!(api_key, "sk-xxx");
            assert_eq!(model_name, "gpt-4o");
            assert_eq!(provider, "openai");
            assert_eq!(provider_id.as_deref(), Some("p1"));
        }
        _ => panic!("unexpected variant"),
    }
    // 序列化方向对称（前端 invoke 的 args 即序列化产物）
    let ser = serde_json::to_value(cmd).unwrap();
    assert_eq!(ser["type"], "providerTestConnection");
    assert!(ser.get("baseUrl").is_some());
    assert!(ser.get("apiKey").is_some());
    assert_eq!(ser["providerId"], "p1");
}

#[test]
fn test_frontend_cmd_wire_provider_list_models() {
    // 与 src/api/provider.ts providerListModels 完全一致的 wire
    let json = r#"{"type":"providerListModels","baseUrl":"https://api.deepseek.com/v1","apiKey":"sk-xxx","provider":"deepseek","providerId":"p1"}"#;
    let cmd: FrontendCmd = serde_json::from_str(json).expect("camelCase 字段应反序列化成功");
    match &cmd {
        FrontendCmd::ProviderListModels {
            base_url,
            api_key,
            provider,
            provider_id,
        } => {
            assert_eq!(base_url, "https://api.deepseek.com/v1");
            assert_eq!(api_key, "sk-xxx");
            assert_eq!(provider, "deepseek");
            assert_eq!(provider_id.as_deref(), Some("p1"));
        }
        _ => panic!("unexpected variant"),
    }
    let ser = serde_json::to_value(cmd).unwrap();
    assert_eq!(ser["type"], "providerListModels");
    assert!(ser.get("baseUrl").is_some());
    assert!(ser.get("apiKey").is_some());
    assert!(ser.get("provider").is_some());
    assert_eq!(ser["providerId"], "p1");
}

/// providerId 省略（旧 wire / 新建引擎未传）必须可反序列化为 None（serde(default)）
#[test]
fn test_frontend_cmd_wire_provider_id_optional() {
    let json = r#"{"type":"providerTestConnection","baseUrl":"https://api.openai.com/v1","apiKey":"","modelName":"gpt-4o","provider":"openai"}"#;
    let cmd: FrontendCmd = serde_json::from_str(json).expect("省略 providerId 应成功");
    match cmd {
        FrontendCmd::ProviderTestConnection { provider_id, .. } => {
            assert!(provider_id.is_none(), "省略 providerId 应为 None");
        }
        _ => panic!("unexpected variant"),
    }
    let json = r#"{"type":"providerListModels","baseUrl":"https://x.com","apiKey":"","provider":"custom"}"#;
    let cmd: FrontendCmd = serde_json::from_str(json).expect("省略 providerId 应成功");
    match cmd {
        FrontendCmd::ProviderListModels { provider_id, .. } => {
            assert!(provider_id.is_none(), "省略 providerId 应为 None");
        }
        _ => panic!("unexpected variant"),
    }
}

// ---------- 线程管理 wire 契约（镜像 src/api/threads.ts; codex thread/fork 语义）----------

/// 2026-08-28 前端桥: listThreads / threadStatusSnapshot / forkSessionThread。
/// fork boundary wire: 变体名 snake_case（tag=kind）、字段 camelCase（对齐 codex
/// thread/fork lastTurnId 的 camelCase 字段风格）。
#[test]
fn test_frontend_cmd_wire_thread_mgmt() {
    // listThreads: includeArchived 省略（serde default → false）与显式 true
    let cmd: FrontendCmd =
        serde_json::from_str(r#"{"type":"listThreads"}"#).expect("省略 includeArchived 应成功");
    match cmd {
        FrontendCmd::ListThreads { include_archived } => {
            assert!(!include_archived, "省略 includeArchived 应为 false");
        }
        _ => panic!("unexpected variant"),
    }
    let cmd: FrontendCmd =
        serde_json::from_str(r#"{"type":"listThreads","includeArchived":true}"#).unwrap();
    match cmd {
        FrontendCmd::ListThreads { include_archived } => assert!(include_archived),
        _ => panic!("unexpected variant"),
    }

    // threadStatusSnapshot
    let cmd: FrontendCmd =
        serde_json::from_str(r#"{"type":"threadStatusSnapshot","sessionId":"s1"}"#).unwrap();
    match cmd {
        FrontendCmd::ThreadStatusSnapshot { session_id } => assert_eq!(session_id, "s1"),
        _ => panic!("unexpected variant"),
    }

    // forkSessionThread: 省略 boundary（→ Latest 整段）
    let cmd: FrontendCmd = serde_json::from_str(
        r#"{"type":"forkSessionThread","sourceSessionId":"s1","newSessionId":"s2"}"#,
    )
    .expect("省略 boundary 应成功");
    match cmd {
        FrontendCmd::ForkSessionThread { boundary, .. } => {
            assert!(boundary.is_none(), "省略 boundary 应为 None（Latest 整段）");
        }
        _ => panic!("unexpected variant"),
    }

    // 显式 through_turn（含 turnId camelCase）
    let cmd: FrontendCmd = serde_json::from_str(
            r#"{"type":"forkSessionThread","sourceSessionId":"s1","newSessionId":"s2","boundary":{"kind":"through_turn","turnId":"t-42"}}"#,
        )
        .expect("boundary through_turn 应成功");
    match cmd {
        FrontendCmd::ForkSessionThread { boundary, .. } => {
            assert_eq!(
                boundary,
                Some(
                    crate::runtime::thread_store::ForkBoundarySpec::ThroughTurn {
                        turn_id: "t-42".into()
                    }
                )
            );
        }
        _ => panic!("unexpected variant"),
    }

    // 序列化方向对称（boundary 变体名 snake_case、字段 camelCase）
    let cmd: FrontendCmd = serde_json::from_str(
            r#"{"type":"forkSessionThread","sourceSessionId":"s1","newSessionId":"s2","boundary":{"kind":"before_turn","turnId":"t-1"}}"#,
        )
        .unwrap();
    let ser = serde_json::to_value(cmd).unwrap();
    assert_eq!(ser["type"], "forkSessionThread");
    assert_eq!(ser["sourceSessionId"], "s1");
    assert_eq!(ser["newSessionId"], "s2");
    assert_eq!(ser["boundary"]["kind"], "before_turn");
    assert_eq!(ser["boundary"]["turnId"], "t-1");
}

#[test]
fn test_frontend_cmd_wire_multiple_variants() {
    // 覆盖多个多词字段变体（曾全部 wire 不匹配）
    let cases = [
        (
            r#"{"type":"runProjectCommand","cmd":"cargo test","cwd":"D:/x","timeoutSecs":30}"#,
            "runProjectCommand",
        ),
        (
            r#"{"type":"clearHubBackground","imagePath":"C:/a/b.jpg"}"#,
            "clearHubBackground",
        ),
        (
            r#"{"type":"orchestratorSpawn","adapterName":"opencode","briefing":{"task_id":"T1.2","session_id":"s1","objective":"t","context_excerpt":"c","workspace_root":"D:/x","forbidden_paths":[],"timeout_secs":300}}"#,
            "orchestratorSpawn",
        ),
        (
            r#"{"type":"grantToolApproval","sessionId":"s1","toolName":"bash"}"#,
            "grantToolApproval",
        ),
        (
            r#"{"type":"motionAliasSet","modelId":"m1","aliases":{"a":"b"}}"#,
            "motionAliasSet",
        ),
    ];
    for (json, expect_type) in cases {
        let cmd: FrontendCmd =
            serde_json::from_str(json).unwrap_or_else(|e| panic!("{json} -> {e}"));
        let ser = serde_json::to_value(cmd).unwrap();
        assert_eq!(ser["type"].as_str().unwrap(), expect_type);
    }
}

/// 「始终允许此命令」字段的向后兼容锚（2026-09-12 命令白名单）：
/// 旧前端不传 rememberCommand → 必须能反序列化且默认 false（不是拒绝整个命令）。
#[test]
fn test_submit_tool_confirmation_remember_command_backward_compatible() {
    let legacy = r#"{"type":"submitToolConfirmation","toolCallId":"t1","approved":true}"#;
    match serde_json::from_str::<FrontendCmd>(legacy).expect("旧前端载荷应仍可反序列化")
    {
        FrontendCmd::SubmitToolConfirmation {
            tool_call_id,
            approved,
            remember_command,
            answers,
        } => {
            assert_eq!(tool_call_id, "t1");
            assert!(approved);
            assert!(!remember_command, "缺省必须是 false（不落盘）");
            assert!(
                answers.is_none(),
                "旧前端不带 answers（2026-09-13 新增字段）"
            );
        }
        _ => panic!("unexpected variant"),
    }

    let current = r#"{"type":"submitToolConfirmation","toolCallId":"t1","approved":true,"rememberCommand":true}"#;
    match serde_json::from_str::<FrontendCmd>(current).expect("新前端载荷应可反序列化") {
        FrontendCmd::SubmitToolConfirmation {
            remember_command, ..
        } => assert!(remember_command, "camelCase rememberCommand 必须生效"),
        _ => panic!("unexpected variant"),
    }
}

/// ask 表单态答案字段（2026-09-13）：answers 对象必须能反序列化并原样保留结构
/// （Rust 只序列化为字符串交给 ask_tools::format_result，不逐字段消费）。
#[test]
fn test_submit_tool_confirmation_answers_roundtrip() {
    let json = r#"{"type":"submitToolConfirmation","toolCallId":"t2","approved":true,"answers":{"answers":[{"question":"布局？","selected":["左右分栏"]}],"notes":"先做布局"}}"#;
    match serde_json::from_str::<FrontendCmd>(json).expect("ask 答案载荷应可反序列化") {
        FrontendCmd::SubmitToolConfirmation { answers, .. } => {
            let a = answers.expect("answers 必须保留");
            assert_eq!(a["answers"][0]["selected"][0], "左右分栏");
            assert_eq!(a["notes"], "先做布局");
        }
        _ => panic!("unexpected variant"),
    }
}

#[test]
fn test_frontend_cmd_wire_optional_fields_omitted() {
    // ttsHotSwitchModel 省略可选路径（src/api/tts.ts:24-26）→ Option 字段须 serde(default)
    let json = r#"{"type":"ttsHotSwitchModel","apiUrl":"http://127.0.0.1:9880"}"#;
    let cmd: FrontendCmd = serde_json::from_str(json).expect("省略可选字段应成功");
    match cmd {
        FrontendCmd::TtsHotSwitchModel {
            api_url,
            gpt_weight_path,
            sovits_weight_path,
        } => {
            assert_eq!(api_url, "http://127.0.0.1:9880");
            assert!(gpt_weight_path.is_none());
            assert!(sovits_weight_path.is_none());
        }
        _ => panic!("unexpected variant"),
    }
}

/// B9: SetPending payload 强类型后必须无损 round-trip（前端 CheckpointRequest 形状）
#[test]
fn test_pending_payload_wire_roundtrip() {
    let wire = serde_json::json!({
        "sessionId": "s-1",
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "hello", "toolUse": true}
        ],
        "projectId": "p-1"
    });
    let payload: PendingPayload = serde_json::from_value(wire.clone()).unwrap();
    let back = serde_json::to_value(&payload).unwrap();
    assert_eq!(back, wire, "B9: SetPending payload 必须无损 round-trip");

    // 无 projectId / 无可选字段时序列化保持省略
    let wire2 = serde_json::json!({
        "sessionId": "s-2",
        "messages": [{"role": "user", "content": "hi"}]
    });
    let payload2: PendingPayload = serde_json::from_value(wire2.clone()).unwrap();
    let back2 = serde_json::to_value(&payload2).unwrap();
    assert_eq!(back2, wire2);
}
