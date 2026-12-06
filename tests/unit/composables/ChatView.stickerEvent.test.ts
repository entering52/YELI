// ChatView 的 sticker://chat 接线（send_sticker chat 通道结构化注入回归锚）：
// 表情作为**独立 assistant 条目**入列；sessionId 不匹配当前会话时绝不动手——
// 这是与 media://generated「落到最后一条 assistant」落点猜测的关键差异
// （media 在切会话时落错消息的缺陷见 docs/polish/findings/A-chat.md）。
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { shallowMount, flushPromises } from '@vue/test-utils'

const mockListen = vi.hoisted(() => vi.fn())
const mocks = vi.hoisted(() => ({
  chatHistory: null as any,
  liveEntryId: null as any,
  configGet: vi.fn(),
  configSet: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({ listen: mockListen, emit: vi.fn() }))
vi.mock('@/core/Database', () => ({ clearHistoryDB: vi.fn() }))
vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: mocks.configGet, set: mocks.configSet }),
}))
vi.mock('@/composables/useConfirm', () => ({ useConfirm: () => ({ confirm: async () => true, notify: vi.fn() }) }))
vi.mock('@/composables/useForkSession', () => ({ useForkSession: () => ({ forkSession: vi.fn() }) }))
vi.mock('@/composables/useChat', async () => {
  const { ref } = await import('vue')
  mocks.chatHistory = ref([])
  mocks.liveEntryId = ref(null)
  const noop = vi.fn()
  return {
    useChat: () => ({
      chatInputText: ref(''),
      chatHistory: mocks.chatHistory,
      bubbleMessage: ref(''),
      isSending: ref(false),
      liveEntryId: mocks.liveEntryId,
      agentMode: ref('minimal'),
      setAgentMode: noop,
      cancelChat: noop,
      sendMessage: noop,
      clearChatHistory: noop,
      loadChatHistory: noop,
      initSessionListener: noop,
      destroySessionListener: noop,
      loadSkills: noop,
      loadMcpConfigs: noop,
      clearBubbleMessage: noop,
      pollClaimedTurns: noop,
    }),
  }
})
vi.mock('@/composables/useTTS', () => ({
  useTTS: () => ({ stopTTS: vi.fn(), isPlayingTTS: false, loadTtsConfig: vi.fn() }),
}))
vi.mock('@/composables/useAgentProgress', () => ({
  useAgentProgress: () => ({ step: null, tool: null, stepPercent: vi.fn(() => 0), init: vi.fn(async () => {}), destroy: vi.fn() }),
}))
vi.mock('@/composables/useVoiceInput', () => ({
  useVoiceInput: () => ({ isAutoVoiceMode: false, isRecording: false, toggleVoice: vi.fn(), stopAutoVoice: vi.fn() }),
}))
vi.mock('@/composables/useDrag', () => ({ useDrag: () => ({ startDrag: vi.fn() }) }))

import ChatView from '@/views/ChatView.vue'
import { EVENT } from '@/types/events'
import type { StickerChatPayload } from '@/types/events'

const payload = (over: Partial<StickerChatPayload> = {}): StickerChatPayload => ({
  sessionId: 'default',
  entryId: 42,
  label: '让我想想',
  url: '/stickers/s17.png',
  userAdded: false,
  ...over,
})

const stickerHandler = () => {
  const call = mockListen.mock.calls.find(c => c[0] === EVENT.STICKER_CHAT)
  return call?.[1] as (e: { payload: StickerChatPayload }) => void
}

beforeEach(() => {
  mockListen.mockReset().mockImplementation(() => vi.fn())
  mocks.configGet.mockReset().mockResolvedValue(null)
  mocks.configSet.mockReset().mockResolvedValue(undefined)
  mocks.chatHistory.value = []
  mocks.liveEntryId.value = null
})

describe('ChatView sticker://chat 接线', () => {
  it('注册了 sticker://chat 监听器', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()
    expect(stickerHandler()).toBeTypeOf('function')
    w.unmount()
  })

  it('sessionId 匹配 → 追加独立 assistant 表情条目（id 锚定 DB rowid）', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()

    stickerHandler()({ payload: payload() })

    expect(mocks.chatHistory.value).toHaveLength(1)
    const e = mocks.chatHistory.value[0]
    expect(e.id).toBe('sticker_42')
    expect(e.role).toBe('assistant')
    expect(e.parts).toEqual([
      { kind: 'sticker', sticker: { label: '让我想想', url: '/stickers/s17.png', userAdded: false } },
    ])
    w.unmount()
  })

  it('透传真实回合/工具定位，仍保留独立表情条目', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()
    stickerHandler()({ payload: payload({ placement: { turnId: 'turn-1', afterToolId: 'call-1' } }) })
    expect(mocks.chatHistory.value[0].parts[0].sticker.placement)
      .toEqual({ turnId: 'turn-1', afterToolId: 'call-1' })
    w.unmount()
  })

  it('sessionId 不匹配当前会话 → 不追加（不切会话落错消息）', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()

    stickerHandler()({ payload: payload({ sessionId: 'other-session' }) })

    expect(mocks.chatHistory.value).toHaveLength(0)
    w.unmount()
  })

  it('entryId 为 null（落库失败）→ 仍追加内存条目（临时 id）', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()

    stickerHandler()({ payload: payload({ entryId: null }) })

    expect(mocks.chatHistory.value).toHaveLength(1)
    expect(mocks.chatHistory.value[0].id).toMatch(/^sticker_\d+$/)
    w.unmount()
  })
})
