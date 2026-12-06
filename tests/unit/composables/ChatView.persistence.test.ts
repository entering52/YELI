// L7 视图测试 — 存储失败不能删除会话 UI/元数据（限制 §五、§十一）。
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { shallowMount, flushPromises } from '@vue/test-utils'
import { ref } from 'vue'

const mocks = vi.hoisted(() => ({
  clearDB: vi.fn(), clearChat: vi.fn(), configGet: vi.fn(), configSet: vi.fn(), notify: vi.fn(),
}))
vi.mock('@/core/Database', () => ({ clearHistoryDB: mocks.clearDB }))
vi.mock('@/composables/useRustConfig', () => ({ useRustConfig: () => ({ get: mocks.configGet, set: mocks.configSet }) }))
vi.mock('@/composables/useConfirm', () => ({ useConfirm: () => ({ confirm: async () => true, notify: mocks.notify }) }))
vi.mock('@/composables/useForkSession', () => ({ useForkSession: () => ({ forkSession: vi.fn() }) }))
vi.mock('@/composables/useChat', () => ({ useChat: () => ({
  chatInputText: ref(''), chatHistory: ref([]), bubbleMessage: ref(''), isSending: ref(false), liveEntryId: ref(null),
  agentMode: ref('minimal'), setAgentMode: vi.fn(), cancelChat: vi.fn(), sendMessage: vi.fn(),
  clearChatHistory: mocks.clearChat, loadChatHistory: vi.fn(), initSessionListener: vi.fn(), destroySessionListener: vi.fn(),
  loadSkills: vi.fn(), loadMcpConfigs: vi.fn(), clearBubbleMessage: vi.fn(), pollClaimedTurns: vi.fn(),
}) }))
vi.mock('@/composables/useTTS', () => ({ useTTS: () => ({ stopTTS: vi.fn(), isPlayingTTS: ref(false), loadTtsConfig: vi.fn() }) }))
vi.mock('@/composables/useAgentProgress', () => ({ useAgentProgress: () => ({
  step: ref(null), tool: ref(null), stepPercent: ref(0), init: async () => {}, destroy: vi.fn(),
}) }))
vi.mock('@/composables/useDrag', () => ({ useDrag: () => ({ startDrag: vi.fn() }) }))
import ChatView from '@/views/ChatView.vue'

beforeEach(() => {
  vi.clearAllMocks()
  mocks.configGet.mockImplementation(async (key: string) => {
    if (key === 'chat.sessions') return [
      { id: 'A', title: 'Keep A', updatedAt: 2, type: 'local' },
      { id: 'B', title: 'Keep B', updatedAt: 1, type: 'local' },
    ]
    if (key === 'session.activeId') return 'A'
    return null
  })
  mocks.configSet.mockResolvedValue(undefined)
  mocks.clearDB.mockResolvedValue(undefined)
  mocks.clearChat.mockResolvedValue(true)
})

describe('ChatView persistence gates', () => {
  it('retains sessions and does not save metadata when DELETE fails', async () => {
    const wrapper = shallowMount(ChatView); await flushPromises()
    mocks.clearDB.mockRejectedValueOnce(new Error('locked'))
    wrapper.findComponent({ name: 'SessionSidebar' }).vm.$emit('delete-session', 'A')
    await flushPromises()
    expect(mocks.clearDB).toHaveBeenCalledWith('A')
    expect(wrapper.findComponent({ name: 'SessionSidebar' }).props('sessions')).toHaveLength(2)
    expect(mocks.configSet).not.toHaveBeenCalled()
    expect(mocks.notify).toHaveBeenCalledWith(expect.objectContaining({ title: '删除失败' }))
    wrapper.unmount()
  })

  it('does not reset the title or save metadata when clear fails', async () => {
    const wrapper = shallowMount(ChatView); await flushPromises()
    mocks.clearChat.mockResolvedValueOnce(false)
    await wrapper.get('[aria-label="清空当前对话记忆"]').trigger('click'); await flushPromises()
    expect(wrapper.get('.header-title').text()).toBe('Keep A')
    expect(mocks.configSet).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('removes session metadata only after DELETE resolves', async () => {
    const wrapper = shallowMount(ChatView); await flushPromises()
    let resolve!: () => void
    mocks.clearDB.mockReturnValueOnce(new Promise<void>(r => { resolve = r }))
    wrapper.findComponent({ name: 'SessionSidebar' }).vm.$emit('delete-session', 'B'); await flushPromises()
    expect(mocks.configSet).not.toHaveBeenCalled()
    expect(wrapper.findComponent({ name: 'SessionSidebar' }).props('sessions')).toHaveLength(2)
    resolve(); await flushPromises()
    expect(wrapper.findComponent({ name: 'SessionSidebar' }).props('sessions')).toHaveLength(1)
    expect(mocks.configSet).toHaveBeenCalledWith('chat.sessions', expect.arrayContaining([expect.objectContaining({ id: 'A' })]))
    wrapper.unmount()
  })
})
