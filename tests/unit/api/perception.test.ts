// 感知关怀只读视图 API（PR-12）—— 命令名/参数形状 + 读类降级契约
// 覆盖：三条独立命令的入参形状（invoke 只出现在 src/api/ 内，R23）；
//       CONFIG_UNAVAILABLE → 返回类型安全降级值（[] / 空统计），不 reject；
//       其余错误（PERCEPTION_ERROR）原样 rethrow —— 绝不把真实失败伪装成「今天没有数据」；
//       env://changed 订阅走 EVENT 常量 + 透传 payload + 返回 unlisten。
import { describe, it, expect, beforeEach, vi } from 'vitest'

const mockInvoke = vi.hoisted(() => vi.fn())
const mockListen = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/api/core', () => ({
  invoke: mockInvoke,
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: mockListen,
}))

import {
  animaCareDecisions,
  animaDeferredCareList,
  animaPerceptionStats,
  onEnvChanged,
  CARE_DECISIONS_DEFAULT_LIMIT,
} from '@/api/perception'
import type { EnvSnapshotPayload } from '@/types/events'
import { EVENT } from '@/types/events'

/** rpc.ts 的降级判定认这个专用码（`code` 优先） */
const DEGRADED_ERR = {
  code: 'CONFIG_UNAVAILABLE',
  message: '配置存储不可用（ConfigManager 初始化失败），请检查 yeli_rust.json 或重启应用',
  retryable: false,
}
/** 真实失败：必须原样上抛 */
const PERCEPTION_ERR = { code: 'PERCEPTION_ERROR', message: '感知关怀数据读取失败', retryable: false }

function lastCall(): [string, Record<string, unknown> | undefined] {
  return mockInvoke.mock.calls[mockInvoke.mock.calls.length - 1] as [
    string,
    Record<string, unknown> | undefined,
  ]
}

describe('API: perception', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
    mockListen.mockReset()
    mockListen.mockImplementation(() => vi.fn())
  })

  // ── 命令名与参数形状 ──────────────────────────────────────────────

  it('animaDeferredCareList 调 anima_deferred_care_list，无入参', async () => {
    mockInvoke.mockResolvedValue([])
    await animaDeferredCareList()

    const [cmd, args] = lastCall()
    expect(cmd).toBe('anima_deferred_care_list')
    expect(args).toBeUndefined()
  })

  it('animaCareDecisions 缺省 limit=50，显式传参原样透出', async () => {
    mockInvoke.mockResolvedValue([])
    await animaCareDecisions()
    expect(lastCall()).toEqual(['anima_care_decisions', { limit: CARE_DECISIONS_DEFAULT_LIMIT }])

    await animaCareDecisions(20)
    expect(lastCall()).toEqual(['anima_care_decisions', { limit: 20 }])
  })

  it('animaPerceptionStats：缺省 day=null（后端取今天），显式 day 原样透出', async () => {
    mockInvoke.mockResolvedValue({ day: '2026-09-14', total: 0, byRoute: [] })
    await animaPerceptionStats()
    expect(lastCall()).toEqual(['anima_perception_stats', { day: null }])

    await animaPerceptionStats('2026-09-14')
    expect(lastCall()).toEqual(['anima_perception_stats', { day: '2026-09-14' }])
  })

  it('命令返回值原样透出（不做前端二次加工）', async () => {
    const stats = { day: '2026-09-14', total: 3, byRoute: [{ route: 'ignore', count: 3 }] }
    mockInvoke.mockResolvedValue(stats)
    expect(await animaPerceptionStats()).toEqual(stats)

    const items = [
      {
        id: 'd1', kind: 'long_work_session', payload: '写了很久代码',
        importance: 0.9, createdAt: 1_700_000_000, expiresAt: 1_700_003_600,
      },
    ]
    mockInvoke.mockResolvedValue(items)
    expect(await animaDeferredCareList()).toEqual(items)
  })

  // ── 读类降级（CONFIG_UNAVAILABLE → 空值，不 reject）────────────────

  it('CONFIG_UNAVAILABLE：延迟池/决策列表降级为空数组', async () => {
    mockInvoke.mockRejectedValue(DEGRADED_ERR)
    await expect(animaDeferredCareList()).resolves.toEqual([])
    await expect(animaCareDecisions(20)).resolves.toEqual([])
  })

  it('CONFIG_UNAVAILABLE：统计降级为空统计对象（字段完整，不是 null）', async () => {
    mockInvoke.mockRejectedValue(DEGRADED_ERR)
    await expect(animaPerceptionStats()).resolves.toEqual({ day: '', total: 0, byRoute: [] })
  })

  it('降级仅限配置不可用：PERCEPTION_ERROR 原样上抛（面板据此显示降级提示）', async () => {
    mockInvoke.mockRejectedValue(PERCEPTION_ERR)
    await expect(animaDeferredCareList()).rejects.toEqual(PERCEPTION_ERR)
    await expect(animaCareDecisions()).rejects.toEqual(PERCEPTION_ERR)
    await expect(animaPerceptionStats()).rejects.toEqual(PERCEPTION_ERR)
  })

  // ── env://changed 订阅 ───────────────────────────────────────────

  it('onEnvChanged 订阅 env://changed 并透传 payload，返回 unlisten', async () => {
    const unlisten = vi.fn()
    mockListen.mockImplementation(() => unlisten)
    const seen: Array<EnvSnapshotPayload | null> = []
    const handler = (p: EnvSnapshotPayload) => seen.push(p)

    const fn = await onEnvChanged(handler)
    expect(mockListen.mock.calls[0][0]).toBe(EVENT.ENV_CHANGED)
    expect(EVENT.ENV_CHANGED).toBe('env://changed')

    // 模拟事件到达：listen 的第二个实参即回调
    const cb = mockListen.mock.calls[0][1] as (e: { payload: EnvSnapshotPayload }) => void
    const payload = {
      idleSecs: 3, fgApp: 'Code.exe', fgTitle: null, fgSensitive: false, fgSecs: 2520,
      onBattery: false, locked: false, screenSummary: null, sampledAt: 1_700_000_000,
      contextKind: 'programming', category: 'programming', sessionDurationSecs: 2520,
      fullscreenRatio: 0.7, blocked: false,
    }
    cb({ payload })
    expect(seen).toEqual([payload])

    expect(fn).toBe(unlisten)
    fn()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })
})
