// 工具确认弹窗（四选回应 + 命令白名单「始终允许此命令」）—— 本组件首个测试（2026-09-12）
// 覆盖：两个「不再询问」按钮的可用性**完全由 Rust 下发的 payload 决定**
// （sessionGrantable / canonicalCommand），前端不得按工具名硬编码；
// 「始终允许此命令」只发 rememberCommand 布尔量（不传命令文本）；
// 「会话始终允许」仍走 grantToolApproval；resolved 事件按 toolCallId 清空 pending。
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import type { VueWrapper } from '@vue/test-utils'
import { mockListen } from '../../mocks/tauri-event'

const mocks = vi.hoisted(() => ({
  submitToolConfirmation: vi.fn(() => Promise.resolve()),
  grantToolApproval: vi.fn(() => Promise.resolve()),
  configGet: vi.fn(() => Promise.resolve('s-1')),
}))

vi.mock('@/api/tools', () => ({
  submitToolConfirmation: mocks.submitToolConfirmation,
  grantToolApproval: mocks.grantToolApproval,
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: mocks.configGet }),
}))

import ToolConfirmPopup from '@/components/ToolConfirmPopup.vue'
import { EVENT } from '@/types/events'

type Handler = (e: { payload: unknown }) => void

/** 挂载并捕获本组件注册的事件处理器（stub Teleport 以便在 wrapper 内查询 DOM）
 *  attachToBody：需要断言焦点时**必须**传 true —— 不挂到 document.body 时
 *  wrapper 渲染在游离节点上，jsdom 的 focus() 对游离元素是 no-op，
 *  会得到 activeElement === body 的假阴性（与产品行为无关）。 */
async function mountPopup(attachToBody = false): Promise<{
  wrapper: VueWrapper
  emitEvent: (event: string, payload: unknown) => Promise<void>
}> {
  const handlers = new Map<string, Handler>()
  mockListen.mockImplementation((event: string, cb: Handler) => {
    handlers.set(event, cb)
    return vi.fn()
  })
  const wrapper = mount(ToolConfirmPopup, {
    ...(attachToBody ? { attachTo: document.body } : {}),
    global: { stubs: { Teleport: true } },
  })
  await flushPromises()
  return {
    wrapper,
    emitEvent: async (event: string, payload: unknown) => {
      handlers.get(event)?.({ payload })
      await flushPromises()
    },
  }
}

/** bash：命令类工具 —— 不可会话 grant，但可「始终允许此命令」（Rust 下发 canonicalCommand） */
const bashRequest = {
  toolCallId: 'tc-1',
  name: 'bash',
  args: '{"command":"powershell -Command x"}',
  riskTier: 'confirm',
  sessionGrantable: false,
  canonicalCommand: 'powershell -Command x',
}

/** 普通 Confirm 工具（write/shell/…）：可会话 grant，无命令白名单 */
const writeRequest = {
  toolCallId: 'tc-w',
  name: 'write',
  args: '{"path":"a.txt"}',
  riskTier: 'confirm',
  sessionGrantable: true,
}

/** ask：无条件确认门，两种「不再询问」都不可用 */
const askRequest = {
  toolCallId: 'tc-3',
  name: 'ask',
  args: '{"question":"继续吗"}',
  riskTier: 'confirm',
  sessionGrantable: false,
}

function buttonTexts(wrapper: VueWrapper): string[] {
  return wrapper.findAll('button').map(b => b.text())
}

async function clickButton(wrapper: VueWrapper, text: string): Promise<void> {
  const btn = wrapper.findAll('button').find(b => b.text() === text)
  expect(btn, `应存在按钮「${text}」`).toBeTruthy()
  await btn!.trigger('click')
  await flushPromises()
}

describe('ToolConfirmPopup', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.submitToolConfirmation.mockImplementation(() => Promise.resolve())
    mocks.grantToolApproval.mockImplementation(() => Promise.resolve())
    mocks.configGet.mockImplementation(() => Promise.resolve('s-1'))
  })

  it('bash（sessionGrantable=false + canonicalCommand）→ 无「会话始终允许」，有「始终允许此命令」', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, bashRequest)

    expect(buttonTexts(wrapper)).toEqual(['拒绝', '允许一次', '始终允许此命令'])
    expect(wrapper.text()).toContain('将要记住的命令')
    expect(wrapper.text()).toContain('powershell -Command x')
  })

  it('普通 Confirm 工具（sessionGrantable=true，无 canonicalCommand）→ 有「会话始终允许」', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, writeRequest)

    expect(buttonTexts(wrapper)).toEqual(['拒绝', '允许一次', '会话始终允许'])
    expect(wrapper.text()).not.toContain('将要记住的命令')
  })

  it('ask（两者皆 false）→ 仅拒绝 / 允许一次', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, askRequest)

    expect(buttonTexts(wrapper)).toEqual(['拒绝', '允许一次'])
  })

  it('按钮可用性只看 payload，与工具名无关（后端策略唯一真相源）', async () => {
    // 名为 bash 但后端声明可会话 grant → 渲染「会话始终允许」（前端不得按名字砍按钮）
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, {
      ...bashRequest,
      sessionGrantable: true,
      canonicalCommand: undefined,
    })
    expect(buttonTexts(wrapper)).toEqual(['拒绝', '允许一次', '会话始终允许'])

    // 名为 write 但后端带 canonicalCommand → 渲染「始终允许此命令」（与会话 grant 并存，
    // 两个开关相互独立，各自只看自己的 payload 字段）
    const second = await mountPopup()
    await second.emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, {
      ...writeRequest,
      canonicalCommand: 'write a.txt',
    })
    expect(buttonTexts(second.wrapper)).toEqual([
      '拒绝',
      '允许一次',
      '会话始终允许',
      '始终允许此命令',
    ])
  })

  it('「始终允许此命令」→ submitToolConfirmation(id, true, true) 且不调 grantToolApproval', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, bashRequest)

    await clickButton(wrapper, '始终允许此命令')

    expect(mocks.submitToolConfirmation).toHaveBeenCalledWith('tc-1', true, true)
    expect(mocks.grantToolApproval).not.toHaveBeenCalled()
    // 回应后弹窗关闭
    expect(wrapper.findAll('button')).toHaveLength(0)
  })

  it('拒绝 / 允许一次 → rememberCommand 缺省（false）', async () => {
    const first = await mountPopup()
    await first.emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, bashRequest)
    await clickButton(first.wrapper, '拒绝')
    expect(mocks.submitToolConfirmation).toHaveBeenCalledWith('tc-1', false)
    expect(mocks.submitToolConfirmation.mock.calls[0]).toHaveLength(2)

    mocks.submitToolConfirmation.mockClear()
    const second = await mountPopup()
    await second.emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, bashRequest)
    await clickButton(second.wrapper, '允许一次')
    // 只传两个参数 → api 层缺省 rememberCommand=false（Rust 侧同样默认不落盘）
    expect(mocks.submitToolConfirmation).toHaveBeenCalledWith('tc-1', true)
    expect(mocks.submitToolConfirmation.mock.calls[0]).toHaveLength(2)
  })

  it('「会话始终允许」→ 先写 session grant（sessionId 取自配置）再批准一次', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, writeRequest)

    await clickButton(wrapper, '会话始终允许')

    expect(mocks.configGet).toHaveBeenCalledWith('session.activeId')
    expect(mocks.grantToolApproval).toHaveBeenCalledWith('s-1', 'write')
    expect(mocks.submitToolConfirmation).toHaveBeenCalledWith('tc-w', true)
    // 会话级路径不带 rememberCommand（不得落盘），且 grant 先于批准
    expect(mocks.submitToolConfirmation.mock.calls[0]).toHaveLength(2)
    expect(mocks.grantToolApproval.mock.invocationCallOrder[0]).toBeLessThan(
      mocks.submitToolConfirmation.mock.invocationCallOrder[0],
    )
  })

  it('grant 写入失败 → 降级为允许一次（仍批准，不阻塞）', async () => {
    mocks.grantToolApproval.mockImplementation(() => Promise.reject(new Error('降级')))
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, writeRequest)

    await clickButton(wrapper, '会话始终允许')

    expect(mocks.submitToolConfirmation).toHaveBeenCalledWith('tc-w', true)
    expect(mocks.submitToolConfirmation.mock.calls[0]).toHaveLength(2)
    expect(warn).toHaveBeenCalled()
    warn.mockRestore()
  })

  it('tool://confirm-resolved 按 toolCallId 匹配清空 pending（跨窗口收尾）', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, bashRequest)

    // 不匹配的 id 不清空
    await emitEvent(EVENT.TOOL_CONFIRM_RESOLVED, {
      toolCallId: 'other',
      approved: true,
      reason: 'answered',
    })
    expect(wrapper.findAll('button').length).toBeGreaterThan(0)

    // 匹配的 id 清空
    await emitEvent(EVENT.TOOL_CONFIRM_RESOLVED, {
      toolCallId: 'tc-1',
      approved: true,
      reason: 'answered',
    })
    expect(wrapper.findAll('button')).toHaveLength(0)
  })

  // ── 监听器生命周期（2026-09-16，X-1 竞态修复；R47 卸载必须 unlisten）──

  it('正常路径：卸载时释放所有已注册监听器', async () => {
    const unlistens = [vi.fn(), vi.fn()]
    let i = 0
    mockListen.mockImplementation(() => Promise.resolve(unlistens[i++]))
    const wrapper = mount(ToolConfirmPopup, { global: { stubs: { Teleport: true } } })
    await flushPromises()
    // 挂载存活期间不释放
    expect(unlistens.every(fn => fn.mock.calls.length === 0)).toBe(true)

    wrapper.unmount()
    expect(unlistens[0]).toHaveBeenCalledTimes(1)
    expect(unlistens[1]).toHaveBeenCalledTimes(1)
  })

  it('竞态：卸载先于 listen resolve → 迟到的 unlisten 立即执行，不泄漏', async () => {
    const unlistens = [vi.fn(), vi.fn()]
    const resolvers: Array<(fn: () => void) => void> = []
    mockListen.mockImplementation(
      () => new Promise<() => void>(resolve => { resolvers.push(resolve) }),
    )
    const wrapper = mount(ToolConfirmPopup, { global: { stubs: { Teleport: true } } })
    await flushPromises()

    // 两个 listen 均未 resolve 时卸载（旧实现此处空跑，随后 resolve 的监听器永久泄漏）
    wrapper.unmount()
    resolvers.forEach((resolve, idx) => resolve(unlistens[idx]))
    await flushPromises()

    expect(unlistens[0]).toHaveBeenCalledTimes(1)
    expect(unlistens[1]).toHaveBeenCalledTimes(1)
  })
})

// ── 键盘可达性（2026-09-25）──
// 本弹窗是工具执行确认门。此前只有 role=dialog + aria-modal，无聚焦、无按键处理
// ⇒ 只用键盘/读屏的用户完全无法回应，只能等 Rust 侧 30s 超时 fail-closed 拒绝。
// 这三条锁住的是「安全门的失败方向必须朝安全侧」，不是普通 a11y 加分项。
describe('ToolConfirmPopup · 键盘可达性', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.submitToolConfirmation.mockImplementation(() => Promise.resolve())
  })

  it('弹窗出现后焦点进入卡片（tabindex=-1），键盘用户可直接接续操作', async () => {
    // attachToBody=true：焦点断言要求元素在 document 内（见 mountPopup 注释）
    const { wrapper, emitEvent } = await mountPopup(true)
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, bashRequest)
    await flushPromises()

    const card = wrapper.find('.confirm-card')
    expect(card.attributes('tabindex')).toBe('-1')
    expect(document.activeElement).toBe(card.element)
    wrapper.unmount()
  })

  it('Escape = 拒绝（approved=false），与 Rust 30s 超时的 fail-closed 语义一致', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, bashRequest)

    await wrapper.find('.confirm-card').trigger('keydown', { key: 'Escape' })
    await flushPromises()

    expect(mocks.submitToolConfirmation).toHaveBeenCalledTimes(1)
    expect(mocks.submitToolConfirmation).toHaveBeenCalledWith('tc-1', false)
  })

  it('Escape 不清 pending 于未应答状态：已应答后重复按 Escape 不再发第二次回应', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, bashRequest)

    const card = wrapper.find('.confirm-card')
    await card.trigger('keydown', { key: 'Escape' })
    await flushPromises()
    await card.trigger('keydown', { key: 'Escape' })
    await flushPromises()

    expect(mocks.submitToolConfirmation).toHaveBeenCalledTimes(1)
  })

  it('Enter **不**被绑成「允许一次」——确认门不能离放行只差一次按键', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, bashRequest)

    await wrapper.find('.confirm-card').trigger('keydown', { key: 'Enter' })
    await flushPromises()

    expect(mocks.submitToolConfirmation).not.toHaveBeenCalled()
  })
})
