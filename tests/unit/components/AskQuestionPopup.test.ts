// ask 结构化提问弹窗（2026-09-13，Claude Code 风格表单态）—— 首个测试
// 覆盖：只消费带 askForm 的载荷（确认态归 ToolConfirmPopup）；单选作答后自动跳题
// 且 tab 变 ☑；多选 toggle；未答完 Submit 禁用；Submit 整卷答案经
// submitToolConfirmation(id, true, false, answers) 回传；备注随 answers.notes；
// 取消发 approved=false；resolved 事件按 toolCallId 清空。
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import type { VueWrapper } from '@vue/test-utils'
import { mockListen } from '../../mocks/tauri-event'

const mocks = vi.hoisted(() => ({
  submitToolConfirmation: vi.fn(() => Promise.resolve()),
}))

vi.mock('@/api/tools', () => ({
  submitToolConfirmation: mocks.submitToolConfirmation,
}))

import AskQuestionPopup from '@/components/AskQuestionPopup.vue'
import { EVENT } from '@/types/events'

type Handler = (e: { payload: unknown }) => void

async function mountPopup(): Promise<{
  wrapper: VueWrapper
  emitEvent: (event: string, payload: unknown) => Promise<void>
}> {
  const handlers = new Map<string, Handler>()
  mockListen.mockImplementation((event: string, cb: Handler) => {
    handlers.set(event, cb)
    return vi.fn()
  })
  const wrapper = mount(AskQuestionPopup, { global: { stubs: { Teleport: true } } })
  await flushPromises()
  return {
    wrapper,
    emitEvent: async (event: string, payload: unknown) => {
      handlers.get(event)?.({ payload })
      await flushPromises()
    },
  }
}

/** 两题表单：Q1 单选（带 preview），Q2 多选 */
const formRequest = {
  toolCallId: 'ask-1',
  name: 'ask',
  args: '{}',
  riskTier: 'confirm',
  sessionGrantable: false,
  askForm: {
    questions: [
      {
        question: '界面布局选哪种？',
        header: '布局',
        multiSelect: false,
        options: [
          { label: '左右分栏', preview: '| 侧边栏 | 主内容区 |' },
          { label: '上下堆叠' },
        ],
      },
      {
        question: '主题要素选哪些？',
        header: '主题',
        multiSelect: true,
        options: [{ label: '深色' }, { label: '高对比' }],
      },
    ],
  },
}

/** 确认态载荷（无 askForm）——本组件不得渲染 */
const confirmRequest = {
  toolCallId: 'tc-9',
  name: 'write',
  args: '{"path":"a.txt"}',
  riskTier: 'confirm',
  sessionGrantable: true,
}

async function emitForm(): Promise<{ wrapper: VueWrapper; emitEvent: (e: string, p: unknown) => Promise<void> }> {
  const ctx = await mountPopup()
  await ctx.emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, formRequest)
  return ctx
}

describe('AskQuestionPopup', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.submitToolConfirmation.mockImplementation(() => Promise.resolve())
  })

  it('带 askForm 的载荷 → 渲染题 tab / 题干 / 选项 / 预览面板', async () => {
    const { wrapper } = await emitForm()
    expect(wrapper.text()).toContain('布局')
    expect(wrapper.text()).toContain('主题')
    expect(wrapper.text()).toContain('Q1 · 界面布局选哪种？')
    expect(wrapper.text()).toContain('左右分栏')
    expect(wrapper.text()).toContain('上下堆叠')
    // 光标在第一个选项 → 预览面板展示其 preview
    expect(wrapper.text()).toContain('| 侧边栏 | 主内容区 |')
    expect(wrapper.text()).toContain('✓ Submit →')
  })

  it('无 askForm 的确认态载荷 → 不渲染（归 ToolConfirmPopup）', async () => {
    const { wrapper, emitEvent } = await mountPopup()
    await emitEvent(EVENT.TOOL_CONFIRM_REQUIRED, confirmRequest)
    expect(wrapper.find('.ask-card').exists()).toBe(false)
  })

  it('单选点击 → 该题 ☑ 并自动跳到下一题；未答完 Submit 禁用', async () => {
    const { wrapper } = await emitForm()
    const submit = () => wrapper.findAll('button').find(b => b.text().includes('Submit'))!

    expect(submit().attributes('disabled')).toBeDefined()

    // 点击 Q1 的「左右分栏」
    await wrapper.findAll('.ask-option')[0].trigger('click')
    await flushPromises()

    // 自动跳到 Q2
    expect(wrapper.text()).toContain('Q2 · 主题要素选哪些？')
    // Q1 tab 已答（☑）
    const tabs = wrapper.findAll('.ask-tab')
    expect(tabs[0].text()).toContain('☑')
    expect(tabs[1].text()).toContain('□')
    // 多选题未作答 → Submit 仍禁用
    expect(submit().attributes('disabled')).toBeDefined()
  })

  it('多选 toggle 两项 → Submit 整卷答案回传（selected 含两项）', async () => {
    const { wrapper } = await emitForm()
    // 答 Q1
    await wrapper.findAll('.ask-option')[1].trigger('click')
    await flushPromises()
    // Q2 多选：两项都选
    const opts = wrapper.findAll('.ask-option')
    await opts[0].trigger('click')
    await opts[1].trigger('click')
    await flushPromises()

    const submit = wrapper.findAll('button').find(b => b.text().includes('Submit'))!
    expect(submit.attributes('disabled')).toBeUndefined()
    await submit.trigger('click')
    await flushPromises()

    expect(mocks.submitToolConfirmation).toHaveBeenCalledWith('ask-1', true, false, {
      answers: [
        { question: '界面布局选哪种？', selected: ['上下堆叠'] },
        { question: '主题要素选哪些？', selected: ['深色', '高对比'] },
      ],
    })
    // 提交后弹窗关闭
    expect(wrapper.find('.ask-card').exists()).toBe(false)
  })

  it('多选再点一次 = 取消勾选（selected 移除）', async () => {
    const { wrapper } = await emitForm()
    await wrapper.findAll('.ask-option')[0].trigger('click') // Q1 答完跳 Q2
    await flushPromises()
    const opt = wrapper.findAll('.ask-option')[0]
    await opt.trigger('click')
    await opt.trigger('click')
    await flushPromises()
    // Q2 未选中任何项 → Submit 禁用
    const submit = wrapper.findAll('button').find(b => b.text().includes('Submit'))!
    expect(submit.attributes('disabled')).toBeDefined()
  })

  it('按 n 开备注框 → 备注随 answers.notes 回传', async () => {
    const { wrapper } = await emitForm()
    // 键盘 n 开备注
    await wrapper.find('.ask-card').trigger('keydown', { key: 'n' })
    await flushPromises()
    const textarea = wrapper.find('textarea')
    expect(textarea.exists()).toBe(true)
    await textarea.setValue('先做布局')

    // 作答并提交
    await wrapper.findAll('.ask-option')[0].trigger('click')
    await flushPromises()
    await wrapper.findAll('.ask-option')[0].trigger('click')
    await flushPromises()
    await wrapper.findAll('button').find(b => b.text().includes('Submit'))!.trigger('click')
    await flushPromises()

    expect(mocks.submitToolConfirmation).toHaveBeenCalledWith(
      'ask-1',
      true,
      false,
      expect.objectContaining({ notes: '先做布局' }),
    )
  })

  it('取消 → submitToolConfirmation(id, false)，不带 answers', async () => {
    const { wrapper } = await emitForm()
    await wrapper.findAll('button').find(b => b.text() === '取消')!.trigger('click')
    await flushPromises()
    expect(mocks.submitToolConfirmation).toHaveBeenCalledWith('ask-1', false)
    expect(mocks.submitToolConfirmation.mock.calls[0]).toHaveLength(2)
  })

  it('tool://confirm-resolved 按 toolCallId 匹配清空（跨窗口收尾）', async () => {
    const { wrapper, emitEvent } = await emitForm()
    expect(wrapper.find('.ask-card').exists()).toBe(true)

    await emitEvent(EVENT.TOOL_CONFIRM_RESOLVED, {
      toolCallId: 'other',
      approved: true,
      reason: 'answered',
    })
    expect(wrapper.find('.ask-card').exists()).toBe(true)

    await emitEvent(EVENT.TOOL_CONFIRM_RESOLVED, {
      toolCallId: 'ask-1',
      approved: true,
      reason: 'answered',
    })
    expect(wrapper.find('.ask-card').exists()).toBe(false)
  })

  // ── 监听器生命周期（2026-09-16，X-1 竞态修复；R47 卸载必须 unlisten）──

  it('正常路径：卸载时释放所有已注册监听器', async () => {
    const unlistens = [vi.fn(), vi.fn()]
    let i = 0
    mockListen.mockImplementation(() => Promise.resolve(unlistens[i++]))
    const wrapper = mount(AskQuestionPopup, { global: { stubs: { Teleport: true } } })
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
    const wrapper = mount(AskQuestionPopup, { global: { stubs: { Teleport: true } } })
    await flushPromises()

    // 两个 listen 均未 resolve 时卸载（旧实现此处空跑，随后 resolve 的监听器永久泄漏）
    wrapper.unmount()
    resolvers.forEach((resolve, idx) => resolve(unlistens[idx]))
    await flushPromises()

    expect(unlistens[0]).toHaveBeenCalledTimes(1)
    expect(unlistens[1]).toHaveBeenCalledTimes(1)
  })
})
