// src/api/voice.ts
import { invokeRpc } from '@/api/rpc'
import type { VoiceStatus } from '@/types/voice'

export function voiceGetStatus(): Promise<VoiceStatus> {
  return invokeRpc<VoiceStatus>({ type: 'voiceGetStatus' })
}
