// MessageList 渲染输出验证：parts 消息模型的 DOM 输出——
// text 气泡 / 工具气泡 / reasoning 折叠块按序交错、raw 流式模式、思考占位、空状态、
// 聊天显示配置（chat.showToolTrace / chat.thinkingDisplay 三态）。
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import MessageList from '@/views/chat/MessageList.vue'
import MessageBubble from '@/views/chat/MessageBubble.vue'
import ToolBubble from '@/views/chat/ToolBubble.vue'
import MediaParts from '@/views/chat/MediaParts.vue'
import type { ChatEntry, ChatPart } from '@/core/chatFlow'

const { mockRcGet, mockReadThinkingDisplay } = vi.hoisted(() => ({
  mockRcGet: vi.fn().mockResolvedValue(null),
  mockReadThinkingDisplay: vi.fn().mockResolvedValue('expanded'),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: mockRcGet }),
  readThinkingDisplay: mockReadThinkingDisplay,
}))

// 媒体资产 URL 解析走真实 useImageRefs 会打 RPC（tests/mocks 里 invoke 无实现），
// 这里给一层固定映射：sha256:dead* 判为失效引用，其余给出可断言的 URL
vi.mock('@/composables/useImageRefs', () => ({
  useImageRefUrl: (id: string) => (id.startsWith('sha256:dead') ? null : `asset://media/${id.slice(7, 15)}`),
  rememberImageRef: vi.fn(),
}))

const textPart = (text: string): ChatPart => ({ kind: 'text', text })
const toolPart = (over: Record<string, unknown> = {}): ChatPart => ({
  kind: 'tool',
  tool: { id: 't1', name: 'grep', argsBrief: '{}', status: 'done', detail: '2 处', ...over },
})
const mediaPart = (count = 1): ChatPart => ({
  kind: 'media',
  media: {
    capability: 'text_to_image',
    assets: Array.from({ length: count }, (_, i) => ({
      id: `sha256:${i}${'a'.repeat(63)}`,
      kind: 'image' as const,
      mediaType: 'image/png',
      bytes: 4096,
      width: 1024,
      height: 768,
    })),
  },
})

const entry = (over: Partial<ChatEntry> = {}): ChatEntry => ({
  id: 'e1',
  role: 'assistant',
  parts: [],
  timestamp: 1,
  ...over,
})

const mountList = (messages: ChatEntry[], extra: Record<string, unknown> = {}) =>
  mount(MessageList, {
    props: { messages, isThinking: false, copiedId: null, ...extra },
  })

beforeEach(() => {
  mockRcGet.mockReset().mockResolvedValue(null)
  mockReadThinkingDisplay.mockReset().mockResolvedValue('expanded')
})

describe('MessageList 渲染输出（parts 模型）', () => {
  it('空历史 → 无气泡无占位（7f398f8 移除空状态欢迎卡）', () => {
    const w = mountList([])
    expect(w.find('.empty-state').exists()).toBe(false)
    expect(w.findComponent(MessageBubble).exists()).toBe(false)
    expect(w.findComponent(ToolBubble).exists()).toBe(false)
  })

  it('user + assistant 两条消息 → 两个气泡，文本输出正确', () => {
    const w = mountList([
      entry({ id: 'u1', role: 'user', parts: [textPart('你好')] }),
      entry({ id: 'a1', parts: [textPart('你好呀！')] }),
    ])
    const bubbles = w.findAllComponents(MessageBubble)
    expect(bubbles).toHaveLength(2)
    expect(bubbles[0].props('message').content).toBe('你好')
    expect(bubbles[0].props('message').role).toBe('user')
    expect(bubbles[1].props('message').content).toBe('你好呀！')
  })

  it('text/tool/reasoning parts 按序渲染（模型输出顺序即时间线）', () => {
    const w = mountList([
      entry({
        id: 'a1',
        parts: [
          textPart('让我先查一下。'),
          toolPart({ name: 'grep', status: 'done' }),
          textPart('找到了！'),
        ],
      }),
    ])
    const bubbles = w.findAllComponents(MessageBubble)
    expect(bubbles).toHaveLength(2)
    expect(bubbles[0].props('message').content).toBe('让我先查一下。')
    expect(bubbles[1].props('message').content).toBe('找到了！')
    const tool = w.findComponent(ToolBubble)
    expect(tool.props('tools')).toHaveLength(1)
    expect(tool.props('tools')[0].name).toBe('grep')
    // DOM 顺序：文本 → 工具 → 文本
    const rows = w.findAll('.message-row')
    expect(rows).toHaveLength(3)
    expect(rows[1].classes()).toContain('tool')
  })

  it('reasoning part → 思考块默认展开（opencode 方式），点击收起', async () => {
    const w = mountList([
      entry({ id: 'a1', parts: [{ kind: 'reasoning', text: '思考内容 1+1=2' }, textPart('答案')] }),
    ])
    const block = w.find('.reasoning-block')
    expect(block.exists()).toBe(true)
    expect(block.text()).toContain('思考过程')
    expect(block.text()).toContain('思考内容') // 默认展开（实时可见）
    await w.find('.rb-toggle').trigger('click')
    expect(block.text()).not.toContain('思考内容') // 点击收起
    await w.find('.rb-toggle').trigger('click')
    expect(block.text()).toContain('思考内容') // 再点展开
    expect(w.text()).toContain('答案')
  })

  it('running 工具 → 流式 spinner 气泡（保留渲染）', () => {
    const w = mountList([
      entry({ id: 'a1', parts: [textPart('开始'), toolPart({ status: 'running', detail: '' })] }),
    ])
    expect(w.findComponent(ToolBubble).props('tools')[0].status).toBe('running')
  })

  it('live entry（liveEntryId 匹配）→ 文本段 raw 流式渲染（无 markdown/时间 meta）', () => {
    const w = mountList(
      [
        entry({ id: 'live', parts: [textPart('流式文本')] }),
        entry({ id: 'old', parts: [textPart('旧消息')] }),
      ],
      { liveEntryId: 'live' },
    )
    const bubbles = w.findAllComponents(MessageBubble)
    const live = bubbles.find(b => b.props('message').content === '流式文本')!
    const old = bubbles.find(b => b.props('message').content === '旧消息')!
    expect(live.props('raw')).toBe(true)
    expect(old.props('raw')).toBe(false)
  })

  it('思考中且 live entry 无 parts → thinking dots；有 parts 则不显示', () => {
    const w1 = mountList([entry({ id: 'live', parts: [] })], { isThinking: true })
    expect(w1.find('.thinking-bubble').exists()).toBe(true)

    const w2 = mountList([entry({ id: 'live', parts: [textPart('有文本')] })], { isThinking: true })
    expect(w2.find('.thinking-bubble').exists()).toBe(false)
  })

  it('media part → 交给 MediaParts 渲染（不落成文本气泡、不泄漏原始 id）', () => {
    const part = mediaPart(3)
    const w = mountList([
      entry({ id: 'a1', parts: [textPart('图好了'), part] }),
    ])
    const mp = w.findComponent(MediaParts)
    expect(mp.exists()).toBe(true)
    expect(mp.props('media')).toEqual(part.media)
    // 一条文本气泡（带头像），媒体段不额外产生气泡
    expect(w.findAllComponents(MessageBubble)).toHaveLength(1)
    expect(w.text()).not.toContain('sha256:')
    expect(w.text()).not.toContain('{"')
  })

  it('只有 media part 的回合 → 无 MessageBubble（不留带空气泡）', () => {
    const w = mountList([entry({ id: 'a1', parts: [mediaPart(1)] })])
    expect(w.findComponent(MediaParts).exists()).toBe(true)
    expect(w.findAllComponents(MessageBubble)).toHaveLength(0)
  })

  it('未知 part kind → 显式降级占位 .unsupported-part，不出 JSON 也不出空气泡', () => {
    const junk = { kind: '__nope__', payload: { secret: '{"raw":true}' } } as unknown as ChatPart
    const w = mountList([entry({ id: 'a1', parts: [junk] })])
    const ph = w.find('.unsupported-part')
    expect(ph.exists()).toBe(true)
    expect(ph.text()).toContain('__nope__')
    expect(w.text()).not.toContain('{"raw"')
    expect(w.findAllComponents(MessageBubble)).toHaveLength(0)
    expect(w.find('.message-row.assistant').exists()).toBe(false)
  })

  it('多次思考与正文保持交错，折叠设置不合并思考段', async () => {
    mockReadThinkingDisplay.mockResolvedValue('collapsed')
    const w = mountList([entry({ parts: [
      { kind: 'reasoning', text: '先思考' }, textPart('第一段'),
      { kind: 'reasoning', text: '再思考' }, textPart('第二段'),
    ] })])
    await flushPromises()
    expect(w.findAll('.reasoning-block')).toHaveLength(2)
    const rows = w.findAll('.message-row')
    expect(rows.map(r => r.find('.reasoning-block').exists() ? 'reasoning' : 'text'))
      .toEqual(['reasoning', 'text', 'reasoning', 'text'])
  })

  it('带真实定位的独立表情插在指定工具后，工具组在该处断开', () => {
    const w = mountList([
      entry({ id: 'turn-1', turnId: 'turn-1', parts: [
        textPart('开头'), toolPart({ id: 't1' }), toolPart({ id: 't2' }), textPart('结尾'),
      ] }),
      entry({ id: 'sticker-1', parts: [{ kind: 'sticker', sticker: {
        label: '思考', url: '/stickers/s17.png', userAdded: false,
        placement: { turnId: 'turn-1', afterToolId: 't1' },
      } }] }),
    ])
    const rows = w.findAll('.message-row')
    expect(rows.map(row => {
      const img = row.find('.sticker-part-img')
      if (img.exists()) return img.attributes('alt')
      const tools = row.findComponent(ToolBubble)
      return tools.exists() ? tools.props('tools').map(t => t.id).join('+') : row.findComponent(MessageBubble).props('message').content
    })).toEqual(['开头', 't1', '思考', 't2', '结尾'])
    expect(w.findAll('.sticker-part-img')).toHaveLength(1)
    expect(rows[2].classes()).toContain('assistant')
  })

  it('定位不匹配的旧表情保留原顺序；用户与 AI 表情分别靠右、靠左', () => {
    const w = mountList([
      entry({ id: 'turn-1', turnId: 'turn-1', parts: [toolPart({ id: 't1' })] }),
      entry({ id: 's1', parts: [{ kind: 'sticker', sticker: {
        label: '旧表情', url: '/stickers/s17.png', userAdded: false,
        placement: { turnId: 'other', afterToolId: 't1' },
      } }] }),
      entry({ id: 's2', role: 'user', parts: [{ kind: 'sticker', sticker: {
        label: '用户表情', url: '/stickers/s18.png', userAdded: false,
      } }] }),
    ])
    const stickers = w.findAll('.message-row.sticker')
    expect(stickers).toHaveLength(2)
    expect(stickers[0].classes()).toContain('assistant')
    expect(stickers[1].classes()).toContain('user')
    expect(w.findAll('.message-row').at(-1)!.find('img').attributes('alt')).toBe('用户表情')
  })

  it('emit 转发：copy / previewImage / startGoal', async () => {
    const w = mountList([entry({ id: 'a1', parts: [textPart('复制我')] })])
    const bubble = w.findComponent(MessageBubble)
    bubble.vm.$emit('copy', '复制我', 'id-0')
    bubble.vm.$emit('previewImage', 'https://x/a.png')
    bubble.vm.$emit('startGoal', '目标文本')
    expect(w.emitted('copy')?.[0]).toEqual(['复制我', 'id-0'])
    expect(w.emitted('previewImage')?.[0]).toEqual(['https://x/a.png'])
    expect(w.emitted('startGoal')?.[0]).toEqual(['目标文本'])
  })
})

describe('MessageList 聊天显示配置（chat.showToolTrace / chat.thinkingDisplay）', () => {
  it('chat.showToolTrace=false → 工具气泡整体不渲染（文本不受影响）', async () => {
    mockRcGet.mockImplementation((key: string) =>
      Promise.resolve(key === 'chat.showToolTrace' ? false : null))
    const w = mountList([
      entry({ id: 'a1', parts: [textPart('前'), toolPart(), textPart('后')] }),
    ])
    await flushPromises()
    expect(w.findComponent(ToolBubble).exists()).toBe(false)
    expect(w.findAllComponents(MessageBubble)).toHaveLength(2)
  })

  it('chat.thinkingDisplay=hidden → 思考块不渲染', async () => {
    mockReadThinkingDisplay.mockResolvedValue('hidden')
    const w = mountList([
      entry({ id: 'a1', parts: [{ kind: 'reasoning', text: '思考内容' }, textPart('回答')] }),
    ])
    await flushPromises()
    expect(w.find('.reasoning-block').exists()).toBe(false)
    expect(w.text()).toContain('回答')
  })

  it('chat.thinkingDisplay=collapsed → 默认收起，点击展开', async () => {
    mockReadThinkingDisplay.mockResolvedValue('collapsed')
    const w = mountList([
      entry({ id: 'a1', parts: [{ kind: 'reasoning', text: '思考内容' }, textPart('回答')] }),
    ])
    await flushPromises()
    const block = w.find('.reasoning-block')
    expect(block.exists()).toBe(true)
    expect(block.text()).not.toContain('思考内容') // 默认收起
    await w.find('.rb-toggle').trigger('click')
    expect(block.text()).toContain('思考内容') // 点击展开
  })
})

describe('MessageList 自动滚动吸底（pinned 跟随，2026-11-03 修复）', () => {
  // jsdom 无布局引擎（scrollHeight 恒 0）：在滚动容器实例上桩出几何属性，
  // 验证滚动策略本身；ResizeObserver 回调经 setup.ts 的 __fireResizeObservers 手动触发
  //（对应真实浏览器里工具块展开/收起动画逐帧、流式渲染、离屏行真实化的高度变化）。
  const stubGeometry = (w: ReturnType<typeof mountList>, geo: { scrollHeight: number; clientHeight: number }) => {
    const el = w.find('.chat-scroll-area').element as HTMLElement
    let scrollTop = 0
    Object.defineProperty(el, 'scrollHeight', { get: () => geo.scrollHeight, configurable: true })
    Object.defineProperty(el, 'clientHeight', { get: () => geo.clientHeight, configurable: true })
    Object.defineProperty(el, 'scrollTop', {
      get: () => scrollTop,
      set: (v: number) => { scrollTop = v },
      configurable: true,
    })
    return el
  }
  const fireRO = () =>
    (globalThis as unknown as { __fireResizeObservers: () => void }).__fireResizeObservers()

  it('吸底期间内容增高（工具块展开/流式输出）→ ResizeObserver 跟随贴到新底部', async () => {
    const w = mountList([entry({ id: 'a1', parts: [textPart('回答')] })])
    const geo = { scrollHeight: 1000, clientHeight: 400 }
    const el = stubGeometry(w, geo)
    el.scrollTop = 600 // 贴底：1000 - 400
    await w.find('.chat-scroll-area').trigger('scroll')
    geo.scrollHeight = 1200 // 工具块展开 / 文本增长 +200px
    fireRO()
    expect(el.scrollTop).toBe(1200) // 跟到新底部，而非停在旧位置
  })

  it('加固路径：漏 stick（RO 未触发）后到来的 scroll 事件 → 补枪回到底部', async () => {
    const w = mountList([entry({ id: 'a1', parts: [textPart('回答')] })])
    const geo = { scrollHeight: 1000, clientHeight: 400 }
    const el = stubGeometry(w, geo)
    el.scrollTop = 600
    await w.find('.chat-scroll-area').trigger('scroll') // 吸底
    // 内容增高（scrollHeight +300）但 RO 未触发；此前程序滚动遗留的 scroll 事件
    // 此刻才送达（scrollTop 未变、distance 大幅 >40、非用户上滚）
    geo.scrollHeight = 1300
    await w.find('.chat-scroll-area').trigger('scroll')
    expect(el.scrollTop).toBe(1300) // pinned 未解除 → 补枪贴底，跟到真正底部
  })

  it('用户上滚脱离底部 → 内容增高不被强行拉回；回到底部附近自动恢复跟随', async () => {
    const w = mountList([entry({ id: 'a1', parts: [textPart('长回答')] })])
    const geo = { scrollHeight: 1000, clientHeight: 400 }
    const el = stubGeometry(w, geo)
    el.scrollTop = 600
    await w.find('.chat-scroll-area').trigger('scroll') // 吸底
    el.scrollTop = 200 // 用户上滚回看（距底 400 > 40）
    await w.find('.chat-scroll-area').trigger('scroll')
    geo.scrollHeight = 1200
    fireRO()
    expect(el.scrollTop).toBe(200) // 不被强行拉回
    el.scrollTop = 780 // 滚回底部附近（距底 20 < 40）
    await w.find('.chat-scroll-area').trigger('scroll')
    geo.scrollHeight = 1400
    fireRO()
    expect(el.scrollTop).toBe(1400) // 自动恢复跟随
  })

  it('用户发消息（user entry 入列）→ 强制重新贴底；assistant entry 入列不打断回看', async () => {
    const base = [entry({ id: 'a0', parts: [textPart('旧消息')] })]
    const w = mountList(base)
    const geo = { scrollHeight: 1000, clientHeight: 400 }
    const el = stubGeometry(w, geo)
    el.scrollTop = 600
    await w.find('.chat-scroll-area').trigger('scroll')
    el.scrollTop = 100 // 用户在上方回看历史
    await w.find('.chat-scroll-area').trigger('scroll')
    // assistant entry 入列（他言/自发言插播）→ 不强制贴底
    await w.setProps({ messages: [...base, entry({ id: 'sp1', role: 'assistant', parts: [textPart('插播')] })] })
    await flushPromises()
    expect(el.scrollTop).toBe(100)
    // 用户发出消息 → 强制重新贴底
    await w.setProps({ messages: [
      ...base,
      entry({ id: 'sp1', role: 'assistant', parts: [textPart('插播')] }),
      entry({ id: 'u1', role: 'user', parts: [textPart('问个问题')] }),
    ] })
    await flushPromises()
    expect(el.scrollTop).toBe(1000)
  })
})
