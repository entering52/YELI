import { describe, expect, it } from 'vitest'
import { getDesktopSafetyStatus, goalCancel, type DesktopSafetyStatus } from '@/api/goal'
import { mockInvoke } from '../../mocks/tauri-core'

const status: DesktopSafetyStatus = {
  available: true,
  reason: null,
  enabled: false,
  targets: [{ goalId: 'desktop-1', app: 'notepad.exe' }, { goalId: 'desktop-2', app: null }],
}

describe('goal API：电脑操作只读契约', () => {
  it.each([
    status,
    { available: false, reason: '热键注册失败', enabled: true, targets: [] },
    { available: false, reason: null, enabled: false, targets: [] },
  ])('合法状态原样返回，不根据热键可用性推断开关：%j', async value => {
    mockInvoke.mockResolvedValue(value)
    await expect(getDesktopSafetyStatus()).resolves.toEqual(value)
    expect(mockInvoke.mock.calls).toEqual([['cua_emergency_status']])
  })

  it.each([
    undefined,
    null,
    {},
    { available: true },
    { ...status, available: null },
    { ...status, enabled: 'false' },
    { ...status, reason: undefined },
    { ...status, reason: 42 },
    { ...status, targets: null },
    { ...status, targets: {} },
    { ...status, targets: [null] },
    { ...status, targets: [{ goalId: 'desktop-1' }] },
    { ...status, targets: [{ app: null }] },
    { ...status, targets: [{ goalId: 42, app: null }] },
    { ...status, targets: [{ goalId: '', app: null }] },
    { ...status, targets: [{ goalId: '  ', app: null }] },
    { ...status, targets: [{ goalId: 'desktop-1', app: 42 }] },
  ])('不完整响应拒绝，不补成关闭/无登记：%j', async value => {
    mockInvoke.mockResolvedValue(value)
    await expect(getDesktopSafetyStatus()).rejects.toThrow('安全状态响应不完整')
  })

  it('IPC 失败原样传播，不把失败伪造成关闭快照', async () => {
    const error = { code: 'DENIED', message: '只读命令被拒', retryable: false }
    mockInvoke.mockRejectedValue(error)
    await expect(getDesktopSafetyStatus()).rejects.toBe(error)
  })

  it('取消只传 goalId，成功仅表示命令返回；失败不吞掉', async () => {
    mockInvoke.mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error('取消失败'))
    await expect(goalCancel('desktop-1')).resolves.toBeUndefined()
    await expect(goalCancel('desktop-2')).rejects.toThrow('取消失败')
    expect(mockInvoke.mock.calls).toEqual([
      ['goal_cancel', { goalId: 'desktop-1' }],
      ['goal_cancel', { goalId: 'desktop-2' }],
    ])
  })
})
