import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import AgentDelegationList from '@/views/agent-space/AgentDelegationList.vue'
import type { DelegationItem, DelegationRecord, TodoState } from '@/views/agent-space/types'

const d = (over: Partial<DelegationItem>): DelegationItem => ({
  taskId: 't', adapterName: 'claude_code', objective: '修一个 bug', status: 'running',
  startedAt: 1, elapsedSecs: 65, summary: null, progress: null, ...over,
})

const record = (over: Partial<DelegationRecord>): DelegationRecord => ({
  task_id: 't', session_id: 's', origin_thread_id: null, adapter_name: 'claude', objective: 'o',
  workspace_root: 'D:/w', status: 'running', started_at: 1, native_session_id: null,
  native_background_id: null, native_log_path: null, summary: null, transcript_path: null, errors: [], ...over,
})

const todoState = {
  plan_title: 'P', plan_goal: 'G',
  steps: [{ id: 's1', title: '绑定的步骤', status: 'in_progress', order: 0, exec_task_id: 'running-1' }],
  todos: [],
} as unknown as TodoState

describe('AgentDelegationList', () => {
  it('没有委托时整块不渲染', () => {
    const w = mount(AgentDelegationList, { props: { delegations: [], todoState: null, records: [] } })
    expect(w.find('.sec').exists()).toBe(false)
  })

  it('running 优先，其余按开始时间降序；计数文案走「活跃」', () => {
    const w = mount(AgentDelegationList, {
      props: {
        todoState: null,
        records: [],
        delegations: [
          d({ taskId: 'old-done', status: 'completed', startedAt: 10 }),
          d({ taskId: 'new-done', status: 'failed', startedAt: 30 }),
          d({ taskId: 'running-1', status: 'running', startedAt: 5 }),
        ],
      },
    })
    const order = w.findAll('.dele-card').map(c => (c.classes().includes('running') ? 'running' : 'stopped'))
    expect(order).toEqual(['running', 'stopped', 'stopped'])
    expect(w.get('.sec-count').text()).toBe('1 活跃')
    expect(w.get('.sec-count').classes()).toContain('hot')
  })

  it('绑定 todo 的委托显示 todo 标题，其余显示截断后的 objective', () => {
    const w = mount(AgentDelegationList, {
      props: { todoState, records: [], delegations: [d({ taskId: 'running-1' }), d({ taskId: 'x', status: 'completed', objective: '常规目标' })] },
    })
    const objectives = w.findAll('.dele-objective').map(o => o.text())
    expect(objectives[0]).toBe('绑定的步骤')
    expect(objectives[1]).toBe('常规目标')
  })

  it('「详情」「原生界面」「停止」只抛事件（确认弹窗与真正停止在外壳）；停止键只给 running', async () => {
    const w = mount(AgentDelegationList, {
      props: {
        todoState: null,
        records: [record({ task_id: 'r', adapter_name: 'claude', native_background_id: 'bg_1' })],
        delegations: [d({ taskId: 'r', adapterName: 'claude' }), d({ taskId: 'c', status: 'completed' })],
      },
    })
    expect(w.findAll('.dele-stop')).toHaveLength(1)
    await w.get('.dele-stop').trigger('click')
    const acts = w.findAll('.dele-card')[0].findAll('.dele-act')
    expect(acts.map(a => a.text())).toEqual(['详情', '原生界面'])
    await acts[0].trigger('click')
    await acts[1].trigger('click')
    expect(w.emitted('stop')).toEqual([['r']])
    expect(w.emitted('inspect')).toEqual([['r']])
    expect(w.emitted('openNative')).toEqual([['r']])
  })

  it('不支持原生续接的 Agent / 无档案指针的卡只留「详情」', () => {
    const w = mount(AgentDelegationList, {
      props: {
        todoState: null,
        records: [record({ task_id: 'dsh', adapter_name: 'deepseek', status: 'failed', native_session_id: 's-1' })],
        delegations: [d({ taskId: 'dsh', adapterName: 'deepseek', status: 'failed' }), d({ taskId: 'none', status: 'failed' })],
      },
    })
    for (const card of w.findAll('.dele-card')) {
      expect(card.findAll('.dele-act').map(a => a.text())).toEqual(['详情'])
    }
  })

  it('失败原因不再只显示单行截断：完整文本在卡上，点击展开/收起', async () => {
    const long = 'Claude CLI 未返回 result 即退出（exit code: 1）：' + 'x'.repeat(120)
    const w = mount(AgentDelegationList, {
      props: { todoState: null, records: [], delegations: [d({ taskId: 'f', status: 'failed', summary: long }), d({ taskId: 'ok', status: 'completed', summary: '全部完成' })] },
    })
    const summaries = w.findAll('.dele-summary')
    expect(summaries, '只有失败/超时卡有原因块').toHaveLength(1)
    expect(summaries[0].text()).toBe(long)
    expect(summaries[0].attributes('aria-expanded')).toBe('false')
    await summaries[0].trigger('click')
    expect(w.get('.dele-summary').classes()).toContain('open')
    expect(w.get('.dele-summary').attributes('aria-expanded')).toBe('true')
    await w.get('.dele-summary').trigger('click')
    expect(w.get('.dele-summary').classes()).not.toContain('open')
  })
})
