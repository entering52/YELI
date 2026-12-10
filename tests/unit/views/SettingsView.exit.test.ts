// SettingsView「退出夜璃」：有运行中的委托 / 目标 → 应用内确认，确认后才退出；无 → 直接退出；查询失败 → 仍然询问
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'

const mocks = vi.hoisted(() => ({
  requestAppExit: vi.fn(() => Promise.resolve()),
  summary: vi.fn(),
  confirm: vi.fn(),
  notify: vi.fn(() => Promise.resolve(true)),
}))

vi.mock('@/api/window', () => ({ requestAppExit: mocks.requestAppExit }))
vi.mock('@/api/orchestrator', () => ({ getRunningWorkSummary: mocks.summary }))
vi.mock('@/composables/useConfirm', () => ({
  useConfirm: () => ({ confirm: mocks.confirm, notify: mocks.notify }),
}))
vi.mock('@/composables/useDrag', () => ({ useDrag: () => ({ startDrag: vi.fn() }) }))

import SettingsView from '@/views/SettingsView.vue'

async function clickExit() {
  const w = mount(SettingsView, { shallow: true })
  await flushPromises()
  await w.find('button.exit-btn').trigger('click')
  await flushPromises()
  return w
}

describe('SettingsView · 退出夜璃二次确认', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.requestAppExit.mockImplementation(() => Promise.resolve())
  })

  it('无活跃委托 / 目标：不弹确认，直接退出', async () => {
    mocks.summary.mockResolvedValue({ runningDelegations: 0, activeGoals: 0 })
    await clickExit()
    expect(mocks.confirm).not.toHaveBeenCalled()
    expect(mocks.requestAppExit).toHaveBeenCalledTimes(1)
  })

  it('有运行中的委托：弹确认；用户取消则不退出且按钮恢复可用', async () => {
    mocks.summary.mockResolvedValue({ runningDelegations: 1, activeGoals: 0 })
    mocks.confirm.mockResolvedValue(false)
    const w = await clickExit()
    expect(mocks.confirm).toHaveBeenCalledTimes(1)
    expect(mocks.confirm.mock.calls[0][0].message).toContain('1 个外部 Agent 委托')
    expect(mocks.requestAppExit).not.toHaveBeenCalled()
    expect(w.find('button.exit-btn').attributes('disabled'), '取消后退出按钮卡死').toBeUndefined()
  })

  it('有活跃目标：用户确认后才退出', async () => {
    mocks.summary.mockResolvedValue({ runningDelegations: 0, activeGoals: 2 })
    mocks.confirm.mockResolvedValue(true)
    await clickExit()
    expect(mocks.confirm.mock.calls[0][0].message).toContain('2 个目标')
    expect(mocks.requestAppExit).toHaveBeenCalledTimes(1)
  })

  it('查询失败：弹「无法确认」，确认后仍可退出（不静默、不卡死）', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined)
    mocks.summary.mockImplementation(() => Promise.reject(new Error('ACL')))
    mocks.confirm.mockResolvedValue(true)
    await clickExit()
    warn.mockRestore()
    expect(mocks.confirm.mock.calls[0][0].title).toBe('无法确认后台任务')
    expect(mocks.requestAppExit).toHaveBeenCalledTimes(1)
  })
})
