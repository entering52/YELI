import { invoke } from '@tauri-apps/api/core'
import { invokeRpc } from '@/api/rpc'
import type { ChatRequest } from '@/types/config'
import type { TurnClaimResult } from '@bindings/TurnClaimResult'
import type { UnclaimedTurn } from '@bindings/UnclaimedTurn'

export function startChatStream(request: ChatRequest): Promise<string> {
  return invokeRpc<string>({ type: 'startChatStream', request })
}

export function cancelChatStream(taskId: string): Promise<void> {
  return invokeRpc<void>({ type: 'cancelChatStream', taskId })
}

/** 1c 渲染交接：认领隐藏回合（未完成 → live + partial_text；已完成 → retrofill + full_text）。独立 Tauri command，ACL hub/chat-room。 */
export function claimTurn(turnId: string, windowLabel: string): Promise<TurnClaimResult> {
  return invoke<TurnClaimResult>('claim_turn', { turnId, windowLabel })
}

/** 1c 渲染交接：拉取该 session 未认领 turns（retrofill 兜底，mount/切会话时补渲染，不播 TTS）。ACL hub/chat-room。 */
export function turnPoll(sessionId: string): Promise<UnclaimedTurn[]> {
  return invoke<UnclaimedTurn[]>('turn_poll', { sessionId })
}
