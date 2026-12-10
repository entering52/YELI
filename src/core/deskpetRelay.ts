// src/core/deskpetRelay.ts
// L5 — 桌宠 ⇄ 主窗口的对话转发协议（前端内部总线，Rust 只登记事件名不发出）
//
//   deskpet ──deskpet://chat-message {relayId, text}──▶ hub（转发执行一个普通用户回合）
//   deskpet ◀──deskpet://chat-reply {relayId, phase, text}── hub（流式 / 完成 / 报错 / 取消）
//
// relayId 由桌宠生成、hub 原样带回：桌宠只认当前这一轮的 id，迟到的上一轮回调一律丢弃，
// 不会覆盖新一轮的「正在思考...」或新回复。

export interface DeskPetChatPayload {
  relayId: string
  text: string
}

/** streaming = 进行中的文本 / 状态；done / error / cancelled = 本轮终态（之后同 id 不再有消息） */
export type DeskPetReplyPhase = 'streaming' | 'done' | 'error' | 'cancelled'

export interface DeskPetReplyPayload {
  relayId: string
  phase: DeskPetReplyPhase
  text: string
}

export const DESKPET_THINKING_TEXT = '正在思考...'
export const DESKPET_BUSY_TEXT = '我还在回上一句话，等我说完再问吧~'
export const DESKPET_NOT_SENT_TEXT = '唔... 这句话没能发出去，稍后再试试？'
export const DESKPET_CANCELLED_TEXT = '好吧，这句先不说啦。'

export function isDeskPetChatPayload(v: unknown): v is DeskPetChatPayload {
  const p = v as DeskPetChatPayload | null
  return !!p && typeof p.relayId === 'string' && p.relayId.length > 0 && typeof p.text === 'string'
}

export function isDeskPetReplyPayload(v: unknown): v is DeskPetReplyPayload {
  const p = v as DeskPetReplyPayload | null
  return !!p && typeof p.relayId === 'string' && typeof p.text === 'string'
    && ['streaming', 'done', 'error', 'cancelled'].includes(p.phase)
}

/** 终态气泡停留时长：按字数给阅读时间，5s ~ 20s */
export function replyHoldMs(text: string): number {
  return Math.min(20_000, Math.max(5_000, 4_000 + text.length * 60))
}
