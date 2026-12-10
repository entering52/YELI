// 主窗委托面板：任务行是查看详情的入口（点击 / 回车 / 空格都抛 inspect），取消键不串到行点击
import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import DelegationPanel from '@/views/hub/DelegationPanel.vue'
import type { ActiveDelegation } from '@/stores'

const d = (over: Partial<ActiveDelegation>): ActiveDelegation => ({
  taskId: 't', adapterName: 'claude', objective: '修复登录页', status: 'running',
  startedAt: 1, elapsedSecs: 3, summary: null, progress: null, ...over,
})

describe('DelegationPanel 任务行直达详情', () => {
  it('点击 / 回车 / 空格任务行都抛 inspect(taskId)，行可聚焦且有读屏文案', async () => {
    const w = mount(DelegationPanel, { props: { delegations: [d({ taskId: 'f1', status: 'failed', summary: '启动失败' })] } })
    const row = w.get('.task-row')
    expect(row.attributes('role')).toBe('button')
    expect(row.attributes('tabindex')).toBe('0')
    expect(row.attributes('aria-label')).toContain('查看任务详情')
    await row.trigger('click')
    await row.trigger('keydown', { key: 'Enter' })
    await row.trigger('keydown', { key: ' ' })
    expect(w.emitted('inspect')).toEqual([['f1'], ['f1'], ['f1']])
  })

  it('失败原因全文放在 title 里（面板上仍只露截断），失败行常显「详情」提示', () => {
    const long = 'Claude CLI 未返回 result 即退出（exit code: 1）：Not logged in · Please run /login'
    const w = mount(DelegationPanel, { props: { delegations: [d({ taskId: 'f1', status: 'failed', summary: long })] } })
    expect(w.get('.task-row').attributes('title')).toContain(long)
    expect(w.get('.task-go').text()).toContain('详情')
  })

  it('运行中行的「取消」只抛 cancel，不顺带触发 inspect', async () => {
    const w = mount(DelegationPanel, { props: { delegations: [d({ taskId: 'r1' })] } })
    await w.get('.cancel-btn').trigger('click')
    await w.get('.cancel-btn').trigger('keydown', { key: 'Enter' })
    expect(w.emitted('cancel')).toEqual([['r1']])
    expect(w.emitted('inspect')).toBeUndefined()
  })
})
