import { ref, nextTick } from 'vue'
import { fetchHistory, clearHistoryDB } from '@/core/Database'
import { useRustConfig } from '@/composables/useRustConfig'
import { emit, listen, type UnlistenFn } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { getCurrentWindow } from '@tauri-apps/api/window'
import {
  deserializeParts, deserializeToolEntries, migrateLegacyToParts,
  type ChatEntry, type ChatPart,
} from '@/core/chatFlow'

interface DbMessage {
  id: number
  role: string
  content: string
  tool_entries: string | null
  parts: string | null
  turn_id: string | null
  created_at: string
  /** 消息来源（'im' = IM 渠道，'local' = 本地）——气泡 IM 标记依据 */
  source?: string
}

/**
 * DB 行 → 渲染模型条目（ChatEntry，parts 消息模型）。
 * parts 列优先（新数据）；旧数据（无 parts 列值）→ tool_entries（旧 ToolEntry[] 带 offset）
 * 一次性转换为 parts（migrateLegacyToParts 按 offset 切分 content）——旧数据只在
 * 加载时转换这一次，渲染层不再有任何切片逻辑。
 * P1：turn_id 列 → ChatEntry.turnId（消息级分叉边界用）。
 */
function mapDbRow(msg: DbMessage): ChatEntry {
  // SQLite datetime('now') 存的是 UTC 无时区串（如 "2026-08-28 03:05:00"），
  // 必须显式按 UTC 解析，否则按本地时间误解 → 时间偏移时区差
  const timestamp = (() => {
    const t = Date.parse(msg.created_at.trim().replace(' ', 'T') + 'Z')
    return Number.isNaN(t) ? msg.created_at : t
  })()
  const parts: ChatPart[] | null = deserializeParts(msg.parts)
  if (parts) {
    return {
      id: String(msg.id),
      role: msg.role === 'assistant' ? 'assistant' : 'user',
      parts,
      timestamp,
      source: msg.source,
      turnId: msg.turn_id ?? undefined,
    }
  }
  // 旧数据兼容：tool_entries（全文+offset）→ parts
  const legacyTools = deserializeToolEntries(msg.tool_entries)
  if (legacyTools.length > 0) {
    return {
      id: String(msg.id),
      role: msg.role === 'assistant' ? 'assistant' : 'user',
      parts: migrateLegacyToParts(msg.content, legacyTools),
      timestamp,
      source: msg.source,
      turnId: msg.turn_id ?? undefined,
    }
  }
  // 旧数据兼容：无工具消息 → 整段文本单 part（parts 模型下消息必须可渲染）
  const legacyParts: ChatPart[] = msg.content ? [{ kind: 'text', text: msg.content }] : []
  return {
    id: String(msg.id),
    role: msg.role === 'assistant' ? 'assistant' : 'user',
    parts: legacyParts,
    timestamp,
    source: msg.source,
    turnId: msg.turn_id ?? undefined,
  }
}

export function useChatMessage() {
  // deep reactive：流式回合的 content/tools 原地更新（live entry），渲染层直接追踪
  const chatHistory = ref<ChatEntry[]>([])
  const bubbleMessage = ref('')
  const isSpeaking = ref(false)
  const bubbleScrollRef = ref<HTMLElement | null>(null)
  const historyScrollRef = ref<HTMLElement | null>(null)
  let speechTimer: ReturnType<typeof setTimeout> | null = null
  let unlistenSessionChanged: UnlistenFn | null = null
  let unlistenHistoryUpdated: UnlistenFn | null = null
  let historyLoadGeneration = 0
  let latestSessionId = 'default'
  let listenerInitToken = 0

  function beginHistoryLoad(sessionId: string) {
    latestSessionId = sessionId
    return ++historyLoadGeneration
  }

  function isCurrentHistoryLoad(generation: number, sessionId: string) {
    // A request is current only when it is the most recently started request.
    // Equality is intentional: an older request must never apply after a newer
    // request has merely started (even if both target the same session).
    return generation === historyLoadGeneration && sessionId === latestSessionId
  }

  async function fetchAndApplyHistory(sessionId: string, generation: number) {
    const rawHistory = await fetchHistory(50, sessionId)
    if (isCurrentHistoryLoad(generation, sessionId)) {
      applyDbRows(rawHistory, sessionId)
    }
  }

  /**
   * 本地流式 entry 保护（多窗口/切会话竞态修复）：本窗口回合进行中（live entry 未落 DB），
   * 任何 refetch（HISTORY_UPDATED / SESSION_CHANGED 的异步整表替换）都会把 live entry
   * 从渲染列表冲掉（对象仍在，但不在数组 → 后续 delta 不显示）。
   * 修复：保护带归属 sessionId，refetch 按目标会话匹配后才保留——
   * 场景：新建会话 → SESSION_CHANGED → listener 异步 fetchHistory 让出事件循环 →
   * 用户已发消息 push 了 live entry → fetchHistory 返回后整表替换冲掉它（7.png 现象）。
   */
  let protectedLive: { entry: ChatEntry; sessionId: string } | null = null
  function setProtectedLive(entry: ChatEntry | null, sessionId?: string) {
    protectedLive = entry ? { entry, sessionId: sessionId ?? '' } : null
  }

  /** refetch 合并：DB 行 + 未落库且属于该会话的本地 live entry */
  function applyDbRows(rawHistory: DbMessage[], targetSessionId: string) {
    const rows = rawHistory.map(mapDbRow)
    if (protectedLive && protectedLive.sessionId === targetSessionId
      && !rows.some(r => r.id === protectedLive!.entry.id)) {
      rows.push(protectedLive.entry)
    }
    chatHistory.value = rows
  }

  async function initSessionListener() {
    const initToken = ++listenerInitToken
    const sessionUnlisten = await listen<{ sessionId: string }>(EVENT.SESSION_CHANGED, async (event) => {
      const { sessionId } = event.payload
      const generation = beginHistoryLoad(sessionId)
      // Clear synchronously, but only this request may subsequently replace it.
      chatHistory.value = []
      try {
        await fetchAndApplyHistory(sessionId, generation)
      } catch (e) {
        if (isCurrentHistoryLoad(generation, sessionId)) {
          chatHistory.value = []
          console.warn('[useChatMessage] session history load failed:', e)
        }
      }
    })
    if (initToken !== listenerInitToken) {
      sessionUnlisten()
      return
    }
    unlistenSessionChanged = sessionUnlisten

    // ponytail: 跨窗口同步——其他窗口发送消息后，本窗口从 DB 重新加载
    // Skip if emitted by this window — chatHistory already appended in Finish handler
    const historyUnlisten = await listen(EVENT.HISTORY_UPDATED, async (event) => {
      const payload = (event.payload || {}) as { sourceWindow?: string }
      if (payload.sourceWindow === getCurrentWindow().label) return
      const generation = ++historyLoadGeneration
      try {
        const activeSessionId = (await useRustConfig().get<string>('session.activeId')) ?? 'default'
        if (generation !== historyLoadGeneration) return
        latestSessionId = activeSessionId
        await fetchAndApplyHistory(activeSessionId, generation)
      } catch (e) {
        if (generation === historyLoadGeneration) {
          chatHistory.value = []
          console.warn('[useChatMessage] history update load failed:', e)
        }
      }
    })
    if (initToken !== listenerInitToken) {
      historyUnlisten()
      return
    }
    unlistenHistoryUpdated = historyUnlisten
  }

  function destroySessionListener() {
    listenerInitToken++
    historyLoadGeneration++
    unlistenSessionChanged?.()
    unlistenHistoryUpdated?.()
    unlistenSessionChanged = null
    unlistenHistoryUpdated = null
  }

  function showError(text: string, durationMs: number = 6000) {
    triggerSpeechBubble(text, durationMs)
  }

  function triggerSpeechBubble(text: string, durationMs: number = 6000) {
    bubbleMessage.value = text
    isSpeaking.value = true
    if (speechTimer) clearTimeout(speechTimer)
    speechTimer = setTimeout(() => { isSpeaking.value = false; bubbleMessage.value = '' }, durationMs)
  }

  async function loadChatHistory(sessionId?: string) {
    // Allocate before any await, including the active-session config read.
    const generation = ++historyLoadGeneration
    try {
      const activeSessionId = sessionId ?? (await useRustConfig().get<string>('session.activeId')) ?? 'default'
      if (generation !== historyLoadGeneration) return
      latestSessionId = activeSessionId
      try {
        const rawHistory = await fetchHistory(50, activeSessionId)
        if (isCurrentHistoryLoad(generation, activeSessionId)) {
          applyDbRows(rawHistory, activeSessionId)
        }
      } catch (e) {
        // 修复(2026-08-03)：DB 读失败时降级为空历史，不阻塞聊天初始化链
        if (isCurrentHistoryLoad(generation, activeSessionId)) {
          chatHistory.value = []
          console.warn('[useChatMessage] loadChatHistory failed:', e)
        }
      }
    } catch (e) {
      if (generation === historyLoadGeneration) {
        chatHistory.value = []
        console.warn('[useChatMessage] loadChatHistory failed:', e)
      }
    }
  }

  async function clearChatHistory(): Promise<boolean> {
    const generation = ++historyLoadGeneration
    try {
      const activeSessionId = (await useRustConfig().get<string>('session.activeId')) ?? 'default'
      if (generation !== historyLoadGeneration) return false
      await clearHistoryDB(activeSessionId)
      // DB 已成功，即使切会话也广播让其它窗口 refetch；仅当前视图清显示。
      if (generation === historyLoadGeneration) {
        protectedLive = null
        chatHistory.value = []
        triggerSpeechBubble('唔...脑袋空空的，前面的事情我都忘光啦！', 4000)
      }
      await emit(EVENT.HISTORY_UPDATED).catch(e => console.warn('[useChatMessage] history notification failed:', e))
      return true
    } catch (e) {
      console.warn('[useChatMessage] clearChatHistory failed:', e)
      if (generation === historyLoadGeneration) {
        triggerSpeechBubble('清除失败了，请稍后重试。', 5000)
      }
      return false
    }
  }

  function scrollToBottom(ref: HTMLElement | null) {
    nextTick(() => { if (ref) ref.scrollTop = ref.scrollHeight })
  }

  return {
    chatHistory, bubbleMessage, isSpeaking, bubbleScrollRef, historyScrollRef,
    loadChatHistory, clearChatHistory, triggerSpeechBubble, showError, scrollToBottom,
    initSessionListener, destroySessionListener,
    // 多窗口竞态保护：本窗口流式回合进行中时，注册 live entry 供 refetch 合并保留
    setProtectedLive,
  }
}
