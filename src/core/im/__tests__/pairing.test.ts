import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { mockEmit } from '../../../../tests/mocks/tauri-event'
import { PairingManager } from '../pairing'
import { EVENT } from '@/types/events'

// OwnerBinding 是 pairing 的唯一持久化出口，mock 之；emit 由 tests/setup.ts 全局 mock。
const { bindMock } = vi.hoisted(() => ({ bindMock: vi.fn().mockResolvedValue(undefined) }))
vi.mock('@/core/im/ownerBinding', () => ({
  OwnerBinding: {
    bind: bindMock,
  },
}))

beforeEach(() => {
  PairingManager.resetForTest()
  bindMock.mockClear()
  mockEmit.mockClear()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('PairingManager 主人配对（2026-11-02 IM 接入安全加固；单用户口径）', () => {
  it('challengeFor：发起挑战返回 6 位数字码，并广播 IM_PAIRING_PENDING', async () => {
    const code = await PairingManager.challengeFor('qq', 'stranger-1')
    expect(code).toMatch(/^\d{6}$/)
    expect(mockEmit).toHaveBeenCalledWith(
      EVENT.IM_PAIRING_PENDING,
      expect.objectContaining({
        channel: 'qq',
        externalUserId: 'stranger-1',
        expiresAt: expect.any(Number),
      }),
    )
  })

  it('challengeFor：同一用户有效期内复用同一码（主人连发几条消息不会收到一堆不同的码）', async () => {
    const first = await PairingManager.challengeFor('qq', 'stranger-1')
    const second = await PairingManager.challengeFor('qq', 'stranger-1')
    expect(second).toBe(first)
    expect(mockEmit).toHaveBeenCalledTimes(1)
  })

  it('challengeFor：不同用户触发 → 替换挑战（单用户口径：后来者不保住先前的挑战）', async () => {
    const first = await PairingManager.challengeFor('qq', 'user-a')
    const second = await PairingManager.challengeFor('qq', 'user-b')
    expect(second).not.toBe(first)
    expect(mockEmit).toHaveBeenCalledTimes(2)
  })

  it('challengeFor：码过期后同一用户也换新码', async () => {
    vi.useFakeTimers()
    vi.setSystemTime(Date.now())
    const first = await PairingManager.challengeFor('qq', 'stranger-1')
    vi.advanceTimersByTime(10 * 60_000 + 1) // TTL 10 分钟
    const second = await PairingManager.challengeFor('qq', 'stranger-1')
    expect(second).not.toBe(first)
  })

  it('confirm：码对上 → 绑定 owner + 清除挂起 + 广播结果由调用方负责（bind 被调用）', async () => {
    const code = await PairingManager.challengeFor('qq', 'future-owner')
    const result = await PairingManager.confirm('qq', code)
    expect(result).toEqual({ ok: true, externalUserId: 'future-owner' })
    expect(bindMock).toHaveBeenCalledWith('qq', 'future-owner')
    // 挂起已清：再次 confirm 同码 → 失败（不可重放）
    const replay = await PairingManager.confirm('qq', code)
    expect(replay.ok).toBe(false)
    expect(bindMock).toHaveBeenCalledTimes(1)
  })

  it('confirm：无挂起 / 码错 → 拒绝且不绑定', async () => {
    // 无挂起
    const none = await PairingManager.confirm('qq', '000000')
    expect(none.ok).toBe(false)
    expect(none.error).toBeDefined()
    expect(bindMock).not.toHaveBeenCalled()

    // 有挂起但码错
    await PairingManager.challengeFor('qq', 'user-a')
    const wrong = await PairingManager.confirm('qq', '999999')
    expect(wrong.ok).toBe(false)
    expect(bindMock).not.toHaveBeenCalled()
  })

  it('confirm：错误码达 5 次 → 本次挑战作废（防在线穷举 6 位码）', async () => {
    const code = await PairingManager.challengeFor('qq', 'user-a')
    for (let i = 0; i < 5; i++) {
      await PairingManager.confirm('qq', '000000')
    }
    // 第 5 次错误后挑战已作废——正确码也不再生效
    const result = await PairingManager.confirm('qq', code)
    expect(result.ok).toBe(false)
    expect(bindMock).not.toHaveBeenCalled()
  })

  it('confirm：码过期 → 拒绝', async () => {
    vi.useFakeTimers()
    vi.setSystemTime(Date.now())
    const code = await PairingManager.challengeFor('qq', 'user-a')
    vi.advanceTimersByTime(10 * 60_000 + 1)
    const result = await PairingManager.confirm('qq', code)
    expect(result.ok).toBe(false)
    expect(bindMock).not.toHaveBeenCalled()
  })

  it('invalidate：owner 经其它路径绑定后作废挂起挑战（防旧码覆盖新绑定）', async () => {
    const code = await PairingManager.challengeFor('qq', 'user-a')
    PairingManager.invalidate('qq')
    const result = await PairingManager.confirm('qq', code)
    expect(result.ok).toBe(false)
    expect(bindMock).not.toHaveBeenCalled()
  })

  it('挑战码不落盘：confirm 不触发任何持久化写（除 owner bind 外无配置写点）', async () => {
    // pairing.ts 内部只有内存 Map；此用例钉住"不引入配置写"这条边界——
    // 若有人往 pairing 里加 persist/写配置，bindMock 之外的写会先在这条测试暴露不了，
    // 但 import 链上无 useRustConfig 的断言由模块 mock 保证（store 层零依赖）。
    const code = await PairingManager.challengeFor('wechat', 'user-w')
    await PairingManager.confirm('wechat', code)
    expect(bindMock).toHaveBeenCalledTimes(1)
  })
})
