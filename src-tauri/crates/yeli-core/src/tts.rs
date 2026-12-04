use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::Ordering;
use ts_rs::TS;

use crate::config::ConfigManager;
use crate::error::AppError;

struct TtsConfig {
    engine_type: String,
    api_url: String,
    api_key: String,
    model: String,
    voice_id: String,
    // GPT-SoVITS 参考音频参数（与前端 testTTS 对齐）
    ref_audio_path: String,
    prompt_text: String,
    prompt_lang: String,
    text_lang: String,
}

/// TTS 语音测试请求配置（L3 / R3.6 + R2.4.3）。
/// 测试仅验证连通性：**不含 apiKey 字段**，Rust 侧发请求时绝不读取/携带 apiKey。
/// 跨 IPC 传输（rpc.rs FrontendCmd::TtsTestVoice），serde 与 ts-rs 的 rename_all 成对出现
/// （CLAUDE.md anti-pattern：缺 serde(rename_all) 会导致前端 camelCase JSON 反序列化失败）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct TtsTestVoiceConfig {
    pub api_url: String,
    pub engine_type: String, // "gpt-sovits" | "mimo-tts" | 其他 → openai
    pub model: String,       // 默认 mimo-v2.5-tts / tts-1
    pub voice_id: String,
    pub text_lang: String,
    pub prompt_text: String,
    pub prompt_lang: String,
    pub ref_audio_path: String,
    pub text: String,
}

fn get_active_tts_config<R: tauri::Runtime>(cm: &ConfigManager<R>) -> Result<TtsConfig, String> {
    let enabled: bool = cm.get("tts.enabled").unwrap_or(false);
    if !enabled {
        return Err("TTS disabled".into());
    }

    let list: Vec<Value> = cm.get("tts.list").unwrap_or_default();
    let active_id: String = cm.get("tts.activeId").unwrap_or_default();

    let cfg = list
        .iter()
        .find(|v| v["id"].as_str() == Some(&active_id))
        .or_else(|| list.first())
        .ok_or("no TTS config found")?;

    Ok(TtsConfig {
        engine_type: cfg["engineType"]
            .as_str()
            .unwrap_or("gpt-sovits")
            .to_string(),
        api_url: cfg["apiUrl"].as_str().unwrap_or("").to_string(),
        api_key: cfg["apiKey"].as_str().unwrap_or("").to_string(),
        model: cfg["model"].as_str().unwrap_or("").to_string(),
        voice_id: cfg["voiceId"].as_str().unwrap_or("").to_string(),
        ref_audio_path: cfg["refAudioPath"].as_str().unwrap_or("").to_string(),
        prompt_text: cfg["promptText"].as_str().unwrap_or("").to_string(),
        prompt_lang: cfg["promptLang"].as_str().unwrap_or("zh").to_string(),
        text_lang: cfg["textLang"].as_str().unwrap_or("zh").to_string(),
    })
}

/// tts_synthesize 的输出：音频字节 + 口型音量数组（方案1：后端 RMS 音量数组）。
/// audio 保持原始字节（wav/mp3），base64 编码留在 IPC 层（rpc.rs，与历史注释同因）；
/// volumes 为空表示无法计算音量（如外部引擎解码失败），前端降级随机口型。
#[derive(Debug, Clone)]
pub struct TtsSynthesisOutput {
    pub audio: Vec<u8>,
    pub volumes: Vec<f32>,
    pub slice_ms: u32,
}

/// 外部引擎字节 → TtsSynthesisOutput（symphonia 解码算音量；解码失败降级空 volumes，
/// 不阻断播放——音频本身是有效载荷，口型只是增强）
fn external_output(audio: Vec<u8>) -> TtsSynthesisOutput {
    let volumes = match crate::audio_analysis::decode_to_mono_f32(&audio) {
        Ok((samples, sample_rate)) => crate::audio_analysis::compute_rms_volumes(
            &samples,
            sample_rate,
            crate::audio_analysis::TTS_SLICE_MS,
        ),
        Err(e) => {
            tracing::warn!("[TTS] 外部引擎音量计算失败（口型降级随机）: {e}");
            Vec::new()
        }
    };
    TtsSynthesisOutput {
        audio,
        volumes,
        slice_ms: crate::audio_analysis::TTS_SLICE_MS,
    }
}

// 注意：未注册为直接 tauri command（经 rpc_handler 转发），故可泛型化供 mock 测试
// emotion 保留：FrontendCmd::TtsSynthesize 的 IPC 契约参数（rpc.rs + api/tts.ts），
// 当前各引擎实现未消费（gpt-sovits /tts 无 emotion 参数，sherpa 本地引擎不支持情绪）
#[allow(unused_variables)]
pub async fn tts_synthesize<R: tauri::Runtime>(
    text: String,
    emotion: String,
    state: tauri::State<'_, ConfigManager<R>>,
    sherpa_state: tauri::State<'_, crate::sherpa::SherpaState>,
) -> Result<TtsSynthesisOutput, String> {
    // voice.engine 分发：sherpa-onnx（默认）→ 本地 VITS；external → 外部 3 引擎
    let engine: String = state
        .get("voice.engine")
        .unwrap_or_else(|| "sherpa-onnx".into());
    if engine == "sherpa-onnx" || engine.is_empty() {
        let init = sherpa_state.init_status.load(Ordering::Relaxed);
        if init != 1 {
            let err = sherpa_state.init_error.lock().await.clone();
            return Err(format!("Sherpa 引擎未就绪（状态 {init}）: {err}"));
        }
        let tts = sherpa_state.tts.clone();
        let sid: i32 = state.get("voice.sherpa.ttsSpeakerId").unwrap_or(2);
        let speed: f32 = state.get("voice.sherpa.ttsSpeed").unwrap_or(1.0);
        tokio::task::spawn_blocking(move || {
            let guard = tts.blocking_lock();
            let tts = guard.as_ref().ok_or_else(|| "tts 未初始化".to_string())?;
            // A3：PCM 在手直接算音量，不做 WAV→PCM 二次解码
            let (samples, sample_rate) = crate::sherpa::tts_synthesize_pcm(tts, &text, sid, speed)
                .map_err(|e| e.to_string())?;
            let volumes = crate::audio_analysis::compute_rms_volumes(
                &samples,
                sample_rate,
                crate::audio_analysis::TTS_SLICE_MS,
            );
            let wav = crate::wav::f32_to_wav_bytes(&samples, sample_rate);
            Ok(TtsSynthesisOutput {
                audio: wav,
                volumes,
                slice_ms: crate::audio_analysis::TTS_SLICE_MS,
            })
        })
        .await
        .map_err(|e| e.to_string())?
    } else {
        // external 模式：现有 3 引擎逻辑（字节 → symphonia 解码算音量）
        let config = get_active_tts_config(&state)?;
        // R1 P2-6：复用进程级共享 client（provider::shared_llm_client 连接池），
        // 不再每次调用新建；YELI_PROXY 现在同样作用于 TTS 出站（2026-08-06 收敛）。
        let client = crate::ai_chat::provider::shared_llm_client().clone();

        let audio: Vec<u8> = match config.engine_type.as_str() {
            "gpt-sovits" => {
                // 参数与前端 testTTS（TtsSettings.vue）一致：GPT-SoVITS /tts 无 emotion 参数，
                // 必须携带参考音频参数（ref_audio_path/prompt_text/prompt_lang/text_lang）
                let url = format!(
                    "{}/tts?text={}&text_lang={}&prompt_text={}&prompt_lang={}&ref_audio_path={}",
                    config.api_url.trim_end_matches('/'),
                    urlencoding(&text),
                    urlencoding(&config.text_lang),
                    urlencoding(&config.prompt_text),
                    urlencoding(&config.prompt_lang),
                    urlencoding(&config.ref_audio_path),
                );
                let resp = client.get(&url).send().await.map_err(|e| e.to_string())?;
                resp.bytes()
                    .await
                    .map(|b| b.to_vec())
                    .map_err(|e| e.to_string())?
            }
            "mimo-tts" => {
                let body = serde_json::json!({
                    "model": if config.model.is_empty() { "mimo-v2.5-tts" } else { &config.model },
                    "messages": [
                        { "role": "user", "content": "请用自然的声音朗读" },
                        { "role": "assistant", "content": text }
                    ],
                    "audio": { "format": "wav", "voice": config.voice_id },
                    "stream": false
                });
                let mut req = client
                    .post(&config.api_url)
                    .header("Content-Type", "application/json");
                if !config.api_key.is_empty() {
                    req = req.header("api-key", &config.api_key);
                }
                let resp = req.json(&body).send().await.map_err(|e| e.to_string())?;
                let json: Value = resp.json().await.map_err(|e| e.to_string())?;
                let b64 = json["choices"][0]["message"]["audio"]["data"]
                    .as_str()
                    .ok_or("no audio data in response")?;
                use base64::Engine;
                base64::engine::general_purpose::STANDARD
                    .decode(if let Some(stripped) = b64.split(',').nth(1) {
                        stripped
                    } else {
                        b64
                    })
                    .map_err(|e| e.to_string())?
            }
            "openai" => {
                let url = format!("{}/audio/speech", config.api_url.trim_end_matches('/'));
                let body = serde_json::json!({
                    "model": if config.model.is_empty() { "tts-1" } else { &config.model },
                    "input": text,
                    "voice": if config.voice_id.is_empty() { "alloy" } else { &config.voice_id },
                });
                let mut req = client.post(&url).header("Content-Type", "application/json");
                if !config.api_key.is_empty() {
                    req = req.header("Authorization", format!("Bearer {}", config.api_key));
                }
                let resp = req.json(&body).send().await.map_err(|e| e.to_string())?;
                resp.bytes()
                    .await
                    .map(|b| b.to_vec())
                    .map_err(|e| e.to_string())?
            }
            other => return Err(format!("unknown TTS engine: {}", other)),
        };
        Ok(external_output(audio))
    }
}

/// TTS 测试请求的执行计划（纯函数，可单测）。
/// engine 分发与 URL/body 构建和网络解耦：tts_test_voice 只按 plan 发请求。
#[derive(Debug, PartialEq)]
enum TtsTestKind {
    GptSovits { url: String },
    Mimo { url: String, body: Value },
    Openai { url: String, body: Value },
}

/// 构建 TTS 语音测试请求计划：engine 分发 + URL/body 组装。
/// 与前端旧 testTTS（TtsSettings.vue）对齐，差异点：
/// - 不含 apiKey（R2.4.3，测试仅连通性）
/// - mimo 默认 voice 沿用前端旧值 mimo_default
/// - 其他 engine → openai 兼容协议（契约）
fn tts_test_plan(config: &TtsTestVoiceConfig) -> Result<TtsTestKind, AppError> {
    if config.api_url.trim().is_empty() {
        return Err(AppError::Config("请先填写 API 地址哦！".into()));
    }
    match config.engine_type.as_str() {
        "gpt-sovits" => {
            // 参数与 tts_synthesize 的 gpt-sovits 分支一致（参考音频五参数 + 测试文本）
            let url = format!(
                "{}/tts?text={}&text_lang={}&prompt_text={}&prompt_lang={}&ref_audio_path={}",
                config.api_url.trim_end_matches('/'),
                urlencoding(&config.text),
                urlencoding(&config.text_lang),
                urlencoding(&config.prompt_text),
                urlencoding(&config.prompt_lang),
                urlencoding(&config.ref_audio_path),
            );
            Ok(TtsTestKind::GptSovits { url })
        }
        "mimo-tts" => {
            let body = serde_json::json!({
                "model": if config.model.is_empty() { "mimo-v2.5-tts" } else { config.model.as_str() },
                "messages": [
                    { "role": "user", "content": "请用自然的声音朗读" },
                    { "role": "assistant", "content": config.text.as_str() }
                ],
                "audio": {
                    "format": "wav",
                    "voice": if config.voice_id.is_empty() { "mimo_default" } else { config.voice_id.as_str() }
                },
                "stream": false
            });
            Ok(TtsTestKind::Mimo {
                url: config.api_url.clone(),
                body,
            })
        }
        // 其他 → openai 兼容协议
        _ => {
            let url = format!("{}/audio/speech", config.api_url.trim_end_matches('/'));
            let body = serde_json::json!({
                "model": if config.model.is_empty() { "tts-1" } else { config.model.as_str() },
                "input": config.text.as_str(),
                "voice": if config.voice_id.is_empty() { "alloy" } else { config.voice_id.as_str() },
            });
            Ok(TtsTestKind::Openai { url, body })
        }
    }
}

/// 语音测试：按 engine 发 HTTP 请求取音频，返回 base64 编码的音频。
/// - 绝不携带/读取 apiKey（R2.4.3：测试仅连通性）
/// - 复用进程级共享 client（provider::shared_llm_client，connect 10s/total 120s + YELI_PROXY，
///   与 tts_synthesize 同源，见 tts.rs:86 收敛注释）
/// - gpt-sovits /openai 返回 WAV/MP3 字节 → base64 编码；mimo 响应内
///   choices[0].message.audio.data 已是 base64，剥离可能的 data: 前缀后透传
pub async fn tts_test_voice(config: TtsTestVoiceConfig) -> Result<String, AppError> {
    let client = crate::ai_chat::provider::shared_llm_client().clone();
    match tts_test_plan(&config)? {
        TtsTestKind::GptSovits { url } => {
            let resp = client
                .get(&url)
                .send()
                .await
                .map_err(|e| AppError::Internal(format!("GPT-SoVITS 测试请求失败: {e}")))?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::Internal(format!(
                    "GPT-SoVITS 测试失败 HTTP {status}: {}",
                    truncate_str(&body, 200)
                )));
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| AppError::Internal(format!("读取 GPT-SoVITS 音频失败: {e}")))?;
            use base64::Engine;
            Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
        }
        TtsTestKind::Mimo { url, body } => {
            let resp = client
                .post(&url)
                .header("Content-Type", "application/json")
                .json(&body)
                .send()
                .await
                .map_err(|e| AppError::Internal(format!("MiMo TTS 测试请求失败: {e}")))?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::Internal(format!(
                    "MiMo TTS 测试失败 HTTP {status}: {}",
                    truncate_str(&body, 200)
                )));
            }
            let json: Value = resp
                .json()
                .await
                .map_err(|e| AppError::Internal(format!("MiMo TTS 响应解析失败: {e}")))?;
            let b64 = json["choices"][0]["message"]["audio"]["data"]
                .as_str()
                .ok_or_else(|| AppError::Internal("响应中未找到音频数据".into()))?;
            // 可能带 data:audio/wav;base64, 前缀，剥离后透传纯 base64（与前端旧行为一致）
            Ok(b64.split(',').nth(1).unwrap_or(b64).to_string())
        }
        TtsTestKind::Openai { url, body } => {
            let resp = client
                .post(&url)
                .header("Content-Type", "application/json")
                .json(&body)
                .send()
                .await
                .map_err(|e| AppError::Internal(format!("OpenAI TTS 测试请求失败: {e}")))?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::Internal(format!(
                    "OpenAI TTS 测试失败 HTTP {status}: {}",
                    truncate_str(&body, 200)
                )));
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| AppError::Internal(format!("读取 OpenAI TTS 音频失败: {e}")))?;
            use base64::Engine;
            Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
        }
    }
}

/// 构建 GPT-SoVITS 模型权重热切换的 GET URL 列表（纯函数，可单测）。
/// 只保留非空路径；两者皆空时报错（与前端 switchTTSModels 的预校验一致）。
fn hot_switch_urls(
    api_url: &str,
    gpt_weight_path: Option<&str>,
    sovits_weight_path: Option<&str>,
) -> Result<Vec<String>, AppError> {
    if api_url.trim().is_empty() {
        return Err(AppError::Config("请先填写 API 地址哦！".into()));
    }
    let base = api_url.trim_end_matches('/');
    let mut urls = Vec::new();
    if let Some(g) = gpt_weight_path {
        if !g.trim().is_empty() {
            urls.push(format!(
                "{}/set_gpt_weights?weights_path={}",
                base,
                urlencoding(g)
            ));
        }
    }
    if let Some(s) = sovits_weight_path {
        if !s.trim().is_empty() {
            urls.push(format!(
                "{}/set_sovits_weights?weights_path={}",
                base,
                urlencoding(s)
            ));
        }
    }
    if urls.is_empty() {
        return Err(AppError::Config("至少需要填写一个模型路径！".into()));
    }
    Ok(urls)
}

/// 模型权重热切换：依次 GET set_gpt_weights / set_sovits_weights。
/// 任一失败返回含 HTTP 状态的错误信息（供前端 alert）。
/// 复用进程级共享 client；无 apiKey 参与。
pub async fn tts_hot_switch_model(
    api_url: String,
    gpt_weight_path: Option<String>,
    sovits_weight_path: Option<String>,
) -> Result<(), AppError> {
    let urls = hot_switch_urls(
        &api_url,
        gpt_weight_path.as_deref(),
        sovits_weight_path.as_deref(),
    )?;
    let client = crate::ai_chat::provider::shared_llm_client().clone();
    for url in urls {
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("模型切换请求失败: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(format!(
                "模型切换失败 HTTP {status}: {}",
                truncate_str(&body, 200)
            )));
        }
    }
    Ok(())
}

/// 截断字符串到 max_chars 字符（UTF-8 char 边界安全）。
fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn urlencoding(s: &str) -> String {
    let mut result = String::with_capacity(s.len() * 3);
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                result.push(byte as char)
            }
            _ => result.push_str(&format!("%{:02X}", byte)),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::Manager;

    #[test]
    fn test_urlencoding_ascii() {
        assert_eq!(urlencoding("hello"), "hello");
    }

    #[test]
    fn test_urlencoding_chinese() {
        let encoded = urlencoding("你好");
        assert!(!encoded.is_empty());
        assert!(encoded.contains('%'));
    }

    #[test]
    fn test_urlencoding_space() {
        assert_eq!(urlencoding("hello world"), "hello%20world");
    }

    #[test]
    fn test_urlencoding_empty() {
        assert_eq!(urlencoding(""), "");
    }

    #[test]
    fn test_urlencoding_alphanumeric_unchanged() {
        assert_eq!(urlencoding("abc123XYZ-_.~"), "abc123XYZ-_.~");
    }

    fn test_cfg(
        api_url: &str,
        engine_type: &str,
        text: &str,
        ref_audio_path: &str,
    ) -> TtsTestVoiceConfig {
        TtsTestVoiceConfig {
            api_url: api_url.into(),
            engine_type: engine_type.into(),
            model: String::new(),
            voice_id: String::new(),
            text_lang: "zh".into(),
            prompt_text: "参考音频".into(),
            prompt_lang: "zh".into(),
            ref_audio_path: ref_audio_path.into(),
            text: text.into(),
        }
    }

    /// 前端发送 camelCase JSON 必须能反序列化（serde 与 ts-rs 的 rename_all 成对出现）。
    #[test]
    fn test_tts_test_voice_config_wire_roundtrip() {
        let wire = serde_json::json!({
            "apiUrl": "http://127.0.0.1:9880",
            "engineType": "gpt-sovits",
            "model": "",
            "voiceId": "",
            "textLang": "zh",
            "promptText": "",
            "promptLang": "zh",
            "refAudioPath": "D:/ref.wav",
            "text": "你好"
        });
        let cfg: TtsTestVoiceConfig = serde_json::from_value(wire).expect("deserialize camelCase");
        assert_eq!(cfg.api_url, "http://127.0.0.1:9880");
        assert_eq!(cfg.engine_type, "gpt-sovits");
        assert_eq!(cfg.text_lang, "zh");
        assert_eq!(cfg.ref_audio_path, "D:/ref.wav");
        assert_eq!(cfg.text, "你好");
    }

    /// gpt-sovits plan：URL 构建含参考音频五参数 + 文本百分号编码。
    #[test]
    fn test_tts_test_plan_gpt_sovits_url() {
        let cfg = test_cfg(
            "http://127.0.0.1:9880/",
            "gpt-sovits",
            "你好 世界",
            "D:/ref.wav",
        );
        match tts_test_plan(&cfg).expect("plan") {
            TtsTestKind::GptSovits { url } => {
                assert!(url.starts_with("http://127.0.0.1:9880/tts?"));
                assert!(url.contains("text_lang=zh"));
                assert!(url.contains("prompt_lang=zh"));
                assert!(url.contains("prompt_text=%E5%8F%82%E8%80%83%E9%9F%B3%E9%A2%91"));
                assert!(url.contains("ref_audio_path=D%3A%2Fref.wav"));
                assert!(url.contains("text=%E4%BD%A0%E5%A5%BD%20%E4%B8%96%E7%95%8C"));
            }
            other => panic!("期望 GPT-SoVITS plan，得到 {other:?}"),
        }
    }

    /// mimo plan：model 默认 mimo-v2.5-tts、voice 默认 mimo_default、POST 到完整 api_url。
    #[test]
    fn test_tts_test_plan_mimo() {
        let cfg = test_cfg(
            "https://api.mimo-v2.com/v1/audio/speech",
            "mimo-tts",
            "你好",
            "",
        );
        match tts_test_plan(&cfg).expect("plan") {
            TtsTestKind::Mimo { url, body } => {
                assert_eq!(url, "https://api.mimo-v2.com/v1/audio/speech");
                assert_eq!(body["model"], "mimo-v2.5-tts");
                assert_eq!(body["audio"]["voice"], "mimo_default");
                assert_eq!(body["messages"][1]["content"], "你好");
                assert_eq!(body["stream"], false);
            }
            other => panic!("期望 MiMo plan，得到 {other:?}"),
        }
    }

    /// 未知 engine → openai 兼容协议；model/voice 默认与自定义值均正确。
    #[test]
    fn test_tts_test_plan_unknown_engine_defaults_openai() {
        let mut cfg = test_cfg("https://api.openai.com/v1", "other-engine", "你好", "");
        cfg.model = "custom-tts".into();
        cfg.voice_id = "nova".into();
        match tts_test_plan(&cfg).expect("plan") {
            TtsTestKind::Openai { url, body } => {
                assert_eq!(url, "https://api.openai.com/v1/audio/speech");
                assert_eq!(body["model"], "custom-tts");
                assert_eq!(body["voice"], "nova");
                assert_eq!(body["input"], "你好");
            }
            other => panic!("期望 OpenAI plan，得到 {other:?}"),
        }
    }

    /// 空 api_url 必须报配置错误（前端漏填兜底）。
    #[test]
    fn test_tts_test_plan_empty_api_url_rejected() {
        let cfg = test_cfg("", "gpt-sovits", "你好", "D:/ref.wav");
        assert!(tts_test_plan(&cfg).is_err());
    }

    /// base64 往返（若 tts_test_voice 用 base64 编码音频，编码/解码必须无损）。
    #[test]
    fn test_base64_roundtrip() {
        use base64::Engine;
        let bytes = vec![0u8, 1, 2, 3, 254, 255, 128];
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&b64)
            .expect("decode");
        assert_eq!(decoded, bytes);
    }

    /// 热切换 URL 构建：两个权重路径 → 两个 GET URL，路径百分号编码。
    #[test]
    fn test_hot_switch_urls_build() {
        let urls = hot_switch_urls(
            "http://127.0.0.1:9880/",
            Some("D:/s1bert.ckpt"),
            Some("D:/s2G488k.pth"),
        )
        .expect("urls");
        assert_eq!(urls.len(), 2);
        assert!(urls[0].contains("/set_gpt_weights?weights_path=D%3A%2Fs1bert.ckpt"));
        assert!(urls[1].contains("/set_sovits_weights?weights_path=D%3A%2Fs2G488k.pth"));
    }

    /// 热切换边界：空 api_url / 空路径都要报错。
    #[test]
    fn test_hot_switch_urls_reject_empty() {
        assert!(hot_switch_urls("", Some("D:/g.ckpt"), None).is_err());
        assert!(hot_switch_urls("http://127.0.0.1:9880", Some(""), Some("")).is_err());
        assert!(hot_switch_urls("http://127.0.0.1:9880", None, None).is_err());
    }

    // ---------- voice.engine 分发决策（tts_synthesize） ----------

    type MockRuntime = tauri::test::MockRuntime;

    /// 构建可测 tts_synthesize 的 mock app：ConfigManager + SherpaState 均 manage。
    /// 与 rpc.rs mock_app 同构（store 插件 + 清空隔离），仅 manage 本测试所需状态。
    fn mock_app() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
        crate::config::TestStoreGuard,
    ) {
        let _store_lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(
            crate::config::ConfigManager::from_app(&handle)
                .expect("ConfigManager::from_app under mock runtime"),
        );
        handle.manage(crate::sherpa::SherpaState::new());
        // mock 的 app_data_dir 在并行测试间共享 → 清空 store 保证隔离
        use tauri_plugin_store::StoreExt;
        let store = handle.store("yeli_rust.json").expect("open store");
        store.clear();
        store.save().expect("save cleared store");
        (app, handle, _store_lock)
    }

    /// sherpa-onnx 模式（voice.engine 未设 → 默认）且 init_status=0 → 明确报错，不发外部请求。
    #[tokio::test]
    async fn test_tts_dispatch_sherpa_not_ready_pending() {
        let (_app, handle, _store_lock) = mock_app();
        let r = tts_synthesize::<MockRuntime>(
            "你好".into(),
            String::new(),
            handle.state::<crate::config::ConfigManager<MockRuntime>>(),
            handle.state::<crate::sherpa::SherpaState>(),
        )
        .await;
        let err = r.expect_err("sherpa 未就绪必须报错");
        assert!(
            err.contains("Sherpa 引擎未就绪") && err.contains("状态 0"),
            "实际: {err}"
        );
    }

    /// sherpa-onnx 模式 init_status=2 → 透传 init_error 原文。
    #[tokio::test]
    async fn test_tts_dispatch_sherpa_error_state() {
        let (_app, handle, _store_lock) = mock_app();
        {
            let st = handle.state::<crate::sherpa::SherpaState>();
            st.init_status.store(2, Ordering::Relaxed);
            *st.init_error.lock().await = "VITS 模型缺失".into();
        }
        let r = tts_synthesize::<MockRuntime>(
            "你好".into(),
            String::new(),
            handle.state::<crate::config::ConfigManager<MockRuntime>>(),
            handle.state::<crate::sherpa::SherpaState>(),
        )
        .await;
        let err = r.expect_err("sherpa error 状态必须报错");
        assert!(err.contains("VITS 模型缺失"), "实际: {err}");
    }

    /// external 模式 → 走外部 3 引擎分支（unknown engine 报错证明未走 sherpa）。
    #[tokio::test]
    async fn test_tts_dispatch_external_unknown_engine() {
        let (_app, handle, _store_lock) = mock_app();
        {
            let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
            cm.set("voice.engine", "external").unwrap();
            cm.set("tts.enabled", true).unwrap();
            cm.set(
                "tts.list",
                serde_json::json!([{
                    "id": "ext-1",
                    "engineType": "unknown-engine",
                    "apiUrl": "http://127.0.0.1:1",
                    "apiKey": "",
                    "model": "",
                    "voiceId": "",
                    "refAudioPath": "",
                    "promptText": "",
                    "promptLang": "zh",
                    "textLang": "zh"
                }]),
            )
            .unwrap();
            cm.set("tts.activeId", "ext-1").unwrap();
        }
        let r = tts_synthesize::<MockRuntime>(
            "你好".into(),
            String::new(),
            handle.state::<crate::config::ConfigManager<MockRuntime>>(),
            handle.state::<crate::sherpa::SherpaState>(),
        )
        .await;
        let err = r.expect_err("external 分支必须被执行");
        assert!(
            err.contains("unknown TTS engine"),
            "期望 external 分支报错，实际: {err}"
        );
    }

    /// external 模式但 tts.enabled=false → 外部配置读取报错（证明未走 sherpa，且无网络请求）。
    #[tokio::test]
    async fn test_tts_dispatch_external_disabled() {
        let (_app, handle, _store_lock) = mock_app();
        {
            let cm = handle.state::<crate::config::ConfigManager<MockRuntime>>();
            cm.set("voice.engine", "external").unwrap();
            cm.set("tts.enabled", false).unwrap();
        }
        let r = tts_synthesize::<MockRuntime>(
            "你好".into(),
            String::new(),
            handle.state::<crate::config::ConfigManager<MockRuntime>>(),
            handle.state::<crate::sherpa::SherpaState>(),
        )
        .await;
        let err = r.expect_err("external + TTS disabled 必须报 TTS disabled");
        assert!(err.contains("TTS disabled"), "实际: {err}");
    }
}
