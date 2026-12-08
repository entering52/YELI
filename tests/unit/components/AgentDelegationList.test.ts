import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import AgentDelegationList from '@/views/agent-space/AgentDelegationList.vue'
import type { DelegationItem, TodoState } from '@/views/agent-space/types'

const d = (over: Partial<DelegationItem>): DelegationItem => ({
  taskId: 't', adapterName: 'claude_code', objective: '修一个 bug', status: 'running',
  startedAt: 1, elapsedSecs: 65, summary: null, progress: null, ...over,
})

const todoState = {
  plan_title: 'P', plan_goal: 'G',
  steps: [{ id: 's1', title: '绑定的步骤', status: 'in_progress', order: 0, exec_task_id: 'running-1' }],
  todos: [],
} as unknown as TodoState

describe('AgentDelegationList', () => {
  it('没有委托时整块不渲染', () => {
    const w = mount(AgentDelegationList, { props: { delegations: [], todoState: null } })
    expect(w.find('.sec').exists()).toBe(false)
  })

  it('running 优先，其余按开始时间降序；计数文案走「活跃」', () => {
    const w = mount(AgentDelegationList, {
      props: {
        todoState: null,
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
      props: { todoState, delegations: [d({ taskId: 'running-1' }), d({ taskId: 'x', status: 'completed', objective: '常规目标' })] },
    })
    const objectives = w.findAll('.dele-objective').map(o => o.text())
    expect(objectives[0]).toBe('绑定的步骤')
    expect(objectives[1]).toBe('常规目标')
  })

  it('「原生界面」「停止」只抛事件（确认弹窗与真正停止在外壳）；停止键只给 running', async () => {
    const w = mount(AgentDelegationList, {
      props: { todoState: null, delegations: [d({ taskId: 'r' }), d({ taskId: 'c', status: 'completed' })] },
    })
    expect(w.findAll('.dele-stop')).toHaveLength(1)
    await w.get('.dele-stop').trigger('click')
    await w.findAll('.dele-act')[0].trigger('click')
    expect(w.emitted('stop')).toEqual([['r']])
    expect(w.emitted('openNative')).toEqual([['r']])
  })
})
