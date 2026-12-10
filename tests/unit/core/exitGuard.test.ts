// 「退出夜璃」前的二次确认：有活跃委托 / 目标 → 弹确认；无 → 直接退出；查询失败 → 询问而不静默退出或卡死
import { describe, it, expect, vi, beforeEach } from 'vitest'

const mocks = vi.hoisted(() => ({ summary: vi.fn() }))
vi.mock('@/api/orchestrator', () => ({ getRunningWorkSummary: mocks.summary }))

import { confirmExitIfBusy, describeRunningWork } from '@/core/exitGuard'

describe('confirmExitIfBusy', () => {
  // 花括号不能省：箭头函数返回 mockReset() 的结果（mock 本身）会被 vitest 当成 teardown 在用例后调用一次
  beforeEach(() => { mocks.summary.mockReset() })

  it('无活跃任务：不弹框，直接放行', async () => {
    mocks.summary.mockResolvedValue({ runningDelegations: 0, activeGoals: 0 })
    const confirm = vi.fn()
    expect(await confirmExitIfBusy(confirm)).toBe(true)
    expect(confirm).not.toHaveBeenCalled()
  })

  it('有运行中的委托 / 目标：确认框写明数量，按用户选择返回', async () => {
    mocks.summary.mockResolvedValue({ runningDelegations: 2, activeGoals: 1 })
    const confirm = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true)
    expect(await confirmExitIfBusy(confirm)).toBe(false)
    const opts = confirm.mock.calls[0][0]
    expect(opts.message).toContain('2 个外部 Agent 委托、1 个目标')
    expect(opts.danger).toBe(true)
    expect(await confirmExitIfBusy(confirm)).toBe(true)
  })

  it('查询失败：不当成「没有任务」，改为「无法确认」的确认框', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined)
    mocks.summary.mockImplementation(() => Promise.reject(new Error('ACL denied')))
    const confirm = vi.fn().mockResolvedValue(false)
    const allowed = await confirmExitIfBusy(confirm)
    warn.mockRestore()
    expect(allowed).toBe(false)
    expect(confirm.mock.calls[0][0].title).toBe('无法确认后台任务')
  })

  it('describeRunningWork 只列非零项', () => {
    expect(describeRunningWork({ runningDelegations: 0, activeGoals: 3 })).toBe('3 个目标')
    expect(describeRunningWork({ runningDelegations: 0, activeGoals: 0 })).toBe('')
  })
})
