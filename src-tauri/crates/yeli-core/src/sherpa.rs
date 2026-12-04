// src-tauri/src/sherpa.rs
// 所属层级：L3 Agent 核心层
// 职责：sherpa-onnx 进程内引擎（SenseVoice STT 固定 + VITS TTS），后台线程惰性加载
// 对应规则：限制.md #15（tokio::sync::Mutex）、#73、#67
// 参考：k2-fsa/sherpa-onnx tauri-examples/non-streaming-speech-recognition-from-file

use crate::error::AppError;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

/// init 状态：0=pending 1=ready 2=error
pub struct SherpaState {
    pub recognizer: Arc<tokio::sync::Mutex<Option<sherpa_onnx::OfflineRecognizer>>>,
    pub tts: Arc<tokio::sync::Mutex<Option<sherpa_onnx::OfflineTts>>>,
    pub init_status: Arc<AtomicU8>,
    pub init_error: Arc<tokio::sync::Mutex<String>>,
}

impl Default for SherpaState {
    fn default() -> Self {
        Self::new()
    }
}

impl SherpaState {
    pub fn new() -> Self {
        Self {
            recognizer: Arc::new(tokio::sync::Mutex::new(None)),
            tts: Arc::new(tokio::sync::Mutex::new(None)),
            init_status: Arc::new(AtomicU8::new(0)),
            init_error: Arc::new(tokio::sync::Mutex::new(String::new())),
        }
    }
}

/// dev 基准目录序列：cwd（tauri dev 启动目录，迁移前唯一基准）+ 编译期 src-tauri 根
/// （骨架对齐后本 crate 位于 crates/yeli-core，cargo test 的 cwd 变为包根，模型实际在
/// src-tauri/resources）。发布版构建机路径不存在性探测为 false，无害回退。
///
/// 抽成独立函数是为了让测试能注入临时基准目录——否则「dev 目录存在时优先」这条
/// 分支只能靠仓库里**真的下载了模型**才可测，模型未下载即必然失败（2026-09-13 修正）。
fn dev_base_dirs() -> [PathBuf; 2] {
    let cwd = std::env::current_dir().unwrap_or_default();
    [
        cwd,
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(".."),
    ]
}

/// `resolve_model_dir` 的实现体：在给定的 dev 基准目录序列下解析。
/// 生产调用方走 `dev_base_dirs()`；测试注入临时目录以获得确定性。
fn resolve_model_dir_with_bases(
    configured: &str,
    default_name: &str,
    resource_dir: &Path,
    dev_bases: &[PathBuf],
) -> PathBuf {
    if !configured.trim().is_empty() {
        return PathBuf::from(configured.trim());
    }
    for base in dev_bases {
        let dev = base.join("resources").join("sherpa").join(default_name);
        if dev.exists() {
            return dev;
        }
    }
    resource_dir
        .join("resources")
        .join("sherpa")
        .join(default_name)
}

/// 模型目录解析：用户配置 > dev(cwd/resources/sherpa) > prod(resource_dir/resources/sherpa)
pub fn resolve_model_dir(configured: &str, default_name: &str, resource_dir: &Path) -> PathBuf {
    resolve_model_dir_with_bases(configured, default_name, resource_dir, &dev_base_dirs())
}

/// SenseVoice 情绪标签集合（小写）。LAUGH 是事件标签但语义映射开心，一并透传，
/// 由前端预设目录（expressions.json）裁决可用 presetId。
const SENSE_VOICE_EMOTION_TAGS: &[&str] = &[
    "happy",
    "laugh",
    "sad",
    "angry",
    "neutral",
    "fearful",
    "disgusted",
    "surprised",
];

/// 剥离 SenseVoice 标签并提取情绪（B3：情绪标签不再丢弃）。
/// "<|HAPPY|>你好" → ("你好", Some("happy"))；非情绪标签（BGM/Speech 等事件）
/// 照旧剥离但返回 None；未闭合的 `<|` 保留原文。
fn strip_sense_voice_tags(text: &str) -> (String, Option<String>) {
    let mut out = String::with_capacity(text.len());
    let mut emotion: Option<String> = None;
    let mut rest = text;
    loop {
        match rest.find("<|") {
            Some(start) => {
                out.push_str(&rest[..start]);
                match rest[start..].find("|>") {
                    // 闭合标签：整个 <|...|> 跳过；内容命中情绪集则提取（第一个优先）
                    Some(rel_end) => {
                        if emotion.is_none() {
                            let label = rest[start + 2..start + rel_end].to_ascii_lowercase();
                            if SENSE_VOICE_EMOTION_TAGS.contains(&label.as_str()) {
                                emotion = Some(label);
                            }
                        }
                        rest = &rest[start + rel_end + 2..];
                    }
                    // 未闭合的 <|：保留从 <| 起的剩余原文（不重复已消费前缀）
                    None => {
                        out.push_str(&rest[start..]);
                        break;
                    }
                }
            }
            None => {
                out.push_str(rest);
                break;
            }
        }
    }
    (out.trim().to_string(), emotion)
}

/// STT 转写结果：text = 剥离标签后的净文本，emotion = SenseVoice 情绪（小写；无则 None）
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SttTranscription {
    pub text: String,
    pub emotion: Option<String>,
}

/// SenseVoice 识别一句话（阻塞；调用方在 spawn_blocking 中执行）
pub fn stt_transcribe_blocking(
    recognizer: &sherpa_onnx::OfflineRecognizer,
    wav_bytes: &[u8],
) -> Result<SttTranscription, AppError> {
    let samples = crate::wav::wav_bytes_to_f32(wav_bytes).map_err(AppError::Internal)?;
    let stream = recognizer.create_stream();
    stream.accept_waveform(16000, &samples);
    recognizer.decode(&stream);
    match stream.get_result() {
        Some(r) => {
            let (text, emotion) = strip_sense_voice_tags(&r.text);
            Ok(SttTranscription { text, emotion })
        }
        None => Ok(SttTranscription {
            text: String::new(),
            emotion: None,
        }),
    }
}

/// STT 异步入口（rpc 调用）：引擎未就绪时给出明确错误
pub async fn stt_transcribe(
    state: tauri::State<'_, SherpaState>,
    audio_bytes: Vec<u8>,
) -> Result<SttTranscription, AppError> {
    let init = state.init_status.load(Ordering::Relaxed);
    if init != 1 {
        let err = state.init_error.lock().await.clone();
        return Err(AppError::Internal(format!(
            "Sherpa 引擎未就绪（状态 {init}）: {err}"
        )));
    }
    let rec = state.recognizer.clone();
    tokio::task::spawn_blocking(move || {
        let guard = rec.blocking_lock();
        let rec = guard
            .as_ref()
            .ok_or_else(|| AppError::Internal("recognizer 未初始化".into()))?;
        stt_transcribe_blocking(rec, &audio_bytes)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}

/// VITS 合成一句话 → (f32 PCM 样本, 采样率)（阻塞；调用方在 spawn_blocking 中执行）
/// 口型音量计算直接消费 PCM（验收 A3：VITS 路径不引入 WAV→PCM 二次解码）
pub fn tts_synthesize_pcm(
    tts: &sherpa_onnx::OfflineTts,
    text: &str,
    sid: i32,
    speed: f32,
) -> Result<(Vec<f32>, u32), AppError> {
    let gen = sherpa_onnx::GenerationConfig {
        sid,
        speed,
        ..Default::default()
    };
    let audio = tts
        .generate_with_config::<fn(&[f32], f32) -> bool>(text, &gen, None)
        .ok_or_else(|| AppError::Internal("TTS 生成失败".into()))?;
    Ok((audio.samples().to_vec(), audio.sample_rate() as u32))
}

/// VITS 合成一句话 → WAV bytes（阻塞；调用方在 spawn_blocking 中执行）
pub fn tts_synthesize_blocking(
    tts: &sherpa_onnx::OfflineTts,
    text: &str,
    sid: i32,
    speed: f32,
) -> Result<Vec<u8>, AppError> {
    let (samples, sample_rate) = tts_synthesize_pcm(tts, text, sid, speed)?;
    Ok(crate::wav::f32_to_wav_bytes(&samples, sample_rate))
}

/// 后台加载模型（返回错误描述字符串）
pub fn load_models_blocking(
    asr_model_dir: &str,
    tts_model_dir: &str,
    num_threads: i32,
    resource_dir: &Path,
) -> Result<(sherpa_onnx::OfflineRecognizer, sherpa_onnx::OfflineTts), String> {
    // ASR
    let asr_dir = resolve_model_dir(
        asr_model_dir,
        "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17",
        resource_dir,
    );
    let model = asr_dir.join("model.int8.onnx");
    let tokens = asr_dir.join("tokens.txt");
    if !model.exists() || !tokens.exists() {
        return Err(format!(
            "SenseVoice 模型缺失: {:?}（请按 docs/语音模型下载.md 下载）",
            asr_dir
        ));
    }
    let mut asr_cfg = sherpa_onnx::OfflineRecognizerConfig::default();
    asr_cfg.model_config.sense_voice = sherpa_onnx::OfflineSenseVoiceModelConfig {
        model: Some(model.to_string_lossy().to_string()),
        language: Some("auto".into()),
        use_itn: true,
    };
    asr_cfg.model_config.tokens = Some(tokens.to_string_lossy().to_string());
    asr_cfg.model_config.num_threads = num_threads;
    let recognizer = sherpa_onnx::OfflineRecognizer::create(&asr_cfg)
        .ok_or_else(|| "创建 SenseVoice recognizer 失败".to_string())?;

    // TTS
    let tts_dir = resolve_model_dir(tts_model_dir, "vits-zh-ll", resource_dir);
    let t_model = tts_dir.join("model.onnx");
    let t_tokens = tts_dir.join("tokens.txt");
    let t_lexicon = tts_dir.join("lexicon.txt");
    if !t_model.exists() || !t_tokens.exists() {
        return Err(format!(
            "VITS 模型缺失: {:?}（请按 docs/语音模型下载.md 下载）",
            tts_dir
        ));
    }
    let tts_cfg = sherpa_onnx::OfflineTtsConfig {
        model: sherpa_onnx::OfflineTtsModelConfig {
            vits: sherpa_onnx::OfflineTtsVitsModelConfig {
                model: Some(t_model.to_string_lossy().to_string()),
                tokens: Some(t_tokens.to_string_lossy().to_string()),
                lexicon: Some(t_lexicon.to_string_lossy().to_string()),
                noise_scale: 0.667,
                noise_scale_w: 0.8,
                length_scale: 1.0,
                ..Default::default()
            },
            num_threads,
            ..Default::default()
        },
        ..Default::default()
    };
    let tts = sherpa_onnx::OfflineTts::create(&tts_cfg)
        .ok_or_else(|| "创建 VITS tts 失败".to_string())?;
    Ok((recognizer, tts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tauri::Manager;

    // ---------- strip_sense_voice_tags（B3：返回 (净文本, 情绪)） ----------

    #[test]
    fn test_strip_sense_voice_tags_happy() {
        let (text, emotion) = strip_sense_voice_tags("<|HAPPY|>你好");
        assert_eq!(text, "你好");
        assert_eq!(emotion.as_deref(), Some("happy"));
    }

    #[test]
    fn test_strip_sense_voice_tags_no_tags() {
        let (text, emotion) = strip_sense_voice_tags("你好世界");
        assert_eq!(text, "你好世界");
        assert_eq!(emotion, None);
    }

    #[test]
    fn test_strip_sense_voice_tags_multiple() {
        let (text, emotion) = strip_sense_voice_tags("<|HAPPY|><|LAUGH|>哈哈你好");
        assert_eq!(text, "哈哈你好");
        // 第一个命中的情绪标签优先
        assert_eq!(emotion.as_deref(), Some("happy"));
    }

    #[test]
    fn test_strip_sense_voice_tags_tag_at_end() {
        let (text, emotion) = strip_sense_voice_tags("你好<|SAD|>");
        assert_eq!(text, "你好");
        assert_eq!(emotion.as_deref(), Some("sad"));
    }

    /// 非情绪事件标签（BGM/Speech）：照旧剥离，但 emotion 为 None。
    #[test]
    fn test_strip_sense_voice_tags_event_tags_not_emotion() {
        let (text, emotion) = strip_sense_voice_tags("<|BGM|><|Speech|>你好");
        assert_eq!(text, "你好");
        assert_eq!(emotion, None);
    }

    /// 情绪标签在句中/句尾同样提取（不要求句首）。
    #[test]
    fn test_strip_sense_voice_tags_emotion_mid_string() {
        let (text, emotion) = strip_sense_voice_tags("你好<|ANGRY|>世界");
        assert_eq!(text, "你好世界");
        assert_eq!(emotion.as_deref(), Some("angry"));
    }

    #[test]
    fn test_strip_sense_voice_tags_empty() {
        let (text, emotion) = strip_sense_voice_tags("");
        assert_eq!(text, "");
        assert_eq!(emotion, None);
    }

    /// 标签在句子中间：只剥离标签，前后文本拼接。
    #[test]
    fn test_strip_sense_voice_tags_mid_string() {
        let (text, _) = strip_sense_voice_tags("你好<|HAPPY|>世界");
        assert_eq!(text, "你好世界");
    }

    /// 未闭合标签（无 |>）：保留 <| 起原文，且不重复已消费前缀。
    #[test]
    fn test_strip_sense_voice_tags_unclosed_keeps_rest() {
        assert_eq!(
            strip_sense_voice_tags("你好<|HAPPY"),
            ("你好<|HAPPY".to_string(), None)
        );
        assert_eq!(
            strip_sense_voice_tags("<|HAPPY"),
            ("<|HAPPY".to_string(), None)
        );
    }

    /// 整段只有标签：剥离后为空字符串，情绪仍提取。
    #[test]
    fn test_strip_sense_voice_tags_only_tags() {
        assert_eq!(
            strip_sense_voice_tags("<|HAPPY|><|LAUGH|>"),
            ("".to_string(), Some("happy".to_string()))
        );
    }

    /// 剥离后整体 trim。
    #[test]
    fn test_strip_sense_voice_tags_whitespace_trim() {
        let (text, emotion) = strip_sense_voice_tags("  <|HAPPY|>你好  ");
        assert_eq!(text, "你好");
        assert_eq!(emotion.as_deref(), Some("happy"));
    }

    /// 大小写归一：SenseVoice 输出恒为大写，统一转小写供 presetId 匹配。
    #[test]
    fn test_strip_sense_voice_tags_lowercase_normalized() {
        let (_, emotion) = strip_sense_voice_tags("<|Surprised|>咦");
        assert_eq!(emotion.as_deref(), Some("surprised"));
    }

    // ---------- resolve_model_dir ----------

    #[test]
    fn test_resolve_model_dir_configured_wins() {
        let resource_dir = PathBuf::from("C:/fake-resources");
        // 配置值 trim 后直接返回（无论是否存在）
        let result = resolve_model_dir("  D:/custom/sense  ", "vits-zh-ll", &resource_dir);
        assert_eq!(result, PathBuf::from("D:/custom/sense"));
    }

    #[test]
    fn test_resolve_model_dir_resource_dir_fallback() {
        // 配置为空且 dev 目录不存在（用不存在的默认名保证 dev 一定不存在）
        let resource_dir = PathBuf::from("C:/fake-resources");
        let result = resolve_model_dir("", "does-not-exist-model", &resource_dir);
        assert_eq!(
            result,
            resource_dir
                .join("resources")
                .join("sherpa")
                .join("does-not-exist-model")
        );
    }

    /// dev 目录存在时优先于 prod 回退 —— 用**临时目录注入** dev 基准，
    /// 不再依赖仓库里是否真的下载了模型。
    ///
    /// 修正（2026-09-13）：旧版直接用真实 `dev_base_dirs()` 并断言
    /// `resources/sherpa/vits-zh-ll` 存在（`assert!(result.exists())`）。
    /// 而 `src-tauri/resources/sherpa/` 里只有 `.gitignore` + `README.md`，
    /// 模型（358 MB）需另行下载且不进仓库 → **该测试在未下载模型的机器上必然失败**。
    /// 现在三个分支（命中首基准 / 跳过缺失基准命中次基准 / 全缺失回退 prod）
    /// 全部用受控输入覆盖，确定性且不依赖环境。
    #[test]
    fn test_resolve_model_dir_dev_path_when_exists() {
        let resource_dir = PathBuf::from("C:/fake-resources");
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().to_path_buf();
        // 造出 dev 目录：<base>/resources/sherpa/vits-zh-ll
        let model = base.join("resources").join("sherpa").join("vits-zh-ll");
        std::fs::create_dir_all(&model).unwrap();

        // ① 唯一基准命中 → dev 胜出，不落到 resource_dir
        let hit = resolve_model_dir_with_bases("", "vits-zh-ll", &resource_dir, &[base.clone()]);
        assert_eq!(hit, model, "dev 目录存在时应返回 dev 候选");
        assert!(hit.exists(), "返回的 dev 路径应真实存在");

        // ② 前一个基准不存在 → 继续命中后一个（候选序列顺序语义）
        let missing = base.join("does-not-exist-base");
        let second =
            resolve_model_dir_with_bases("", "vits-zh-ll", &resource_dir, &[missing, base.clone()]);
        assert_eq!(second, model, "前一基准缺失时应命中后一 dev 基准");

        // ③ 全部基准缺失 → 回退 resource_dir
        let fallback = resolve_model_dir_with_bases("", "vits-zh-ll", &resource_dir, &[]);
        assert_eq!(
            fallback,
            resource_dir
                .join("resources")
                .join("sherpa")
                .join("vits-zh-ll"),
            "无 dev 基准命中时应回退 resource_dir"
        );
    }

    // ---------- stt_transcribe 未就绪守卫 ----------

    fn mock_app_with_sherpa() -> (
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
        handle.manage(SherpaState::new());
        (app, handle, _store_lock)
    }

    /// init_status=0（pending）时 stt_transcribe 必须返回明确错误而非 panic。
    #[tokio::test]
    async fn test_stt_transcribe_not_ready_pending() {
        let (_app, handle, _store_lock) = mock_app_with_sherpa();
        let st = handle.state::<SherpaState>();
        let err = stt_transcribe(st, vec![0u8; 44])
            .await
            .expect_err("pending 状态必须报错");
        let msg = err.to_string();
        assert!(
            msg.contains("Sherpa 引擎未就绪") && msg.contains("状态 0"),
            "期望 pending 错误文案，实际: {msg}"
        );
    }

    /// init_status=2（error）时透传 init_error 原文。
    #[tokio::test]
    async fn test_stt_transcribe_not_ready_error() {
        let (_app, handle, _store_lock) = mock_app_with_sherpa();
        let st = handle.state::<SherpaState>();
        st.init_status.store(2, Ordering::Relaxed);
        *st.init_error.lock().await = "SenseVoice 模型缺失".into();
        let err = stt_transcribe(st, vec![0u8; 44])
            .await
            .expect_err("error 状态必须报错");
        let msg = err.to_string();
        assert!(
            msg.contains("状态 2") && msg.contains("SenseVoice 模型缺失"),
            "期望透传 init_error，实际: {msg}"
        );
    }

    // ---------- load_models_blocking 缺失守卫 ----------

    /// 模型路径不存在时必须显式报错（带缺失路径），不静默失败。
    #[test]
    fn test_load_models_blocking_missing_asr_model() {
        let resource_dir = std::env::temp_dir();
        let err = match load_models_blocking(
            "C:/nonexistent/sense-dir",
            "C:/nonexistent/tts-dir",
            2,
            &resource_dir,
        ) {
            Ok(_) => panic!("模型缺失必须报错"),
            Err(e) => e,
        };
        assert!(
            err.contains("SenseVoice 模型缺失") && err.contains("语音模型下载"),
            "期望缺失文案，实际: {err}"
        );
    }

    // ---------- 冒烟（需本地模型） ----------

    /// 真实模型加载 + STT 一句 + TTS 一句非空 WAV。
    /// 运行：cargo test -p yeli sherpa:: -- --ignored --nocapture
    /// 模型缺失时跳过（不失败），供有模型的机器手动验证。
    #[test]
    #[ignore = "需要本地 sherpa 模型（src-tauri/resources/sherpa/）"]
    fn smoke_sherpa_stt_tts() {
        let resource_dir = std::env::current_dir().unwrap_or_default();
        let (recognizer, tts) = match load_models_blocking("", "", 2, &resource_dir) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("[smoke] sherpa 模型缺失，跳过冒烟: {e}");
                return;
            }
        };
        eprintln!("[smoke] 模型加载成功");

        // STT：优先用模型自带 zh.wav（真实语音），否则用静音 WAV 验证链路不 panic
        let test_wav = resource_dir
            .join("resources")
            .join("sherpa")
            .join("sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17")
            .join("test_wavs")
            .join("zh.wav");
        let text = if test_wav.exists() {
            let bytes = std::fs::read(&test_wav).expect("读取 zh.wav");
            stt_transcribe_blocking(&recognizer, &bytes).expect("STT 不应失败")
        } else {
            let silence: Vec<f32> = vec![0.0; 16000];
            let wav = crate::wav::f32_to_wav_bytes(&silence, 16000);
            stt_transcribe_blocking(&recognizer, &wav).expect("STT 不应失败")
        };
        eprintln!("[smoke] STT 识别结果 = {:?}", text);

        let audio = tts_synthesize_blocking(&tts, "你好夜璃", 2, 1.0).expect("TTS 不应失败");
        assert!(
            audio.len() > 44,
            "TTS 输出必须为非空 WAV，实际 {} 字节",
            audio.len()
        );
        eprintln!("[smoke] TTS 输出 {} 字节 WAV", audio.len());
    }
}
