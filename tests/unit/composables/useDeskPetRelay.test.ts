// useDeskPetRelay（hub 侧）：桌宠转发 → 执行 → 流式 / 完成 / 报错 / 取消回传；回合没起来也要有结局
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { defineComponent, ref, nextTick } from 'vue'
import { mount, type VueWrapper } from '@vue/test-utils'
import { mockEmit } from '../../mocks/tauri-event'
import { useDeskPetRelay, DESKPET_STREAM_THROTTLE_MS, type DeskPetRelayChat } from '@/composables/useDeskPetRelay'
import { DESKPET_BUSY_TEXT, DESKPET_NOT_SENT_TEXT, type DeskPetReplyPayload } from '@/core/deskpetRelay'
import type { TurnEnd } from '@/composables/useChat'
import type { ChatEntry } from '@/core/chatFlow'
import { EVENT } from '@/types/events'

function makeChat() {
  const chat: DeskPetRelayChat = {
    isSending: ref(false),
    liveText: ref(''),
    bubbleMessage: ref(''),
    turnEnd: ref<TurnEnd | null>(null),
    chatInputText: ref(''),
    chatHistory: ref<ChatEntry[]>([]),
    sendMessage: vi.fn(async () => { chat.isSending.value = true }),
  }
  return chat
}
let seq = 0
const end = (kind: TurnEnd['kind'], message = ''): TurnEnd => ({ seq: ++seq, kind, message })

let wrapper: VueWrapper | null = null
function host(chat: DeskPetRelayChat) {
  let api!: ReturnType<typeof useDeskPetRelay>
  wrapper = mount(defineComponent({ setup() { api = useDeskPetRelay(chat); return () => null } }))
  return api
}
const replies = (): DeskPetReplyPayload[] =>
  mockEmit.mock.calls.filter(c => c[0] === EVENT.DESKPET_CHAT_REPLY).map(c => c[1] as DeskPetReplyPayload)

describe('useDeskPetRelay', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    mockEmit.mockReset()
    mockEmit.mockImplementation(() => Promise.resolve())
  })
  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
    vi.useRealTimers()
  })

  it('转发执行一个 forwarded 回合，流式文本节流回传，完成后带上最终回复', async () => {
    const chat = makeChat()
    const relay = host(chat)
    await relay.onForward({ relayId: 'r1', text: '讲个笑话' })
    expect(chat.sendMessage).toHaveBeenCalledWith('forwarded')
    expect(chat.chatInputText.value).toBe('讲个笑话')

    chat.bubbleMessage.value = '🤔 正在思考…'
    await nextTick()
    chat.liveText.value = '从前'
    await nextTick()
    chat.liveText.value = '从前有座山'
    await nextTick()
    vi.advanceTimersByTime(DESKPET_STREAM_THROTTLE_MS)
    expect(replies(), '碎 chunk 没有合并').toEqual([{ relayId: 'r1', phase: 'streaming', text: '从前有座山' }])

    chat.isSending.value = false
    chat.turnEnd.value = end('done')
    await nextTick()
    expect(replies().at(-1)).toEqual({ relayId: 'r1', phase: 'done', text: '从前有座山' })
  })

  it('报错 / 取消：终态带提示文本；本轮之前的 turnEnd 不算数', async () => {
    const chat = makeChat()
    chat.turnEnd.value = end('done') // 上一回合（hub 自己的）留下的终态
    const relay = host(chat)
    await relay.onForward({ relayId: 'r2', text: 'hi' })
    expect(replies(), '旧回合的终态被当成本轮结束').toEqual([])

    chat.turnEnd.value = end('error', 'API Key 好像失效了')
    await nextTick()
    expect(replies().at(-1)).toEqual({ relayId: 'r2', phase: 'error', text: 'API Key 好像失效了' })

    chat.isSending.value = false
    await relay.onForward({ relayId: 'r3', text: 'again' })
    chat.turnEnd.value = end('cancelled')
    await nextTick()
    expect(replies().at(-1)).toMatchObject({ relayId: 'r3', phase: 'cancelled' })
  })

  it('hub 正在回别的话：立即回「忙」，不发起回合', async () => {
    const chat = makeChat()
    chat.isSending.value = true
    const relay = host(chat)
    await relay.onForward({ relayId: 'r4', text: '在吗' })
    expect(chat.sendMessage).not.toHaveBeenCalled()
    expect(replies()).toEqual([{ relayId: 'r4', phase: 'error', text: DESKPET_BUSY_TEXT }])
  })

  it('回合没起来（sendMessage 返回但没在发送、也没有终态）或抛错：给桌宠明确失败，不留正在思考', async () => {
    const chat = makeChat()
    chat.sendMessage = vi.fn(async () => {})
    const relay = host(chat)
    await relay.onForward({ relayId: 'r5', text: 'x' })
    expect(replies().at(-1)).toEqual({ relayId: 'r5', phase: 'error', text: DESKPET_NOT_SENT_TEXT })

    chat.sendMessage = vi.fn(async () => { throw new Error('boom') })
    await relay.onForward({ relayId: 'r6', text: 'y' })
    expect(replies().at(-1)).toEqual({ relayId: 'r6', phase: 'error', text: DESKPET_NOT_SENT_TEXT })
  })

  it('发起前失败（sendMessage 内同步打出终态）：直接回传那条提示', async () => {
    const chat = makeChat()
    chat.sendMessage = vi.fn(async () => { chat.turnEnd.value = end('error', '还没有配置 AI 引擎哦') })
    const relay = host(chat)
    await relay.onForward({ relayId: 'r7', text: 'z' })
    expect(replies().at(-1)).toEqual({ relayId: 'r7', phase: 'error', text: '还没有配置 AI 引擎哦' })
    expect(replies().filter(r => r.relayId === 'r7'), '同一轮只能收尾一次').toHaveLength(1)
  })

  it('不是本 composable 发起的 hub 回合，不往桌宠回传任何东西', async () => {
    const chat = makeChat()
    host(chat)
    chat.liveText.value = 'hub 自己的回复'
    await nextTick()
    vi.advanceTimersByTime(DESKPET_STREAM_THROTTLE_MS)
    chat.turnEnd.value = end('done')
    await nextTick()
    expect(replies()).toEqual([])
  })
})
