// ChatView 的 media://generated 接线（任务 3 回归锚）：事件载荷 → 当前 assistant 回合的
// media part。三条落点（live 回合 / 最后一条 assistant / 都没有时新建）与「空资产不动手」，
// 外加一条关键约束：注入必须换 parts 引用——MessageList 的分段缓存以 parts 引用为键，
// 原地 push 会让图永远渲染不出来。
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
import type { MediaGeneratedPayload } from '@/types/events'

const ASSET = { id: 'sha256:aaaa', kind: 'image' as const, mediaType: 'image/png', bytes: 2048, width: 1024, height: 768 }
const payload = (assets: unknown[]): MediaGeneratedPayload => ({ capability: 'text_to_image', assets } as MediaGeneratedPayload)

/** 取 ChatView 注册到 media://generated 上的处理函数 */
const mediaHandler = () => {
  const call = mockListen.mock.calls.find(c => c[0] === EVENT.MEDIA_GENERATED)
  return call?.[1] as (e: { payload: MediaGeneratedPayload }) => void
}

beforeEach(() => {
  mockListen.mockReset().mockImplementation(() => vi.fn())
  mocks.configGet.mockReset().mockResolvedValue(null)
  mocks.configSet.mockReset().mockResolvedValue(undefined)
  mocks.chatHistory.value = []
  mocks.liveEntryId.value = null
})

describe('ChatView media://generated 接线', () => {
  it('注册了 media://generated 监听器', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()
    expect(mediaHandler()).toBeTypeOf('function')
    w.unmount()
  })

  it('有 live 回合 → 追加到该回合，且换掉 parts 引用（分段缓存按引用键）', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()
    const live = { id: 'turn-1', role: 'assistant' as const, parts: [{ kind: 'text', text: '稍等' }], timestamp: 1 }
    const stale = { id: 'turn-0', role: 'assistant' as const, parts: [], timestamp: 1 }
    mocks.chatHistory.value = [stale, live]
    mocks.liveEntryId.value = 'turn-1'
    const before = live.parts

    mediaHandler()({ payload: payload([ASSET]) })

    expect(live.parts).not.toBe(before)
    expect(live.parts[1]).toEqual({ kind: 'media', media: { capability: 'text_to_image', assets: [ASSET] } })
    expect(stale.parts).toHaveLength(0)
    w.unmount()
  })

  it('无 live 回合 → 落到最后一条 assistant 消息', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()
    const user = { id: 'u1', role: 'user' as const, parts: [], timestamp: 1 }
    const last = { id: 'a2', role: 'assistant' as const, parts: [], timestamp: 1 }
    mocks.chatHistory.value = [user, { id: 'a1', role: 'assistant' as const, parts: [], timestamp: 1 }, last]

    mediaHandler()({ payload: payload([ASSET]) })

    expect(last.parts.map(p => p.kind)).toEqual(['media'])
    w.unmount()
  })

  it('一条 assistant 都没有 → 新建回合兜住，绝不把已落盘的图丢掉', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()
    mocks.chatHistory.value = [{ id: 'u1', role: 'user' as const, parts: [], timestamp: 1 }]

    mediaHandler()({ payload: payload([ASSET]) })

    const created = mocks.chatHistory.value[1]
    expect(created.role).toBe('assistant')
    expect(created.parts).toHaveLength(1)
    w.unmount()
  })

  it('空资产载荷 → 不改历史（畸形事件不该挤出空气泡）', async () => {
    const w = shallowMount(ChatView)
    await flushPromises()
    const a = { id: 'a1', role: 'assistant' as const, parts: [], timestamp: 1 }
    mocks.chatHistory.value = [a]

    mediaHandler()({ payload: payload([]) })
    expect(a.parts).toHaveLength(0)
    expect(mocks.chatHistory.value).toHaveLength(1)

    mediaHandler()({ payload: { capability: 'text_to_image' } as unknown as MediaGeneratedPayload })
    expect(mocks.chatHistory.value).toHaveLength(1)
    w.unmount()
  })

  it('卸载后释放监听器（unlisten 由登记器执行，不泄漏）', async () => {
    const unlisten = vi.fn()
    mockListen.mockImplementation(() => unlisten)
    const w = shallowMount(ChatView)
    await flushPromises()
    w.unmount()
    await flushPromises()
    expect(unlisten).toHaveBeenCalled()
  })
})
