//! rpc 测试 · config（自原 `rpc.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::{mock_app, store_guard};
use crate::config::ConfigManager;
use crate::rpc::settings::merge_mcp_envs;
use crate::rpc::{rpc_handler_impl, FrontendCmd};
use serde_json::Value;
use std::collections::HashMap;
use tauri::Manager;

#[tokio::test]
async fn test_rpc_config_save_failure_is_error_without_changed_event() {
    use tauri::Listener;
    let _store_lock = store_guard();
    let _app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let handle = _app.handle().clone();
    handle.manage(ConfigManager::from_app(&handle).unwrap());
    let path = handle.path().app_data_dir().unwrap().join("yeli_rust.json");
    let backup = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = events.clone();
    let listener = handle.listen(crate::events::EVENT_CONFIG_CHANGED, move |e| {
        captured.lock().unwrap().push(e.payload().to_string());
    });
    let result = rpc_handler_impl(
        handle.clone(),
        FrontendCmd::ConfigSet {
            key: "theme".into(),
            value: serde_json::json!("unsaved"),
        },
    )
    .await;
    let providers_result = rpc_handler_impl(
        handle.clone(),
        FrontendCmd::ConfigSetProviders { providers: vec![] },
    )
    .await;
    // 先恢复测试现场，断言失败也不会污染后续测试。
    handle.unlisten(listener);
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, backup).unwrap();
    assert!(result.is_err(), "ConfigSet 持久化失败必须返回 error");
    assert!(
        providers_result.is_err(),
        "ConfigSetProviders 持久化失败必须返回 error"
    );
    assert!(events.lock().unwrap().is_empty(), "失败不得广播成功事件");
    assert_eq!(
        handle
            .state::<ConfigManager<tauri::test::MockRuntime>>()
            .get_raw("theme"),
        Value::Null
    );
    let error = result.unwrap_err();
    assert_eq!(error.code, "CONFIG_ERROR");
    assert!(!error.message.contains(&path.to_string_lossy().to_string()));
}

/// GrantToolApproval 只接受「会话始终允许」对其有意义的工具（2026-09-12 语义收敛）。
/// ask/im_send 无条件确认门、bash 走逐条命令白名单——它们都不再读取 SessionGrants，
/// 静默收下 grant 等于让调用方误以为授权生效 → 必须直接拒绝（失败方向 = 不放行）。
#[tokio::test]
async fn test_grant_tool_approval_rejects_non_grantable_tools() {
    let (_app, handle, _store_lock) = mock_app();
    let grants = handle.state::<crate::ai_chat::types::SessionGrants>();

    for tool in ["bash", "ask", "im_send"] {
        let err = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::GrantToolApproval {
                session_id: "s-1".into(),
                tool_name: tool.into(),
            },
        )
        .await
        .expect_err(&format!("'{tool}' 不支持会话级授权，必须拒绝"));
        assert_eq!(err.code, "CONFIG_ERROR", "普通失败码（非降级码）: {err:?}");
        assert!(
            !grants.has_grant("s-1", tool).await,
            "'{tool}' 的 grant 不得落入 SessionGrants"
        );
    }

    // 普通 Confirm 级工具（write/shell/…）仍接受会话级授权
    rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::GrantToolApproval {
            session_id: "s-1".into(),
            tool_name: "write".into(),
        },
    )
    .await
    .expect("write 应接受会话级授权");
    assert!(grants.has_grant("s-1", "write").await);
}

/// 敏感 key 经 ConfigGet 必须返回 Null（R2.4.2 密钥不进前端）
#[tokio::test]
async fn test_rpc_config_get_sensitive_key_null() {
    let (_app, handle, _store_lock) = mock_app();
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ConfigGet {
            key: "providers.list".into(),
        },
    )
    .await
    .expect("ConfigGet 不应失败");
    assert_eq!(r, Value::Null, "敏感 key 必须返回 Null");
}

/// 敏感 key 经 ConfigGetBatch 必须返回 Null（批量路径同样拦截）
#[tokio::test]
async fn test_rpc_config_get_batch_sensitive_key_null() {
    let (_app, handle, _store_lock) = mock_app();
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ConfigGetBatch {
            keys: vec!["im.qq.appSecret".into(), "normal.key".into()],
        },
    )
    .await
    .expect("ConfigGetBatch 不应失败");
    let map: HashMap<String, Value> = serde_json::from_value(r).expect("应返回 map");
    assert_eq!(map["im.qq.appSecret"], Value::Null, "敏感 key 必须为 Null");
    assert!(
        map["normal.key"].is_null(),
        "普通 key 缺失时也应为 Null（不存在）"
    );
}

/// D3 (2026-09-11)：微信运行时状态（baseUrl / contextTokens）的**读/写不对称**回归。
/// im.wechat.* 属 SENSITIVE_KEY_PREFIXES：ConfigSet 侧对 im.qq/im.wechat 有豁免（写得进），
/// ConfigGet 侧无豁免（一律 Null）。所以这两个键只能经 `ImChannelSecrets::load`（Rust 侧读取层，渠道适配器 boot 时使用）
/// 回读——走 configGet 恒 null，重启后 baseUrl 静默落硬编码、contextTokens 丢恢复且不报错。
/// （阶段四审计：原「前端回传面」`ImGetChannelSecrets` 已移除，这里只锁 Rust 侧读写对称。）
/// 按真实路径（ConfigSet → ImChannelSecrets::load）往返，同时锁住 key 字面量。
#[tokio::test]
async fn test_im_channel_secrets_roundtrip_wechat_runtime_state() {
    let (_app, handle, _store_lock) = mock_app();

    // 写入：与 WeChatChannelAdapter 的 ctx.persist 同一命令路径
    for (key, value) in [
        (
            "im.wechat.baseUrl",
            serde_json::json!("https://ilinkai-idc.weixin.qq.com"),
        ),
        (
            "im.wechat.contextTokens",
            serde_json::json!({ "u@im.wechat": "ctx_tok_1" }),
        ),
    ] {
        rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::ConfigSet {
                key: key.into(),
                value,
            },
        )
        .await
        .expect("im.wechat 前缀的写入有豁免，不应被拒");
    }

    // 不对称的另一半：读侧必须保持 Null（密钥不进前端），不得为了修 D3 而放开读豁免
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::ConfigGet {
            key: "im.wechat.baseUrl".into(),
        },
    )
    .await
    .expect("ConfigGet 不应失败");
    assert_eq!(r, Value::Null, "im.wechat.* 读侧必须仍为 Null（R2.4.2）");

    // secrets 回传面才是运行时状态的读取通道
    let cm = handle.state::<ConfigManager<tauri::test::MockRuntime>>();
    let sec = crate::im::ImChannelSecrets::load(&cm);
    assert_eq!(sec.wechat_base_url, "https://ilinkai-idc.weixin.qq.com");
    assert_eq!(
        sec.wechat_context_tokens
            .get("u@im.wechat")
            .map(String::as_str),
        Some("ctx_tok_1"),
        "contextTokens 必须能经 secrets 回传面完整回读"
    );
}

/// B4: ConfigManager 未初始化（from_app 失败降级）时，config 命令返回明确的
/// "配置存储不可用" 错误而不是 panic（R2.2.1 禁止 state 未 manage 时崩溃）。
#[tokio::test]
async fn test_rpc_config_get_unavailable_degrades() {
    let _store_lock = store_guard();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("mock app build failed");
    let handle = app.handle().clone();
    // 故意不 manage ConfigManager —— 模拟 from_app 失败后的降级启动状态
    handle.manage(crate::config::McpToolCache::new());

    let err = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ConfigGet {
            key: "theme".into(),
        },
    )
    .await
    .expect_err("ConfigManager 未管理时必须返回错误而非 panic");
    assert_eq!(
        err.code, "CONFIG_UNAVAILABLE",
        "降级错误码应为 CONFIG_UNAVAILABLE（专用码，勿与通用 CONFIG_ERROR 合并）"
    );
    assert!(
        err.message.contains("配置存储不可用"),
        "错误消息应包含降级文案，实际: {}",
        err.message
    );
}

/// MCP 配置写入时命令黑名单校验（R3.3.1：shell 解释器不得作为 MCP 服务器命令）
#[tokio::test]
async fn test_rpc_config_set_mcp_rejects_shell_command() {
    let (_app, handle, _store_lock) = mock_app();
    let bad_cfg = serde_json::json!([{
        "name": "bad",
        "command": "cmd.exe",
        "args": ["/c", "calc"],
        "env": {},
        "enabled": true
    }]);
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ConfigSet {
            key: "mcp.configs".into(),
            value: bad_cfg,
        },
    )
    .await;
    let err = r.expect_err("黑名单命令必须被拒绝");
    assert_eq!(
        err.code, "CONFIG_ERROR",
        "错误码应为 CONFIG_ERROR: {}",
        err.message
    );
}

/// 普通 key ConfigSet → ConfigGet roundtrip（配置主链路）
#[tokio::test]
async fn test_rpc_config_set_get_roundtrip() {
    let (_app, handle, _store_lock) = mock_app();
    let h1 = handle.clone();
    rpc_handler_impl::<tauri::test::MockRuntime>(
        h1,
        FrontendCmd::ConfigSet {
            key: "theme.mode".into(),
            value: serde_json::json!("dark"),
        },
    )
    .await
    .expect("ConfigSet 失败");

    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ConfigGet {
            key: "theme.mode".into(),
        },
    )
    .await
    .expect("ConfigGet 失败");
    assert_eq!(r, serde_json::json!("dark"));
}

/// 合法 MCP 配置写入后，ConfigGetBatch 回读 env 必须全部掩码（mask_mcp_envs）
#[tokio::test]
async fn test_rpc_mcp_env_masked_on_read() {
    let (_app, handle, _store_lock) = mock_app();
    let h1 = handle.clone();
    let good_cfg = serde_json::json!([{
        "name": "server",
        "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-everything"],
        "env": { "SECRET_TOKEN": "real-token-123" },
        "enabled": true
    }]);
    rpc_handler_impl::<tauri::test::MockRuntime>(
        h1,
        FrontendCmd::ConfigSet {
            key: "mcp.configs".into(),
            value: good_cfg,
        },
    )
    .await
    .expect("合法 MCP 配置写入失败");

    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ConfigGetBatch {
            keys: vec!["mcp.configs".into()],
        },
    )
    .await
    .expect("ConfigGetBatch 失败");
    let map: HashMap<String, Value> = serde_json::from_value(r).expect("应返回 map");
    let env = &map["mcp.configs"][0]["env"]["SECRET_TOKEN"];
    let s = env.as_str().unwrap_or_default();
    assert!(
        s.starts_with("__YELI_MASK__"),
        "env 回读必须掩码（不可碰撞前缀），防止 token 泄漏到前端: {}",
        s
    );
    assert_ne!(s, "real-token-123", "掩码不得等于真实值");
}

/// B3: ConfigSet 敏感 key 写入必须拒绝（providers.list），im.qq 例外放行
#[tokio::test]
async fn test_rpc_config_set_blocks_sensitive_write() {
    let (_app, handle, _store_lock) = mock_app();
    let h1 = handle.clone();
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        h1,
        FrontendCmd::ConfigSet {
            key: "providers.list".into(),
            value: serde_json::json!([{"id": "x", "apiKey": "sk-hack"}]),
        },
    )
    .await;
    let err = r.expect_err("敏感 key 写入必须被拒绝");
    assert_eq!(
        err.code, "CONFIG_ERROR",
        "错误码应为 CONFIG_ERROR: {}",
        err.message
    );

    let r2 = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ConfigSet {
            key: "im.qq.appSecret".into(),
            value: serde_json::json!("s3cr3t"),
        },
    )
    .await;
    assert!(r2.is_ok(), "im.qq 例外写入（DEVIATION R2.4.2）不应被拦截");
}

/// B11 回归：MCP 卡片重命名（只改 name，env 仍为掩码占位符）后，
/// merge_mcp_envs 必须在新 name 下恢复旧 env；占位符不得原样落库。
#[test]
fn test_merge_mcp_envs_rename_preserves_env() {
    let old = serde_json::json!([{
        "name": "旧卡片",
        "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-everything"],
        "env": { "SECRET_TOKEN": "real-token-123", "PLAIN": "plain-value" },
        "enabled": true
    }]);
    let masked_token = crate::config::mask_env_value("SECRET_TOKEN");
    let new = serde_json::json!([{
        "name": "新卡片（重命名后）",
        "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-everything"],
        "env": { "SECRET_TOKEN": masked_token, "PLAIN": "plain-value" },
        "enabled": true
    }]);
    let old_list: Vec<Value> = serde_json::from_value(old).unwrap();
    let new_list: Vec<Value> = serde_json::from_value(new).unwrap();
    let merged = merge_mcp_envs(old_list, new_list);

    assert_eq!(merged.len(), 1);
    let merged_str = serde_json::to_string(&merged).unwrap();
    assert!(
        !merged_str.contains("__YELI_MASK__"),
        "重命名后占位符不得原样落库: {merged_str}"
    );
    assert_eq!(
        merged[0]["name"], "新卡片（重命名后）",
        "name 应保留重命名后的新值"
    );
    assert_eq!(
        merged[0]["env"]["SECRET_TOKEN"], "real-token-123",
        "重命名后 env 必须在新 name 下恢复真实值"
    );
    assert_eq!(
        merged[0]["env"]["PLAIN"], "plain-value",
        "真实（非掩码）值不受影响"
    );
}

/// B11 边界：无任何旧 env 来源的掩码占位符（孤儿）→ 清空为空串，绝不原样落库。
#[test]
fn test_merge_mcp_envs_orphan_mask_cleared_not_persisted() {
    let old_list: Vec<Value> = serde_json::from_value(serde_json::json!([])).unwrap();
    let masked = crate::config::mask_env_value("GHOST_KEY");
    let new_list: Vec<Value> = serde_json::from_value(serde_json::json!([{
        "name": "新卡片",
        "command": "npx",
        "args": ["-y", "pkg"],
        "env": { "GHOST_KEY": masked },
        "enabled": true
    }]))
    .unwrap();
    let merged = merge_mcp_envs(old_list, new_list);
    let merged_str = serde_json::to_string(&merged).unwrap();
    assert!(
        !merged_str.contains("__YELI_MASK__"),
        "孤儿占位符必须清空: {merged_str}"
    );
    assert_eq!(
        merged[0]["env"]["GHOST_KEY"], "",
        "孤儿占位符应被清空为空串"
    );
}

/// B11 既有行为不回归：name 匹配路径仍按旧 name 恢复真实值。
#[test]
fn test_merge_mcp_envs_name_match_preserves_existing_behavior() {
    let old = serde_json::json!([{
        "name": "server",
        "command": "npx",
        "args": ["-y", "pkg"],
        "env": { "TOKEN": "real-1" },
        "enabled": true
    }]);
    let masked = crate::config::mask_env_value("TOKEN");
    let new = serde_json::json!([{
        "name": "server",
        "command": "npx",
        "args": ["-y", "pkg"],
        "env": { "TOKEN": masked },
        "enabled": true
    }]);
    let old_list: Vec<Value> = serde_json::from_value(old).unwrap();
    let new_list: Vec<Value> = serde_json::from_value(new).unwrap();
    let merged = merge_mcp_envs(old_list, new_list);
    assert_eq!(
        merged[0]["env"]["TOKEN"], "real-1",
        "name 匹配路径应照旧恢复真实值"
    );
    assert!(
        !serde_json::to_string(&merged)
            .unwrap()
            .contains("__YELI_MASK__"),
        "mask 回写后占位符不得残留"
    );
}
