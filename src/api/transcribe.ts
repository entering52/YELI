import { invokeRpc } from '@/api/rpc'

/**
 * Uint8Array → base64（分块规避 String.fromCharCode 参数上限；大音频一次展开会栈溢出）
 */
function bytesToBase64(bytes: Uint8Array): string {
  let bin = ''
  const CHUNK = 0x8000
  for (let i = 0; i < bytes.length; i += CHUNK) {
    bin += String.fromCharCode(...bytes.subarray(i, i + CHUNK))
  }
  return btoa(bin)
}

/**
 * 语音转文字。入参音频字节在 api 层编码为 base64 后经 IPC 传输（2026-08-24）：
 * 旧 number[] 通道 JSON 序列化体积膨胀 3-5x（30s 语音 ≈ 960KB→4MB 字符串逐字符
 * 解析），base64 仅 1.33x；Rust rpc.rs TranscribeAudio 侧解码后走原 stt 管线。
 *
 * 返回（B3）：text = 剥离 SenseVoice 标签后的净文本；emotion = 情绪标签小写
 * （happy/sad/...；无则 null）——IM 语音情绪映射 Live2D 表情预设。
 */
export interface SttTranscriptionResult {
  text: string
  emotion: string | null
}

export function transcribeAudio(audio: Uint8Array): Promise<SttTranscriptionResult> {
  return invokeRpc<SttTranscriptionResult>({ type: 'transcribeAudio', audioB64: bytesToBase64(audio) })
}
