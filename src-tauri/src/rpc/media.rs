//! 媒体生成配置 / 语音（STT·TTS）/ 图片入库 / 模型与背景资产文件操作。
//!
//! 自 `rpc.rs` 原样拆出（零行为变更）：分支体逐字搬迁；路由见 `mod.rs`。

use super::{config_unavailable, resolve_app_data_dir, FrontendCmd};
use crate::config::ConfigManager;
use crate::error::{AppError, ErrorPayload};
use crate::media::config::MediaGroup;
use serde_json::Value;
use std::sync::atomic::Ordering;
use tauri::Manager;

/// 前端传来的媒体配置组名。刻意在 Rust 侧收口成枚举而不是让字符串一路传到底：
/// 它决定读哪个 config key、取哪个 keyring 账号，传错就会写到另一组去。
fn parse_media_group(raw: &str) -> Option<MediaGroup> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "image" => Some(MediaGroup::Image),
        "video" => Some(MediaGroup::Video),
        _ => None,
    }
}

/// 组名写错的后果是「配置静默写到另一组去」，所以这里给显式错误码而不是兜底成 image。
/// 不走 `AppError::Config(..).to_payload()`：那条路径会把消息剥成笼统的「配置错误」
/// （`error.rs` 的 `to_payload` Config 臂），前端就看不出是自己传错了。
fn invalid_media_group() -> ErrorPayload {
    ErrorPayload {
        code: "INVALID_MEDIA_GROUP".into(),
        message: "媒体配置组只能是 image 或 video".into(),
        retryable: false,
        detail: None,
    }
}

/// ImageAdmit / ImageAdmitBytes 共用的响应结构（前端 `ImageAdmitResult` 镜像）。
fn image_admit_value(r: crate::ai_chat::tools::image_store::ImageRef) -> Value {
    serde_json::json!({
        "id": r.id,
        "path": r.path.to_string_lossy(),
        "mediaType": r.media_type,
        "bytes": r.bytes,
        "width": r.width,
        "height": r.height,
    })
}

pub(super) async fn dispatch<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cmd: FrontendCmd,
) -> Result<Value, ErrorPayload> {
    match cmd {
        FrontendCmd::MediaGetConfig => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let image = MediaGroup::Image;
            let video = MediaGroup::Video;
            Ok(serde_json::json!({
                "image": cfg.media_group_view(image),
                "video": cfg.media_group_view(video),
                "presets": ConfigManager::<R>::media_presets(),
            }))
        }
        FrontendCmd::MediaSetConfig { group, config } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let Some(g) = parse_media_group(&group) else {
                return Err(invalid_media_group());
            };
            cfg.set_media_group(g, config).map_err(|e| e.to_payload())?;
            Ok(Value::Null)
        }
        FrontendCmd::MediaSetApiKey { group, api_key } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let Some(g) = parse_media_group(&group) else {
                return Err(invalid_media_group());
            };
            // 空串 = 删除（与 ConfigSetProviderApiKey 同语义）；错误文案不回显密钥。
            // Some(文案) = 有一层问不到 ⇒ **光记日志不够**（评审批次 87 的 B1：那时弹窗正显示
            // "已从系统密钥链删除密钥"）⇒ 文案一并回给前端，由界面显示成 warning。
            let note = cfg
                .set_media_api_key(g, &api_key)
                .map_err(|e| e.to_payload())?;
            if let Some(n) = &note {
                crate::emit_log(&app, "warn", "MediaGen", n);
            }
            Ok(note.map(Value::String).unwrap_or(Value::Null))
        }
        FrontendCmd::MediaTestImage { group } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let g =
                parse_media_group(group.as_deref().unwrap_or("image")).unwrap_or(MediaGroup::Image);
            let cfg_for_test = cfg.media_group(g);
            let preset = cfg_for_test
                .preset_id
                .as_deref()
                .and_then(crate::media::config::preset_by_id);
            let endpoint = match cfg_for_test.resolve(preset, g, cfg.media_api_key(g).as_deref()) {
                Ok(e) => e,
                Err(e) => {
                    return Ok(serde_json::json!({
                        "ok": false, "message": e.to_string(), "errorKind": e.kind.retry_hint(),
                    }))
                }
            };
            // 最小真生成：1 张、1:1、1K 档（供应商最便宜形态）。prompt 刻意无信息量，
            // 不携带任何用户内容出网。
            let mut req = crate::media::types::MediaRequest::new(
                crate::media::types::MediaCapability::TextToImage,
                "a small red circle on a white background",
            );
            req.model = endpoint.model.clone();
            req.count = Some(1);
            req.aspect = Some(crate::media::types::AspectRatio::R1x1);
            req.tier = Some(crate::media::types::ResolutionTier::OneK);
            match crate::media::service::generate_images(&endpoint, &req).await {
                Ok(out) => {
                    let first = out.stored.first();
                    Ok(serde_json::json!({
                        "ok": true,
                        "message": format!(
                            "生成成功：{}（模型 {}，{} 字节）",
                            first.map(|s| format!("{}×{}", s.width.unwrap_or(0), s.height.unwrap_or(0))).unwrap_or_default(),
                            endpoint.model,
                            first.map(|s| s.bytes).unwrap_or(0),
                        ),
                        "model": endpoint.model,
                        "assets": out.stored.iter().map(|s| serde_json::json!({
                            "id": s.id, "mediaType": s.media_type, "bytes": s.bytes,
                            "width": s.width, "height": s.height,
                        })).collect::<Vec<_>>(),
                    }))
                }
                Err(e) => Ok(serde_json::json!({
                    "ok": false, "message": e.to_string(), "errorKind": e.kind.retry_hint(),
                    "retryable": e.retryable,
                })),
            }
        }
        FrontendCmd::MediaListTasks => Ok(serde_json::json!({
            "tasks": crate::media::video::list_live_tasks(),
        })),
        FrontendCmd::MediaCancelTask { task_id } => {
            // 幂等：已终态/不存在的任务返回 false，前端据此收起卡片而不是报错。
            // reason 只进台账与日志，不回显密钥（MediaTask 本身也不含任何凭据字段）。
            let cancelled = crate::media::video::cancel(&task_id, Some("用户从任务卡取消"));
            Ok(serde_json::json!({ "cancelled": cancelled }))
        }
        FrontendCmd::TranscribeAudio { audio_b64 } => {
            use base64::Engine as _;
            let audio_bytes = base64::engine::general_purpose::STANDARD
                .decode(audio_b64.as_bytes())
                .map_err(|e| AppError::Internal(format!("音频 base64 解码失败: {e}")))?;
            let state = app.state::<crate::sherpa::SherpaState>();
            let result = crate::sherpa::stt_transcribe(state, audio_bytes).await?;
            // B3：SenseVoice 情绪标签随转写结果下发（前端映射 Live2D 表情预设）
            Ok(serde_json::json!({
                "text": result.text,
                "emotion": result.emotion,
            }))
        }
        FrontendCmd::ClearHubBackground { image_path } => {
            // 真正删除已保存的背景文件（与 CopyToAppData 同款 B1 门禁，S1 P0-3）。
            // 目录门禁：父目录必须恰为 <app_data>/backgrounds/，防路径穿越。
            let app_data = resolve_app_data_dir(&app)?;
            let backgrounds_dir = app_data.join("backgrounds");
            let target = std::path::Path::new(&image_path);
            if target
                .parent()
                .map(|p| p != backgrounds_dir.as_path())
                .unwrap_or(true)
            {
                return Err(AppError::Config(
                    "ClearHubBackground: 路径不在 backgrounds 目录内".into(),
                )
                .into());
            }
            // 文件名门禁：仅允许本应用生成的 hub_bg.* 命名。
            // 两种前缀都放行：`hub_bg.<时间戳>.<ext>`（当前前端 ThemeSettings 生成）
            // 与 `hub_bg_<时间戳>.<ext>`（旧前缀，门禁曾只认 `hub_bg.` 导致存量文件删不掉）。
            let fname = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if fname.is_empty() || !(fname.starts_with("hub_bg.") || fname.starts_with("hub_bg_")) {
                return Err(AppError::Config("ClearHubBackground: 非法文件名".into()).into());
            }
            // IO 不进 IPC 线程（限制 26），NotFound 视为幂等成功（返回 false）。
            let target_copy = target.to_path_buf();
            let removed =
                tokio::task::spawn_blocking(move || match std::fs::remove_file(&target_copy) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(e) => Err(AppError::Internal(format!("删除背景文件失败: {e}"))),
                })
                .await
                .map_err(|e| AppError::Internal(format!("ClearHubBackground task failed: {e}")))?;
            Ok(Value::Bool(removed?))
        }
        FrontendCmd::DeleteModelFolder { dir_name } => {
            // 真正删除 models 下的模型目录（与 ClearHubBackground 同款 B1 门禁）。
            // 目录名门禁：必须是单一目录名（无分隔符/..），防路径穿越。
            let name_path = std::path::Path::new(&dir_name);
            let is_flat_dir_name = !dir_name.is_empty()
                && name_path
                    .file_name()
                    .map(|n| n.to_string_lossy() == dir_name.as_str())
                    .unwrap_or(false);
            if !is_flat_dir_name {
                return Err(AppError::Config("DeleteModelFolder: 非法目录名".into()).into());
            }
            let app_data = resolve_app_data_dir(&app)?;
            let models_dir = app_data.join("models");
            let target = models_dir.join(&dir_name);
            // 父目录门禁：目标父目录必须恰为 <app_data>/models/。
            if target
                .parent()
                .map(|p| p != models_dir.as_path())
                .unwrap_or(true)
            {
                return Err(
                    AppError::Config("DeleteModelFolder: 路径不在 models 目录内".into()).into(),
                );
            }
            // IO 不进 IPC 线程（限制 26），NotFound 视为幂等成功（返回 false）。
            let target_copy = target.clone();
            let removed =
                tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&target_copy) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(e) => Err(AppError::Internal(format!("删除模型目录失败: {e}"))),
                })
                .await
                .map_err(|e| AppError::Internal(format!("DeleteModelFolder task failed: {e}")))?;
            Ok(Value::Bool(removed?))
        }
        FrontendCmd::AttachmentsCopy { source_path } => {
            // 附件复制（B12 / 前端 src/api/fs.ts attachmentsCopy）。
            // 目标：app_data_dir()/attachments/<uuid>.<原扩展名>。唯一名由 uuid 生成
            // （Cargo.toml 已含 uuid v4 依赖，不新增），来源是 dialog 选中的任意路径，
            // 目标名不含用户输入 → 无路径穿越面。复用 CopyToAppData 骨架
            // （spawn_blocking + 源文件校验，限制#26 DB/IO 不进 IPC 线程）。
            let app_data = resolve_app_data_dir(&app)?;
            let dest_dir = app_data.join("attachments");
            let src = std::path::PathBuf::from(&source_path);
            // 保留原扩展名（供前端按类型展示/预览）；无扩展名则仅 uuid。
            let ext = src
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .filter(|e| !e.is_empty());
            let unique = uuid::Uuid::new_v4().to_string();
            let file_name = match &ext {
                Some(e) => format!("{unique}.{e}"),
                None => unique,
            };
            let dest = dest_dir.join(&file_name);
            let dest_dir_copy = dest_dir.clone();
            let dest_copy = dest.clone();
            let src_copy = src.clone();
            let copy_result = tokio::task::spawn_blocking(move || {
                let src_meta = std::fs::metadata(&src_copy)
                    .map_err(|e| AppError::Config(format!("AttachmentsCopy: 源文件不可读: {e}")))?;
                if !src_meta.is_file() {
                    return Err(AppError::Config(
                        "AttachmentsCopy: source 不是普通文件".into(),
                    ));
                }
                std::fs::create_dir_all(&dest_dir_copy)?;
                std::fs::copy(&src_copy, &dest_copy)?;
                Ok::<(), AppError>(())
            })
            .await
            .map_err(|e| AppError::Internal(format!("AttachmentsCopy task failed: {e}")))?;
            copy_result?;
            Ok(Value::String(dest.to_string_lossy().to_string()))
        }
        FrontendCmd::ImageAdmit { source_path } => {
            // 图片统一入场（对齐 harness 规范化附件层）：读源 → image_store::admit
            // （规范化 + content-addressed 持久化）。与 AttachmentsCopy 同骨架：
            // 任意路径来源（dialog 选中），spawn_blocking 承载解码/IO（限制#26）。
            let app_data = resolve_app_data_dir(&app)?;
            let src = std::path::PathBuf::from(&source_path);
            let src_copy = src.clone();
            let admit_result = tokio::task::spawn_blocking(move || {
                let src_meta = std::fs::metadata(&src_copy)
                    .map_err(|e| AppError::Config(format!("ImageAdmit: 源文件不可读: {e}")))?;
                if !src_meta.is_file() {
                    return Err(AppError::Config("ImageAdmit: source 不是普通文件".into()));
                }
                if src_meta.len() > 20 * 1024 * 1024 {
                    return Err(AppError::Config("ImageAdmit: 源图片超过 20MB 上限".into()));
                }
                let bytes = std::fs::read(&src_copy)
                    .map_err(|e| AppError::Config(format!("ImageAdmit: 读取失败: {e}")))?;
                // 存储根幂等初始化（正常路径由 app setup 先行完成）
                crate::ai_chat::tools::image_store::init_root(&app_data);
                let r = crate::ai_chat::tools::image_store::admit(&bytes)
                    .map_err(|e| AppError::Config(format!("ImageAdmit: {e}")))?;
                Ok::<serde_json::Value, AppError>(image_admit_value(r))
            })
            .await
            .map_err(|e| AppError::Internal(format!("ImageAdmit task failed: {e}")))?;
            Ok(admit_result?)
        }
        FrontendCmd::ImageAdmitBytes { data_base64 } => {
            // 粘贴图片字节入场（输入框 Ctrl+V / 文件转 base64）：解码后走与 ImageAdmit
            // 完全相同的 image_store::admit 管线，返回同一引用事实结构。
            let app_data = resolve_app_data_dir(&app)?;
            let admit_result = tokio::task::spawn_blocking(move || {
                use base64::Engine as _;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data_base64.as_bytes())
                    .map_err(|e| {
                        AppError::Config(format!("ImageAdmitBytes: base64 解码失败: {e}"))
                    })?;
                if bytes.len() > 20 * 1024 * 1024 {
                    return Err(AppError::Config(
                        "ImageAdmitBytes: 源图片超过 20MB 上限".into(),
                    ));
                }
                crate::ai_chat::tools::image_store::init_root(&app_data);
                let r = crate::ai_chat::tools::image_store::admit(&bytes)
                    .map_err(|e| AppError::Config(format!("ImageAdmitBytes: {e}")))?;
                Ok::<serde_json::Value, AppError>(image_admit_value(r))
            })
            .await
            .map_err(|e| AppError::Internal(format!("ImageAdmitBytes task failed: {e}")))?;
            Ok(admit_result?)
        }
        FrontendCmd::ImageRefPath { id } => {
            // 图片引用解析（前端渲染历史消息标记）：bucket 目录扫描，只读。
            let app_data = resolve_app_data_dir(&app)?;
            let id_copy = id.clone();
            let resolved = tokio::task::spawn_blocking(move || {
                crate::ai_chat::tools::image_store::init_root(&app_data);
                Ok::<serde_json::Value, AppError>(
                    match crate::ai_chat::tools::image_store::ref_path(&id_copy) {
                        Some((path, media_type)) => serde_json::json!({
                            "path": path.to_string_lossy(),
                            "mediaType": media_type,
                        }),
                        None => Value::Null,
                    },
                )
            })
            .await
            .map_err(|e| AppError::Internal(format!("ImageRefPath task failed: {e}")))?;
            Ok(resolved?)
        }
        FrontendCmd::TtsSynthesize { text, emotion } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let out = crate::tts::tts_synthesize(
                text,
                emotion,
                cfg,
                app.state::<crate::sherpa::SherpaState>(),
            )
            .await
            .map_err(AppError::Internal)?;
            // 音频字节 IPC 改 base64 返回（2026-08-24）：与 TranscribeAudio 入向同因
            //（Vec<u8> → JSON number[] 膨胀 3-5x）；与 ttsTestVoice 的返回形态统一。
            // 2026-09-20 起扩展为 { audioBase64, volumes, sliceMs }：口型音量数组
            // 由 Rust 计算（D1：前端不再有 AnalyserNode 特征提取路径）。
            use base64::Engine as _;
            Ok(serde_json::json!({
                "audioBase64": base64::engine::general_purpose::STANDARD.encode(&out.audio),
                "volumes": out.volumes,
                "sliceMs": out.slice_ms,
            }))
        }
        FrontendCmd::TtsTestVoice { config } => {
            // S1 P1-2：settings 窗口 http scope 只放行 openai.com，前端 fetch 直连
            // GPT-SoVITS/MiMo 必被拦截；测试请求整体迁到 Rust 共享 client 发出。
            let b64 = crate::tts::tts_test_voice(config)
                .await
                .map_err(|e| e.to_payload())?;
            Ok(Value::String(b64))
        }
        FrontendCmd::TtsHotSwitchModel {
            api_url,
            gpt_weight_path,
            sovits_weight_path,
        } => {
            crate::tts::tts_hot_switch_model(api_url, gpt_weight_path, sovits_weight_path)
                .await
                .map_err(|e| e.to_payload())?;
            Ok(Value::Null)
        }
        FrontendCmd::VoiceGetStatus => {
            // B4: ConfigManager 未初始化时回退默认引擎（sherpa-onnx），不阻断状态查询
            let engine: String = app
                .try_state::<ConfigManager<R>>()
                .and_then(|cfg| cfg.get("voice.engine"))
                .unwrap_or_else(|| "sherpa-onnx".into());
            let s = app.state::<crate::sherpa::SherpaState>();
            let status = serde_json::json!({
                "engine": engine,
                "initStatus": s.init_status.load(Ordering::Relaxed),
                "error": s.init_error.lock().await.clone(),
            });
            Ok(status)
        }
        other => Err(super::unrouted(&other)),
    }
}
