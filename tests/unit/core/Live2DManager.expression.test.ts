// tests/unit/core/Live2DManager.expression.test.ts
// 遗留 #5：preserveExpressionOnMotion 与预设通道的联动 + 预设诊断状态（2026-09-20）
//
// 背景：库内 MotionManager 在 preserveExpressionOnMotion=false 且动作优先级 > IDLE 时，
// 会调 expressionManager.resetExpression()（dist/cubism4.es.js shouldOverrideExpression()），
// 把 face 通道表情抹掉。此前该配置只跟 live2d.enhanced_scheduler 走 → 关掉增强调度后
// 预设通道的表情会被任何情绪动作当场清掉。
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mockEmit, mockListen } from '../../mocks/tauri-event'
import { mockGetCurrentWindow } from '../../mocks/tauri-window'

// 需要 config + MotionPriority + Live2DModel：比 Live2DManager.test.ts 的 mock 更完整
vi.mock('pixi-live2d-display/cubism4', () => ({
  Live2DModel: { from: vi.fn() },
  MotionPriority: { NONE: 0, IDLE: 1, NORMAL: 2, FORCE: 3 },
  config: { preserveExpressionOnMotion: false },
}))

vi.mock('pixi.js', () => {
  const app = function () {
    return {
      view: {} as HTMLCanvasElement,
      stage: { addChild: vi.fn(), removeChild: vi.fn(), children: [] },
      renderer: { render: vi.fn(), resize: vi.fn(), resolution: 1 },
      ticker: { maxFPS: 30, start: vi.fn(), stop: vi.fn() },
      destroy: vi.fn(),
    }
  }
  return {
    Application: vi.fn(app),
    utils: { TextureCache: {}, BaseTextureCache: {}, clearTextureCache: vi.fn() },
  }
})

vi.mock('@/api/config', () => ({ configGet: vi.fn().mockResolvedValue(undefined) }))
// 模型预检无需真实资源：返回最小 settings，避免走 fetch
vi.mock('@/core/live2dPreflight', () => ({
  preflightModelSettings: vi.fn(),
  Live2DPreflightError: class extends Error {},
}))

import { Live2DManager } from '@/core/Live2DManager'
import { config as Live2DConfig } from 'pixi-live2d-display/cubism4'

/** 访问私有字段：仅用于模拟「预设目录已就绪」这一状态（真实加载需完整模型资源） */
type Probe = {
  expressionPresets: unknown
  presetStatus: { state: string; url: string | null; source: string | null; reason: string | null }
}

function makeManager(): { manager: Live2DManager; probe: Probe } {
  const canvas = document.createElement('canvas')
  const manager = new Live2DManager(canvas)
  return { manager, probe: manager as unknown as Probe }
}

beforeEach(() => {
  vi.clearAllMocks()
  mockEmit.mockClear()
  mockListen.mockResolvedValue(vi.fn())
  mockGetCurrentWindow()
  Live2DConfig.preserveExpressionOnMotion = false
})

describe('preserveExpressionOnMotion 与预设通道联动（遗留 #5）', () => {
  it('增强调度开启 → 保留表情', () => {
    const { manager } = makeManager()
    manager.setEnhancedMode(true)
    expect(Live2DConfig.preserveExpressionOnMotion).toBe(true)
  })

  it('关闭增强调度且无预设通道 → 恢复库默认（动作自带表情覆盖）', () => {
    const { manager } = makeManager()
    manager.setEnhancedMode(true)
    manager.setEnhancedMode(false)
    expect(Live2DConfig.preserveExpressionOnMotion).toBe(false)
  })

  it('关闭增强调度但**预设通道就绪** → 仍须保留表情（本次修复的核心）', () => {
    const { manager, probe } = makeManager()
    probe.expressionPresets = { fake: 'controller' } // 模拟预设目录已挂载
    manager.setEnhancedMode(true)
    manager.setEnhancedMode(false)
    expect(Live2DConfig.preserveExpressionOnMotion).toBe(true)
  })

  it('预设通道就绪后再开/关增强调度，任何时刻都保持 true', () => {
    const { manager, probe } = makeManager()
    probe.expressionPresets = { fake: 'controller' }
    manager.setEnhancedMode(false)
    expect(Live2DConfig.preserveExpressionOnMotion).toBe(true)
    manager.setEnhancedMode(true)
    expect(Live2DConfig.preserveExpressionOnMotion).toBe(true)
  })
})

describe('预设通道诊断状态（遗留 #1）', () => {
  it('未加载模型 → inactive 且诊断字段齐全（不再静默）', () => {
    const { manager } = makeManager()
    const status = manager.getExpressionPresetStatus()
    expect(status.state).toBe('inactive')
    expect(status.presets).toEqual([])
    expect(status).toHaveProperty('reason')
    expect(status).toHaveProperty('url')
  })

  it('hasExpressionPresets 与 getExpressionPresetList 在未就绪时安全返回', () => {
    const { manager } = makeManager()
    expect(manager.hasExpressionPresets()).toBe(false)
    expect(manager.getExpressionPresetList()).toEqual([])
  })

  it('预设未就绪时 setExpressionPreset 返回 false（调用方据日志定位原因）', async () => {
    const { manager } = makeManager()
    const spy = vi.spyOn(console, 'warn').mockImplementation(() => {})
    await expect(manager.setExpressionPreset('happy')).resolves.toBe(false)
    expect(spy).toHaveBeenCalled()
    spy.mockRestore()
  })

  it('同一 presetId 的未生效告警只打一次（防每回合刷屏）', async () => {
    const { manager, probe } = makeManager()
    probe.expressionPresets = { hasPreset: () => false, getPresetList: () => [] }
    const spy = vi.spyOn(console, 'warn').mockImplementation(() => {})
    await manager.setExpressionPreset('happy')
    await manager.setExpressionPreset('happy')
    await manager.setExpressionPreset('happy')
    expect(spy).toHaveBeenCalledTimes(1)
    spy.mockRestore()
  })

  it('目录里没有该键时，告警里带可用键列表（可直接照抄修目录）', async () => {
    const { manager, probe } = makeManager()
    probe.expressionPresets = { hasPreset: () => false, getPresetList: () => ['sad', 'shy'] }
    const spy = vi.spyOn(console, 'warn').mockImplementation(() => {})
    await manager.setExpressionPreset('happy')
    expect(String(spy.mock.calls[0][0])).toContain('sad, shy')
    spy.mockRestore()
  })
})
