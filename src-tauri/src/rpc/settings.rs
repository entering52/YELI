//! 配置读写、Provider 配置与连通性探测、动作别名。
//!
//! 自 `rpc.rs` 原样拆出（零行为变更）：分支体逐字搬迁；路由见 `mod.rs`。

use super::provider_probe::{
    apply_llm_auth, classify_probe_failure, parse_model_ids, prepare_llm_probe, probe_detail,
    probe_log, ProbePrep,
};
use super::{config_unavailable, FrontendCmd};
use crate::config::ConfigManager;
use crate::error::{AppError, ErrorPayload};
use serde_json::Value;
use std::collections::HashMap;
use tauri::Manager;

/// Merge apiKey from old TTS config entries when frontend sends empty apiKey.
/// Frontend can't read apiKey (SENSITIVE_KEY blocks it), so unedited entries arrive with empty apiKey.
/// Preserve the old key for entries with matching id.
fn merge_tts_api_keys(old_list: Vec<Value>, new_list: Vec<Value>) -> Vec<Value> {
    new_list
        .into_iter()
        .map(|mut entry| {
            if let Some(obj) = entry.as_object_mut() {
                let new_key = obj.get("apiKey").and_then(|v| v.as_str()).unwrap_or("");
                if new_key.is_empty() {
                    let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(old) = old_list
                        .iter()
                        .find(|e| e.get("id").and_then(|v| v.as_str()) == Some(id))
                    {
                        if let Some(old_key) = old.get("apiKey").and_then(|v| v.as_str()) {
                            if !old_key.is_empty() {
                                obj.insert(
                                    "apiKey".to_string(),
                                    Value::String(old_key.to_string()),
                                );
                            }
                        }
                    }
                }
            }
            entry
        })
        .collect()
}

/// Restore real env values that were masked by `mask_mcp_envs` (S1 P2-2):
/// the non-collidable `__YELI_MASK__<hash>` placeholder echoed back by the
/// frontend is replaced with the previously stored value (matched by config
/// `name`); real env values are kept untouched. Unknown masked keys (mask
/// present but no prior value) are cleared to empty to avoid persisting a
/// literal placeholder.
///
/// B11 修复 (2026-08-06)：McpPanel.vue 重命名卡片只改 `name`，env 仍是掩码占位符。
/// 若仍按 `name` 匹配 → 新 name 无旧 base → 占位符原样落库 → env/token 永久丢失。
/// 兜底：name 失配时用**掩码 key 集签名**反查旧配置（掩码占位符由 env key 哈希生成，
/// 重命名不改变 env → key 集可唯一识别被重命名的旧 item），在新 name 下恢复真实值。
/// 仍找不到来源的占位符一律清空（不落库占位符），与 S1 P2-2 既有策略保持一致。
pub(super) fn merge_mcp_envs(old_list: Vec<Value>, new_list: Vec<Value>) -> Vec<Value> {
    let mask_prefix = crate::config::MASK_PREFIX;
    new_list
        .into_iter()
        .enumerate()
        .map(|(new_idx, mut item)| {
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(Value::Object(map)) = item.get_mut("env") {
                // 主匹配：按 config name 找旧 env（原逻辑）。
                let mut old_env = old_list
                    .iter()
                    .find(|e| e.get("name").and_then(|v| v.as_str()) == Some(name.as_str()))
                    .and_then(|e| e.get("env"))
                    .and_then(|e| e.as_object());
                // B11 兜底：name 失配 = 卡片被重命名（env 掩码占位符未变）。
                if old_env.is_none() {
                    old_env = find_old_env_by_mask_signature(&old_list, map, new_idx);
                }
                if let Some(old_env) = old_env {
                    for (k, v) in map.iter_mut() {
                        let is_mask = v
                            .as_str()
                            .map(|s| s.starts_with(mask_prefix))
                            .unwrap_or(false);
                        if is_mask {
                            if let Some(real) = old_env.get(k) {
                                *v = real.clone();
                            } else {
                                *v = Value::String(String::new());
                            }
                        }
                    }
                } else {
                    // 无任何旧 env 来源：禁止占位符原样落库（真实值不受影响）。
                    for v in map.values_mut() {
                        if v.as_str()
                            .map(|s| s.starts_with(mask_prefix))
                            .unwrap_or(false)
                        {
                            *v = Value::String(String::new());
                        }
                    }
                }
            }
            item
        })
        .collect()
}

/// B11 重命名兜底匹配：旧列表中哪个 item 的 env key 与当前 item 的掩码 key 集重合最多。
/// 掩码占位符 `__YELI_MASK__<hash(key)>` 由 env key 决定，重命名不改变 env →
/// 用 key 集签名识别被重命名的旧配置。取最高分；同分时优先同下标（重命名保持数组顺序），
/// 其次保持旧列表先后顺序（确定性）。无候选（掩码 key 集为空 / 无重合）返回 None。
fn find_old_env_by_mask_signature<'a>(
    old_list: &'a [Value],
    new_map: &serde_json::Map<String, Value>,
    new_idx: usize,
) -> Option<&'a serde_json::Map<String, Value>> {
    let mask_prefix = crate::config::MASK_PREFIX;
    let masked_keys: Vec<&str> = new_map
        .iter()
        .filter(|(_, v)| {
            v.as_str()
                .map(|s| s.starts_with(mask_prefix))
                .unwrap_or(false)
        })
        .map(|(k, _)| k.as_str())
        .collect();
    if masked_keys.is_empty() {
        return None;
    }
    let mut best: Option<(usize, usize)> = None; // (score, old_idx)
    for (i, e) in old_list.iter().enumerate() {
        let Some(old_env) = e.get("env").and_then(|e| e.as_object()) else {
            continue;
        };
        let score = masked_keys
            .iter()
            .filter(|k| old_env.contains_key(**k))
            .count();
        if score == 0 {
            continue;
        }
        let better = match best {
            None => true,
            Some((bs, bi)) => score > bs || (score == bs && i == new_idx && bi != new_idx),
        };
        if better {
            best = Some((score, i));
        }
    }
    best.and_then(|(_, i)| {
        old_list
            .get(i)
            .and_then(|e| e.get("env"))
            .and_then(|e| e.as_object())
    })
}

pub(super) async fn dispatch<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cmd: FrontendCmd,
) -> Result<Value, ErrorPayload> {
    match cmd {
        FrontendCmd::ConfigGet { key } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            if key == "providers" {
                return Ok(
                    serde_json::to_value(cfg.get_provider_info_list()).unwrap_or(Value::Null)
                );
            }
            if key == "mcp.configs" {
                let val = cfg.get::<Value>(&key).unwrap_or(Value::Null);
                return Ok(crate::config::mask_mcp_envs(&val));
            }
            if crate::config::SENSITIVE_KEY_PREFIXES
                .iter()
                .any(|p| key.starts_with(p))
            {
                return Ok(Value::Null);
            }
            Ok(cfg.get::<Value>(&key).unwrap_or(Value::Null))
        }
        FrontendCmd::ConfigGetBatch { keys } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let mut results: HashMap<String, Value> = HashMap::new();
            for key in &keys {
                // mcp.configs 掩码分支须先于 SENSITIVE_KEY_PREFIXES 拦截（与单 key
                // ConfigGet 对齐）：C2 只要求 LLM config action=get 整体拦截，前端回读需要
                // 掩码结构（env 占位符 __YELI_MASK__<hash> 由回写 merge_mcp_envs 还原）。
                if key == "mcp.configs" {
                    let val = cfg.get_raw(key);
                    results.insert(key.clone(), crate::config::mask_mcp_envs(&val));
                } else if crate::config::SENSITIVE_KEY_PREFIXES
                    .iter()
                    .any(|p| key.starts_with(p))
                {
                    results.insert(key.clone(), Value::Null);
                } else {
                    results.insert(key.clone(), cfg.get_raw(key));
                }
            }
            Ok(serde_json::to_value(results).map_err(AppError::Serde)?)
        }
        FrontendCmd::ConfigSet { key, value } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            if key == "providers" {
                let p: Vec<crate::ai_chat::types::ProviderConfig> =
                    serde_json::from_value(value)
                        .map_err(|e| AppError::Config(format!("Invalid providers: {e}")))?;
                cfg.set_providers(p)?;
                // 广播由 ConfigManager::set 统一发出（限制 29）
                return Ok(Value::Null);
            }
            // Special: tts.list — merge apiKey from existing config (same pattern as providers)
            if key == "tts.list" {
                let new_list: Vec<Value> = serde_json::from_value(value)
                    .map_err(|e| AppError::Config(format!("Invalid tts.list: {e}")))?;
                cfg.update("tts.list", |old_list: Vec<Value>| {
                    Ok(merge_tts_api_keys(old_list, new_list))
                })?;
                // 广播由 ConfigManager::set_raw 统一发出（限制 29）
                return Ok(Value::Null);
            }
            // Special: mcp.configs — restore real env values masked as "****" by mask_mcp_envs.
            // The frontend echoes the whole array back on save; masked placeholders must be
            // replaced with the previously stored values, otherwise McpPanel edits would
            // overwrite real env (often MCP server tokens) with "****".
            if key == "mcp.configs" {
                let new_list: Vec<Value> = serde_json::from_value(value)
                    .map_err(|e| AppError::Config(format!("Invalid mcp.configs: {e}")))?;
                // R4.4.4: 命令白名单校验 — 拒绝 shell 解释器，防 XSS 注入任意命令
                for v in &new_list {
                    let cmd = v["command"].as_str().unwrap_or_default();
                    crate::config::validate_mcp_command(cmd).map_err(|e| {
                        AppError::Config(format!("MCP 命令校验失败（{}）: {}", v["name"], e))
                    })?;
                }
                cfg.update("mcp.configs", |old_list: Vec<Value>| {
                    Ok(merge_mcp_envs(old_list, new_list))
                })?;
                // 广播由 ConfigManager::set_raw 统一发出（限制 29）
                return Ok(Value::Null);
            }
            // B3 (R2.4.2): 敏感 key 写拦截 —— 与读侧 SENSITIVE_KEY_PREFIXES 对称。
            // providers/tts.list/mcp.configs 已在上面特判路径处理；im.qq/im.wechat 是 IM 渠道凭证，
            // 设置页必须经此路径写入（读回只经 `ImConfig` 掩码的 `*Exists` 标志，运行时凭证只在 Rust 内流转），
            // 其余敏感前缀（providers.list / tts.api_key）一律拒绝。
            if crate::config::SENSITIVE_KEY_PREFIXES
                .iter()
                .any(|p| key.starts_with(p))
                && !key.starts_with("im.qq")
                && !key.starts_with("im.wechat")
            {
                return Err(AppError::Config(format!(
                    "拒绝写入敏感配置 key '{}'（密钥值不得经 ConfigSet 写入）",
                    key
                ))
                .into());
            }
            cfg.set_raw(&key, value)?;
            Ok(Value::Null)
        }
        FrontendCmd::ConfigGetProviders => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            Ok(serde_json::to_value(cfg.get_provider_info_list()).map_err(AppError::Serde)?)
        }
        FrontendCmd::ConfigSetProviders { providers } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            cfg.set_providers(providers)?;
            // 广播由 ConfigManager::set 统一发出（限制 29）
            Ok(Value::Null)
        }
        FrontendCmd::ConfigSetProviderApiKey {
            provider_id,
            api_key,
        } => {
            // B8 回归修复：key 只写 keychain（读回校验，失败不落明文 config），
            // 由 ConfigManager::set_provider_api_key 统一处理（内部含 DPAPI 兜底）。
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            cfg.set_provider_api_key(&provider_id, &api_key)
                .map_err(|e| e.to_payload())?;
            Ok(Value::Null)
        }
        FrontendCmd::ConfigGetTtsList => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            Ok(serde_json::to_value(cfg.get_tts_info_list()).map_err(AppError::Serde)?)
        }
        FrontendCmd::ProviderTestConnection {
            base_url,
            api_key,
            model_name,
            provider,
            provider_id,
        } => {
            // 共用探测管道（校验 → key 解析 → client），每步盯点日志见 prepare_llm_probe
            let (client, key, is_anthropic) = match prepare_llm_probe(
                &app,
                &base_url,
                &api_key,
                provider_id.as_deref(),
                &provider,
                Some(&model_name),
            )? {
                ProbePrep::Invalid { kind, message } => {
                    return Ok(
                        serde_json::json!({ "ok": false, "message": message, "errorKind": kind }),
                    )
                }
                ProbePrep::Ready {
                    client,
                    key,
                    is_anthropic,
                } => (client, key, is_anthropic),
            };
            let url = if is_anthropic {
                crate::ai_chat::provider::anthropic_messages_url(&base_url)
            } else {
                crate::ai_chat::provider::chat_completions_url(&base_url)
            };
            probe_log(&app, "info", &format!("端点 URL: POST {url}"));
            let body = serde_json::json!({
                "model": model_name,
                "max_tokens": 3,
                "messages": [{"role": "user", "content": "hi"}]
            });
            let req = apply_llm_auth(client.post(&url).json(&body), is_anthropic, &key);
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    probe_log(&app, "info", &format!("测试连通性响应: HTTP {status}"));
                    if status.is_success() {
                        Ok(
                            serde_json::json!({"ok": true, "message": "连接成功", "errorKind": "none"}),
                        )
                    } else {
                        // 失败必须说清哪里错（2026-08-26）：分类 + 修复指引 + 原始响应摘要
                        let text = resp.text().await.unwrap_or_default();
                        let (kind, msg) =
                            classify_probe_failure(None, Some(status.as_u16()), &text);
                        probe_log(
                            &app,
                            "warn",
                            &format!("测试失败分类: kind={kind}, HTTP {status}"),
                        );
                        Ok(serde_json::json!({
                            "ok": false,
                            "message": format!("{msg}{}", probe_detail(&text)),
                            "errorKind": kind,
                        }))
                    }
                }
                Err(e) => {
                    let (kind, msg) = classify_probe_failure(Some(&e), None, "");
                    probe_log(&app, "warn", &format!("测试失败分类: kind={kind}, {e}"));
                    Ok(serde_json::json!({ "ok": false, "message": msg, "errorKind": kind }))
                }
            }
        }
        FrontendCmd::ProviderListModels {
            base_url,
            api_key,
            provider,
            provider_id,
        } => {
            let (client, key, is_anthropic) = match prepare_llm_probe(
                &app,
                &base_url,
                &api_key,
                provider_id.as_deref(),
                &provider,
                None,
            )? {
                ProbePrep::Invalid { kind, message } => {
                    return Ok(
                        serde_json::json!({ "ok": false, "message": message, "errorKind": kind }),
                    )
                }
                ProbePrep::Ready {
                    client,
                    key,
                    is_anthropic,
                } => (client, key, is_anthropic),
            };
            // OpenAI 兼容（openai/deepseek/custom/ollama）: {base}/models；
            // Anthropic: {base}/v1/models（limit=100 拉满分页上限）
            let url = if is_anthropic {
                crate::ai_chat::provider::anthropic_models_url(&base_url)
            } else {
                format!("{}/models", base_url.trim_end_matches('/'))
            };
            probe_log(&app, "info", &format!("端点 URL: GET {url}"));
            let req = apply_llm_auth(client.get(&url), is_anthropic, &key);
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    probe_log(&app, "info", &format!("模型列表响应: HTTP {status}"));
                    if !status.is_success() {
                        // 失败必须说清哪里错（2026-08-26）：分类 + 修复指引 + 原始响应摘要
                        let (kind, msg) =
                            classify_probe_failure(None, Some(status.as_u16()), &text);
                        probe_log(
                            &app,
                            "warn",
                            &format!("获取模型失败分类: kind={kind}, HTTP {status}"),
                        );
                        return Ok(serde_json::json!({
                            "ok": false,
                            "message": format!("{msg}{}", probe_detail(&text)),
                            "errorKind": kind,
                        }));
                    }
                    let models = parse_model_ids(&text);
                    probe_log(&app, "info", &format!("解析出 {} 个模型", models.len()));
                    if models.is_empty() {
                        return Ok(serde_json::json!({
                            "ok": false,
                            "message": "该服务未提供可解析的模型列表（可能不支持 /models 接口）。请直接手动填写模型代码。",
                            "errorKind": "unknown",
                        }));
                    }
                    Ok(serde_json::json!({"ok": true, "models": models}))
                }
                Err(e) => {
                    let (kind, msg) = classify_probe_failure(Some(&e), None, "");
                    probe_log(&app, "warn", &format!("获取模型失败分类: kind={kind}, {e}"));
                    Ok(serde_json::json!({ "ok": false, "message": msg, "errorKind": kind }))
                }
            }
        }
        FrontendCmd::MotionAliasSet { model_id, aliases } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            cfg.update(
                "motion_aliases",
                |mut all: HashMap<String, HashMap<String, String>>| {
                    all.insert(model_id, aliases);
                    Ok(all)
                },
            )?;
            Ok(Value::Null)
        }

        // ── Orchestrator ──
        other => Err(super::unrouted(&other)),
    }
}
