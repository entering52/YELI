// 设置页「感知关怀」只读面板（PR-12）—— 统计分档 / 决策 gate 中文映射 / 延迟素材池 / 空态与降级
// 覆盖：① 今日统计 total + 四档中文标签（含「忽略」档——计数包含最终被忽略的事件）
//      ② 决策列表 gate: null → 「未过门」、gate: 'allow' → 「已投递」+ memory/interaction/timing 中文
//      ③ 延迟素材：payload / kind / 重要度 / 剩余有效时间（由 expiresAt 推算）
//      ④ 空态人话（不显示空白）⑤ 加载失败显示降级提示且不显示错误码（R59）
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'

const mocks = vi.hoisted(() => ({
  animaDeferredCareList: vi.fn(),
  animaCareDecisions: vi.fn(),
  animaPerceptionStats: vi.fn(),
}))

vi.mock('@/api/perception', () => ({
  animaDeferredCareList: mocks.animaDeferredCareList,
  animaCareDecisions: mocks.animaCareDecisions,
  animaPerceptionStats: mocks.animaPerceptionStats,
}))

import PerceptionCarePanel from '@/views/settings/PerceptionCarePanel.vue'

const NOW_SECS = Math.floor(Date.now() / 1000)

function statsDay(total: number, byRoute: Array<{ route: string; count: number }>) {
  return { day: '2026-09-14', total, byRoute }
}

function decision(overrides: Record<string, unknown> = {}) {
  return {
    id: 'd1',
    reason: '深夜仍在工作',
    careLevel: 0.82,
    memory: 'long_term',
    interaction: 'later',
    timing: 'next_conversation',
    confidence: 0.9,
    gate: null as string | null,
    createdAt: 1_700_000_000,
    consumedAt: null as number | null,
    ...overrides,
  }
}

async function mountPanel(): Promise<VueWrapper> {
  const wrapper = mount(PerceptionCarePanel)
  await flushPromises()
  return wrapper
}

describe('PerceptionCarePanel', () => {
  beforeEach(() => {
    mocks.animaDeferredCareList.mockReset()
    mocks.animaCareDecisions.mockReset()
    mocks.animaPerceptionStats.mockReset()
    mocks.animaPerceptionStats.mockResolvedValue(statsDay(0, []))
    mocks.animaCareDecisions.mockResolvedValue([])
    mocks.animaDeferredCareList.mockResolvedValue([])
  })

  it('挂载后并行拉取三张视图（决策取最近 20 条）', async () => {
    await mountPanel()
    expect(mocks.animaPerceptionStats).toHaveBeenCalledTimes(1)
    expect(mocks.animaCareDecisions).toHaveBeenCalledWith(20)
    expect(mocks.animaDeferredCareList).toHaveBeenCalledTimes(1)
  })

  it('今日统计：渲染 total + 四个分档计数与中文标签', async () => {
    mocks.animaPerceptionStats.mockResolvedValue(
      statsDay(12, [
        { route: 'ignore', count: 5 },
        { route: 'short_term', count: 2 },
        { route: 'memory_candidate', count: 3 },
        { route: 'care_llm_queue', count: 2 },
      ]),
    )
    const wrapper = await mountPanel()
    const text = wrapper.text()

    expect(text).toContain('2026-09-14')
    expect(text).toContain('12')
    for (const label of ['忽略', '短期', '记忆候选', '送 LLM']) {
      expect(text).toContain(label)
    }
    expect(wrapper.findAll('.stat-cell')).toHaveLength(4)
    // 「被忽略的事件」也在计数里——系统要能回答"它为什么不说话"
    expect(text).toContain('计数包含「最终被忽略的事件」')
  })

  it('今日统计：total 为 0 → 空态人话（不是空白）', async () => {
    const wrapper = await mountPanel()
    expect(wrapper.find('.block-empty').exists()).toBe(true)
    expect(wrapper.text()).toContain('今天还没有需要关心的事')
    expect(wrapper.findAll('.stat-cell')).toHaveLength(0)
  })

  it('缺失的分档按 0 显示（后端只返回出现过的档，四档顺序固定）', async () => {
    mocks.animaPerceptionStats.mockResolvedValue(statsDay(2, [{ route: 'ignore', count: 2 }]))
    const wrapper = await mountPanel()
    const cells = wrapper.findAll('.stat-cell')

    expect(cells.map((c) => c.text())).toEqual(['2忽略', '0短期', '0记忆候选', '0送 LLM'])
  })

  it('决策列表：gate null → 未过门；allow → 已投递；其余短码给中文', async () => {
    mocks.animaCareDecisions.mockResolvedValue([
      decision({ id: 'a', gate: null }),
      decision({ id: 'b', gate: 'allow', consumedAt: NOW_SECS }),
      decision({ id: 'c', gate: 'cooldown' }),
      decision({ id: 'd', gate: 'hard_block' }),
    ])
    const wrapper = await mountPanel()
    const gates = wrapper.findAll('.item-gate').map((g) => g.text())

    expect(gates).toEqual(['未过门', '已投递', '冷却中', '沉浸状态拦截'])
    // 未过门用中性灰：不是错误态
    expect(wrapper.findAll('.item-gate')[0].classes()).toContain('gate-pending')
    expect(wrapper.findAll('.item-gate')[1].classes()).not.toContain('gate-pending')
  })

  it('决策列表：渲染时间、关心度、记忆/互动/时机中文标签与理由', async () => {
    mocks.animaCareDecisions.mockResolvedValue([decision()])
    const wrapper = await mountPanel()
    const text = wrapper.text()

    expect(text).toContain('关心度 82%')
    expect(text).toContain('长期记忆')
    expect(text).toContain('稍后说')
    expect(text).toContain('下次对话')
    expect(text).toContain('深夜仍在工作')
    // 不使用内部短码原样展示
    expect(text).not.toContain('long_term')
    expect(text).not.toContain('next_conversation')
  })

  it('决策列表为空 → 空态人话', async () => {
    const wrapper = await mountPanel()
    expect(wrapper.text()).toContain('还没有决策记录')
  })

  it('延迟素材池：payload / kind / 重要度 / 剩余有效时间', async () => {
    mocks.animaDeferredCareList.mockResolvedValue([
      {
        id: 'f1', kind: 'long_work_session', payload: '你连续写了很久代码',
        importance: 0.75, createdAt: NOW_SECS - 60, expiresAt: NOW_SECS + 42 * 60,
      },
    ])
    const wrapper = await mountPanel()
    const text = wrapper.text()

    expect(text).toContain('你连续写了很久代码')
    expect(text).toContain('长时间工作')
    expect(text).toContain('重要度 75%')
    // 剩余时间由 expiresAt 推算（跨秒边界 41/42 分钟都算对）
    expect(text).toMatch(/还剩 (41|42) 分钟/)
  })

  it('延迟素材池为空 → 空态人话', async () => {
    const wrapper = await mountPanel()
    expect(wrapper.text()).toContain('素材池是空的')
  })

  it('加载失败：各区块独立降级，显示人话提示且不泄漏错误码', async () => {
    mocks.animaPerceptionStats.mockRejectedValue({ code: 'PERCEPTION_ERROR', message: 'DB 细节' })
    mocks.animaCareDecisions.mockRejectedValue({ code: 'PERCEPTION_ERROR', message: 'DB 细节' })
    mocks.animaDeferredCareList.mockRejectedValue({ code: 'PERCEPTION_ERROR', message: 'DB 细节' })
    const wrapper = await mountPanel()

    expect(wrapper.findAll('.block-error')).toHaveLength(3)
    expect(wrapper.text()).toContain('暂时读不到数据，请稍后重试。')
    expect(wrapper.text()).not.toContain('PERCEPTION_ERROR')
    expect(wrapper.text()).not.toContain('DB 细节')
    // 面板本体仍在（不白屏），刷新按钮可用
    expect(wrapper.find('.panel-refresh').exists()).toBe(true)
  })

  it('刷新按钮重新拉取三张视图', async () => {
    const wrapper = await mountPanel()
    mocks.animaPerceptionStats.mockClear()
    mocks.animaCareDecisions.mockClear()
    mocks.animaDeferredCareList.mockClear()
    mocks.animaPerceptionStats.mockResolvedValue(statsDay(1, [{ route: 'ignore', count: 1 }]))

    await wrapper.find('.panel-refresh').trigger('click')
    await flushPromises()

    expect(mocks.animaPerceptionStats).toHaveBeenCalledTimes(1)
    expect(mocks.animaCareDecisions).toHaveBeenCalledWith(20)
    expect(mocks.animaDeferredCareList).toHaveBeenCalledTimes(1)
    expect(wrapper.text()).toContain('忽略')
  })
})
