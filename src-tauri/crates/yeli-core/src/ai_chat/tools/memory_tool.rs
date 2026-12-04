// L3 Agent 核心 — 记忆写入原子工具
// 职责: LLM 主动写长期记忆（复用 anima_remember 完整管线：embed → 情绪注解 → 节律折扣 → insert）
// 规则: R3.4.1 限制#62, R2.5.4 限制#26, R3.3.4 限制#34
use tauri::Manager;

use crate::anima::commands::{anima_remember, AnimaState};
use crate::anima::model::{Memory, MemoryType, RememberInput};

/// 解析工具参数 JSON
fn parse_args(args: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))
}

/// JSON-schema 的 `enum` 数组（与执行器白名单同源于 `MemoryType::ALL`）。
pub(crate) fn memory_type_enum() -> serde_json::Value {
    serde_json::json!(MemoryType::ALL.map(|t| t.as_str()))
}

/// 错误文案里的可读可选值（同样派生，避免与 schema 漂移）。
fn memory_type_hint() -> String {
    MemoryType::ALL.map(|t| t.as_str()).join("/")
}

/// memory_type 字符串 → MemoryType。
/// 接受 serde wire 值（PascalCase 变体名）与 `MemoryType::as_str` 小写形式；非法值返回 None。
fn parse_memory_type(s: &str) -> Option<MemoryType> {
    match s {
        "Episodic" | "episodic" => Some(MemoryType::Episodic),
        "Semantic" | "semantic" => Some(MemoryType::Semantic),
        "Procedural" | "procedural" => Some(MemoryType::Procedural),
        "Dream" | "dream" => Some(MemoryType::Dream),
        _ => None,
    }
}

/// 记忆工具分发：`action` 缺省/`write` → 写入（原路径不变）；`forget` / `correct` → 记忆册内核（见 `anima::memory_book`）。
/// 非法 action 直接报错，不静默当成写入。
pub(crate) async fn execute_memory_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    turn_kind: &crate::ai_chat::types::TurnKind,
) -> Result<String, String> {
    let v = parse_args(args)?;
    match v.get("action").and_then(|a| a.as_str()).map(str::trim) {
        None | Some("") | Some("write") => execute_memory_write_tool(app, args).await,
        Some(a @ ("forget" | "correct")) => {
            if app.try_state::<AnimaState>().is_none() {
                return Err("记忆系统未初始化".to_string());
            }
            crate::anima::memory_book::tool_action(app, a, &v, turn_kind).await
        }
        Some(other) => Err(format!(
            "非法的 action: {other}（可选：write/forget/correct）"
        )),
    }
}

/// 记忆写入工具：LLM 主动写长期记忆（沉淀用户偏好/重要事实/决策）。
/// 与前端 remember 按钮 / 对话回合自动 remember 同走 `anima_remember` 单一管线
/// （embed → 情绪注解 → 节律/疲劳折扣 → insert → 联想边 → mood perturb），
/// 本工具只是包一层 LLM 工具壳，不直接 repository.insert 绕过情绪/节律管线。
pub(crate) async fn execute_memory_write_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let v = parse_args(args)?;
    let content = v["content"]
        .as_str()
        .ok_or("缺少 content 参数")?
        .to_string();

    // 与 tool_loop::execute_anima_memory_tool 同约定：AnimaState 未初始化 → 明确降级文案。
    // anima_remember 内部虽也检查，但其 ErrorPayload 经 R2.2.3 剥离为通用文案
    // （message 恒为「内部处理错误」），无法传达具体原因，故此处显式检查一次。
    if app.try_state::<AnimaState>().is_none() {
        crate::emit_log(
            app,
            "warn",
            "Anima",
            "AnimaState 不可用，memory_write 工具降级",
        );
        return Err("记忆系统未初始化".to_string());
    }

    let memory_type =
        match v.get("memory_type") {
            Some(serde_json::Value::String(s)) => Some(parse_memory_type(s).ok_or_else(|| {
                format!("非法的 memory_type: {s}（可选：{}）", memory_type_hint())
            })?),
            Some(_) => {
                return Err(format!(
                    "memory_type 必须是字符串（可选：{}）",
                    memory_type_hint()
                ))
            }
            None => None,
        };
    let valence = v["valence"].as_f64().map(|f| f as f32);
    let arousal = v["arousal"].as_f64().map(|f| f as f32);
    let importance = v["importance"].as_f64().map(|f| f as f32);
    let tags = v["tags"].as_array().map(|arr| {
        arr.iter()
            .filter_map(|t| t.as_str())
            .map(String::from)
            .collect::<Vec<String>>()
    });
    // 核心画像置顶：只接受显式布尔值（其它类型直接拒绝，不静默忽略），且内容必须精简。
    let pinned = match v.get("pinned") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Bool(b)) => Some(*b),
        Some(_) => return Err("pinned 必须是布尔值".to_string()),
    };
    let pin_max = crate::anima::core_profile::PINNED_ITEM_MAX_CHARS;
    if pinned == Some(true) && content.chars().count() > pin_max {
        return Err(format!(
            "pinned 仅用于姓名、称呼、职业、长期沟通偏好等极稳定信息，请精简到 {pin_max} 字以内（其它内容不要 pinned）"
        ));
    }

    let input = RememberInput {
        content,
        memory_type,
        valence,
        arousal,
        importance,
        tags,
        pinned,
        // LLM 工具路径与用户自己说的话同源（都是"她对我说过什么"）
        ..Default::default()
    };

    match anima_remember(app.clone(), input).await {
        Ok(mem) => {
            let Memory {
                id,
                content,
                memory_type,
                ..
            } = mem;
            serde_json::to_string(&serde_json::json!({
                "memory_id": id,
                "content": content,
                "memory_type": memory_type.as_str(),
            }))
            .map_err(|e| format!("序列化失败: {}", e))
        }
        Err(payload) => Err(format!("{}: {}", payload.code, payload.message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    use tauri::Manager;

    use crate::anima::commands::AnimaState;
    use crate::anima::embedder::{EmbedderKind, HashEmbedder, ResolvedEmbedder};
    use crate::anima::model::{EmbedderStatusKind, EmbeddingStatus, MemoryType};
    use crate::anima::soul::MoodState;

    /// 裸 mock app（不 manage AnimaState）— 测未初始化降级
    fn mock_app() -> tauri::App<tauri::test::MockRuntime> {
        tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed")
    }

    /// mock AnimaState：真实 tempfile SQLite + HashEmbedder + MoodState + RhythmEngine + AnnIndex
    fn mock_app_with_anima() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
        tempfile::TempDir,
    ) {
        let app = mock_app();
        let handle = app.handle().clone();
        let dir = tempfile::TempDir::new().expect("tempdir created");
        let conn = rusqlite::Connection::open(dir.path().join("yeli.db")).expect("open db");
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;",
        )
        .expect("pragma ok");
        crate::anima::db::init_tables(&conn).expect("init_tables ok");
        let resolved = ResolvedEmbedder {
            kind: EmbedderKind::Hash,
            inner: Arc::new(HashEmbedder),
            degraded: false,
            reason: None,
        };
        let state = AnimaState {
            conn: Arc::new(parking_lot::Mutex::new(conn)),
            embedder: Arc::new(parking_lot::RwLock::new(resolved)),
            mood: Arc::new(MoodState::new()),
            anima_running: Arc::new(AtomicBool::new(true)),
            mood_loop_active: Arc::new(AtomicBool::new(false)),
            reembed_running: Arc::new(AtomicBool::new(false)),
            reembed_cancel: Arc::new(AtomicBool::new(false)),
            embed_status: Arc::new(parking_lot::RwLock::new(EmbeddingStatus {
                kind: "hash".into(),
                dim: 256,
                status: EmbedderStatusKind::Hash,
                degraded: false,
                reason: None,
                pending: 0,
                processed: 0,
            })),
            ann: Arc::new(parking_lot::RwLock::new(crate::anima::ann::AnnIndex::new(
                "hash", 256,
            ))),
        };
        handle.manage(state);
        (app, handle, dir)
    }

    #[tokio::test]
    async fn test_memory_write_ok_persists() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let out = execute_memory_write_tool(&handle, r#"{"content":"用户喜欢喝美式咖啡"}"#)
            .await
            .expect("memory_write 应成功");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("返回应为 JSON");
        let memory_id = parsed["memory_id"].as_str().expect("应含 memory_id");
        assert!(!memory_id.is_empty());
        assert_eq!(parsed["content"], "用户喜欢喝美式咖啡");
        assert_eq!(
            parsed["memory_type"], "episodic",
            "缺省 memory_type 应为 episodic"
        );

        // 写库确认：行存在、content 正确
        let state = handle.state::<AnimaState>();
        let guard = state.conn.lock();
        let row = crate::anima::repository::load_memory_by_id(&guard, memory_id)
            .expect("db read ok")
            .expect("行应存在");
        assert_eq!(row.content, "用户喜欢喝美式咖啡");
        drop(guard);
    }

    fn recalled_of(
        handle: &tauri::AppHandle<tauri::test::MockRuntime>,
        id: &str,
    ) -> crate::anima::model::RecalledMemory {
        let state = handle.state::<AnimaState>();
        let memory = crate::anima::repository::load_memory_by_id(&state.conn.lock(), id)
            .unwrap()
            .unwrap();
        crate::anima::model::RecalledMemory {
            memory,
            retention: 1.0,
            relevance: 1.0,
            final_score: 1.0,
            feeling: "平静".into(),
        }
    }

    fn id_of(out: &str) -> String {
        serde_json::from_str::<serde_json::Value>(out).unwrap()["memory_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// `pinned: true` 才进核心画像块；缺省/false 不进（turn_persist 自动抽取走缺省路径）；
    /// 已置顶条目在普通自动召回里去重。
    #[tokio::test]
    async fn test_memory_write_pinned_enters_core_profile_and_dedups_recall() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let write = |args: serde_json::Value| {
            let handle = handle.clone();
            async move {
                execute_memory_write_tool(&handle, &args.to_string())
                    .await
                    .unwrap()
            }
        };
        let plain =
            write(serde_json::json!({"content": "用户今天吃了面", "memory_type": "semantic"}))
                .await;
        let not_pinned =
            write(serde_json::json!({"content": "用户喜欢散步", "pinned": false})).await;
        assert!(crate::anima::core_profile::load_selection(&handle)
            .ids
            .is_empty());

        let pinned = write(serde_json::json!({
            "content": "用户名字叫小李，职业是程序员", "memory_type": "semantic", "pinned": true
        }))
        .await;
        let (plain_id, not_pinned_id, pinned_id) =
            (id_of(&plain), id_of(&not_pinned), id_of(&pinned));
        let sel = crate::anima::core_profile::load_selection(&handle);
        assert_eq!(sel.ids, vec![pinned_id.clone()]);
        assert!(sel
            .block
            .starts_with(crate::anima::core_profile::CORE_PROFILE_TITLE));
        assert!(sel.block.contains("用户名字叫小李，职业是程序员"));

        // 召回去重：置顶条目被剔除，其它保留
        let cfg = crate::anima::immune::ConfidenceConfig::default();
        let kept = crate::anima::core_profile::injectable(
            &handle,
            vec![
                recalled_of(&handle, &pinned_id),
                recalled_of(&handle, &plain_id),
                recalled_of(&handle, &not_pinned_id),
            ],
            &cfg,
        );
        let kept_ids: Vec<&str> = kept.iter().map(|r| r.memory.id.as_str()).collect();
        assert_eq!(kept_ids, vec![plain_id.as_str(), not_pinned_id.as_str()]);
    }

    /// 显式 pinned 负载校验：非布尔拒绝；过长拒绝（且不落库）；超长但不置顶照常写入。
    #[tokio::test]
    async fn test_memory_write_pinned_validation() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let err = execute_memory_write_tool(&handle, r#"{"content":"x","pinned":"yes"}"#)
            .await
            .unwrap_err();
        assert!(err.contains("pinned"), "{err}");
        let long = "长".repeat(crate::anima::core_profile::PINNED_ITEM_MAX_CHARS + 1);
        let args = serde_json::json!({"content": long, "pinned": true}).to_string();
        let err = execute_memory_write_tool(&handle, &args).await.unwrap_err();
        assert!(err.contains("极稳定"), "{err}");
        assert!(crate::anima::core_profile::load_selection(&handle)
            .ids
            .is_empty());
        let args = serde_json::json!({"content": long}).to_string();
        assert!(execute_memory_write_tool(&handle, &args).await.is_ok());
        assert!(crate::anima::core_profile::load_selection(&handle)
            .ids
            .is_empty());
    }

    /// 同一事实先普通写、再显式置顶写：去重合并会撤销其中一条，置顶必须落在幸存行上（不能丢）。
    #[tokio::test]
    async fn test_memory_write_pinned_survives_dedup_merge() {
        let (_app, handle, _dir) = mock_app_with_anima();
        for pinned in [None, Some(true)] {
            let mut args =
                serde_json::json!({"content": "用户称呼是李哥", "memory_type": "semantic"});
            if let Some(p) = pinned {
                args["pinned"] = serde_json::json!(p);
            }
            execute_memory_write_tool(&handle, &args.to_string())
                .await
                .unwrap();
        }
        let sel = crate::anima::core_profile::load_selection(&handle);
        assert_eq!(sel.ids.len(), 1, "幸存行必须被置顶: {sel:?}");
        assert!(sel.block.contains("用户称呼是李哥"));
    }

    #[tokio::test]
    async fn test_memory_write_missing_content() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let err = execute_memory_write_tool(&handle, r#"{}"#)
            .await
            .expect_err("缺 content 应 Err");
        assert!(err.contains("缺少 content"), "实际: {}", err);
    }

    /// 秘密纪律（对齐 grok-build memory）：LLM 转述含凭据形态的内容（如 shell 命令
    /// 输出内嵌 api_key=...）→ anima_remember 入口脱敏后落库，明文不得进记忆库。
    #[tokio::test]
    async fn test_memory_write_redacts_secrets_before_persist() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let out = execute_memory_write_tool(
            &handle,
            r#"{"content":"部署命令输出：api_key=sk-abcdef1234567890 部署成功"}"#,
        )
        .await
        .expect("memory_write 应成功");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("返回应为 JSON");
        let memory_id = parsed["memory_id"].as_str().expect("应含 memory_id");

        let state = handle.state::<AnimaState>();
        let guard = state.conn.lock();
        let row = crate::anima::repository::load_memory_by_id(&guard, memory_id)
            .expect("db read ok")
            .expect("行应存在");
        assert!(
            !row.content.contains("sk-abcdef1234567890"),
            "密钥明文不得落库: {}",
            row.content
        );
        assert!(
            row.content.contains("***REDACTED***"),
            "应替换为占位符: {}",
            row.content
        );
        assert!(
            row.content.contains("部署成功"),
            "非敏感上下文保留: {}",
            row.content
        );
        drop(guard);
    }

    #[tokio::test]
    async fn test_memory_write_invalid_memory_type() {
        let (_app, handle, _dir) = mock_app_with_anima();
        // 真机回归（2026-10-21）：模型按回合分析器的 kind 词表传 "preference"，
        // 不在 MemoryType 白名单内 → Err，不 panic（随后模型自行重试成功）
        let err =
            execute_memory_write_tool(&handle, r#"{"content":"x","memory_type":"preference"}"#)
                .await
                .expect_err("非法 memory_type 应 Err（不 panic）");
        assert!(err.contains("memory_type"), "实际: {}", err);
    }

    /// 契约锚：schema enum、错误文案、执行器白名单必须同一份词表。
    /// 真机日志里那次 `preference` 失败的直接原因就是 schema 未声明 enum，
    /// 模型只能自己猜——补上 enum 后由契约而非试错告诉它合法取值。
    #[test]
    fn test_memory_type_contract_matches_schema() {
        let def = super::super::builtin_tool_definitions()
            .into_iter()
            .find(|d| d.name == "memory_write")
            .expect("memory_write 不在内置工具目录里");
        let expected = serde_json::json!(["episodic", "semantic", "procedural", "dream"]);
        assert_eq!(
            def.input_schema.pointer("/properties/memory_type/enum"),
            Some(&expected),
            "memory_write.memory_type 的 schema enum 必须与执行器词表一致"
        );

        for t in [
            MemoryType::Episodic,
            MemoryType::Semantic,
            MemoryType::Procedural,
            MemoryType::Dream,
        ] {
            assert!(
                parse_memory_type(t.as_str()).is_some(),
                "{} 应可解析",
                t.as_str()
            );
            // serde wire 形式（PascalCase）是既有兼容面，不能被 enum 改动误伤
            let pascal = format!("{t:?}");
            assert!(
                parse_memory_type(&pascal).is_some(),
                "{pascal} 应可解析（兼容面）"
            );
        }

        // 回合分析器 kind 词表（situation/fact/preference）不是本字段取值；
        // 其中偏好/事实在语义上属 semantic，描述必须给出这个映射提示。
        // 2026-10-23 真机回归：模型对「用户名叫…希望被称呼为…」自造了
        // `user_profile`——描述必须把这类自造值显式列入禁用示例。
        for bad in ["preference", "fact", "situation", "user_profile", "profile"] {
            assert!(parse_memory_type(bad).is_none(), "{bad} 不应被接受");
        }
        let desc = def
            .input_schema
            .pointer("/properties/memory_type/description")
            .and_then(|v| v.as_str())
            .expect("memory_type 应有 description 指明 kind 词表不是本字段取值");
        assert!(
            desc.contains("semantic"),
            "description 应提示事实/偏好用 semantic: {desc}"
        );
        assert!(
            desc.contains("user_profile"),
            "description 应把真机翻车值 user_profile 列入禁用示例: {desc}"
        );
        assert!(
            desc.contains("省略"),
            "description 应提示拿不准时可省略参数（逃生口，防模型硬凑类型名）: {desc}"
        );
    }

    #[tokio::test]
    async fn test_memory_write_memory_type_semantic() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let out = execute_memory_write_tool(
            &handle,
            r#"{"content":"语义记忆测试","memory_type":"semantic"}"#,
        )
        .await
        .expect("memory_write 应成功");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("返回应为 JSON");
        assert_eq!(parsed["memory_type"], "semantic");

        let memory_id = parsed["memory_id"].as_str().expect("应含 memory_id");
        let state = handle.state::<AnimaState>();
        let guard = state.conn.lock();
        let row = crate::anima::repository::load_memory_by_id(&guard, memory_id)
            .expect("db read ok")
            .expect("行应存在");
        assert_eq!(row.memory_type, MemoryType::Semantic);
        drop(guard);
    }

    #[tokio::test]
    async fn test_memory_write_anima_uninitialized() {
        let app = mock_app();
        let handle = app.handle().clone();
        let err = execute_memory_write_tool(&handle, r#"{"content":"x"}"#)
            .await
            .expect_err("AnimaState 未 manage 应 Err");
        assert!(err.contains("记忆系统未初始化"), "实际: {}", err);
    }

    // ── action=forget|correct（对话内「忘掉 / 更正」闭环）──

    use crate::ai_chat::types::TurnKind;

    async fn act(
        handle: &tauri::AppHandle<tauri::test::MockRuntime>,
        args: serde_json::Value,
        kind: TurnKind,
    ) -> Result<serde_json::Value, String> {
        execute_memory_tool(handle, &args.to_string(), &kind)
            .await
            .map(|s| serde_json::from_str(&s).expect("返回应为 JSON"))
    }

    async fn write(handle: &tauri::AppHandle<tauri::test::MockRuntime>, text: &str) -> String {
        let v = act(
            handle,
            serde_json::json!({"content": text}),
            TurnKind::Normal,
        )
        .await
        .expect("写入应成功");
        v["memory_id"].as_str().unwrap().to_string()
    }

    fn revoked(handle: &tauri::AppHandle<tauri::test::MockRuntime>, id: &str) -> bool {
        let state = handle.state::<AnimaState>();
        let row = crate::anima::repository::load_memory_by_id(&state.conn.lock(), id)
            .unwrap()
            .expect("行必须仍在（软撤销，不物理删除）");
        row.is_revoked
    }

    #[tokio::test]
    async fn test_forget_by_unique_query_returns_receipt_and_is_restorable() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let id = write(&handle, "用户喜欢喝美式咖啡").await;
        let other = write(&handle, "用户周末去爬山").await;
        let v = act(
            &handle,
            serde_json::json!({"action":"forget","query":"咖啡"}),
            TurnKind::Normal,
        )
        .await
        .unwrap();
        assert_eq!(v["status"], "ok", "{v}");
        assert!(v["receipt"].as_str().unwrap().starts_with("已忘掉"), "{v}");
        assert!(v["receipt"].as_str().unwrap().contains("美式咖啡"));
        assert!(v["hint"].as_str().unwrap().contains("复述"));
        assert!(
            revoked(&handle, &id) && !revoked(&handle, &other),
            "只撤销目标那一条"
        );
        // 立即从召回源（活跃记忆）和记忆册里摘除
        {
            let state = handle.state::<AnimaState>();
            let active = crate::anima::repository::load_all_active(&state.conn.lock()).unwrap();
            assert_eq!(
                active.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
                vec![other.as_str()]
            );
            assert_eq!(state.ann.read().len(), 1);
        }
        // 再忘一次：找不到（不重复宣称成功）
        let again = act(
            &handle,
            serde_json::json!({"action":"forget","id":id}),
            TurnKind::Normal,
        )
        .await
        .unwrap();
        assert_eq!(again["status"], "not_found");
        assert_eq!(again["receipt"], "");
        // 可恢复
        let state = handle.state::<AnimaState>();
        crate::anima::immune::restore_memory(&state.conn.lock(), &id, 1).unwrap();
        assert!(!revoked(&handle, &id));
    }

    #[tokio::test]
    async fn test_forget_ambiguous_query_changes_nothing() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let a = write(&handle, "用户喜欢美式咖啡").await;
        let b = write(&handle, "用户不喝拿铁咖啡").await;
        let v = act(
            &handle,
            serde_json::json!({"action":"forget","query":"咖啡"}),
            TurnKind::Normal,
        )
        .await
        .unwrap();
        assert_eq!(v["status"], "ambiguous");
        assert_eq!(v["receipt"], "");
        assert_eq!(v["candidates"].as_array().unwrap().len(), 2);
        assert!(
            !revoked(&handle, &a) && !revoked(&handle, &b),
            "多条命中不得执行"
        );
        let none = act(
            &handle,
            serde_json::json!({"action":"forget","query":"火星人"}),
            TurnKind::Normal,
        )
        .await
        .unwrap();
        assert_eq!(none["status"], "not_found");
        // 既没 id 也没 query：直接报错
        let err = act(
            &handle,
            serde_json::json!({"action":"forget"}),
            TurnKind::Normal,
        )
        .await
        .unwrap_err();
        assert!(err.contains("id 或 query"), "{err}");
    }

    #[tokio::test]
    async fn test_correct_by_id_supersedes_and_returns_receipt() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let id = write(&handle, "用户住在上海").await;
        let v = act(
            &handle,
            serde_json::json!({"action":"correct","id":id,"content":"用户住在杭州"}),
            TurnKind::Normal,
        )
        .await
        .unwrap();
        assert_eq!(v["status"], "ok", "{v}");
        let receipt = v["receipt"].as_str().unwrap();
        assert!(
            receipt.starts_with("已更新为") && receipt.contains("杭州") && receipt.contains("上海"),
            "{receipt}"
        );
        assert!(revoked(&handle, &id), "旧版保留在版本链里但不再被召回");
        let new_id = v["id"].as_str().unwrap();
        let state = handle.state::<AnimaState>();
        let row = crate::anima::repository::load_memory_by_id(&state.conn.lock(), new_id)
            .unwrap()
            .unwrap();
        assert_eq!(row.supersedes_id.as_deref(), Some(id.as_str()));
        assert!(row
            .tags
            .iter()
            .any(|t| t == crate::anima::memory_book::CORRECTION_TAG));
        // correct 必须给 content
        let err = act(
            &handle,
            serde_json::json!({"action":"correct","id":new_id}),
            TurnKind::Normal,
        )
        .await
        .unwrap_err();
        assert!(err.contains("content"), "{err}");
    }

    /// 只有用户对话回合可以改记忆：汇报 / 目标 / 感知等内部回合一律拒绝，且什么都不动。
    #[tokio::test]
    async fn test_forget_and_correct_refused_in_internal_turns() {
        let (_app, handle, _dir) = mock_app_with_anima();
        let id = write(&handle, "用户喜欢美式咖啡").await;
        for kind in [
            TurnKind::HiddenReport,
            TurnKind::GoalStep,
            TurnKind::GoalCompletionReport,
            TurnKind::Perception,
        ] {
            for args in [
                serde_json::json!({"action":"forget","id":id}),
                serde_json::json!({"action":"correct","id":id,"content":"x"}),
            ] {
                let err = act(&handle, args, kind.clone()).await.unwrap_err();
                assert!(err.contains("对话回合"), "{kind:?}: {err}");
            }
        }
        assert!(!revoked(&handle, &id));
        // 写入不受影响（原路径）
        assert!(act(
            &handle,
            serde_json::json!({"content":"内部回合照常可写"}),
            TurnKind::HiddenReport
        )
        .await
        .is_ok());
    }

    #[tokio::test]
    async fn test_memory_tool_action_dispatch_rules() {
        let (_app, handle, _dir) = mock_app_with_anima();
        // 非法 action 显式报错，不静默当成写入
        let err = act(
            &handle,
            serde_json::json!({"action":"delete_all","content":"x"}),
            TurnKind::Normal,
        )
        .await
        .unwrap_err();
        assert!(err.contains("非法的 action"), "{err}");
        // action=write 与缺省等价
        for args in [
            serde_json::json!({"action":"write","content":"显式 write"}),
            serde_json::json!({"content":"缺省 write"}),
        ] {
            assert!(act(&handle, args, TurnKind::Normal).await.unwrap()["memory_id"].is_string());
        }
        // 未初始化时 forget 也给明确降级文案
        let bare = mock_app();
        let err = act(
            &bare.handle().clone(),
            serde_json::json!({"action":"forget","id":"x"}),
            TurnKind::Normal,
        )
        .await
        .unwrap_err();
        assert!(err.contains("记忆系统未初始化"), "{err}");
    }

    /// 工具描述与模式必须如实声明能力边界（模型只看得到这段文字）。
    #[test]
    fn test_memory_write_definition_declares_actions_and_boundaries() {
        let def = crate::ai_chat::tools::builtin_tool_definitions()
            .into_iter()
            .find(|d| d.name == "memory_write")
            .expect("memory_write 在目录里");
        let actions: Vec<&str> = def.input_schema["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(actions, vec!["write", "forget", "correct"]);
        for needle in ["receipt", "永久授权", "唯一命中"] {
            assert!(def.description.contains(needle), "描述缺 {needle}");
        }
        assert!(def.input_schema["properties"]["pinned"]["description"]
            .as_str()
            .unwrap()
            .contains("极稳定"));
    }
}
