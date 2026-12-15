//! 回合请求的工具集收窄：日常档 = 17 件套 + 本机委派（bash|shell 按 `exec.backend` 互斥），
//! IM 远程回合不含命令行工具，工作档不动前端工具表（全量注入在 agent_loop）。

use super::*;
use crate::runtime::protocol::ThreadEvent;

fn tool(name: &str) -> crate::ai_chat::types::ToolDefinition {
    crate::ai_chat::types::ToolDefinition {
        name: name.into(),
        description: String::new(),
        input_schema: serde_json::json!({}),
        output_schema: None,
        danger_level: crate::ai_chat::types::DangerLevel::Safe,
    }
}

fn sorted_names(req: &ChatRequest) -> Vec<String> {
    let mut names: Vec<String> = req.tools.iter().map(|t| t.name.clone()).collect();
    names.sort();
    names
}

#[tokio::test]
async fn minimal_turn_tools_are_daily_roster_plus_delegates_and_im_has_no_command_line() {
    use crate::runtime::protocol::Op;
    use crate::runtime::thread_store::{CreateThreadParams, LocalThreadStore, ThreadStore};
    use tauri_plugin_store::StoreExt;

    let _store_lock = crate::config::test_store_lock();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let handle = app.handle().clone();
    handle.manage(crate::config::ConfigManager::from_app(&handle).unwrap());
    let store = handle.store("yeli_rust.json").unwrap();
    store.clear();
    store.save().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let thread_store = LocalThreadStore::new(dir.path().to_path_buf()).unwrap();
    let params = CreateThreadParams {
        thread_id: "toolset".into(),
        session_id: "toolset".into(),
        title: "test".into(),
        originator: "test".into(),
        forked_from: None,
        parent_thread: None,
        rollout_id: None,
        history_base: None,
        interrupted_turn: None,
    };
    thread_store.create_thread(params.clone()).await.unwrap();
    let (sess, tx, mut events) = Session::spawn(&handle, thread_store, params, vec![])
        .await
        .unwrap();
    let ctx = TurnContext {
        provider: crate::ai_chat::types::ProviderConfig {
            id: "p".into(),
            name: "p".into(),
            provider: "openai".into(),
            base_url: "http://localhost/v1".into(),
            model_name: "m".into(),
            api_key: "sk-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        workspace: dir.path().to_string_lossy().into(),
        persona: resolve_persona(&handle),
        env_block: build_env_block(""),
        limits: None,
        emotion_prefix_enabled: false,
        core_profile: None,
    };
    let make_input = |payload: TurnInputPayload| TurnInputRequest {
        turn_id: "toolset-turn".into(),
        session_id: "toolset".into(),
        thread_id: None,
        turn_kind: TurnKind::Normal,
        source: crate::session_loop::types::TurnSource::UserMessage,
        payload,
        limits: None,
        created_at_ms: now_ms(),
    };
    let chat = |mode: AgentMode| {
        TurnInputPayload::ChatRequest(Box::new(ChatRequest {
            session_id: "toolset".into(),
            provider: ctx.provider.clone(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "帮我看看目录".into(),
            }],
            system_prompt: String::new(),
            // 前端按可用性声明的委派 + 一个不该留下的前端工具
            tools: vec![tool("delegate_to_opencode"), tool("read")],
            workspace_path: ctx.workspace.clone(),
            temperature: None,
            round: 0,
            request_id: "toolset-turn".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: mode,
            subject: String::new(),
        }))
    };
    let cm = handle.state::<crate::config::ConfigManager<tauri::test::MockRuntime>>();

    for (backend, exec) in [("git-bash", "bash"), ("powershell", "shell")] {
        cm.set("exec.backend", backend).unwrap();

        // 本地日常（Minimal）：17 件套（命令行槽位二选一）+ 委派；前端其它工具丢弃
        let input = make_input(chat(AgentMode::Minimal));
        let req = build_request(&sess, &handle, &input, &ctx, &[], &[input.turn_id.clone()])
            .await
            .unwrap();
        let mut want = vec![
            exec,
            "memory",
            "memory_write",
            "todo",
            "ask",
            "evolution_decide",
            "send_sticker",
            "read",
            "glob",
            "edit",
            "write",
            "vision",
            "speak",
            "websearch",
            "read_console",
            "yeli_window",
            "show_float",
            "delegate_to_opencode",
        ];
        want.sort_unstable();
        assert_eq!(
            sorted_names(&req),
            want,
            "{backend}: 日常 = 17 件套 + delegate_to_*"
        );
        assert!(
            req.tools_curated,
            "{backend}: 日常回合由 Rust 收窄并置 curated"
        );
        let both = ["bash", "shell"]
            .iter()
            .filter(|n| req.tools.iter().any(|t| t.name == **n))
            .count();
        assert_eq!(both, 1, "{backend}: 同一回合绝不同时暴露 bash 与 shell");

        // 工作（Full）：前端工具表原样保留（内置全量由 agent_loop 注入，bash|shell 同样互斥）
        let input = make_input(chat(AgentMode::Full));
        let req = build_request(&sess, &handle, &input, &ctx, &[], &[input.turn_id.clone()])
            .await
            .unwrap();
        assert_eq!(
            sorted_names(&req),
            vec!["delegate_to_opencode".to_string(), "read".to_string()]
        );
        assert!(!req.tools_curated);

        // IM（QQ/微信）：仍是 Minimal 日常集，但不含 bash/shell，也不带委派
        let input = make_input(TurnInputPayload::ImMessage {
            user_id: "owner".into(),
            content: "在吗".into(),
        });
        let req = build_request(&sess, &handle, &input, &ctx, &[], &[input.turn_id.clone()])
            .await
            .unwrap();
        assert_eq!(req.agent_mode, AgentMode::Minimal);
        assert!(req.tools_curated);
        assert_eq!(
            sorted_names(&req),
            vec![
                "ask",
                "edit",
                "evolution_decide",
                "glob",
                "memory",
                "memory_write",
                "read",
                "read_console",
                "send_sticker",
                "show_float",
                "speak",
                "todo",
                "vision",
                "websearch",
                "write",
                "yeli_window"
            ],
            "{backend}: IM 不含命令行工具"
        );
    }

    tx.send(Op::Shutdown).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(event) = events.recv().await {
            if matches!(event, ThreadEvent::ThreadClosed { .. }) {
                break;
            }
        }
    })
    .await
    .unwrap();
}
