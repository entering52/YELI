// useDeskPetBubble：发送即「正在思考...」→ 按 relayId 接收 hub 回流 → 终态停留后收起；
// 流式中手动关闭 → 本轮后续 chunk / 终态都不再弹出，下一次发送恢复；报错 / 取消及时替换「正在思考...」
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { defineComponent, ref, nextTick } from 'vue'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { mockEmit } from '../../mocks/tauri-event'
import { useDeskPetBubble, DESKPET_ERROR_HOLD_MS } from '@/composables/useDeskPetBubble'
import { DESKPET_THINKING_TEXT, DESKPET_NOT_SENT_TEXT, DESKPET_CANCELLED_TEXT, replyHoldMs } from '@/core/deskpetRelay'
import { EVENT } from '@/types/events'

const chat = {
  liveText: ref(''),
  liveEntryId: ref<string | null>(null),
  bubbleMessage: ref(''),
  clearBubbleMessage: vi.fn(() => { chat.bubbleMessage.value = '' }),
}

let wrapper: VueWrapper | null = null
function host() {
  let api!: ReturnType<typeof useDeskPetBubble>
  wrapper = mount(defineComponent({ setup() { api = useDeskPetBubble(chat); return () => null } }))
  return api
}

async function sendAndGetId(api: ReturnType<typeof useDeskPetBubble>, text = '你好'): Promise<string> {
  mockEmit.mockClear()
  await api.send(text)
  const call = mockEmit.mock.calls.find(c => c[0] === EVENT.DESKPET_CHAT_MESSAGE)
  expect(call, '没有转发给 hub').toBeTruthy()
  return (call![1] as { relayId: string }).relayId
}

describe('useDeskPetBubble', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    chat.liveText.value = ''
    chat.liveEntryId.value = null
    chat.bubbleMessage.value = ''
    chat.clearBubbleMessage.mockClear()
    mockEmit.mockReset()
  })
  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
    vi.useRealTimers()
  })

  it('发送即显示「正在思考...」，载荷带 relayId 与原文', async () => {
    const api = host()
    const id = await sendAndGetId(api, '  帮我查天气  ')
    expect(mockEmit).toHaveBeenCalledWith(EVENT.DESKPET_CHAT_MESSAGE, { relayId: id, text: '帮我查天气' })
    expect(api.visible.value).toBe(true)
    expect(api.message.value).toBe(DESKPET_THINKING_TEXT)
  })

  it('流式 → 完成：气泡跟随，完成后按字数停留再收起；其它 relayId 的迟到回调被丢弃', async () => {
    const api = host()
    const id = await sendAndGetId(api)
    api.onReply({ relayId: id, phase: 'streaming', text: '你' })
    expect(api.message.value).toBe('你')
    api.onReply({ relayId: 'stale', phase: 'error', text: '旧轮次报错' })
    expect(api.message.value, '跨轮次回调覆盖了当前轮').toBe('你')

    api.onReply({ relayId: id, phase: 'done', text: '你好呀主人' })
    expect(api.message.value).toBe('你好呀主人')
    api.onReply({ relayId: id, phase: 'streaming', text: '迟到的 chunk' })
    expect(api.message.value, '终态之后的同轮消息不得改写').toBe('你好呀主人')

    vi.advanceTimersByTime(replyHoldMs('你好呀主人') - 1)
    expect(api.visible.value).toBe(true)
    vi.advanceTimersByTime(1)
    await nextTick()
    expect(api.visible.value).toBe(false)
  })

  it('报错 / 取消立刻替换掉「正在思考...」，不残留', async () => {
    const api = host()
    const id = await sendAndGetId(api)
    api.onReply({ relayId: id, phase: 'error', text: 'API Key 好像失效了' })
    expect(api.message.value).toBe('API Key 好像失效了')
    vi.advanceTimersByTime(DESKPET_ERROR_HOLD_MS)
    expect(api.visible.value).toBe(false)

    const id2 = await sendAndGetId(api)
    api.onReply({ relayId: id2, phase: 'cancelled', text: '' })
    expect(api.message.value).toBe(DESKPET_CANCELLED_TEXT)
  })

  it('emit 失败：气泡直接给出「没能发出去」，不卡在正在思考', async () => {
    const api = host()
    vi.spyOn(console, 'warn').mockImplementation(() => {})
    mockEmit.mockRejectedValueOnce(new Error('hub 不在'))
    expect(await api.send('在吗')).toBe(false)
    expect(api.message.value).toBe(DESKPET_NOT_SENT_TEXT)
  })

  it('流式中手动关闭：后续 chunk 与终态都不再弹出；下一次发送恢复显示', async () => {
    const api = host()
    const id = await sendAndGetId(api)
    api.onReply({ relayId: id, phase: 'streaming', text: '一段很长的' })
    api.close()
    expect(api.visible.value).toBe(false)
    expect(chat.clearBubbleMessage).toHaveBeenCalled()

    api.onReply({ relayId: id, phase: 'streaming', text: '一段很长的回复还在继续' })
    expect(api.visible.value, '后续 chunk 把关掉的气泡重新顶开了').toBe(false)
    api.onReply({ relayId: id, phase: 'done', text: '一段很长的回复还在继续，完' })
    expect(api.visible.value, '终态把关掉的气泡重新顶开了').toBe(false)

    await sendAndGetId(api, '下一句')
    expect(api.visible.value).toBe(true)
    expect(api.message.value).toBe(DESKPET_THINKING_TEXT)
  })

  it('关闭期间本地出现新的独立气泡（摸头互动）照常显示', async () => {
    const api = host()
    const id = await sendAndGetId(api)
    api.onReply({ relayId: id, phase: 'streaming', text: '回复中' })
    api.close()
    chat.bubbleMessage.value = '嗯~ 摸头会长不高的啦！'
    await nextTick()
    expect(api.visible.value).toBe(true)
    expect(api.message.value).toBe('嗯~ 摸头会长不高的啦！')
  })

  it('订阅回流：格式不对的载荷被忽略', async () => {
    const api = host()
    const id = await sendAndGetId(api)
    await api.listenReplies()
    await flushPromises()
    api.onReply({ relayId: id, phase: 'streaming', text: 'ok' })
    expect(api.message.value).toBe('ok')
  })
})
