// src/composables/useDeskPetBubble.ts
// L5 — 桌宠气泡：本窗口的提示/语音回合 + hub 转发回合的回流（2026-12-10 P1）
//
// 两路来源合成一个气泡：
//   · 转发轮次（relay）：发出即显示「正在思考...」，随后按 hub 回传的 streaming / done / error / cancelled 更新；
//     终态按字数停留后自动收起。只认当前 relayId，迟到的上一轮回调一律丢弃（不会覆盖新一轮）。
//   · 本窗口自己的 useChat 气泡（摸头互动、语音回合的流式文本、欢迎语…）：转发轮次不在显示时才用它。
// 手动关闭：转发轮次在流式中被关 → 该 relayId 保持隐藏直到本轮结束（之后的 chunk 不再顶开），
// 下一次发送 / 本地新气泡照常显示；本地气泡的关闭交给 useBubbleDismiss。
import { computed, ref, onUnmounted, type Ref } from 'vue'
import { emit, listen } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { useBubbleDismiss } from '@/composables/useBubbleDismiss'
import {
  DESKPET_CANCELLED_TEXT, DESKPET_NOT_SENT_TEXT, DESKPET_THINKING_TEXT,
  isDeskPetReplyPayload, replyHoldMs, type DeskPetChatPayload, type DeskPetReplyPayload,
} from '@/core/deskpetRelay'

export interface DeskPetBubbleChat {
  liveText: Ref<string>
  liveEntryId: Ref<string | null>
  bubbleMessage: Ref<string>
  clearBubbleMessage: () => void
}

export const DESKPET_ERROR_HOLD_MS = 6_000
export const DESKPET_CANCEL_HOLD_MS = 2_500

interface RelayRound {
  id: string
  text: string
  /** 已收到终态：只剩停留计时，之后同 id 的任何消息都丢弃 */
  settled: boolean
}

export function useDeskPetBubble(chat: DeskPetBubbleChat) {
  const relay = ref<RelayRound | null>(null)
  const suppressedRelayId = ref<string | null>(null)
  let holdTimer: ReturnType<typeof setTimeout> | null = null

  const localMessage = computed(() => chat.liveText.value || chat.bubbleMessage.value)
  const localDismiss = useBubbleDismiss(localMessage, chat.liveEntryId)
  const relayShown = computed(() => relay.value !== null && relay.value.id !== suppressedRelayId.value)

  const message = computed(() => (relayShown.value ? relay.value!.text : localMessage.value))
  const visible = computed(() => (relayShown.value ? relay.value!.text !== '' : localDismiss.visible.value))

  function clearHold(): void {
    if (holdTimer) clearTimeout(holdTimer)
    holdTimer = null
  }
  function endRelay(): void {
    clearHold()
    relay.value = null
    suppressedRelayId.value = null
  }
  function settle(id: string, text: string, holdMs: number): void {
    relay.value = { id, text, settled: true }
    clearHold()
    holdTimer = setTimeout(endRelay, holdMs)
  }

  /** 发出一句话；返回是否已交给 hub（emit 失败时气泡直接给出失败原因） */
  async function send(text: string): Promise<boolean> {
    const trimmed = text.trim()
    if (!trimmed) return false
    const id = crypto.randomUUID()
    clearHold()
    suppressedRelayId.value = null
    relay.value = { id, text: DESKPET_THINKING_TEXT, settled: false }
    const payload: DeskPetChatPayload = { relayId: id, text: trimmed }
    try {
      await emit(EVENT.DESKPET_CHAT_MESSAGE, payload)
      return true
    } catch (e) {
      console.warn('[deskpet] 消息没能发给主窗口:', e)
      if (relay.value?.id === id) settle(id, DESKPET_NOT_SENT_TEXT, DESKPET_ERROR_HOLD_MS)
      return false
    }
  }

  function onReply(p: DeskPetReplyPayload): void {
    const r = relay.value
    if (!r || p.relayId !== r.id || r.settled) return
    if (p.phase === 'streaming') {
      if (p.text) relay.value = { ...r, text: p.text }
      return
    }
    // 流式中被手动关掉的这一轮：终态也不再弹出，直接收尾
    if (suppressedRelayId.value === r.id) {
      endRelay()
      return
    }
    if (p.phase === 'done') {
      const text = p.text || '（回复已显示在主窗口）'
      settle(r.id, text, replyHoldMs(text))
    } else if (p.phase === 'error') {
      settle(r.id, p.text || DESKPET_NOT_SENT_TEXT, DESKPET_ERROR_HOLD_MS)
    } else {
      settle(r.id, p.text || DESKPET_CANCELLED_TEXT, DESKPET_CANCEL_HOLD_MS)
    }
  }

  function close(): void {
    const r = relay.value
    if (relayShown.value && r) {
      if (r.settled) endRelay()
      else suppressedRelayId.value = r.id
      // 本地气泡里可能还压着旧提示：一并清掉，关闭后不该露出它
      chat.clearBubbleMessage()
      return
    }
    localDismiss.dismiss()
    chat.clearBubbleMessage()
  }

  /** 订阅 hub 的回流；交给调用方的 listeners.track() 管生命周期 */
  function listenReplies() {
    return listen<unknown>(EVENT.DESKPET_CHAT_REPLY, e => {
      if (isDeskPetReplyPayload(e.payload)) onReply(e.payload)
    })
  }

  onUnmounted(clearHold)

  return { message, visible, send, onReply, close, listenReplies }
}
