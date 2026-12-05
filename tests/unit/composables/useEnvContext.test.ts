// hub 状态栏「当前语境」纯函数（PR-12）—— payload → 一行人话
// 覆盖：contextKind 中文映射 + 时长阶梯 + 「忙碌中」后缀 + null/unknown 不显示该行
import { describe, it, expect } from 'vitest'
import { formatDuration, formatEnvContextLine } from '@/composables/useEnvContext'
import type { EnvSnapshotPayload } from '@/types/events'

/** 只填空字段的最小快照（其余字段与本用例无关，用 null/false 占位） */
function snapshot(overrides: Partial<EnvSnapshotPayload> = {}): EnvSnapshotPayload {
  return {
    idleSecs: null,
    fgApp: null,
    fgTitle: null,
    fgSensitive: false,
    fgSecs: null,
    onBattery: null,
    locked: null,
    screenSummary: null,
    sampledAt: 1_700_000_000,
    contextKind: null,
    category: null,
    sessionDurationSecs: null,
    fullscreenRatio: 0,
    blocked: false,
    ...overrides,
  }
}

describe('formatDuration', () => {
  it('秒 / 分钟 / 小时阶梯', () => {
    expect(formatDuration(0)).toBe('')
    expect(formatDuration(42)).toBe('42 秒')
    expect(formatDuration(59)).toBe('59 秒')
    expect(formatDuration(60)).toBe('1 分钟')
    expect(formatDuration(2520)).toBe('42 分钟')
    expect(formatDuration(3600)).toBe('1 小时')
    expect(formatDuration(3660)).toBe('1 小时 1 分')
    expect(formatDuration(7200)).toBe('2 小时')
  })

  it('异常输入不产生 NaN 文案', () => {
    expect(formatDuration(Number.NaN)).toBe('')
    expect(formatDuration(-5)).toBe('')
  })
})

describe('formatEnvContextLine', () => {
  it('写代码 42 分钟 → 「在写代码 · 42 分钟」', () => {
    expect(
      formatEnvContextLine(snapshot({ contextKind: 'programming', sessionDurationSecs: 2520 })),
    ).toBe('在写代码 · 42 分钟')
  })

  it('无时长时只显示状态', () => {
    expect(formatEnvContextLine(snapshot({ contextKind: 'idle' }))).toBe('空闲中')
  })

  it('命中硬否决 → 同一行追加「忙碌中」', () => {
    expect(
      formatEnvContextLine(
        snapshot({ contextKind: 'gaming', sessionDurationSecs: 600, blocked: true }),
      ),
    ).toBe('在玩游戏 · 10 分钟 · 忙碌中')
  })

  it('无快照 / contextKind 为 null / 未知取值且无进程名 → 不显示该行', () => {
    expect(formatEnvContextLine(null)).toBeNull()
    expect(formatEnvContextLine(snapshot())).toBeNull()
    expect(formatEnvContextLine(snapshot({ contextKind: 'unknown' }))).toBeNull()
    // 表外取值（后端将来新增状态）不猜、也不显示原始码
    expect(formatEnvContextLine(snapshot({ contextKind: 'meditating' }))).toBeNull()
  })

  /**
   * **回落显示进程名**（2026-09-14 真机验收暴露的修正）。
   *
   * 真机症状：用户在未收录的应用（workbuddy）里操作 1–4 分钟，状态行**整行不显示**，
   * 看到的现象是"状态永远不动" → 读起来就是"这功能坏了"。
   * 而那时我们手上其实有更具体的信息（进程名），只是没显示。
   */
  it('表外应用 → 回落到进程名（而不是整行不显示）', () => {
    const line = formatEnvContextLine(
      snapshot({ contextKind: 'unknown', fgApp: 'workbuddy.exe', sessionDurationSecs: 120 }),
    )
    expect(line).toBe('workbuddy · 2 分钟')
    // 未来新增的未知取值同样回落（不显示原始码，而是显示我们确实知道的那一层）
    expect(
      formatEnvContextLine(snapshot({ contextKind: 'meditating', fgApp: 'C:\\x\\weird.EXE' })),
    ).toBe('weird')
  })

  it('认识的应用优先显示语境标签，进程名不抢位', () => {
    const line = formatEnvContextLine(
      snapshot({ contextKind: 'programming', fgApp: 'Code.exe', sessionDurationSecs: 3600 }),
    )
    expect(line).toBe('在写代码 · 1 小时')
  })

  it('覆盖全部 10 个已知上下文态（每个都有中文短语）', () => {
    const kinds = [
      'idle', 'away', 'locked', 'working', 'programming',
      'gaming', 'browsing', 'creating', 'communicating', 'media',
    ]
    for (const kind of kinds) {
      const line = formatEnvContextLine(snapshot({ contextKind: kind }))
      expect(line).toBeTruthy()
      expect(line).not.toBe(kind)
    }
  })
})
