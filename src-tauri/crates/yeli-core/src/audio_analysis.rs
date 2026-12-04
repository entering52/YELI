// src-tauri/crates/yeli-core/src/audio_analysis.rs
// 所属层级：L3 Agent 核心层
// 职责：TTS 音频的口型特征计算（后端 RMS 音量数组，对齐 docs/Live2D驱动接入设计.md 方案1）
//   - compute_rms_volumes：f32 PCM → 按 slice_ms 切片的 RMS 音量（峰值归一化 [0,1]）
//   - decode_to_mono_f32：WAV/MP3 字节 → 单声道 f32 PCM（symphonia，外部 TTS 引擎用）
// 对应验收：A1（粒度 ≤30ms、静音片=0）、A3（外部引擎路径 volumes 正确）、D1（特征计算只在 Rust）
// 对应规则：限制.md #73（文件头注释）、#12（非测试禁止 unwrap/expect/panic）

use crate::error::AppError;

/// TTS 口型音量切片粒度（ms）。25ms = 40 片/秒，满足验收 A1（≤30ms）。
pub const TTS_SLICE_MS: u32 = 25;

/// 峰值归一化下限：全段最大 RMS 低于此值视为静音，输出全 0（A1：静音片=0）
const SILENCE_RMS_EPS: f32 = 1e-4;

/// 按 slice_ms 切片计算 RMS 音量数组，峰值归一化到 [0,1]。
/// - 切片数 = ceil(样本数 / 每片样本数)，不足一片的尾部独占一片
/// - 峰值归一化保证相对动态（响片高、轻片低），前端再套 sqrt 曲线映射嘴型
pub fn compute_rms_volumes(samples: &[f32], sample_rate: u32, slice_ms: u32) -> Vec<f32> {
    if samples.is_empty() || sample_rate == 0 || slice_ms == 0 {
        return Vec::new();
    }
    let samples_per_slice = (sample_rate as u64 * slice_ms as u64 / 1000) as usize;
    // 极端参数组合（极低采样率 × 极小切片）可能算出 0 样本/片 → 无法切片
    if samples_per_slice == 0 {
        return Vec::new();
    }
    let raw: Vec<f32> = samples
        .chunks(samples_per_slice)
        .map(|chunk| {
            let sum: f32 = chunk.iter().map(|&s| s * s).sum();
            (sum / chunk.len() as f32).sqrt()
        })
        .collect();
    let peak = raw.iter().cloned().fold(0.0f32, f32::max);
    if peak < SILENCE_RMS_EPS {
        return vec![0.0; raw.len()];
    }
    raw.into_iter()
        .map(|v| (v / peak).clamp(0.0, 1.0))
        .collect()
}

/// WAV/MP3 等容器字节 → 单声道 f32 PCM + 采样率（symphonia 解码）。
/// 外部 TTS 引擎（gpt-sovits/mimo/openai）返回的是编码字节，音量计算前先解码；
/// 容器不写死扩展名 hint，由 probe 自动嗅探（openai 返回 mp3，其余 wav）。
pub fn decode_to_mono_f32(bytes: &[u8]) -> Result<(Vec<f32>, u32), AppError> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
    use symphonia::core::errors::Error as SymError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::{MediaSource, MediaSourceStream};
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    // MediaSource 要求 'static → 持有数据的 Cursor（一次拷贝，换取 trait object 生命周期）
    let mss = MediaSourceStream::new(
        Box::new(std::io::Cursor::new(bytes.to_vec())) as Box<dyn MediaSource>,
        Default::default(),
    );
    let probed = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| AppError::Internal(format!("音频容器探测失败: {e}")))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| AppError::Internal("音频流中无可用轨道".into()))?;
    let track_id = track.id;
    let sample_rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| AppError::Internal("音频轨道缺少采样率".into()))?;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| AppError::Internal(format!("音频解码器初始化失败: {e}")))?;

    let mut samples: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            // 流末尾：容器读完的正常结束信号
            Err(SymError::IoError(ref e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => continue,
            Err(e) => return Err(AppError::Internal(format!("音频读取失败: {e}"))),
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = *decoded.spec();
                let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
                buf.copy_interleaved_ref(decoded);
                let interleaved = buf.samples();
                let channels = spec.channels.count();
                if channels <= 1 {
                    samples.extend_from_slice(interleaved);
                } else {
                    // 多声道 → 通道平均成单声道
                    for frame in interleaved.chunks(channels) {
                        let sum: f32 = frame.iter().sum();
                        samples.push(sum / channels as f32);
                    }
                }
            }
            // 单帧损坏跳过（流式容错，不中断整段）
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(AppError::Internal(format!("音频解码失败: {e}"))),
        }
    }
    if samples.is_empty() {
        return Err(AppError::Internal("解码结果为空".into()));
    }
    Ok((samples, sample_rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生成 amplitude 幅度的 sine 波（freq Hz，sample_rate，duration_ms）
    fn sine(freq: f32, amplitude: f32, sample_rate: u32, duration_ms: u32) -> Vec<f32> {
        let n = (sample_rate as u64 * duration_ms as u64 / 1000) as usize;
        (0..n)
            .map(|i| {
                amplitude
                    * (2.0 * std::f32::consts::PI * freq * i as f32 / sample_rate as f32).sin()
            })
            .collect()
    }

    /// 等幅正弦：各片 RMS 相同 → 峰值归一化后全 ≈1.0
    #[test]
    fn test_rms_sine_uniform_amplitude() {
        let samples = sine(440.0, 0.5, 16000, 100);
        let v = compute_rms_volumes(&samples, 16000, 25);
        assert_eq!(v.len(), 4);
        for (i, &x) in v.iter().enumerate() {
            assert!((x - 1.0).abs() < 0.01, "slice {i}: {x}");
        }
    }

    /// 静音 → 全 0（A1）
    #[test]
    fn test_rms_silence_all_zero() {
        let samples = vec![0.0; 16000];
        let v = compute_rms_volumes(&samples, 16000, 25);
        assert_eq!(v.len(), 40);
        assert!(v.iter().all(|&x| x == 0.0));
    }

    /// 前半响后半轻：RMS 随幅度线性缩放 → 归一化后 ≈0.25 的相对动态保留
    #[test]
    fn test_rms_relative_dynamics() {
        let loud = sine(440.0, 1.0, 16000, 50);
        let quiet = sine(440.0, 0.25, 16000, 50);
        let mut samples = loud;
        samples.extend(quiet);
        let v = compute_rms_volumes(&samples, 16000, 25);
        assert_eq!(v.len(), 4);
        for (i, &x) in v.iter().enumerate() {
            let expected = if i < 2 { 1.0 } else { 0.25 };
            assert!((x - expected).abs() < 0.02, "slice {i}: {x} vs {expected}");
        }
    }

    /// 切片数 = ceil(时长/slice_ms)：1000ms → 40 片；1001ms → 41 片（尾部独占）
    #[test]
    fn test_rms_slice_count_ceil() {
        let s1 = sine(440.0, 0.5, 16000, 1000);
        assert_eq!(compute_rms_volumes(&s1, 16000, 25).len(), 40);
        let s2 = sine(440.0, 0.5, 16000, 1001);
        assert_eq!(compute_rms_volumes(&s2, 16000, 25).len(), 41);
    }

    /// 边界：空样本 / 0 采样率 / 0 切片 → 空数组（不 panic）
    #[test]
    fn test_rms_degenerate_inputs() {
        assert!(compute_rms_volumes(&[], 16000, 25).is_empty());
        assert!(compute_rms_volumes(&[0.1, 0.2], 0, 25).is_empty());
        assert!(compute_rms_volumes(&[0.1, 0.2], 16000, 0).is_empty());
    }

    /// symphonia 解码 16bit 单声道 WAV fixture（wav::f32_to_wav_bytes 生成）
    /// → 样本往返一致 + 采样率正确（A3：外部引擎路径 volumes 的前置链路）
    #[test]
    fn test_decode_wav_fixture() {
        let original = sine(440.0, 0.5, 16000, 60);
        let wav = crate::wav::f32_to_wav_bytes(&original, 16000);
        let (samples, sample_rate) = decode_to_mono_f32(&wav).expect("wav 解码");
        assert_eq!(sample_rate, 16000);
        assert_eq!(samples.len(), original.len());
        for (i, (a, b)) in original.iter().zip(samples.iter()).enumerate() {
            assert!((a - b).abs() < 0.001, "sample {i}: {a} vs {b}");
        }
    }

    /// 解码失败路径：垃圾字节报错而非 panic
    #[test]
    fn test_decode_garbage_rejected() {
        assert!(decode_to_mono_f32(b"not audio at all").is_err());
        assert!(decode_to_mono_f32(&[]).is_err());
    }
}
