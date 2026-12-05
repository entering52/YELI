// tests/unit/composables/useEmotionExpression.test.ts
// 情绪 → 模型 统一入口单测（2026-09-20 遗留 #2/#3/#4 收口）
// 覆盖：preset 优先 / 旧绑定回退 / 无绑定可诊断 / 无情绪回落 / 词表归一化 /
//       动作节流只节流动作 / 动作先于表情（防 preserve=false 时被 reset 抹掉）
import { describe, it, expect, vi, beforeEach } from 'vitest'

const mocks = vi.hoisted(() => ({
  configGet: vi.fn(),
  setExpressionPreset: vi.fn(),
  setExpression: vi.fn(),
  resetExpressionPreset: vi.fn(),
  resetExpression: vi.fn(),
  playMotion: vi.fn(),
  getMotionList: vi.fn(),
  hasExpressionPresets: vi.fn(),
  manager: null as unknown,
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: mocks.configGet, set: vi.fn() }),
}))
vi.mock('@/composables/useConsole', () => ({ useConsole: () => ({ addLog: vi.fn() }) }))

/**
 * 假 manager：只实现 useEmotionExpression 用到的面。
 * 调用顺序记录在 order[] 里，用于断言「动作先于表情」。
 */
const order: string[] = []
function makeManager() {
  return {
    hasExpressionPresets: mocks.hasExpressionPresets,
    setExpressionPreset: async (id: string) => {
      order.push(`preset:${id}`)
      return mocks.setExpressionPreset(id)
    },
    setExpression: async (name: string) => {
      order.push(`legacy:${name}`)
      return mocks.setExpression(name)
    },
    resetExpressionPreset: () => { order.push('resetPreset'); mocks.resetExpressionPreset() },
    resetExpression: () => { order.push('resetExpr'); mocks.resetExpression() },
    getMotionList: () => mocks.getMotionList(),
    playMotion: async (g: string, i: number, p?: number) => {
      order.push(`motion:${g}#${i}@${p}`)
      return mocks.playMotion(g, i, p)
    },
  }
}

const { applyEmotionToModel, useEmotionExpression } = await import('@/composables/useEmotionExpression')
const { setActiveManager } = await import('@/live2d/bridge')

/** configGet 按 key 分发（active id + 模型设置） */
function configWith(setting: unknown) {
  mocks.configGet.mockImplementation(async (key: string) => {
    if (key === 'yeli_active_id') return 'm1'
    if (key === 'yeli_model_setting_m1') return setting
    return null
  })
}

beforeEach(() => {
  vi.clearAllMocks()
  order.length = 0
  mocks.hasExpressionPresets.mockReturnValue(false)
  mocks.setExpressionPreset.mockResolvedValue(true)
  mocks.setExpression.mockResolvedValue(true)
  mocks.playMotion.mockResolvedValue(true)
  mocks.getMotionList.mockReturnValue({ Idle: ['idle_a'], TapBody: ['tap_a'] })
  setActiveManager(makeManager() as never)
})

describe('applyEmotionToModel —— 表情通道选择', () => {
  it('有预设通道 → 只走 preset（不碰旧单表情）', async () => {
    configWith({ emotionExpressions: { happy: 'legacy_happy' } })
    mocks.hasExpressionPresets.mockReturnValue(true)
    const res = await applyEmotionToModel('happy')
    expect(res.expression).toBe('preset')
    expect(mocks.setExpressionPreset).toHaveBeenCalledWith('happy')
    expect(mocks.setExpression).not.toHaveBeenCalled()
  })

  it('无预设通道 → 回退旧 emotionExpressions 绑定', async () => {
    configWith({ emotionExpressions: { happy: 'legacy_happy' } })
    const res = await applyEmotionToModel('happy')
    expect(res.expression).toBe('legacy')
    expect(mocks.setExpression).toHaveBeenCalledWith('legacy_happy')
  })

  it('无预设通道且未绑定 → source=none 且给出可操作原因（不再静默）', async () => {
    configWith({})
    const res = await applyEmotionToModel('happy')
    expect(res.expression).toBe('none')
    expect(res.reason).toContain('未绑定情绪表情')
  })

  it('旧通道被增强调度门禁拒绝时，原因里点明替代方案', async () => {
    configWith({ emotionExpressions: { happy: 'legacy_happy' } })
    mocks.setExpression.mockResolvedValue(false)
    const res = await applyEmotionToModel('happy')
    expect(res.expression).toBe('none')
    expect(res.reason).toContain('expressions.json')
  })

  it('无情绪（normal）→ 回落默认表情，且不当作 neutral', async () => {
    configWith({})
    const res = await applyEmotionToModel('normal')
    expect(res.canonical).toBeNull()
    expect(res.expression).toBe('none')
    expect(mocks.resetExpressionPreset).toHaveBeenCalled()
    expect(mocks.resetExpression).toHaveBeenCalled()
    expect(mocks.setExpressionPreset).not.toHaveBeenCalled()
  })

  it('引擎未就绪 → 可诊断原因', async () => {
    configWith({})
    setActiveManager(null)
    const res = await applyEmotionToModel('happy')
    expect(res.reason).toContain('引擎未就绪')
  })
})

describe('applyEmotionToModel —— 词表归一化（遗留 #3）', () => {
  it('SenseVoice 的 laugh 落成 happy 预设键', async () => {
    configWith({})
    mocks.hasExpressionPresets.mockReturnValue(true)
    await applyEmotionToModel('laugh')
    expect(mocks.setExpressionPreset).toHaveBeenCalledWith('happy')
  })

  it('中文别名 脸红 → shy', async () => {
    configWith({})
    mocks.hasExpressionPresets.mockReturnValue(true)
    await applyEmotionToModel(' 脸红 ')
    expect(mocks.setExpressionPreset).toHaveBeenCalledWith('shy')
  })

  it('未知串 → 无情绪（回落），不会误设预设', async () => {
    configWith({})
    mocks.hasExpressionPresets.mockReturnValue(true)
    const res = await applyEmotionToModel('furious')
    expect(res.canonical).toBeNull()
    expect(mocks.setExpressionPreset).not.toHaveBeenCalled()
  })
})

describe('applyEmotionToModel —— 动作与顺序', () => {
  it('动作绑定命中 → playMotion(NORMAL=2)', async () => {
    configWith({ emotionMotions: { happy: ['tap_a'] } })
    const res = await applyEmotionToModel('happy')
    expect(res.motion).toBe(true)
    expect(mocks.playMotion).toHaveBeenCalledWith('TapBody', 0, 2)
  })

  it('同一情绪绑定多条 → 随机取一条（结果始终落在绑定集合内）', async () => {
    configWith({ emotionMotions: { happy: ['idle_a', 'tap_a'] } })
    for (let i = 0; i < 6; i++) await applyEmotionToModel('happy')
    const calls = mocks.playMotion.mock.calls as Array<[string, number, number]>
    expect(calls.length).toBe(6)
    const hits = calls.map(([g, idx]) => `${g}#${idx}`)
    for (const hit of hits) expect(['Idle#0', 'TapBody#0']).toContain(hit)
  })

  it('未绑定动作 → motion=false 并给出原因，但表情仍生效', async () => {
    configWith({ emotionExpressions: { happy: 'legacy_happy' } })
    const res = await applyEmotionToModel('happy')
    expect(res.motion).toBe(false)
    expect(res.expression).toBe('legacy')
  })

  it('找不到动作索引 → motion=false 且原因可见', async () => {
    configWith({ emotionMotions: { happy: ['不存在'] } })
    const res = await applyEmotionToModel('happy')
    expect(res.motion).toBe(false)
    expect(res.reason).toContain('找不到动作索引')
  })

  it('playMotions=false（TTS 复核路径）→ 不播动作，只落地表情', async () => {
    configWith({ emotionMotions: { happy: ['tap_a'] }, emotionExpressions: { happy: 'legacy_happy' } })
    const res = await applyEmotionToModel('happy', { playMotions: false })
    expect(res.motion).toBe(false)
    expect(mocks.playMotion).not.toHaveBeenCalled()
    expect(res.expression).toBe('legacy')
  })

  it('顺序：先动作后表情（preserve=false 时动作会 reset 表情，必须表情最后写入）', async () => {
    configWith({ emotionMotions: { happy: ['tap_a'] } })
    mocks.hasExpressionPresets.mockReturnValue(true)
    await applyEmotionToModel('happy')
    expect(order).toEqual(['motion:TapBody#0@2', 'preset:happy'])
  })
})

describe('useEmotionExpression —— 节流只作用于动作', () => {
  it('2s 内第二次触发：表情仍落地，动作被节流跳过', async () => {
    configWith({ emotionMotions: { happy: ['tap_a'] } })
    mocks.hasExpressionPresets.mockReturnValue(true)
    let now = 1_000_000
    const { handle } = useEmotionExpression({ now: () => now })

    await handle('happy')
    expect(mocks.setExpressionPreset).toHaveBeenCalledTimes(1)
    expect(mocks.playMotion).toHaveBeenCalledTimes(1)

    now += 500 // 窗口内
    await handle('happy')
    expect(mocks.setExpressionPreset).toHaveBeenCalledTimes(2) // 表情是幂等状态，必须落地
    expect(mocks.playMotion).toHaveBeenCalledTimes(1)          // 动作被节流

    now += 2000 // 越过窗口
    await handle('happy')
    expect(mocks.playMotion).toHaveBeenCalledTimes(2)
  })
})
