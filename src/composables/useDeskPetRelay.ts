// src/composables/useDeskPetRelay.ts
// L5 — hub 侧的桌宠对话转发与回流（2026-12-10 P1）
//
// 桌宠窗口只有输入框，没有对话引擎会话：它把文本发给 hub，hub 当作一个普通用户回合执行，
// 这里把这一回合的进展原样回传给桌宠气泡——
//   · 流式：hub 气泡正在显示的内容（回复文本优先，其次「🤔 正在思考… / ⚙️ 正在执行…」状态）；
//   · 终态：按 useChat.turnEnd 判定完成 / 报错 / 取消（只认本轮发起之后的那一条 seq）；
//   · 回合根本没起来（hub 正忙、未就绪、发送抛错）也要给桌宠一个明确结局，不留「正在思考...」。
// 只转发由本 composable 发起的回合：用户在 hub 自己打字的回合不会回传到桌宠。
// 抽离出来是为了不让 HubView（file-size 棘轮上限）继续长逻辑。
import { watch, onUnmounted, type Ref } from 'vue'
import { emit, listen } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import type { SendSource, TurnEnd } from '@/composables/useChat'
import {
  DESKPET_BUSY_TEXT, DESKPET_CANCELLED_TEXT, DESKPET_NOT_SENT_TEXT,
  isDeskPetChatPayload, type DeskPetChatPayload, type DeskPetReplyPayload,
} from '@/core/deskpetRelay'
import { entryText, type ChatEntry } from '@/core/chatFlow'
import { getErrorMessage } from '@/core/errors'

export interface DeskPetRelayChat {
  isSending: Ref<boolean>
  liveText: Ref<string>
  bubbleMessage: Ref<string>
  turnEnd: Ref<TurnEnd | null>
  chatInputText: Ref<string>
  chatHistory: Ref<ChatEntry[]>
  sendMessage: (source: SendSource) => Promise<void>
}

/** 流式回传节流：chunk 很碎，合并成 ≤ 每 100ms 一次跨窗口事件 */
export const DESKPET_STREAM_THROTTLE_MS = 100

export function useDeskPetRelay(chat: DeskPetRelayChat, onLog?: (message: string) => void) {
  let active: { relayId: string; startSeq: number; lastReply: string } | null = null
  let pendingText: string | null = null
  let flushTimer: ReturnType<typeof setTimeout> | null = null

  async function reply(payload: DeskPetReplyPayload): Promise<void> {
    try {
      await emit(EVENT.DESKPET_CHAT_REPLY, payload)
    } catch (e) {
      onLog?.(`桌宠回流发送失败: ${getErrorMessage(e)}`)
    }
  }

  function clearFlush(): void {
    if (flushTimer) clearTimeout(flushTimer)
    flushTimer = null
    pendingText = null
  }

  function finish(phase: 'done' | 'error' | 'cancelled', text: string): void {
    if (!active) return
    const { relayId } = active
    active = null
    clearFlush()
    void reply({ relayId, phase, text })
  }

  /** 最近一条助手回复全文（retrofill 路径没有 live 文本时兜底） */
  function latestReply(): string {
    const entries = chat.chatHistory.value
    for (let i = entries.length - 1; i >= 0; i--) {
      if (entries[i].role === 'assistant') return entryText(entries[i]).trim()
      if (entries[i].role === 'user') break
    }
    return ''
  }

  function finishFromEnd(end: TurnEnd): void {
    if (!active || end.seq <= active.startSeq) return
    if (end.kind === 'done') finish('done', active.lastReply || latestReply() || '（回复已显示在主窗口）')
    else if (end.kind === 'error') finish('error', end.message || DESKPET_NOT_SENT_TEXT)
    else finish('cancelled', end.message || DESKPET_CANCELLED_TEXT)
  }

  // 流式：hub 气泡此刻显示什么，桌宠就显示什么（节流合并）
  watch(() => chat.liveText.value || chat.bubbleMessage.value, text => {
    if (!active || !text) return
    if (chat.liveText.value) active.lastReply = chat.liveText.value
    pendingText = text
    if (flushTimer) return
    flushTimer = setTimeout(() => {
      flushTimer = null
      if (active && pendingText) void reply({ relayId: active.relayId, phase: 'streaming', text: pendingText })
      pendingText = null
    }, DESKPET_STREAM_THROTTLE_MS)
  })

  watch(chat.turnEnd, end => { if (end) finishFromEnd(end) })

  async function onForward(payload: DeskPetChatPayload): Promise<void> {
    const text = payload.text.trim()
    if (!text) return
    // 上一轮还没收尾就来了新一句：旧轮次直接结束（桌宠那边也已经换了新 relayId）
    if (active) finish('cancelled', '')
    if (chat.isSending.value) {
      void reply({ relayId: payload.relayId, phase: 'error', text: DESKPET_BUSY_TEXT })
      return
    }
    active = { relayId: payload.relayId, startSeq: chat.turnEnd.value?.seq ?? 0, lastReply: '' }
    chat.chatInputText.value = text
    try {
      await chat.sendMessage('forwarded')
    } catch (err) {
      onLog?.(`桌宠转发失败: ${getErrorMessage(err)}`)
      if (active?.relayId === payload.relayId) finish('error', DESKPET_NOT_SENT_TEXT)
      return
    }
    if (active?.relayId !== payload.relayId) return
    const end = chat.turnEnd.value
    if (end && end.seq > active.startSeq) finishFromEnd(end)
    // sendMessage 正常返回却没在发送、也没有终态：回合根本没起来（未就绪 / 被斜杠命令拦下等）
    else if (!chat.isSending.value) finish('error', DESKPET_NOT_SENT_TEXT)
  }

  /** 订阅桌宠发来的消息；交给调用方的 listeners.track() 管生命周期 */
  function listenForwards() {
    return listen<unknown>(EVENT.DESKPET_CHAT_MESSAGE, e => {
      if (isDeskPetChatPayload(e.payload)) void onForward(e.payload)
      else onLog?.('桌宠消息格式不对，已忽略')
    })
  }

  onUnmounted(() => {
    clearFlush()
    active = null
  })

  return { listenForwards, onForward }
}
