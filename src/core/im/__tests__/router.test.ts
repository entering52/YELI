import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mockListen, mockEmit } from '../../../../tests/mocks/tauri-event'
import { IMRouter, markdownToPlain } from '../router'
import { EVENT } from '@/types/events'
import type { InboundIMMessage, IMChannelAdapter } from '../types'

// ── 模块 mock：聚焦 router 灰度分支行为，隔离 IPC / DB / 外部依赖 ──
const {
  pushImMessageMock,
  startChatStreamMock,
  animaRelationInteractMock,
  getProvidersMock,
  configGetMock,
  buildChatRequestMock,
  insertMessageMock,
  getAdapterMock,
  sendMock,
  challengeForMock,
} = vi.hoisted(() => ({
  pushImMessageMock: vi.fn(),
  startChatStreamMock: vi.fn(),
  animaRelationInteractMock: vi.fn(),
  getProvidersMock: vi.fn(),
  configGetMock: vi.fn(),
  buildChatRequestMock: vi.fn(),
  insertMessageMock: vi.fn(),
  getAdapterMock: vi.fn(),
  sendMock: vi.fn().mockResolvedValue({ ok: true }),
  challengeForMock: vi.fn().mockResolvedValue('123456'),
}))

vi.mock('@/api/im', () => ({ pushImMessage: pushImMessageMock }))
vi.mock('@/api/chat', () => ({ startChatStream: startChatStreamMock }))
vi.mock('@/api/anima', () => ({ animaRelationInteract: animaRelationInteractMock }))
vi.mock('@/api/config', () => ({ getProviders: getProvidersMock }))
vi.mock('@/core/Database', () => ({ insertMessage: insertMessageMock }))
vi.mock('@/core/chatRequest', () => ({ buildChatRequest: buildChatRequestMock }))
vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: configGetMock }),
}))
vi.mock('@/core/im/channelRegistry', () => ({ getAdapter: getAdapterMock }))
vi.mock('@/core/im/ownerBinding', () => ({
  OwnerBinding: {
    isOwner: vi.fn().mockResolvedValue(true),
    // router（2026-11-02 加固后）直接用 getBoundOwner 比对外部身份；
    // 默认返回 user1 = 本测试组的主人
    getBoundOwner: vi.fn().mockResolvedValue('user1'),
    bind: vi.fn().mockResolvedValue(undefined),
  },
}))
vi.mock('@/core/im/pairing', () => ({
  PairingManager: {
    challengeFor: challengeForMock,
  },
}))

// mockListen 底层签名是 () => unknown，calls 元组为空；这里收窄为
// [事件名, 处理器][] 便于断言（真实 @tauri-apps/api/event 同签名）。
type ListenCall = [string, (payload: unknown) => void | Promise<void>]
const listenCalls = (): ListenCall[] => mockListen.mock.calls as unknown as ListenCall[]

const mockAdapter: IMChannelAdapter = {
  channelId: 'qq',
  label: 'QQ',
  boot: vi.fn().mockResolvedValue(true),
  stop: vi.fn(),
  getStatus: vi.fn(),
  onMessage: vi.fn(),
  send: sendMock,
}

function makeMsg(text = 'hello'): InboundIMMessage {
  return {
    channel: 'qq',
    externalUserId: 'user1',
    externalConversationId: 'conv1',
    contentType: 'text',
    text,
    raw: {},
    receivedAt: Date.now(),
  }
}

const fakeRequest = { session_id: 'im-qq-conv1', messages: [] }

beforeEach(() => {
  vi.clearAllMocks()

  configGetMock.mockImplementation(async (key: string) => {
    switch (key) {
      case 'im.rateLimitPerMinute': return 10
      case 'providers.activeId': return 'ai_test'
      case 'persona': return null
      default: return null
    }
  })
  getProvidersMock.mockResolvedValue([{ id: 'ai_test', name: 'test', provider: 'deepseek', baseUrl: 'https://x', modelName: 'm', apiKey: '' }])
  animaRelationInteractMock.mockResolvedValue({})
  startChatStreamMock.mockResolvedValue('task_1')
  pushImMessageMock.mockResolvedValue(undefined)
  buildChatRequestMock.mockResolvedValue(fakeRequest)
  getAdapterMock.mockReturnValue(mockAdapter)

  // 与 tests/setup.ts 的默认实现保持一致：listen 返回 unlisten 函数
  mockListen.mockImplementation(() => vi.fn())
})

describe('IMRouter SessionLoop 驱动（2026-08-14 收口：唯一路径）', () => {
  it('does not enqueue an IM turn when user persistence fails', async () => {
    insertMessageMock.mockRejectedValueOnce(new Error('disk full'))
    const router = new IMRouter()
    await router.handleMessage(makeMsg('retry'))
    expect(pushImMessageMock).not.toHaveBeenCalled()
    expect(sendMock).toHaveBeenCalledTimes(1)
    expect(JSON.stringify(sendMock.mock.calls[0])).toContain('保存失败')
  })

  it('IM 消息无条件 push_im_message → 收到 turn://completed 回发原渠道 + 退订', async () => {
    const router = new IMRouter()
    await router.handleMessage(makeMsg('hi'))

    // push 替代 stream：不建请求、不启流（旧 startChatStream 直连路径已删除）
    expect(buildChatRequestMock).not.toHaveBeenCalled()
    expect(startChatStreamMock).not.toHaveBeenCalled()
    expect(pushImMessageMock).toHaveBeenCalledTimes(1)
    // 单用户口径（2026-11-02 收敛）：owner 消息进统一会话 im-owner；
    // delegated wire 参数已移除（不再传第 4 个实参）
    expect(pushImMessageMock).toHaveBeenCalledWith('im-owner', 'user1', 'hi')
    // 用户消息落库也进统一会话
    expect(insertMessageMock).toHaveBeenCalledWith('user', 'hi', 'im-owner', 'im')

    // 只监听 TURN_COMPLETED（不监听 STREAM）
    const calls = listenCalls()
    const turnCall = calls.find((c) => c[0] === EVENT.TURN_COMPLETED)
    expect(turnCall).toBeDefined()
    expect(calls.find((c) => c[0] === EVENT.STREAM)).toBeUndefined()

    // 触发匹配 sessionId 的 turn://completed → 回复发回原渠道（assistant 落库由 Rust 侧负责）
    await turnCall![1]({ payload: { turnId: 't1', sessionId: 'im-owner', replyText: '你好！' } })

    // 2026-08-15 双写修复：前端不再写 assistant（Rust persist_turn_history 已带 parts 落库）
    expect(insertMessageMock).not.toHaveBeenCalledWith('assistant', expect.anything(), expect.anything(), expect.anything())
    expect(sendMock).toHaveBeenCalledTimes(1)
    expect(sendMock.mock.calls[0][0]).toMatchObject({
      channel: 'qq',
      externalUserId: 'user1',
      externalConversationId: 'conv1',
      text: '你好！',
    })
    expect(mockEmit).toHaveBeenCalledWith(EVENT.IM_MESSAGE, expect.objectContaining({ sessionId: 'im-owner' }))

    // 单次监听用完即退订（防泄漏）
    const unlisten = mockListen.mock.results[0].value
    expect(unlisten).toHaveBeenCalled()
  })

  it('开关开 → 收到其他 sessionId 的 turn://completed 忽略（按 sessionId 匹配）', async () => {
    const router = new IMRouter()
    await router.handleMessage(makeMsg('hi'))

    const turnCall = listenCalls().find((c) => c[0] === EVENT.TURN_COMPLETED)
    await turnCall![1]({ payload: { turnId: 't2', sessionId: 'im-stranger', replyText: '不该回' } })

    // 非匹配 sessionId：不回发、不写历史、不退订
    expect(sendMock).not.toHaveBeenCalled()
    expect(insertMessageMock).not.toHaveBeenCalledWith('assistant', '不该回', expect.anything(), 'im')
  })

  it('开关开 → 同 session 连发两条消息 → 共享监听器 + FIFO 弹出，两条回复按序一一对应（无双发/丢失）', async () => {
    const router = new IMRouter()

    // 同 session 两条消息并发进入（首条回复到达前第二条已 push）
    await Promise.all([
      router.handleMessage(makeMsg('第一条')),
      router.handleMessage(makeMsg('第二条')),
    ])

    expect(pushImMessageMock).toHaveBeenCalledTimes(2)
    // 单用户口径：同 owner 并发消息都进 im-owner（delegated 参数已移除）
    expect(pushImMessageMock).toHaveBeenCalledWith('im-owner', 'user1', '第一条')
    expect(pushImMessageMock).toHaveBeenCalledWith('im-owner', 'user1', '第二条')

    // 同 session 只注册一个 TURN_COMPLETED 监听器（并发复用，防重复监听双发）
    const turnCalls = listenCalls().filter((c) => c[0] === EVENT.TURN_COMPLETED)
    expect(turnCalls).toHaveLength(1)
    const turnCall = turnCalls[0]

    // 模拟 SessionLoop 按 D6 FIFO 回发两条 completed
    await turnCall[1]({ payload: { turnId: 't1', sessionId: 'im-owner', replyText: '回复一' } })
    await turnCall[1]({ payload: { turnId: 't2', sessionId: 'im-owner', replyText: '回复二' } })

    // 两条回复各一次、按序对应（无重复、无丢失）
    expect(sendMock).toHaveBeenCalledTimes(2)
    expect(sendMock.mock.calls[0][0]).toMatchObject({ text: '回复一' })
    expect(sendMock.mock.calls[1][0]).toMatchObject({ text: '回复二' })

    // 双写修复后前端不写 assistant；user 消息仍由前端各写一条
    const assistantCalls = insertMessageMock.mock.calls.filter((c) => c[0] === 'assistant')
    expect(assistantCalls).toHaveLength(0)

    // 队列清空后退订监听（防泄漏）
    const unlisten = mockListen.mock.results[0].value
    expect(unlisten).toHaveBeenCalled()
  })

  it('开关开 → 队列为空时收到 completed（杂散/乱序）→ 忽略，防双发', async () => {
    const router = new IMRouter()
    await router.handleMessage(makeMsg('hi'))

    const turnCall = listenCalls().find((c) => c[0] === EVENT.TURN_COMPLETED)!

    // 第一条 completed 正常消费
    await turnCall[1]({ payload: { turnId: 't1', sessionId: 'im-owner', replyText: '回复一' } })
    expect(sendMock).toHaveBeenCalledTimes(1)

    // 队列已空，杂散 completed 再到达 → 忽略，不回发
    await turnCall[1]({ payload: { turnId: 't1', sessionId: 'im-owner', replyText: '回复一' } })
    expect(sendMock).toHaveBeenCalledTimes(1)
    expect(insertMessageMock.mock.calls.filter((c) => c[0] === 'assistant')).toHaveLength(0)
  })

  it('开关开 → push_im_message reject → 错误文案 + 该消息从队列移除（不悬挂、退订）', async () => {
    pushImMessageMock.mockRejectedValueOnce(new Error('boom'))
    const router = new IMRouter()
    await router.handleMessage(makeMsg('hi'))

    expect(sendMock).toHaveBeenCalledTimes(1)
    expect(sendMock.mock.calls[0][0]).toMatchObject({ text: '网络不太稳定，稍后再试' })

    // 队列已移除该消息 → 队列空 → 监听已退订（防泄漏）
    const unlisten = mockListen.mock.results[0].value
    expect(unlisten).toHaveBeenCalled()
  })

  it('开关开 → 30s 超时兜底：队首消息无回复 → 发超时文案并清队列项 + 退订', async () => {
    vi.useFakeTimers()
    try {
        const router = new IMRouter()
      await router.handleMessage(makeMsg('hi'))
      expect(sendMock).not.toHaveBeenCalled()

      await vi.advanceTimersByTimeAsync(30_000)

      expect(sendMock).toHaveBeenCalledTimes(1)
      expect(sendMock.mock.calls[0][0]).toMatchObject({ text: '这次思考太久了，我有点累了...' })

      // 队列清空 → 退订监听
      const unlisten = mockListen.mock.results[0].value
      expect(unlisten).toHaveBeenCalled()
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('IMRouter 非 owner 消息（2026-11-02 加固：单用户口径，委托路径已移除）', () => {
  it('已绑定主人 → 非主人消息静默丢弃：不进 agent、不回任何反馈（fail-closed）', async () => {
    const { OwnerBinding } = await import('@/core/im/ownerBinding')
    vi.mocked(OwnerBinding.getBoundOwner).mockResolvedValueOnce('user1') // 主人已绑定
    const strangerMsg: InboundIMMessage = { ...makeMsg('陌生人来试探'), externalUserId: 'stranger-9' }
    const router = new IMRouter()
    await router.handleMessage(strangerMsg)

    // 不进 SessionLoop、不写历史、不回发（不给探测面任何信号）
    expect(pushImMessageMock).not.toHaveBeenCalled()
    expect(insertMessageMock).not.toHaveBeenCalled()
    expect(sendMock).not.toHaveBeenCalled()
    expect(challengeForMock).not.toHaveBeenCalled()
  })

  it('渠道未绑定主人 → 陌生人消息触发配对码挑战：回挑战文案（含码）但不进 agent', async () => {
    const { OwnerBinding } = await import('@/core/im/ownerBinding')
    vi.mocked(OwnerBinding.getBoundOwner).mockResolvedValueOnce(null) // 尚未绑定
    const router = new IMRouter()
    await router.handleMessage(makeMsg('你好呀'))

    // 发起挑战 + 回复配对码（这是未绑定渠道唯一允许的出站反馈）
    expect(challengeForMock).toHaveBeenCalledWith('qq', 'user1')
    expect(sendMock).toHaveBeenCalledTimes(1)
    expect(sendMock.mock.calls[0][0]).toMatchObject({
      channel: 'qq',
      externalUserId: 'user1',
    })
    expect(sendMock.mock.calls[0][0].text).toContain('123456')
    expect(sendMock.mock.calls[0][0].text).toContain('主人配对')
    // 消息本身绝不进 agent
    expect(pushImMessageMock).not.toHaveBeenCalled()
    expect(insertMessageMock).not.toHaveBeenCalled()
  })
})

describe('IMRouter 单用户口径收敛（2026-11-02）：跨通道同 owner → 同一会话/同一关系账户', () => {
  const wechatAdapter: IMChannelAdapter = { ...mockAdapter, channelId: 'wechat', label: '微信' }

  // rateLimitMap 是静态表、跨测试持留——前面用例已把 qq:user1 键打满 10 条/分钟，
  // 本组把限流调高，隔离静态残留对收敛断言的干扰
  beforeEach(() => {
    configGetMock.mockImplementation(async (key: string) => {
      switch (key) {
        case 'im.rateLimitPerMinute': return 1000
        case 'providers.activeId': return 'ai_test'
        case 'persona': return null
        default: return null
      }
    })
  })

  it('QQ 与微信的 owner 消息进同一 im-owner 会话（换通道不换人，上下文共享）', async () => {
    getAdapterMock.mockImplementation((channel: string) =>
      channel === 'wechat' ? wechatAdapter : mockAdapter)
    const router = new IMRouter()
    await router.handleMessage(makeMsg('QQ 上说'))
    await router.handleMessage({ ...makeMsg('微信上说'), channel: 'wechat', externalConversationId: 'wx-conv' })

    // 两条消息进入同一会话 im-owner（旧口径会分账为 im-qq-conv1 / im-wechat-wx-conv）
    expect(pushImMessageMock).toHaveBeenCalledTimes(2)
    expect(pushImMessageMock).toHaveBeenCalledWith('im-owner', 'user1', 'QQ 上说')
    expect(pushImMessageMock).toHaveBeenCalledWith('im-owner', 'user1', '微信上说')
    // 用户消息落库也进同一会话
    expect(insertMessageMock).toHaveBeenCalledWith('user', 'QQ 上说', 'im-owner', 'im')
    expect(insertMessageMock).toHaveBeenCalledWith('user', '微信上说', 'im-owner', 'im')
    // 跨通道仍复用同一 session 的单一监听器（FIFO 队列共享）
    const turnCalls = listenCalls().filter((c) => c[0] === EVENT.TURN_COMPLETED)
    expect(turnCalls).toHaveLength(1)
  })

  it('亲密度一律记到 owner 单一关系账户（local:owner），不按渠道+外部 ID 分账', async () => {
    getAdapterMock.mockImplementation((channel: string) =>
      channel === 'wechat' ? wechatAdapter : mockAdapter)
    const router = new IMRouter()
    await router.handleMessage(makeMsg('hi'))
    await router.handleMessage({ ...makeMsg('在吗'), channel: 'wechat', externalConversationId: 'wx-conv' })

    expect(animaRelationInteractMock).toHaveBeenCalledTimes(2)
    // 两次都记到 local:owner；不带渠道/外部 ID/昵称（避免覆盖用户在关系卡片设置的昵称）
    expect(animaRelationInteractMock).toHaveBeenCalledWith('local', 'owner')
    expect(animaRelationInteractMock).not.toHaveBeenCalledWith('qq', 'user1', 'user1')
    expect(animaRelationInteractMock).not.toHaveBeenCalledWith('wechat', 'user1', 'user1')
  })
})

describe('markdownToPlain（IM 出站 Markdown 剥离，2026-08-15）', () => {
  it('普通纯文本原样返回', () => {
    expect(markdownToPlain('你好，今天过得怎么样？')).toBe('你好，今天过得怎么样？')
    expect(markdownToPlain('')).toBe('')
  })

  it('粗体/斜体/删除线标记被剥离', () => {
    expect(markdownToPlain('**重要**通知')).toBe('重要通知')
    expect(markdownToPlain('__重要__通知')).toBe('重要通知')
    expect(markdownToPlain('*轻轻*地说')).toBe('轻轻地说')
    expect(markdownToPlain('_轻轻_地说')).toBe('轻轻地说')
    expect(markdownToPlain('~~过期~~信息')).toBe('过期信息')
  })

  it('snake_case 标识符不受下划线斜体误伤', () => {
    expect(markdownToPlain('my_var_name 字段')).toBe('my_var_name 字段')
  })

  it('标题/引用/水平线前缀被移除', () => {
    expect(markdownToPlain('## 标题内容')).toBe('标题内容')
    expect(markdownToPlain('###三级也行')).toBe('###三级也行') // 无空格的 # 不算标题（CommonMark）
    expect(markdownToPlain('> 引用内容')).toBe('引用内容')
    expect(markdownToPlain('---')).toBe('—')
  })

  it('无序列表转 •，有序列表保留', () => {
    expect(markdownToPlain('- 第一项\n- 第二项')).toBe('• 第一项\n• 第二项')
    expect(markdownToPlain('* 星号列表')).toBe('• 星号列表')
    expect(markdownToPlain('  - 缩进列表')).toBe('  • 缩进列表')
    expect(markdownToPlain('1. 第一\n2. 第二')).toBe('1. 第一\n2. 第二')
  })

  it('链接保留文字，图片转占位', () => {
    expect(markdownToPlain('看[这个文档](https://example.com)吧')).toBe('看这个文档吧')
    expect(markdownToPlain('截图![截图](https://x.com/a.png)如下')).toBe('截图[图片]如下')
  })

  it('行内代码与代码块围栏被剥离（内容保留）', () => {
    expect(markdownToPlain('运行 `cargo test` 命令')).toBe('运行 cargo test 命令')
    const md = '代码如下：\n```rust\nfn main() {}\n```\n完毕'
    expect(markdownToPlain(md)).toBe('代码如下：\n\nfn main() {}\n\n完毕')
  })

  it('混合 Markdown 回复整体转换', () => {
    const md = '# 今日待办\n\n- **写代码**：完成 `router` 模块\n- 看[文档](https://d.com)\n\n> 加油！'
    expect(markdownToPlain(md)).toBe('今日待办\n\n• 写代码：完成 router 模块\n• 看文档\n\n加油！')
  })

  it('数学乘号与未配对星号不被误伤', () => {
    expect(markdownToPlain('2 * 3 * 4 = 24')).toBe('2 * 3 * 4 = 24')
    expect(markdownToPlain('50% 的*号')).toBe('50% 的*号')
  })
})
