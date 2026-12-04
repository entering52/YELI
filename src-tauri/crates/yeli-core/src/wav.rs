// src-tauri/src/wav.rs
// 所属层级：L3 Agent 核心层
// 职责：16bit PCM WAV ↔ f32 采样互转（sherpa 引擎消费 f32；TTS 输出需 WAV bytes）
// 对应规则：限制.md #73（文件头注释）、#12（非测试禁止 unwrap/expect/panic）

/// 解析 16bit/单声道 WAV bytes → f32 samples（-1.0..1.0）
pub fn wav_bytes_to_f32(wav: &[u8]) -> Result<Vec<f32>, String> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("不是有效的 WAV 文件".into());
    }
    let channels = u16::from_le_bytes([wav[22], wav[23]]) as usize;
    let bits = u16::from_le_bytes([wav[34], wav[35]]);
    if channels != 1 || bits != 16 {
        return Err(format!("仅支持 16bit/单声道，实际 {bits}bit/{channels}ch"));
    }
    let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize;
    // 损坏/恶意头：data_len 超出文件剩余长度 → 减法下溢 panic 或切片越界
    if data_len > wav.len() - 44 {
        return Err(format!(
            "WAV data 尺寸越界: 声明 {data_len} 字节，文件仅 {} 字节",
            wav.len()
        ));
    }
    // 前端 useRecorder.encodeTo16kHzWAV 保证 data chunk 在文件末尾
    let data_start = wav.len() - data_len;
    let mut out = Vec::with_capacity(data_len / 2);
    for chunk in wav[data_start..].chunks_exact(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0;
        out.push(s.clamp(-1.0, 1.0));
    }
    Ok(out)
}

/// f32 samples → 16bit PCM WAV bytes
pub fn f32_to_wav_bytes(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut wav = Vec::with_capacity(44 + data_len);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data_len as u32).to_le_bytes());
    for &s in samples {
        let pcm = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        wav.extend_from_slice(&pcm.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_roundtrip() {
        let original: Vec<f32> = vec![0.0, 0.5, -0.5, 1.0, -1.0, 0.25, -0.75];
        let wav = f32_to_wav_bytes(&original, 16000);
        let decoded = wav_bytes_to_f32(&wav).expect("roundtrip should succeed");
        assert_eq!(decoded.len(), original.len());
        for (i, (orig, dec)) in original.iter().zip(decoded.iter()).enumerate() {
            // 16bit 量化有 ±1/32768 误差
            let diff = (orig - dec).abs();
            assert!(
                diff < 0.0001,
                "sample {i}: orig={orig}, dec={dec}, diff={diff}"
            );
        }
    }

    #[test]
    fn test_rejects_non_wav() {
        let result = wav_bytes_to_f32(b"not a wav file at all");
        assert!(result.is_err());
    }

    #[test]
    fn test_rejects_stereo() {
        // 构建一个立体声 WAV（2 通道，16bit）
        let samples: Vec<f32> = vec![0.1, 0.2, 0.3, 0.4];
        let data_len = samples.len() * 2;
        let mut wav = Vec::with_capacity(44 + data_len);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&2u16.to_le_bytes()); // stereo (2 channels)
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&(16000u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data_len as u32).to_le_bytes());
        for &s in &samples {
            let pcm = (s * 32767.0) as i16;
            wav.extend_from_slice(&pcm.to_le_bytes());
        }
        let result = wav_bytes_to_f32(&wav);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("单声道") || err.contains("立体声"),
            "expected stereo/channel error, got: {err}"
        );
    }

    #[test]
    fn test_empty_samples() {
        let wav = f32_to_wav_bytes(&[], 22050);
        let decoded = wav_bytes_to_f32(&wav).expect("empty should succeed");
        assert!(decoded.is_empty());
    }

    #[test]
    fn test_rejects_non_16bit() {
        // 8-bit WAV（bits=8）必须被拒绝（仅支持 16bit 单声道）
        let data_len = 4;
        let mut wav = Vec::with_capacity(44 + data_len);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes()); // byte rate = sample_rate * 1
        wav.extend_from_slice(&1u16.to_le_bytes()); // block align
        wav.extend_from_slice(&8u16.to_le_bytes()); // bits = 8
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data_len as u32).to_le_bytes());
        wav.extend_from_slice(&[0x80u8, 0x90, 0xA0, 0xB0]);
        let result = wav_bytes_to_f32(&wav);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("16bit") || err.contains("8bit"),
            "expected bit-depth error, got: {err}"
        );
    }

    #[test]
    fn test_rejects_oversized_data_len() {
        // data_len 字段声称 0xFFFFFFFF，远超文件长度 → 必须报错而非减法下溢 panic
        let mut wav = f32_to_wav_bytes(&[0.0, 1.0], 16000);
        wav[40..44].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let result = wav_bytes_to_f32(&wav);
        assert!(result.is_err());
    }

    #[test]
    fn test_single_sample() {
        let wav = f32_to_wav_bytes(&[0.5], 8000);
        let decoded = wav_bytes_to_f32(&wav).expect("single sample should succeed");
        assert_eq!(decoded.len(), 1);
        assert!((decoded[0] - 0.5).abs() < 0.0001);
    }
}
