import { invokeRpc } from '@/api/rpc'
import type { TtsTestVoiceConfig } from '@bindings/TtsTestVoiceConfig'

/**
 * TTS 合成结果（2026-09-20，Live2D 方案1）：音频 base64 + 后端 RMS 音量数组。
 * volumes 由 Rust 计算（VITS 直接取 PCM；外部引擎 symphonia 解码），前端只按
 * sliceMs 播放时钟消费——音频特征计算只在 Rust 一处（验收 D1）。
 * volumes 为空表示引擎路径无法计算音量，前端降级随机口型。
 */
export interface TtsSynthesisResult {
  audioBase64: string
  volumes: number[]
  sliceMs: number
}

/**
 * 合成语音，返回 base64 编码的音频 + 口型音量数组（2026-08-24：旧 Vec<u8>/number[]
 * 通道 JSON 序列化膨胀 3-5x，base64 仅 1.33x，且与 ttsTestVoice 返回形态统一）。
 * useTTS 侧 atob 解码后构建 Blob，volumes 交 LipsyncController 播放。
 */
export function ttsSynthesize(text: string, emotion: string): Promise<TtsSynthesisResult> {
  // 写类（合成不可用时不应静默返回空音频）：不提供降级值 → 出错一律 rethrow
  // （含配置降级态），useTTS.processQueue 的 try/catch 会捕获并 addLog，避免队列卡死。
  return invokeRpc<TtsSynthesisResult>({ type: 'ttsSynthesize', text, emotion })
}

/**
 * 语音测试（S1 P1-2）：测试请求已从前端 fetch 迁移到 Rust 侧共享 client 发出，
 * 规避 settings 窗口 http scope 只放行 openai.com 导致的必然失败。
 * 返回 base64 编码的音频（gpt-sovits/openai 由 Rust 编码；mimo 透传 API 返回的 base64）。
 */
export function ttsTestVoice(config: TtsTestVoiceConfig): Promise<string> {
  return invokeRpc<string>({ type: 'ttsTestVoice', config })
}

/**
 * GPT-SoVITS 模型权重热切换（S1 P1-2）：同样走 Rust，规避 webview http scope。
 * 可选路径缺失时不发送对应字段（undefined 被 IPC 序列化丢弃 → Rust Option None）。
 */
export function ttsHotSwitchModel(apiUrl: string, gptWeightPath?: string, sovitsWeightPath?: string): Promise<void> {
  const cmd: Record<string, unknown> = { type: 'ttsHotSwitchModel', apiUrl }
  if (gptWeightPath) cmd.gptWeightPath = gptWeightPath
  if (sovitsWeightPath) cmd.sovitsWeightPath = sovitsWeightPath
  return invokeRpc<void>(cmd)
}
