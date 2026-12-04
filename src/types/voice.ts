// src/types/voice.ts
export type VoiceEngineMode = 'sherpa-onnx' | 'external'

export interface VoiceStatus {
  engine: VoiceEngineMode
  initStatus: 0 | 1 | 2
  error: string
}
