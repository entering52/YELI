import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import AgentGoalCards from '@/views/agent-space/AgentGoalCards.vue'
import type { ActiveGoal, GoalPending } from '@/views/agent-space/types'

const labels = {
  statusLabel: (s: string) => `状态:${s}`,
  reasonLabel: (r: string) => `原因:${r}`,
}
const goal = (status: string, reason: ActiveGoal['reason'] = null): ActiveGoal => ({ goalId: 'g1', status, reason })
const pendingGoal = (): GoalPending => ({
  goalId: 'g2', goal: '把大象装进冰箱',
  steps: [{ id: 'a', title: '开门' }, { id: 'b', title: '放大象' }] as unknown as GoalPending['steps'],
})

const mountCards = (props: Record<string, unknown>) => mount(AgentGoalCards, {
  props: { activeGoal: null, goalPending: null, planGoal: null, cancellingGoalIds: new Set<string>(), ...labels, ...props },
})

describe('AgentGoalCards · 目标卡', () => {
  it('没有活跃目标、没有待确认清单时两张卡都不渲染', () => {
    const w = mountCards({})
    expect(w.find('.goal-card').exists()).toBe(false)
    expect(w.find('.pending-card').exists()).toBe(false)
  })

  it('暂停态：显示暂停原因类别，只有「恢复」和「取消」，点击抛事件', async () => {
    const w = mountCards({ activeGoal: goal('Paused', { pauseReason: 'Preempted', message: '被抢占' }), planGoal: '目标原文' })
    expect(w.get('.goal-name').text()).toBe('目标原文')
    expect(w.get('.goal-chip').text()).toBe('状态:Paused')
    expect(w.get('.goal-pause-note .tag').text()).toBe('原因:Preempted')
    const btns = w.findAll('.goal-actions .gbtn').map(b => b.text())
    expect(btns).toEqual(['恢复', '取消'])
    await w.get('.gbtn.primary').trigger('click')
    await w.get('.gbtn.danger').trigger('click')
    expect(w.emitted('resume')).toEqual([['g1']])
    expect(w.emitted('cancel')).toEqual([['g1']])
  })

  it('运行态：「暂停」抛 pause；取消中按钮禁用并显示「请求中…」', async () => {
    const w = mountCards({ activeGoal: goal('Running') })
    await w.get('.gbtn.ghost').trigger('click')
    expect(w.emitted('pause')).toEqual([['g1']])
    await w.setProps({ cancellingGoalIds: new Set(['g1']) })
    const cancel = w.get('.gbtn.danger')
    expect(cancel.attributes('disabled')).toBeDefined()
    expect(cancel.text()).toBe('请求中…')
  })

  it('已完成 / 已取消的目标不再提供取消', () => {
    expect(mountCards({ activeGoal: goal('Completed') }).find('.gbtn.danger').exists()).toBe(false)
    expect(mountCards({ activeGoal: goal('Cancelled') }).find('.gbtn.danger').exists()).toBe(false)
  })
})

describe('AgentGoalCards · 拆解待确认卡', () => {
  it('渲染步骤、编辑 / 删除 / 确认 / 直接开始 / 取消全部抛事件', async () => {
    const w = mountCards({ goalPending: pendingGoal() })
    expect(w.get('.pending-count').text()).toBe('2 步')
    expect(w.findAll('.pending-input').map(i => (i.element as HTMLInputElement).value)).toEqual(['开门', '放大象'])

    await w.findAll('.pending-input')[1].setValue('把大象放进去')
    expect(w.emitted('editStep')![0][1]).toBe('把大象放进去')
    await w.findAll('.pending-del')[0].trigger('click')
    expect(w.emitted('removeStep')).toEqual([['a']])

    const [confirm, direct, cancel] = w.findAll('.goal-actions .gbtn')
    await confirm.trigger('click')
    await direct.trigger('click')
    await cancel.trigger('click')
    expect(w.emitted('confirm')).toEqual([[false], [true]])
    expect(w.emitted('cancel')).toEqual([['g2']])
  })

  it('步骤删光后「确认执行」「直接开始」禁用', () => {
    const w = mountCards({ goalPending: { goalId: 'g3', goal: 'x', steps: [] } })
    const [confirm, direct] = w.findAll('.goal-actions .gbtn')
    expect(confirm.attributes('disabled')).toBeDefined()
    expect(direct.attributes('disabled')).toBeDefined()
  })
})
