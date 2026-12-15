//! config_tool 单测（自 config_tool.rs 迁出：file-size 棘轮 + 新增 float_window 配置校验用例）。

use super::*;
use crate::mcp_policy::format_mcp_list;
use tauri::Manager;

// ── 凭据隔离黑名单与敏感 key ──

#[test]
fn test_config_set_blacklist_isolation() {
    // 普通配置全部允许（含此前白名单外的 key）
    for key in [
        "workspace.path",
        "persona",
        "adapter.codex.path",
        "voice.sherpa.numThreads",
        "tts.enabled",
        "tools.confirmWrites",
        "embodiment.gui.enabled",
        "perception.screen.enabled",
        "skill_dirs",
        "session.activeId",
        "float_window.max_windows",
    ] {
        assert!(is_agent_writable(key), "普通配置 {key} 应可写");
    }
    // 敏感凭据与显式拒绝 key 不可写
    for key in [
        "providers.list",
        "tts.api_key",
        "im.qq.appid",
        "mcp.configs",
        "",
    ] {
        assert!(!is_agent_writable(key), "{key} 不应可写");
    }
}

#[test]
fn test_sensitive_key_blocked_even_if_prefix_tricks() {
    // 敏感前缀拦截独立于显式拒绝名单（双保险）
    assert!(is_sensitive_key("providers.list"));
    assert!(is_sensitive_key("providers.list.evil"));
    assert!(is_sensitive_key("im.qq.token"));
    assert!(is_sensitive_key("mcp.configs"));
}

#[test]
fn test_explicit_deny_keys_are_never_writable() {
    for key in CONFIG_SET_DENY_KEYS {
        assert!(!is_agent_writable(key), "显式拒绝的 {key} 不得可写");
        assert!(is_sensitive_key(key), "显式拒绝的 {key} 应同时命中敏感前缀");
    }
}

/// 目录的 `[可写]` 列必须是 `is_agent_writable()` 的**复述**，不是第二份真相。
/// 漂移的两个方向不对称：列说可写而黑名单拒 ⇒ agent 白走一次确认门（会报错，看得见）；
/// 列说只读而实际可写 ⇒ agent 根本不去试（静默丢能力，没有任何信号）。
#[test]
fn test_catalog_writable_column_is_a_restatement_of_the_predicate() {
    for (key, _desc, writable) in CONFIG_KEY_CATALOG {
        assert_eq!(
            is_agent_writable(key),
            *writable,
            "目录里 {} 标成 [{}]，而 is_agent_writable() 判为 [{}]",
            key,
            if *writable { "可写" } else { "只读" },
            if is_agent_writable(key) {
                "可写"
            } else {
                "只读"
            },
        );
    }
}

/// 目录不许有重复行：同一个键两行会打出两个标记，agent 看到的就是自相矛盾的清单。
#[test]
fn test_catalog_has_no_duplicate_keys() {
    let mut seen: Vec<&str> = Vec::new();
    for row in CONFIG_KEY_CATALOG {
        assert!(!seen.contains(&row.0), "目录里 {} 出现了两遍", row.0);
        seen.push(row.0);
    }
}

/// `BOOL_KEYS` 是"写前类型校验"（防 LLM 传字符串 "true"），它只对**可写**的键有意义：
/// 不可写的键早在前面就被拒了，那条校验守的是一条走不到的分支。
#[test]
fn test_bool_keys_guard_a_reachable_path() {
    for key in BOOL_KEYS {
        assert!(
            is_agent_writable(key),
            "BOOL_KEYS 里的 {} 不在可写范围 ⇒ 类型校验永不生效",
            key
        );
    }
}

/// 环境感知全族 key 允许经 agent config action=set 写入（凭据隔离模式：非敏感均可配）。
#[test]
fn test_perception_keys_are_agent_writable() {
    for key in [
        "perception.enabled",
        "perception.foreground_window.enabled",
        "perception.foreground_window.title_mode",
        "perception.proactive.enabled",
        "perception.screen.enabled",
        "perception.screen.interval_secs",
    ] {
        assert!(is_agent_writable(key), "agent 应能写 {key}");
    }
}

// ── float_window.max_windows（AI 可配置单） ──

#[test]
fn test_float_window_max_windows_catalog_entry() {
    let (desc, writable) = CONFIG_KEY_CATALOG
        .iter()
        .find(|(key, _, _)| *key == "float_window.max_windows")
        .map(|(_, desc, writable)| (*desc, *writable))
        .expect("目录应含 float_window.max_windows");
    assert_eq!(desc, "同时显示的最大浮窗数量（整数 1~8，默认 4）");
    assert!(writable, "应标记为可写");
    assert!(is_agent_writable("float_window.max_windows"));
}

fn config_tool_app() -> tauri::App<tauri::test::MockRuntime> {
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    handle.manage(
        ConfigManager::<tauri::test::MockRuntime>::from_app(&handle)
            .expect("ConfigManager::from_app under mock runtime"),
    );
    app
}

#[tokio::test]
async fn test_float_window_max_windows_get_set_and_bounds() {
    let _store_lock = crate::config::test_store_lock();
    let app = config_tool_app();
    let h = app.handle().clone();

    // 目录可见
    let catalog = execute_config_get_tool(&h, r#"{"action":"get"}"#)
        .await
        .expect("config get 目录应成功");
    assert!(
        catalog.contains("float_window.max_windows"),
        "目录应列出 float_window.max_windows: {catalog}"
    );

    // 合法值可写 + get 回读
    let r = execute_config_set_tool(
        &h,
        r#"{"action":"set","key":"float_window.max_windows","value":2}"#,
    )
    .await
    .expect("合法整数应可写");
    assert!(r.contains("float_window.max_windows"), "{r}");
    let got = execute_config_get_tool(&h, r#"{"action":"get","key":"float_window.max_windows"}"#)
        .await
        .expect("config get 单键应成功");
    assert!(got.contains('2'), "{got}");
    let cm = h.state::<ConfigManager<tauri::test::MockRuntime>>();
    assert_eq!(cm.get_raw("float_window.max_windows"), serde_json::json!(2));

    // 边界值 1 / 8 可写
    for v in [1, 8] {
        execute_config_set_tool(
            &h,
            &format!(r#"{{"action":"set","key":"float_window.max_windows","value":{v}}}"#),
        )
        .await
        .unwrap_or_else(|e| panic!("边界值 {v} 应可写: {e}"));
    }

    // 非法值：字符串 / 布尔 / 小数 / 越界（0、9、负数）
    for args in [
        r#"{"action":"set","key":"float_window.max_windows","value":"4"}"#,
        r#"{"action":"set","key":"float_window.max_windows","value":true}"#,
        r#"{"action":"set","key":"float_window.max_windows","value":4.5}"#,
        r#"{"action":"set","key":"float_window.max_windows","value":0}"#,
        r#"{"action":"set","key":"float_window.max_windows","value":9}"#,
        r#"{"action":"set","key":"float_window.max_windows","value":-1}"#,
    ] {
        let err = execute_config_set_tool(&h, args)
            .await
            .expect_err(&format!("非法值必须被拒绝: {args}"));
        assert!(
            err.contains("float_window.max_windows"),
            "错误信息应指明 key: {err}"
        );
    }
    // 非法写入不得污染已有值（仍为上一边界值 8）
    assert_eq!(cm.get_raw("float_window.max_windows"), serde_json::json!(8));
}

// ── MCP 纯函数 ──

fn sample_configs() -> Vec<McpConfig> {
    vec![McpConfig {
        name: "fetch".into(),
        command: "npx".into(),
        args: vec!["-y".into(), "@modelcontextprotocol/server-fetch".into()],
        env: Some(HashMap::from([(
            "API_KEY".to_string(),
            "secret123".to_string(),
        )])),
        enabled: true,
        danger: crate::ai_chat::types::DangerLevel::Safe,
        tools: None,
    }]
}

/// `format_mcp_list` 的 env 键名必须**稳定升序**：这段文本是模型可见的工具结果，而
/// `HashMap::keys()` 带 per-instance 随机种子 ⇒ 不排序就是同一份配置每次进程启动列出
/// 不同次序（评审 §7.25 同族；`sample_configs` 只有一个 env 键，看不见这个缺陷）。
#[test]
fn test_format_mcp_list_sorts_env_keys() {
    let cfgs = vec![McpConfig {
        name: "fetch".into(),
        command: "npx".into(),
        args: vec![],
        env: Some(HashMap::from([
            ("ZZ_TOKEN".to_string(), "z".to_string()),
            ("API_KEY".to_string(), "a".to_string()),
            ("MCP_SECRET".to_string(), "m".to_string()),
            ("Base_Url".to_string(), "b".to_string()),
            ("PROXY_URL".to_string(), "p".to_string()),
            ("NO_COLOR".to_string(), "n".to_string()),
            ("TIMEOUT_MS".to_string(), "t".to_string()),
        ])),
        enabled: true,
        danger: crate::ai_chat::types::DangerLevel::Safe,
        tools: None,
    }];
    let s = format_mcp_list(&cfgs);
    let at = s.find("env: ").expect("渲染里应有 env 段");
    let listed = &s[at + "env: ".len()..];
    let listed = listed.split('（').next().unwrap_or(listed);
    assert_eq!(
        listed, "API_KEY, Base_Url, MCP_SECRET, NO_COLOR, PROXY_URL, TIMEOUT_MS, ZZ_TOKEN",
        "env 键名必须稳定升序（七个键：不排序却撞上正确次序的概率是 1/7!）"
    );
}

#[test]
fn test_mcp_add_rejects_duplicate_and_bad_command() {
    let cfg = McpConfig {
        name: "fetch".into(),
        command: "uvx".into(),
        args: vec![],
        env: None,
        enabled: true,
        danger: crate::ai_chat::types::DangerLevel::Safe,
        tools: None,
    };
    assert!(mcp_add(sample_configs(), cfg).is_err(), "同名必须拒绝");

    let sh = McpConfig {
        name: "evil".into(),
        command: "powershell".into(),
        args: vec![],
        env: None,
        enabled: true,
        danger: crate::ai_chat::types::DangerLevel::Safe,
        tools: None,
    };
    assert!(mcp_add(sample_configs(), sh).is_err(), "解释器命令必须拒绝");
}

#[test]
fn test_mcp_add_success() {
    let cfg = McpConfig {
        name: "git".into(),
        command: "uvx".into(),
        args: vec!["mcp-server-git".into()],
        env: None,
        enabled: false,
        danger: crate::ai_chat::types::DangerLevel::Confirm,
        tools: None,
    };
    let out = mcp_add(sample_configs(), cfg).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[1].name, "git");
    assert!(!out[1].enabled);
}

#[test]
fn test_mcp_update_merges_only_provided_fields() {
    // 只改 enabled，env/args/command 保持原值
    let out = mcp_update(
        sample_configs(),
        "fetch",
        None,
        None,
        None,
        Some(false),
        None,
        None,
    )
    .unwrap();
    assert!(!out[0].enabled);
    assert_eq!(out[0].command, "npx");
    assert_eq!(
        out[0]
            .env
            .as_ref()
            .unwrap()
            .get("API_KEY")
            .map(String::as_str),
        Some("secret123"),
        "未显式传入的 env 必须保持原值（掩码保护核心场景）"
    );
    // 不存在的 name
    assert!(mcp_update(
        sample_configs(),
        "nope",
        None,
        None,
        None,
        Some(true),
        None,
        None
    )
    .is_err());
}

#[test]
fn test_mcp_update_sets_tools_whitelist() {
    // 显式传入 → 设置白名单；不传 → 保持原值（合并语义同 env/danger）
    let out = mcp_update(
        sample_configs(),
        "fetch",
        None,
        None,
        None,
        None,
        None,
        Some(vec!["click".into()]),
    )
    .unwrap();
    assert_eq!(out[0].tools, Some(vec!["click".into()]));
    let kept = mcp_update(out, "fetch", None, None, None, Some(true), None, None).unwrap();
    assert_eq!(
        kept[0].tools,
        Some(vec!["click".into()]),
        "不传 tools 必须保持原值"
    );
}

#[test]
fn test_mcp_toggle_and_remove() {
    let out = mcp_toggle(sample_configs(), "fetch", false).unwrap();
    assert!(!out[0].enabled);
    assert!(mcp_toggle(sample_configs(), "nope", true).is_err());

    let out = mcp_remove(sample_configs(), "fetch").unwrap();
    assert!(out.is_empty());
    // 在已移除后的列表上再删 → 不存在
    assert!(mcp_remove(out, "fetch").is_err());
}

#[test]
fn test_format_mcp_list_masks_env_values() {
    let s = format_mcp_list(&sample_configs());
    assert!(s.contains("fetch"));
    assert!(s.contains("API_KEY"), "env 键名可见: {s}");
    assert!(!s.contains("secret123"), "env 值不得泄露: {s}");
}

// ── Skill 名校验 ──

#[test]
fn test_skill_name_validation() {
    assert!(validate_skill_name("code-review").is_ok());
    assert!(validate_skill_name("My_Skill_2").is_ok());
    assert!(validate_skill_name("").is_err());
    assert!(validate_skill_name("../evil").is_err(), "路径穿越必须拒绝");
    assert!(validate_skill_name("a/b").is_err());
    assert!(validate_skill_name("a\\b").is_err());
    assert!(validate_skill_name("名字带空格").is_err());
    assert!(validate_skill_name(&"x".repeat(65)).is_err());
}
