import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mockListen } from '../../../tests/mocks/tauri-event'

// ── 模块 mock：聚焦 useClaimedTurn 认领逻辑，隔离 IPC（claim_turn/turn_poll）──
const { claimTurnMock, turnPollMock } = vi.hoisted(() => ({
  claimTurnMock: vi.fn(),
  turnPollMock: vi.fn(),
}))

vi.mock('@/api/chat', () => ({
  claimTurn: claimTurnMock,
  turnPoll: turnPollMock,
  startChatStream: vi.fn(),
  cancelChatStream: vi.fn(),
}))

import { useClaimedTurn, type ClaimedTurnHandlers } from '../useClaimedTurn'

type ListenCall = [string, (payload: { payload?: unknown }) => void | Promise<void>]
const listenCalls = (): ListenCall[] => mockListen.mock.calls as unknown as ListenCall[]
const handlerFor = (event: string): ListenCall[1] | undefined =>
  listenCalls().find(([name]) => name === event)?.[1]

describe('useClaimedTurn', () => {
  const onLiveText = vi.fn()
  const onCompletedText = vi.fn()
  const onStreamEnded = vi.fn()

  beforeEach(() => {
    vi.clearAllMocks()
    // mockReset 清除实现（避免上一测试的 mockResolvedValue 泄漏）
    claimTurnMock.mockReset()
    turnPollMock.mockReset()
    mockListen.mockReset()
    mockListen.mockImplementation(() => vi.fn())
    onLiveText.mockClear()
    onCompletedText.mockClear()
    onStreamEnded.mockClear()
  })

  function make(opts?: { windowLabel?: string; handlers?: ClaimedTurnHandlers; ownsTurn?: (turnId: string) => boolean }) {
    return useClaimedTurn({
      getSessionId: () => 's1',
      windowLabel: opts?.windowLabel ?? 'chat-room',
      ownsTurn: opts?.ownsTurn,
      handlers: opts?.handlers ?? { onLiveText, onCompletedText, onStreamEnded },
    })
  }

  function claimResult(partial: Partial<{ accepted: boolean; reason: string | null; mode: string; partialText: string | null; fullText: string | null; context: string | null }>) {
    return {
      accepted: true,
      reason: null,
      mode: 'live',
      partialText: null,
      fullText: null,
      context: null,
      ...partial,
    }
  }

  it('partial 渲染 + live 追加 + Finish 静默入历史（不播 TTS）', async () => {
    const { init, destroy } = make()
    await init()

    // turn://available（session 匹配）→ claim_turn 认领 live
    claimTurnMock.mockResolvedValue(claimResult({ mode: 'live', partialText: '你好' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't1', sessionId: 's1', source: 'notification:T1', context: null, createdAt: 1 } })

    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalledWith('t1', 'chat-room'))
    await vi.waitFor(() => expect(onLiveText).toHaveBeenCalledWith('你好', 't1', expect.any(Array), 's1'))

    // live delta 追加（rAF 合帧交付：onLiveText 异步到下一帧）
    handlerFor('agent://stream')?.({ payload: { request_id: 't1', type: 'TextDelta', content: '，世界' } })
    await vi.waitFor(() => expect(onLiveText).toHaveBeenLastCalledWith('你好，世界', 't1', expect.any(Array), 's1'))

    // Finish → onCompletedText（静默入历史）+ onStreamEnded（清显示层），且只提交一次
    // parts 模型：第 4 参 = 结构化 parts；第 5 参 isSilent（notification 来源 → true，不播 TTS）
    handlerFor('agent://stream')?.({ payload: { request_id: 't1', type: 'Finish', finish_reason: 'stop' } })
    expect(onCompletedText).toHaveBeenCalledWith('你好，世界', 't1', 's1', expect.any(Array), true)
    expect(onStreamEnded).toHaveBeenCalledWith('t1')
    expect(onCompletedText).toHaveBeenCalledTimes(1)

    // 不播 TTS：composable 无 TTS 依赖，只经 onLiveText/onCompletedText/onStreamEnded 三个回调
    //（无任何 speak/speakSentence 调用路径——此处断言 handlers 之外的 TTS 从未被触碰）
    destroy()
  })

  it('同帧多个 TextDelta 合并为一次 onLiveText 交付（rAF 批处理）', async () => {
    const { init, destroy } = make()
    await init()

    // partial 为空 → claim 基线不触发直接交付；live 渲染全走 rAF 调度
    claimTurnMock.mockResolvedValue(claimResult({ mode: 'live', partialText: '' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't-batch', sessionId: 's1', source: 'notification:T', context: null, createdAt: 1 } })
    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalledWith('t-batch', 'chat-room'))

    // 同一 tick 内 3 个 delta（模拟高频流 chunk）→ 单帧单次快照交付，数据不丢
    handlerFor('agent://stream')?.({ payload: { request_id: 't-batch', type: 'TextDelta', content: '甲' } })
    handlerFor('agent://stream')?.({ payload: { request_id: 't-batch', type: 'TextDelta', content: '乙' } })
    handlerFor('agent://stream')?.({ payload: { request_id: 't-batch', type: 'TextDelta', content: '丙' } })
    await vi.waitFor(() => expect(onLiveText).toHaveBeenLastCalledWith('甲乙丙', 't-batch', expect.any(Array), 's1'))
    expect(onLiveText).toHaveBeenCalledTimes(1) // 合帧：3 delta → 1 次交付

    destroy()
  })

  it('ReasoningStart/Delta + ToolCall → parts 实时快照（创建即渲染）', async () => {
    const { init, destroy } = make()
    await init()

    claimTurnMock.mockResolvedValue(claimResult({ mode: 'live', partialText: '' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't5', sessionId: 's1', source: 'user_message', context: null, createdAt: 1 } })
    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalledWith('t5', 'chat-room'))

    handlerFor('agent://stream')?.({ payload: { request_id: 't5', type: 'ReasoningStart' } })
    handlerFor('agent://stream')?.({ payload: { request_id: 't5', type: 'ReasoningDelta', content: '想' } })
    await vi.waitFor(() => expect(onLiveText).toHaveBeenLastCalledWith('', 't5', expect.arrayContaining([expect.objectContaining({ kind: 'reasoning', text: '想' })]), 's1'))

    handlerFor('agent://stream')?.({ payload: { request_id: 't5', type: 'ToolCall', tool_call_id: 'c9', name: 'read', args: '{}' } })
    await vi.waitFor(() => expect(onLiveText).toHaveBeenLastCalledWith('', 't5', expect.arrayContaining([expect.objectContaining({ kind: 'tool' })]), 's1'))

    // rendered 为空不提交历史（未完成无结论）；有文本后 Finish 才提交
    handlerFor('agent://stream')?.({ payload: { request_id: 't5', type: 'TextDelta', content: '开始' } })
    handlerFor('agent://stream')?.({ payload: { request_id: 't5', type: 'Finish', finish_reason: 'stop' } })
    expect(onCompletedText).toHaveBeenCalledWith('开始', 't5', 's1', expect.any(Array), false)
    destroy()
  })

  it('多轮思考与正文按事件顺序交错，合帧与收尾均不合并之前的思考', async () => {
    const turn = make()
    await turn.init()
    claimTurnMock.mockResolvedValue(claimResult({ partialText: '' }))
    handlerFor('turn://available')?.({ payload: { turnId: 'ordered', sessionId: 's1', source: 'user_message' } })
    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalledWith('ordered', 'chat-room'))
    const fire = (payload: Record<string, unknown>) => handlerFor('agent://stream')?.({ payload: { request_id: 'ordered', ...payload } })
    fire({ type: 'ReasoningStart' })
    fire({ type: 'ReasoningDelta', content: '先想' })
    fire({ type: 'ReasoningDelta', content: '一下' })
    fire({ type: 'ReasoningEnd' })
    fire({ type: 'TextDelta', content: '第一段回复' })
    fire({ type: 'ToolCall', tool_call_id: 'lookup', name: 'read', args: '{}' })
    fire({ type: 'ToolResult', tool_call_id: 'lookup', result_value: '结果' })
    fire({ type: 'ReasoningStart' })
    fire({ type: 'ReasoningDelta', content: '再想一下' })
    fire({ type: 'ReasoningEnd' })
    fire({ type: 'TextDelta', content: '第二段回复' })
    const expected = [
      { kind: 'reasoning', text: '先想一下' },
      { kind: 'text', text: '第一段回复' },
      { kind: 'tool', tool: { id: 'lookup', name: 'read', argsBrief: '{}', status: 'done', detail: '结果' } },
      { kind: 'reasoning', text: '再想一下' },
      { kind: 'text', text: '第二段回复' },
    ]
    await vi.waitFor(() => expect(onLiveText).toHaveBeenLastCalledWith('第一段回复第二段回复', 'ordered', expected, 's1'))
    fire({ type: 'Finish', finish_reason: 'stop' })
    expect(onCompletedText).toHaveBeenCalledWith('第一段回复第二段回复', 'ordered', 's1', expected, false)
    turn.destroy()
  })

  it('没有 ReasoningStart 的后续思考仍在正文后新建；独立 Start 保留段边界', async () => {
    const turn = make()
    await turn.init()
    claimTurnMock.mockResolvedValue(claimResult({ partialText: '' }))
    handlerFor('turn://available')?.({ payload: { turnId: 'implicit', sessionId: 's1', source: 'user_message' } })
    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalled())
    for (const payload of [
      { type: 'ReasoningDelta', content: '思考一' },
      { type: 'TextDelta', content: '回复' },
      { type: 'ReasoningDelta', content: '思考二' },
      { type: 'ReasoningEnd' },
      { type: 'ReasoningStart' },
      { type: 'ReasoningDelta', content: '思考三' },
      { type: 'Finish', finish_reason: 'stop' },
    ]) handlerFor('agent://stream')?.({ payload: { request_id: 'implicit', ...payload } })
    expect(onCompletedText.mock.calls[0][3]).toEqual([
      { kind: 'reasoning', text: '思考一' }, { kind: 'text', text: '回复' },
      { kind: 'reasoning', text: '思考二' }, { kind: 'reasoning', text: '思考三' },
    ])
    turn.destroy()
  })

  it('纯工具回合（无文本）→ Finish 也提交（parts 含工具痕迹，刷新不丢）', async () => {
    const { init, destroy } = make()
    await init()

    claimTurnMock.mockResolvedValue(claimResult({ mode: 'live', partialText: '' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't7', sessionId: 's1', source: 'user_message', context: null, createdAt: 1 } })
    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalledWith('t7', 'chat-room'))

    // 只有工具调用，无任何文本 delta（模型直接调工具）
    handlerFor('agent://stream')?.({ payload: { request_id: 't7', type: 'ToolCall', tool_call_id: 'c7', name: 'read', args: '{}' } })
    handlerFor('agent://stream')?.({ payload: { request_id: 't7', type: 'ToolResult', tool_call_id: 'c7', name: 'read', result_value: '内容' } })
    handlerFor('agent://stream')?.({ payload: { request_id: 't7', type: 'Finish', finish_reason: 'stop' } })

    // rendered 空但 parts 非空 → 必须提交（旧条件只看 rendered 导致纯工具回合不落库）
    expect(onCompletedText).toHaveBeenCalledWith('', 't7', 's1', expect.any(Array), false)
    destroy()
  })
  it('live 流 finish_reason=tool_calls 不终结（工具循环中间态）', async () => {
    const { init, destroy } = make()
    await init()

    claimTurnMock.mockResolvedValue(claimResult({ mode: 'live', partialText: '初始' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't1', sessionId: 's1', source: 'notification:T1', context: null, createdAt: 1 } })
    await vi.waitFor(() => expect(onLiveText).toHaveBeenCalledWith('初始', 't1', expect.any(Array), 's1'))

    handlerFor('agent://stream')?.({ payload: { request_id: 't1', type: 'Finish', finish_reason: 'tool_calls' } })
    expect(onCompletedText).not.toHaveBeenCalled()
    // 后续 delta 仍追加
    handlerFor('agent://stream')?.({ payload: { request_id: 't1', type: 'TextDelta', content: '续' } })
    await vi.waitFor(() => expect(onLiveText).toHaveBeenLastCalledWith('初始续', 't1', expect.any(Array), 's1'))

    handlerFor('agent://stream')?.({ payload: { request_id: 't1', type: 'Finish', finish_reason: 'stop' } })
    expect(onCompletedText).toHaveBeenCalledWith('初始续', 't1', 's1', expect.any(Array), true)
    destroy()
  })

  it('retrofill 直接 full_text 入历史（不播 TTS）', async () => {
    const { init, destroy } = make()
    await init()

    claimTurnMock.mockResolvedValue(claimResult({ mode: 'retrofill', fullText: '完整汇报', context: '摘要' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't9', sessionId: 's1', source: 'notification:T9', context: '摘要', createdAt: 1 } })

    await vi.waitFor(() => expect(onCompletedText).toHaveBeenCalledWith('完整汇报', 't9', 's1', undefined, true))
    expect(onLiveText).not.toHaveBeenCalled()
    destroy()
  })

  it('claim 拒绝不渲染（先到先得者拥有）', async () => {
    const { init, destroy } = make()
    await init()

    claimTurnMock.mockResolvedValue(claimResult({ accepted: false, reason: '已认领', mode: '' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't2', sessionId: 's1', source: 'notification:T2', context: null, createdAt: 1 } })

    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalled())
    expect(onLiveText).not.toHaveBeenCalled()
    expect(onCompletedText).not.toHaveBeenCalled()
    destroy()
  })

  it('session 不匹配不 claim', async () => {
    const { init, destroy } = make()
    await init()

    handlerFor('turn://available')?.({ payload: { turnId: 't3', sessionId: 'other-session', source: 'notification:T3', context: null, createdAt: 1 } })
    expect(claimTurnMock).not.toHaveBeenCalled()
    destroy()
  })

  it('ownsTurn: 非本窗口发起的 user_message turn 不认领（live 渲染权归发起窗口）', async () => {
    const { init, destroy } = make({ ownsTurn: (turnId) => turnId === 'own-req' })
    await init()

    // 非本窗口发起的用户回合 → 不 claim（发起窗口才实时渲染）
    handlerFor('turn://available')?.({ payload: { turnId: 'other-req', sessionId: 's1', source: 'user_message', context: null, createdAt: 1 } })
    expect(claimTurnMock).not.toHaveBeenCalled()

    // 隐藏回合不受 ownsTurn 过滤（先到先得）
    claimTurnMock.mockResolvedValue(claimResult({ mode: 'live', partialText: '' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't-hidden', sessionId: 's1', source: 'notification:T1', context: null, createdAt: 1 } })
    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalledWith('t-hidden', 'chat-room'))
    destroy()
  })

  it('ownsTurn: 本窗口发起的 user_message turn 正常认领', async () => {
    const { init, destroy } = make({ ownsTurn: (turnId) => turnId === 'own-req' })
    await init()

    claimTurnMock.mockResolvedValue(claimResult({ mode: 'live', partialText: '' }))
    handlerFor('turn://available')?.({ payload: { turnId: 'own-req', sessionId: 's1', source: 'user_message', context: null, createdAt: 1 } })
    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalledWith('own-req', 'chat-room'))
    destroy()
  })

  it('poll 拉未认领 turns retrofill 补渲染（不播 TTS）', async () => {
    const { init, destroy, poll } = make()
    await init()

    turnPollMock.mockResolvedValue([{ turnId: 'p1', sessionId: 's1', fullText: '补渲染文本' }])
    claimTurnMock.mockResolvedValue(claimResult({ mode: 'retrofill', fullText: '补渲染文本' }))
    await poll()

    expect(turnPollMock).toHaveBeenCalledWith('s1')
    expect(claimTurnMock).toHaveBeenCalledWith('p1', 'chat-room')
    expect(onCompletedText).toHaveBeenCalledWith('补渲染文本', 'p1', 's1', undefined, true)
    destroy()
  })

  it('I-1: 两个窗口 poll 同一 turn → 只有先到者写历史（先到先得）', async () => {
    const onA: ClaimedTurnHandlers = { onLiveText: vi.fn(), onCompletedText: vi.fn(), onStreamEnded: vi.fn() }
    const onB: ClaimedTurnHandlers = { onLiveText: vi.fn(), onCompletedText: vi.fn(), onStreamEnded: vi.fn() }
    const a = make({ windowLabel: 'hub', handlers: onA })
    const b = make({ windowLabel: 'chat-room', handlers: onB })
    await a.init()
    await b.init()

    turnPollMock.mockResolvedValue([{ turnId: 'p1', sessionId: 's1', fullText: '汇报文本' }])
    // hub 先到拿 accepted:true；chat-room 后到被拒（已认领）
    claimTurnMock
      .mockResolvedValueOnce(claimResult({ mode: 'retrofill', fullText: '汇报文本' }))
      .mockResolvedValueOnce(claimResult({ accepted: false, reason: '已认领', mode: '' }))

    await a.poll()
    await b.poll()

    expect(claimTurnMock).toHaveBeenNthCalledWith(1, 'p1', 'hub')
    expect(claimTurnMock).toHaveBeenNthCalledWith(2, 'p1', 'chat-room')
    expect(onA.onCompletedText).toHaveBeenCalledWith('汇报文本', 'p1', 's1', undefined, true)
    expect(onB.onCompletedText).not.toHaveBeenCalled()
  })

  it('I-2: 切会话后 poll 用新 session，turn://available 按新 session 过滤不被旧值污染', async () => {
    const { init, destroy, poll } = make()
    await init()

    // 切换到新会话 s2 后显式 poll → turnPoll 收到 s2（非 getSessionId 的 s1）
    turnPollMock.mockResolvedValue([{ turnId: 'p2', sessionId: 's2', fullText: '新会话汇报' }])
    claimTurnMock.mockResolvedValue(claimResult({ mode: 'retrofill', fullText: '新会话汇报' }))
    await poll('s2')
    expect(turnPollMock).toHaveBeenCalledWith('s2')
    expect(onCompletedText).toHaveBeenCalledWith('新会话汇报', 'p2', 's2', undefined, true)

    // turn://available 监听用显式会话（s2）过滤：新会话触发 claim
    claimTurnMock.mockClear()
    claimTurnMock.mockResolvedValue(claimResult({ mode: 'retrofill', fullText: '新' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't-new', sessionId: 's2', source: 'notification:T', context: null, createdAt: 1 } })
    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalledWith('t-new', 'chat-room'))

    // 旧会话 s1 的事件不再触发 claim（显式会话已切走，不被 getSessionId 旧值污染）
    claimTurnMock.mockClear()
    handlerFor('turn://available')?.({ payload: { turnId: 't-old', sessionId: 's1', source: 'notification:T', context: null, createdAt: 1 } })
    expect(claimTurnMock).not.toHaveBeenCalled()
    destroy()
  })

  it('N-1: explicitSessionId 随新建/删除会话重置——新会话事件触发、旧会话不触发', async () => {
    const { init, destroy, poll } = make()
    await init()

    // 模拟 createNewSession：新建会话 s3 后显式 poll（ChatView.createNewSession 调用 pollClaimedTurns(id)），
    // 重置 explicitSessionId——否则永久钉旧会话，新会话 turn://available 漏认领
    turnPollMock.mockResolvedValue([])
    await poll('s3')

    // 新会话 s3 事件触发 claim
    claimTurnMock.mockResolvedValue(claimResult({ mode: 'retrofill', fullText: '新' }))
    handlerFor('turn://available')?.({ payload: { turnId: 't-new3', sessionId: 's3', source: 'notification:T', context: null, createdAt: 1 } })
    await vi.waitFor(() => expect(claimTurnMock).toHaveBeenCalledWith('t-new3', 'chat-room'))

    // 旧会话 s1（getSessionId 默认值）事件不触发——explicitSessionId 已重置为 s3，不被 cfg.sessionId 旧值污染
    claimTurnMock.mockClear()
    handlerFor('turn://available')?.({ payload: { turnId: 't-old', sessionId: 's1', source: 'notification:T', context: null, createdAt: 1 } })
    expect(claimTurnMock).not.toHaveBeenCalled()
    destroy()
  })

  it('N-2: poll s2 命中 → onCompletedText 第 3 参为显式会话 s2（写历史用 turn 归属会话）', async () => {
    const { init, destroy, poll } = make()
    await init()

    turnPollMock.mockResolvedValue([{ turnId: 'p2', sessionId: 's2', fullText: '新会话汇报' }])
    claimTurnMock.mockResolvedValue(claimResult({ mode: 'retrofill', fullText: '新会话汇报' }))
    await poll('s2')

    // onCompletedText 收到显式会话 s2（而非 getSessionId 的 s1）——DB 写历史不会跨会话错位
    expect(onCompletedText).toHaveBeenCalledWith('新会话汇报', 'p2', 's2', undefined, true)
    destroy()
  })

  function deferred<T>() {
    let resolve!: (value: T) => void
    const promise = new Promise<T>(r => { resolve = r })
    return { promise, resolve }
  }

  const available = () => handlerFor('turn://available')?.({ payload: { turnId: 'race', sessionId: 's1', source: 'user_message' } })
  const delta = (content: string) => handlerFor('agent://stream')?.({ payload: { request_id: 'race', type: 'TextDelta', content } })
  const finish = () => handlerFor('agent://stream')?.({ payload: { request_id: 'race', type: 'Finish', finish_reason: 'stop' } })
  const textParts = (parts: { kind: string; text?: string }[]) => parts.filter(p => p.kind === 'text').map(p => p.text).join('')

  it.each(['cancel', 'destroy', 'switch'] as const)('ignores claim response after %s', async action => {
    const pending = deferred<ReturnType<typeof claimResult>>()
    claimTurnMock.mockReturnValue(pending.promise)
    turnPollMock.mockResolvedValue([])
    const api = make(); await api.init(); available()
    if (action === 'switch') { await api.poll('s2'); await api.poll('s1') }
    else api[action]()
    pending.resolve(claimResult({ mode: 'retrofill', fullText: 'late' }))
    await pending.promise; await Promise.resolve()
    expect(onCompletedText).not.toHaveBeenCalled()
    expect(onLiveText).not.toHaveBeenCalled()
    api.destroy()
  })

  it.each(['poll', 'claim'] as const)('invalidates pending %s on session switch and return', async phase => {
    const pendingPoll = deferred<{ turnId: string; sessionId: string; fullText: string }[]>()
    const pendingClaim = deferred<ReturnType<typeof claimResult>>()
    turnPollMock.mockReturnValueOnce(pendingPoll.promise).mockResolvedValue([])
    claimTurnMock.mockReturnValue(pendingClaim.promise)
    const api = make(); const old = api.poll('s1')
    if (phase === 'claim') {
      pendingPoll.resolve([{ turnId: 'p', sessionId: 's1', fullText: 'old' }])
      await Promise.resolve(); await Promise.resolve()
    }
    await api.poll('s2'); await api.poll('s1')
    pendingPoll.resolve([{ turnId: 'p', sessionId: 's1', fullText: 'old' }])
    pendingClaim.resolve(claimResult({ mode: 'retrofill', fullText: 'old' }))
    await old
    expect(onCompletedText).not.toHaveBeenCalled()
    if (phase === 'poll') expect(claimTurnMock).not.toHaveBeenCalled()
    api.destroy()
  })

  it.each([1, 2])('unlistens late registration %s after destroy', async registration => {
    const pending = deferred<() => void>()
    const unlisten = vi.fn()
    if (registration === 2) mockListen.mockImplementationOnce(() => vi.fn())
    const asyncListen = mockListen as unknown as ReturnType<typeof vi.fn<() => (() => void) | Promise<() => void>>>
    asyncListen.mockImplementationOnce(() => pending.promise)
    const api = make(); const init = api.init()
    await Promise.resolve()
    api.destroy(); pending.resolve(unlisten); await init
    expect(unlisten).toHaveBeenCalledTimes(1)
    expect(mockListen).toHaveBeenCalledTimes(registration)
  })

  it('keeps repeated live deltas verbatim after handoff', async () => {
    claimTurnMock.mockResolvedValue(claimResult({ partialText: '哈' }))
    const api = make(); await api.init(); available(); await Promise.resolve()
    delta('哈'); delta('哈'); delta('\n'); delta('\n'); finish()
    const call = onCompletedText.mock.calls[0]
    expect(call[0]).toBe('哈哈哈\n\n')
    expect(textParts(call[3])).toBe(call[0])
    api.destroy()
  })

  it.each([
    ['前缀中段', '中段后缀', '前缀中段后缀'],
    ['完整基线', '', '完整基线'],
    ['甲乙丙', '甲乙', '甲乙丙'],
    ['甲乙', '甲乙丙', '甲乙丙'],
  ])('reconciles partial %s with inflight %s in both text and parts', async (partial, inflight, expected) => {
    const pending = deferred<ReturnType<typeof claimResult>>()
    claimTurnMock.mockReturnValue(pending.promise)
    const api = make(); await api.init(); available()
    delta(inflight)
    handlerFor('agent://stream')?.({ payload: { request_id: 'race', type: 'ToolCall', tool_call_id: 'tool', name: 'read', args: '{}' } })
    pending.resolve(claimResult({ partialText: partial })); await pending.promise; await Promise.resolve()
    finish()
    const call = onCompletedText.mock.calls[0]
    expect(call[0]).toBe(expected)
    expect(textParts(call[3])).toBe(expected)
    expect(call[3]).toEqual(expect.arrayContaining([expect.objectContaining({ kind: 'tool' })]))
    api.destroy()
  })

  it.each(['cancel', 'destroy'] as const)('invalidates pending poll on %s', async action => {
    const pending = deferred<{ turnId: string; sessionId: string; fullText: string }[]>()
    turnPollMock.mockReturnValue(pending.promise)
    const api = make(); const poll = api.poll()
    api[action]()
    pending.resolve([{ turnId: 'late', sessionId: 's1', fullText: 'old' }]); await poll
    expect(claimTurnMock).not.toHaveBeenCalled()
    expect(onCompletedText).not.toHaveBeenCalled()
  })

  it('does not render unaccepted inflight data on the next animation frame', async () => {
    const pending = deferred<ReturnType<typeof claimResult>>()
    claimTurnMock.mockReturnValue(pending.promise)
    const api = make(); await api.init(); available(); delta('not accepted')
    await new Promise<void>(resolve => requestAnimationFrame(() => resolve()))
    expect(onLiveText).not.toHaveBeenCalled()
    pending.resolve(claimResult({ accepted: false })); await pending.promise; await Promise.resolve()
    finish()
    expect(onCompletedText).not.toHaveBeenCalled()
    api.destroy()
  })

  it('waits for accepted baseline when Finish arrives during claim', async () => {
    const pending = deferred<ReturnType<typeof claimResult>>()
    claimTurnMock.mockReturnValue(pending.promise)
    const api = make(); await api.init(); available(); delta('尾部'); finish()
    expect(onCompletedText).not.toHaveBeenCalled()
    pending.resolve(claimResult({ mode: 'retrofill', fullText: '完整尾部' }))
    await pending.promise; await Promise.resolve()
    expect(onCompletedText).toHaveBeenCalledTimes(1)
    expect(onCompletedText.mock.calls[0][0]).toBe('完整尾部')
    api.destroy()
  })

  it('destroy 释放监听（unlisten 全部调用）与内存态', async () => {
    const { init, destroy } = make()
    await init()

    const unlisteners = mockListen.mock.results.map((r) => r.value as ReturnType<typeof vi.fn>)
    expect(unlisteners.length).toBeGreaterThanOrEqual(2) // turn://available + agent://stream
    expect(unlisteners.every((u) => typeof u === 'function')).toBe(true)

    destroy()
    for (const u of unlisteners) expect(u).toHaveBeenCalled()
  })
})
