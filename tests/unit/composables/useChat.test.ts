import { describe, it, expect, beforeEach, vi, afterEach } from 'vitest'
import { mockStore, mockLoad } from '../../mocks/tauri-store'
import { mockEmit, mockListen } from '../../mocks/tauri-event'
import { mockInvoke, mockAddLog } from '../../mocks/tauri-core'
import { readFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const { mockSmartFilter, mockBuildPrompt, mockSpeakSentence, mockGetProviders, mockGetWorkspacePath, mockGetMcpConfigs, mockSetMcpConfigs, mockRcSet, mockRcGet } = vi.hoisted(() => ({
  mockSmartFilter: vi.fn(() => []),
  mockBuildPrompt: vi.fn(() => ''),
  mockSpeakSentence: vi.fn(),
  mockGetProviders: vi.fn(),
  mockGetWorkspacePath: vi.fn(),
  mockGetMcpConfigs: vi.fn(),
  mockSetMcpConfigs: vi.fn(),
  mockRcSet: vi.fn(),
  mockRcGet: vi.fn(),
}))

vi.mock('vue', async () => {
  const vue = await vi.importActual<any>('vue')
  return {
    ...vue,
    onMounted: vi.fn((cb: () => void) => cb()),
    onUnmounted: vi.fn(),
  }
})

vi.mock('@/composables/useConsole', () => ({
  useConsole: () => ({
    addLog: mockAddLog,
    logs: { value: [] },
    clearLogs: vi.fn(),
    initConsoleListener: vi.fn(),
    hijackNativeConsole: vi.fn(),
  }),
}))

vi.mock('@/composables/useTTS', () => ({
  useTTS: () => ({
    isPlayingTTS: { value: false },
    isTtsEnabled: { value: false },
    ttsList: { value: [] },
    activeTtsId: { value: '' },
    loadTtsConfig: vi.fn(),
    saveTtsConfig: vi.fn(),
    stopTTS: vi.fn(),
    speakSentence: mockSpeakSentence,
    stopTextLipsync: vi.fn(),
  }),
}))

vi.mock('@/core/SkillManager', () => ({
  smartFilterSkills: mockSmartFilter,
  buildSkillPrompt: mockBuildPrompt,
  // useChatConfig 以值方式引用配置键常量（Vitest 对未定义导出会抛错，
  // 且该抛错会被 saveSkills 的 try/catch 静默吞掉 → rc.set 零调用的假失败）
  SKILLS_LIST_KEY: 'skills.list',
  SKILLS_FILES_KEY: 'skills.files',
  SKILL_DIRS_KEY: 'skills.dirs',
}))

vi.mock('@/composables/useChatTool', () => ({
  useChatTool: () => ({
    handleDelegateRequest: vi.fn(),
  }),
}))

vi.mock('@/core/persona/delegationBridge', () => ({
  getDelegationTools: vi.fn(async () => []),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({
    get: mockRcGet,
    set: mockRcSet,
    getWorkspacePath: mockGetWorkspacePath,
    setWorkspacePath: vi.fn(),
    getProviders: mockGetProviders,
    setProviders: vi.fn(),
    getMcpConfigs: mockGetMcpConfigs,
    setMcpConfigs: mockSetMcpConfigs,
  }),
}))

import { useChat } from '@/composables/useChat'

describe('useChat', () => {
  // 真实环境 useChatStream 与 claimed 都监听 agent://stream——mock 广播给所有 listener
  let streamCallbacks: ((event: any) => void)[] = []
  let turnAvailableHandler: ((event: any) => void) | null = null

  beforeEach(async () => {
    mockStore.get.mockReset()
    mockStore.set.mockReset()
    mockStore.save.mockReset()
    mockLoad.mockReset()
    mockEmit.mockReset()
    mockInvoke.mockReset()
    mockAddLog.mockReset()
    mockSmartFilter.mockReset()
    mockBuildPrompt.mockReset()
    mockSpeakSentence.mockReset()
    mockSpeakSentence.mockResolvedValue(undefined)
    mockGetProviders.mockReset()
    mockGetWorkspacePath.mockReset()
    mockGetMcpConfigs.mockReset()
    mockSetMcpConfigs.mockReset()
    mockRcSet.mockReset()
    mockRcGet.mockReset()
    // Default: return Promise.resolve(undefined) so .catch() chains work
    mockRcGet.mockImplementation(() => Promise.resolve(undefined))
    mockGetProviders.mockResolvedValue([])
    mockGetWorkspacePath.mockResolvedValue('')
    mockGetMcpConfigs.mockResolvedValue([])
    mockLoad.mockResolvedValue(mockStore)
    mockEmit.mockResolvedValue(undefined)

    mockListen.mockReset()
    streamCallbacks = []
    turnAvailableHandler = null
    mockListen.mockImplementation((event: string, cb: (event: any) => void) => {
      if (event === 'agent://stream') streamCallbacks.push(cb)
      if (event === 'turn://available') turnAvailableHandler = cb
      return Promise.resolve(() => {})
    })

    // rAF 合帧交付（2026-08-24 useClaimedTurn 批处理恢复）：mock 以 setTimeout(0)
    // 异步执行回调（模拟下一帧），测试侧用 vi.waitFor 等帧——不再吞回调
    vi.spyOn(window, 'requestAnimationFrame').mockImplementation((cb: FrameRequestCallback) => {
      setTimeout(() => cb(performance.now()), 0)
      return 1
    })
    vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => {})

    mockStore.get.mockImplementation((key: string) => {
      if (key === 'yeli_active_ai') return 'test-ai'
      if (key === 'session.activeId') return 'my-session'
      return undefined
    })
    mockRcGet.mockImplementation((key: string) => {
      if (key === 'session.activeId') return Promise.resolve('my-session')
      return Promise.resolve(undefined)
    })
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  // 阶段三 Commit 1：聊天记录读写不再经 plugin-sql，而是 rpc_handler 的 `chatHistory*` 命令。
  // 下面两个帮手只接管对应命令，其它命令照旧返回 undefined（与 mockReset 后的默认一致）。
  type RpcArgs = { cmd?: { type?: string } }
  const mockChatInsert = (impl: () => Promise<unknown>) =>
    mockInvoke.mockImplementation((name: string, args?: RpcArgs) =>
      name === 'rpc_handler' && args?.cmd?.type === 'chatHistoryInsert' ? impl() : Promise.resolve(undefined))
  const mockChatFetch = (rows: unknown[]) =>
    mockInvoke.mockImplementation((name: string, args?: RpcArgs) =>
      Promise.resolve(name === 'rpc_handler' && args?.cmd?.type === 'chatHistoryFetch' ? rows : undefined))

  // B1: 走真实 runTurn 发消息（内部 setActiveRequestId），从 mockInvoke 捕获的
  // startChatStream 请求里取回刚生成的 request_id，构造匹配的事件 payload。
  async function startTurnAndGetRid(chat: any, text = '你好'): Promise<string> {
    for (let i = 0; i < 20; i++) {
      chat.chatInputText.value = text
      await chat.sendMessage('text')
      await new Promise(r => setTimeout(r, 0))
      const calls = mockInvoke.mock.calls as unknown as [string, { cmd: { type: string; request?: { request_id?: string } } }][]
      for (let j = calls.length - 1; j >= 0; j--) {
        const [cmd, args] = calls[j]
        if (cmd === 'rpc_handler' && args?.cmd?.type === 'startChatStream' && args.cmd.request?.request_id) {
          return args.cmd.request.request_id
        }
      }
    }
    throw new Error('no startChatStream invoke with request_id found')
  }

  // B1: 在 useChat() 之前注入 AI 配置（beforeEach 默认为空 → no-AI 测试不受影响）
  async function mountChatWithAi(): Promise<{ chat: any; rid: string }> {
    mockRcGet.mockImplementation((key: string) =>
      Promise.resolve(key === 'providers.activeId' ? 'test-ai' : undefined)
    )
    mockGetProviders.mockResolvedValue([
      { id: 'test-ai', name: 'Test AI', baseUrl: 'http://localhost', modelName: 'test', apiKey: 'test' },
    ])
    const chat = useChat()
    await new Promise(r => setTimeout(r, 0))
    const rid = await startTurnAndGetRid(chat)
    return { chat, rid }
  }

  // B4 收口后用户回合走引擎 = claimed 路径：模拟 turn://available → claim_turn 认领 live
  //（claim_turn/turn_poll 是独立 Tauri command，不走 rpc_handler）
  async function startEngineTurn(rid: string) {
    expect(turnAvailableHandler).not.toBeNull()
    mockInvoke.mockImplementation((cmd: string, args: any) => {
      if (cmd === 'claim_turn') return Promise.resolve({ accepted: true, mode: 'live', partialText: '' })
      if (cmd === 'turn_poll') return Promise.resolve([])
      return Promise.resolve('task-1')
    })
    turnAvailableHandler!({ payload: { turnId: rid, sessionId: 'default', source: 'user_message', context: null, createdAt: 1 } })
    await new Promise(r => setTimeout(r, 0))
  }

  it('initial state', () => {
    const chat = useChat()
    expect(chat.isChatInputOpen.value).toBe(false)
    expect(chat.isSpeaking.value).toBe(false)
    expect(chat.chatInputText.value).toBe('')
    expect(chat.bubbleMessage.value).toBe('')
    expect(chat.currentEmotion.value).toBe('normal')
    expect(chat.chatHistory.value).toEqual([])
    expect(chat.mcpConfigs.value).toEqual([])
    expect(chat.agentSkills.value).toEqual([])
  })

  it('triggerSpeechBubble sets message and isSpeaking', async () => {
    const chat = useChat()
    chat.triggerSpeechBubble('hello')
    expect(chat.isSpeaking.value).toBe(true)
    expect(chat.bubbleMessage.value).toBe('hello')
  })

  it('triggerSpeechBubble auto-clears isSpeaking after duration', async () => {
    const chat = useChat()
    chat.triggerSpeechBubble('hi', 10)
    expect(chat.isSpeaking.value).toBe(true)
    await new Promise(r => setTimeout(r, 20))
    expect(chat.isSpeaking.value).toBe(false)
  })

  it('sendMessage returns early for empty text', async () => {
    const chat = useChat()
    await chat.sendMessage('text')
    expect(chat.bubbleMessage.value).toBe('')
  })

  it('sendMessage with /clear clears history', async () => {
    mockRcGet.mockImplementation((key: string) =>
      Promise.resolve(key === 'providers.activeId' ? 'test-ai' : undefined)
    )
    const chat = useChat()
    await new Promise(r => setTimeout(r, 0))
    chat.chatInputText.value = '/clear'
    await chat.sendMessage('text')
    expect(chat.chatInputText.value).toBe('')
    expect(chat.chatHistory.value).toEqual([])
  })

  // 批 261 P0：命令只能由本窗输入框显式输入触发。
  // 下面两条对「不得清历史」的判定不靠内部状态，而靠**可观测的替代路径**：
  // 未被当作命令 ⇒ 走 runTurn ⇒ 无引擎配置时冒泡报错，且输入框保留原文。
  // 若哪天有人把 source 判断去掉，这两条会变成「输入框被清空 + 无报错」而红。
  it('语音来源（voice）不得触发 /clear —— ASR 有损，自动语音模式下用户未逐条决策', async () => {
    const chat = useChat()
    await new Promise(r => setTimeout(r, 0))
    chat.chatInputText.value = '/clear'
    await chat.sendMessage('voice')
    await new Promise(resolve => setTimeout(resolve, 0))
    expect(chat.bubbleMessage.value).toBe('还没有配置 AI 引擎哦，去设置里添加一个吧？')
    expect(chat.chatInputText.value).toBe('/clear')
  })

  it('跨窗转发来源（forwarded）不得触发 /clear —— 清的是本窗会话', async () => {
    const chat = useChat()
    await new Promise(r => setTimeout(r, 0))
    chat.chatInputText.value = '/clear'
    await chat.sendMessage('forwarded')
    await new Promise(resolve => setTimeout(resolve, 0))
    expect(chat.bubbleMessage.value).toBe('还没有配置 AI 引擎哦，去设置里添加一个吧？')
    expect(chat.chatInputText.value).toBe('/clear')
  })

  it('「清除记忆」不再是命令 —— 它是会被误当成"想讨论这件事"的日常中文短语', async () => {
    const chat = useChat()
    await new Promise(r => setTimeout(r, 0))
    chat.chatInputText.value = '清除记忆'
    await chat.sendMessage('text')
    await new Promise(resolve => setTimeout(resolve, 0))
    expect(chat.bubbleMessage.value).toBe('还没有配置 AI 引擎哦，去设置里添加一个吧？')
    expect(chat.chatInputText.value).toBe('清除记忆')
  })

  it('sendMessage with no AI config shows error', async () => {    const chat = useChat()
    await new Promise(r => setTimeout(r, 0))
    chat.chatInputText.value = 'hello'
    await chat.sendMessage('text')
    await new Promise(resolve => setTimeout(resolve, 0))
    expect(chat.bubbleMessage.value).toBe('还没有配置 AI 引擎哦，去设置里添加一个吧？')
  })

  it('does not start a turn or lose retry input when the user insert fails', async () => {
    mockRcGet.mockImplementation((key: string) => Promise.resolve(key === 'providers.activeId' ? 'test-ai' : undefined))
    mockGetProviders.mockResolvedValue([{ id: 'test-ai', name: 'Test AI', baseUrl: 'http://localhost', modelName: 'test', apiKey: 'test' }])
    const chat = useChat(); await new Promise(r => setTimeout(r, 0))
    mockChatInsert(() => Promise.reject(new Error('disk full')))
    chat.chatInputText.value = 'retry me'
    await chat.sendMessage('text')
    expect(mockInvoke.mock.calls.some(c => c[1]?.cmd?.type === 'startChatStream')).toBe(false)
    expect(chat.isSending.value).toBe(false)
    expect(chat.chatInputText.value).toBe('retry me')
    expect(chat.chatHistory.value).toEqual([])
    expect(chat.bubbleMessage.value).toContain('保存失败')
  })

  // 日志中心（ConsoleView）里那句也必须是**后端给的话**。后端这些命令的失败形状是
  // `ErrorPayload`（`Result<_, ErrorPayload>` ⇒ `invoke` reject 出普通对象，不是 Error），
  // 而 `catch` 里写 `String(e)` 恰好得到 `[object Object]` —— 第一百一十八批量出的 77 处之一。
  // 断言取"该 tag 的全部日志行"整体相等：没有调用就是 `[]`，不会因为"没采到"而假绿。
  it('logs the backend message, not [object Object], when the insert fails with an ErrorPayload', async () => {
    mockRcGet.mockImplementation((key: string) => Promise.resolve(key === 'providers.activeId' ? 'test-ai' : undefined))
    mockGetProviders.mockResolvedValue([{ id: 'test-ai', name: 'Test AI', baseUrl: 'http://localhost', modelName: 'test', apiKey: 'test' }])
    const chat = useChat(); await new Promise(r => setTimeout(r, 0))
    mockChatInsert(() => Promise.reject({ code: 'DB_ERROR', message: '数据盘写入失败：磁盘已满', retryable: false }))
    chat.chatInputText.value = 'payload me'
    await chat.sendMessage('text')
    const lines = mockAddLog.mock.calls.filter(c => c[1] === 'Chat_Save').map(c => c[2])
    expect(lines).toEqual(['数据盘写入失败：磁盘已满'])
  })

  it('does not clear a newer draft when the pending insert fails', async () => {
    mockRcGet.mockImplementation((key: string) => Promise.resolve(key === 'providers.activeId' ? 'test-ai' : undefined))
    mockGetProviders.mockResolvedValue([{ id: 'test-ai', name: 'Test AI', baseUrl: 'http://localhost', modelName: 'test', apiKey: 'test' }])
    const chat = useChat(); await new Promise(r => setTimeout(r, 0))
    let reject!: (reason: Error) => void
    mockChatInsert(() => new Promise((_resolve, rej) => { reject = rej }))
    chat.chatInputText.value = 'old draft'; const send = chat.sendMessage('text')
    await vi.waitFor(() => expect(reject).toBeDefined())
    chat.chatInputText.value = 'new draft'; reject(new Error('locked')); await send
    expect(chat.chatInputText.value).toBe('new draft')
    expect(chat.isSending.value).toBe(false)
  })

  it('does not start or render the old turn when cancelled during INSERT', async () => {
    mockRcGet.mockImplementation((key: string) => Promise.resolve(key === 'providers.activeId' ? 'test-ai' : undefined))
    mockGetProviders.mockResolvedValue([{ id: 'test-ai', name: 'Test AI', baseUrl: 'http://localhost', modelName: 'test', apiKey: 'test' }])
    const chat = useChat(); await new Promise(r => setTimeout(r, 0))
    let resolve!: (value: number) => void
    mockChatInsert(() => new Promise<number>(r => { resolve = r }))
    chat.chatInputText.value = 'old'; const send = chat.sendMessage('text')
    await vi.waitFor(() => expect(resolve).toBeDefined())
    await chat.cancelChat(); chat.pollClaimedTurns('new-session')
    resolve(7); await send
    expect(chat.chatHistory.value).toEqual([])
    expect(mockInvoke.mock.calls.some(c => c[1]?.cmd?.type === 'startChatStream')).toBe(false)
  })

  it('saveMcpConfigs persists via ConfigStore', async () => {
    mockSetMcpConfigs.mockResolvedValue(undefined)
    const chat = useChat()
    chat.mcpConfigs.value = [{ name: 'my-tool' }]
    await chat.saveMcpConfigs()
    expect(mockSetMcpConfigs).toHaveBeenCalledWith([{ name: 'my-tool' }])
  })

  it('saveSkills persists via ConfigStore', async () => {
    mockRcSet.mockResolvedValue(undefined)
    const chat = useChat()
    chat.agentSkills.value = [{ name: 'my-skill' }]
    await chat.saveSkills()
    expect(mockRcSet).toHaveBeenCalledWith('skills.list', [{ name: 'my-skill' }])
  })

  it('loadChatHistory reads from Database', async () => {
    mockStore.get.mockResolvedValue('my-session')
    mockChatFetch([
      { id: 1, role: 'user', content: 'hello', created_at: '2026-08-15 00:00:00' },
    ])
    const chat = useChat()
    await new Promise(resolve => setTimeout(resolve, 0))
    await chat.loadChatHistory()
    expect(chat.chatHistory.value.length).toBe(1)
    // 旧数据（无 parts 列）→ 整段文本转 text part
    expect(chat.chatHistory.value[0].parts[0].kind).toBe('text')
    expect((chat.chatHistory.value[0].parts[0] as { text: string }).text).toBe('hello')
  })

  it('clearChatHistory stops TTS, clears DB, resets state, emits', async () => {
    mockStore.get.mockResolvedValue('my-session')
    const chat = useChat()
    await new Promise(resolve => setTimeout(resolve, 0))
    chat.chatHistory.value = [{ role: 'user', content: 'old' }] as any
    expect(chat.chatHistory.value.length).toBe(1)
    await chat.clearChatHistory()
    expect(chat.chatHistory.value).toEqual([])
    expect(chat.bubbleMessage.value).toBeTruthy()
    expect(chat.isSpeaking.value).toBe(true)
    expect(mockEmit).toHaveBeenCalledWith('memory://history-updated')
  })

  describe('yeli-stream event handler（引擎回合 = claimed 实时渲染通道）', () => {
    // B4 收口后用户回合走 SessionLoop 引擎：流事件由 claimed 直接映射 parts 进
    // chatHistory（创建即渲染，onLiveText 按 rAF 合帧交付——数据同步累积，
    // 快照每帧最多一次）。lastEntry = claimed 建的回合 entry。
    const fire = (payload: any) => { for (const cb of streamCallbacks) cb({ payload }) }
    const lastEntry = (chat: any) => chat.chatHistory.value[chat.chatHistory.value.length - 1]
    const lastText = (chat: any) => {
      const parts: any[] = lastEntry(chat).parts
      const t = parts.filter((p: any) => p.kind === 'text').map((p: any) => p.text).join('')
      return t
    }

    it('TextDelta 创建即渲染（claimed 通道，rAF 合帧交付）', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      expect(streamCallbacks.length).toBeGreaterThan(0)

      // 认领完成（空 partial 不建 entry）；首个 delta 才创建回合 entry（id=turnId）
      expect(lastEntry(chat).id).not.toBe(rid)

      fire({ type: 'TextDelta', content: 'Hello', request_id: rid })
      await vi.waitFor(() => expect(lastEntry(chat).id).toBe(rid))
      await vi.waitFor(() => expect(lastText(chat)).toBe('Hello'))

      fire({ type: 'TextDelta', content: ' world', request_id: rid })
      await vi.waitFor(() => expect(lastText(chat)).toBe('Hello world'))
    })

    it('渲染层注入的 media part 不被后续流式换壳抹掉（快照按 id 补回，且不重复）', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      fire({ type: 'TextDelta', content: '图好了', request_id: rid })
      await vi.waitFor(() => expect(lastEntry(chat).id).toBe(rid))

      const entry = lastEntry(chat)
      const media = {
        kind: 'media',
        media: {
          capability: 'text_to_image',
          assets: [{ id: 'sha256:aa', kind: 'image', mediaType: 'image/png', bytes: 1 }],
        },
      }
      entry.parts = [...entry.parts, media]
      const before = entry.parts

      fire({ type: 'TextDelta', content: ' 还要改吗', request_id: rid })
      await vi.waitFor(() => expect(lastText(chat)).toBe('图好了 还要改吗'))
      // 确实换了壳（否则这条测试什么都没守住）；换壳后 media 仍在且只有一份
      expect(entry.parts).not.toBe(before)
      expect(entry.parts.filter((p: any) => p.kind === 'media')).toHaveLength(1)
    })

    it('Emotion sets currentEmotion', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      fire({ type: 'Emotion', emotion: 'happy', request_id: rid })
      expect(chat.currentEmotion.value).toBe('happy')

      fire({ type: 'Emotion', emotion: 'sad', request_id: rid })
      expect(chat.currentEmotion.value).toBe('sad')
    })

    it('ToolCall 创建即渲染 tool part（running spinner 立即可见）', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      fire({ type: 'TextDelta', content: '我来查', request_id: rid })
      fire({ type: 'ToolCall', tool_call_id: 'call_1', name: 'search_web', args: '{"q":"x"}', request_id: rid })

      await vi.waitFor(() => {
        const entry = lastEntry(chat)
        expect(entry.parts.map((p: any) => p.kind)).toEqual(['text', 'tool'])
      })
      const entry = lastEntry(chat)
      expect(entry.parts[1].tool).toMatchObject({ id: 'call_1', name: 'search_web', status: 'running' })
      expect(chat.bubbleMessage.value).toContain('search_web')

      // ToolResult 原地更新 tool part 状态（同样立即渲染）
      fire({ type: 'ToolResult', tool_call_id: 'call_1', name: 'search_web', result_value: '找到 2 条', request_id: rid })
      await vi.waitFor(() => expect(entry.parts[1].tool.status).toBe('done'))
      expect(entry.parts[1].tool.detail).toBe('找到 2 条')
    })

    it('ReasoningDelta → reasoning part（思考进消息，创建即渲染）', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      fire({ type: 'ReasoningStart', request_id: rid })
      fire({ type: 'ReasoningDelta', content: '让我想想：', request_id: rid })
      fire({ type: 'ReasoningDelta', content: '应该先读文件', request_id: rid })
      fire({ type: 'TextDelta', content: '好的', request_id: rid })

      await vi.waitFor(() => {
        const entry = lastEntry(chat)
        expect(entry.parts.map((p: any) => p.kind)).toEqual(['reasoning', 'text'])
      })
      const entry = lastEntry(chat)
      expect(entry.parts[0].text).toBe('让我想想：应该先读文件')
    })

    it('Usage logs token info', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      fire({ type: 'Usage', input_tokens: 150, output_tokens: 42, request_id: rid })
      expect(mockAddLog).toHaveBeenCalledWith('info', 'Token_Usage', expect.stringContaining('150'))
      expect(mockAddLog).toHaveBeenCalledWith('info', 'Token_Usage', expect.stringContaining('42'))
    })

    it('Error sets sad emotion and speech bubble, keeps partial text', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      fire({ type: 'TextDelta', content: '部分文本', request_id: rid })
      fire({ type: 'Error', message: 'connection lost', request_id: rid })
      // 2026-09-20 修正：错误态情绪此前写作 'shame'——不在 Rust VALID_EMOTIONS、
      // 也不在前端 canonical 词表（src/live2d/emotion.ts）→ 归一化为 null，表情通道
      // 永不生效。改取语义最接近的 canonical 'sad'。
      expect(chat.currentEmotion.value).toBe('sad')
      expect(chat.isSpeaking.value).toBe(true)
      expect(chat.bubbleMessage.value).toContain('断网')
      // 部分文本保留在历史（claimed entry 已渲染，finalize 后仍在）
      expect(lastText(chat)).toBe('部分文本')
      expect(chat.liveEntryId.value).toBeNull()
    })

    it('Finish triggers speakSentence with content（用户回合 isSilent=false）', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      // Use content > 20 chars to pass the TTS length gate
      fire({ type: 'TextDelta', content: 'Hello world, this is a longer message.', request_id: rid })
      fire({ type: 'Finish', request_id: rid })

      expect(mockSpeakSentence).toHaveBeenCalledWith('Hello world, this is a longer message.', expect.any(String))
    })

    it('Finish logs Chat_Response_Body once per turn in DEV (response-side full body, symmetric to Chat_Request_Body)', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      // 完整回复经 onCompletedText（claimed finalizeTurn）落盘
      fire({ type: 'TextDelta', content: '你好，这是一条用于验证的回复。', request_id: rid })
      fire({ type: 'Finish', request_id: rid })

      // 响应侧全量体：Chat_Response_Body 应出现且含 turnId
      await vi.waitFor(() => {
        const calls = mockAddLog.mock.calls.filter(c => c[1] === 'Chat_Response_Body')
        expect(calls.length).toBeGreaterThan(0)
      })
      const bodyCall = mockAddLog.mock.calls.find(c => c[1] === 'Chat_Response_Body')!
      expect(bodyCall[2]).toContain(rid)
      // 去重：同一回合只一条
      const count = mockAddLog.mock.calls.filter(c => c[1] === 'Chat_Response_Body').length
      expect(count).toBe(1)
      // 对称摘要级 Chat_Response 也应出现（finish_reason + 回复长度）
      const summaryCall = mockAddLog.mock.calls.find(c => c[1] === 'Chat_Response')
      expect(summaryCall).toBeTruthy()
      expect(summaryCall![2]).toContain('finish_reason')
    })

    it('Finish settles live entry（落库已移回 Rust 侧，前端不再写 DB）', async () => {
      const { chat, rid } = await mountChatWithAi()
      await startEngineTurn(rid)
      fire({ type: 'TextDelta', content: '让我查一下资料然后回答', request_id: rid })
      fire({ type: 'ToolCall', tool_call_id: 'c1', name: 'websearch', args: '{}', request_id: rid })
      fire({ type: 'ToolResult', tool_call_id: 'c1', name: 'websearch', result_value: '结果', request_id: rid })
      fire({ type: 'Finish', request_id: rid })
      await new Promise(r => setTimeout(r, 0))

      // 回合收尾：claimedLiveId 释放，entry 留在历史（parts 完整）
      expect(chat.liveEntryId.value).toBeNull()
      const entry = lastEntry(chat)
      expect(entry.parts.map((p: any) => p.kind)).toEqual(['text', 'tool'])
      expect(entry.parts[1].tool.status).toBe('done')
      // 架构修正（R3.1.3）：assistant 落库由 Rust turn_executor 负责，前端不再
      // 调用 insertMessage('assistant')——只保留用户消息落库（runTurn）。
      // 落库现在是 rpc_handler 的 chatHistoryInsert 命令，按它的 role 字段判。
      const assistantInserts = mockInvoke.mock.calls.filter(
        (c: unknown[]) => c[0] === 'rpc_handler'
          && (c[1] as RpcArgs | undefined)?.cmd?.type === 'chatHistoryInsert'
          && (c[1] as { cmd: { role?: string } }).cmd.role === 'assistant'
      )
      expect(assistantInserts).toHaveLength(0)
    })
  })

  describe('cancelChat', () => {
    it('cancels active stream via invoke', async () => {
      mockRcGet.mockImplementation((key: string) =>
        Promise.resolve(key === 'providers.activeId' ? 'test-ai' : undefined)
      )
      mockGetProviders.mockResolvedValue([{ id: 'test-ai', name: 'Test AI', baseUrl: 'http://localhost', modelName: 'test', apiKey: 'test' }])
      mockGetWorkspacePath.mockResolvedValue('/tmp/workspace')

      const chat = useChat()
      await new Promise(r => setTimeout(r, 0))

      mockInvoke.mockResolvedValue('task-123')
      chat.chatInputText.value = 'hello'
      await chat.sendMessage('text')
      await new Promise(r => setTimeout(r, 0))

      await chat.cancelChat()
      expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'cancelChatStream', taskId: 'task-123' } })
    })
  })
})

// ─────────────────────────────────────────────────────────────────────────────
// 批 261 P0 · 真实半径守卫（视图层不得吞掉来源）
// 上面的用例直接测 useChat，**绕过了视图层的薄包装**。本批第一次修复正是栽在这里：
// ChatView 的包装零参，把 'voice' 吞掉 ⇒ 核心收到默认 'text' ⇒ P0 语义没生效，
// 而单测全绿（坑②「断言写在替身上」的"多一层包装"变体；`vue-tsc` TS2554 才暴露）。
// 这组断言扫**真实接线**：来源必须一路透传到核心，且不许留下无参调用（fail-open）。
describe('批 261 P0 · 真实半径守卫（视图层不得吞掉来源）', () => {
  // 确定性解析（不依赖 cwd，也不依赖 `new URL` 的环境差异）。
  // 实测（vitest + jsdom）：`import.meta.url` 是正常 `file:///D:/…`、`__dirname` 也是正常字符串，
  // **但** `new URL('../../../src/…', import.meta.url).href` 会被解析成
  // `http://localhost:3000/@fs/…/src/…`（Vite dev-server origin，`/@fs/` 是 Vite 的前缀）——
  // 非 `file:` 协议，fs 拿不到目标文件。⚠️ 原始失败报的是 `ENOENT …/undefined` 这个**不同形状**，
  // 我未能逐字复现（推测与该 URL 对象再进 fs 的转换有关），此处**不作因果断言**；结论只用可复现的那半：
  // 「`new URL(rel, import.meta.url)` 在本环境不产出 `file:` URL」。
  const SRC = resolve(dirname(fileURLToPath(import.meta.url)), '../../../src')
  const read = (p: string) => readFileSync(resolve(SRC, p), 'utf8')

  it('chat-room：语音回调传 voice，且薄包装把 source 透传给 coreSendMessage', () => {
    const src = read('views/ChatView.vue')
    expect(src).toContain("await sendMessage('voice')")
    expect(src).toMatch(/coreSendMessage\(source\)/)
  })

  it('hub：语音传 voice、deskpet 转发传 forwarded（2026-12-10 转发抽到 useDeskPetRelay，hub 只组装）', () => {
    const src = read('views/HubView.vue')
    expect(src).toContain("await sendMessage('voice')")
    expect(src).toMatch(/useDeskPetRelay\(chat,/)
    expect(read('composables/useDeskPetRelay.ts')).toContain("sendMessage('forwarded')")
  })

  it('deskpet：自动语音回调传 voice', () => {
    expect(read('views/deskpet/DeskPetView.vue')).toContain("sendMessage('voice')")
  })

  it('三窗都不许留下无参 sendMessage()（默认值 = fail-open，漏传即静默获得命令权限）', () => {
    for (const p of ['views/ChatView.vue', 'views/HubView.vue', 'views/deskpet/DeskPetView.vue', 'composables/useDeskPetRelay.ts']) {
      expect(read(p)).not.toMatch(/\bsendMessage\(\s*\)/)
    }
  })
})