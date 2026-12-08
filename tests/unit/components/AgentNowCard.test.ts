import { afterEach, beforeEach, describe, it, expect, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import AgentNowCard from '@/views/agent-space/AgentNowCard.vue'

const base = {
  phase: 'idle' as 'idle' | 'busy' | 'pending',
  busy: false,
  step: null,
  tool: null,
  agentState: '',
  doneCount: 2,
  totalCount: 5,
  activeCount: 1,
  availableCount: null as number | null,
}

beforeEach(() => { vi.useFakeTimers() })
afterEach(() => { vi.useRealTimers() })

describe('AgentNowCard · 状态芯片（工作台里唯一的文字状态出处）', () => {
  it('空闲：芯片「空闲」、STANDBY、统计行显示完成数与「—」', () => {
    const w = mount(AgentNowCard, { props: base })
    expect(w.get('.state-chip').text()).toBe('空闲')
    expect(w.get('.state-chip').classes()).toContain('idle')
    expect(w.get('.now-label').text()).toContain('STANDBY')
    expect(w.get('.workspace-stats').text()).toContain('2 / 5')
    expect(w.findAll('.workspace-stats dd')[2].text()).toBe('—')
    expect(w.classes()).toContain('is-idle')
    expect(w.find('.now-timer').exists()).toBe(false)
  })

  it('工具调用 / 表达中 / 思考中 / 等待确认 四条分支', () => {
    const tooling = mount(AgentNowCard, { props: { ...base, phase: 'busy', busy: true, tool: { toolName: 'web_search', toolArgs: 'q', sessionId: 's' } } })
    expect(tooling.get('.state-chip').text()).toBe('工具调用')
    expect(tooling.get('.tname').text()).toBe('web_search')
    const speaking = mount(AgentNowCard, { props: { ...base, phase: 'busy', busy: true, agentState: 'speaking' } })
    expect(speaking.get('.state-chip').text()).toBe('表达中')
    const thinking = mount(AgentNowCard, { props: { ...base, phase: 'busy', busy: true, agentState: 'thinking' } })
    expect(thinking.get('.state-chip').text()).toBe('思考中')
    expect(thinking.get('.targs').text()).toBe('思考中…')
    const pending = mount(AgentNowCard, { props: { ...base, phase: 'pending' } })
    expect(pending.get('.state-chip').text()).toBe('等待确认')
    expect(pending.get('.now-label').text()).toContain('REVIEW')
    expect(pending.get('.now-goal').text()).toContain('等待你确认')
  })

  it('可用 Agent 数、活跃委托数照实显示', () => {
    const w = mount(AgentNowCard, { props: { ...base, availableCount: 3, activeCount: 2 } })
    const dd = w.findAll('.workspace-stats dd').map(el => el.text())
    expect(dd).toEqual(['2 / 5', '2', '3'])
  })
})

describe('AgentNowCard · 步骤 pips', () => {
  const mountWith = (stepIndex: number, stepTotal: number) => mount(AgentNowCard, {
    props: { ...base, phase: 'busy', busy: true, step: { stepIndex, stepTotal, stepTitle: 'x', goalTitle: 'g', sessionId: 's' } },
  })

  it('≤ 16 步每步一格：已完成 done / 当前 current / 其余空', () => {
    const w = mountWith(1, 3)
    expect(w.findAll('.pip').map(p => p.classes().filter(c => c !== 'pip')[0] ?? '')).toEqual(['done', 'current', ''])
    expect(w.get('.now-goal').text()).toContain('2/3')
  })

  it('> 16 步按比例压到 16 格，且最多只有一格 current', () => {
    const w = mountWith(10, 40)
    const cells = w.findAll('.pip')
    expect(cells).toHaveLength(16)
    expect(cells.filter(p => p.classes().includes('current'))).toHaveLength(1)
    expect(cells.filter(p => p.classes().includes('done'))).toHaveLength(4)
  })
})

describe('AgentNowCard · 计时器', () => {
  it('只在 busy 期间起定时器、每秒跳一次；回到空闲即停；卸载不留定时器', async () => {
    const w = mount(AgentNowCard, { props: base })
    expect(vi.getTimerCount()).toBe(0)

    await w.setProps({ phase: 'busy', busy: true })
    expect(w.get('.now-timer').text()).toBe('0:00')
    await vi.advanceTimersByTimeAsync(3000)
    expect(w.get('.now-timer').text()).toBe('0:03')

    await w.setProps({ phase: 'idle', busy: false })
    expect(vi.getTimerCount()).toBe(0)

    await w.setProps({ phase: 'busy', busy: true })
    expect(vi.getTimerCount()).toBe(1)
    w.unmount()
    expect(vi.getTimerCount()).toBe(0)
  })
})
