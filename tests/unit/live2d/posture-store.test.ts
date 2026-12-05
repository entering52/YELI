// tests/unit/live2d/posture-store.test.ts
// 状态层信号汇集：复用 agent://state / orchestrator://task-status-changed /
// anima://posture（新）。纯模块（无 Tauri 依赖），监听由 posture-feed.ts 负责。
import { describe, it, expect, beforeEach } from 'vitest'
import {
  setPosture,
  getPostureSnapshot,
  noteAgentState,
  noteTaskStatus,
  touchActivity,
  getActivitySignals,
  resetPostureStore,
  BUSY_STALE_MS,
} from '@/live2d/posture-store'
import { NEUTRAL_POSTURE } from '@/live2d/posture-map'

beforeEach(() => resetPostureStore())

describe('posture 载荷', () => {
  it('未收到事件 → 中性基线（received=false）；收到后原样保存并钳制/清洗非法值', () => {
    expect(getPostureSnapshot()).toEqual({ posture: NEUTRAL_POSTURE, received: false })
    setPosture({ valence: -0.4, arousal: 0.2, intimacy: 0.9, energy: 0.3 })
    expect(getPostureSnapshot()).toEqual({ posture: { valence: -0.4, arousal: 0.2, intimacy: 0.9, energy: 0.3 }, received: true })
    setPosture({ valence: NaN, arousal: 7, intimacy: -2, energy: undefined } as never)
    const p = getPostureSnapshot().posture
    expect(Object.values(p).every(Number.isFinite)).toBe(true)
    expect(p.arousal).toBe(1)
    expect(p.intimacy).toBe(0)
  })
})

describe('busy（委托任务运行中 / 工具调用中）', () => {
  it('任务 started → busy；终态（completed/failed/timeout/cancelled）→ 解除；多任务需全部结束', () => {
    noteTaskStatus('t1', 'started', 1000)
    noteTaskStatus('t2', 'running', 1000)
    expect(getActivitySignals(2000).busy).toBe(true)
    noteTaskStatus('t1', 'completed', 3000)
    expect(getActivitySignals(3000).busy).toBe(true)
    noteTaskStatus('t2', 'cancelled', 4000)
    expect(getActivitySignals(4000).busy).toBe(false)
  })

  it('agent://state tool_calling → busy；回到 idle/thinking/speaking → 解除', () => {
    noteAgentState('tool_calling', 1000)
    expect(getActivitySignals(1500).busy).toBe(true)
    noteAgentState('speaking', 2000)
    expect(getActivitySignals(2000).busy).toBe(false)
  })

  it('过期保护：长时间没有后续事件的「进行中」不会让她永远忙下去', () => {
    noteTaskStatus('lost', 'started', 0)
    expect(getActivitySignals(BUSY_STALE_MS - 1).busy).toBe(true)
    expect(getActivitySignals(BUSY_STALE_MS + 1).busy).toBe(false)
  })
})

describe('idle / sleeping', () => {
  it('idleMs 自最近一次活动算起；agent 非 idle 状态 / 任务事件都算活动', () => {
    touchActivity(1000)
    expect(getActivitySignals(61_000).idleMs).toBe(60_000)
    noteAgentState('thinking', 100_000)
    expect(getActivitySignals(110_000).idleMs).toBe(10_000)
    noteTaskStatus('t', 'started', 200_000)
    expect(getActivitySignals(205_000).idleMs).toBe(5_000)
    // idle 状态本身不算「有人在忙」
    noteAgentState('idle', 300_000)
    expect(getActivitySignals(310_000).idleMs).toBe(110_000)
  })

  it('节律模块下线后 sleeping 恒为 false（犯困由 idleMs / energy 判定）', () => {
    expect(getActivitySignals(0).sleeping).toBe(false)
    expect(getActivitySignals(10 * 60 * 60_000).sleeping).toBe(false)
  })
})
