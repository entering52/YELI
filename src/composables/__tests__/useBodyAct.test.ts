import { describe, it, expect, vi } from 'vitest'

vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }))
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ label: 'hub' }) }))
const { applyEmotionMock } = vi.hoisted(() => ({
  applyEmotionMock: vi.fn(async () => ({ expression: 'preset', motion: false })),
}))
vi.mock('@/composables/useEmotionExpression', () => ({ applyEmotionToModel: applyEmotionMock }))

import { resolveMotion, handleBodyAct, type BodyActPayload } from '../useBodyAct'
import { isCanonicalEmotion } from '@/live2d/emotion'
import type { Live2DManager } from '@/core/Live2DManager'
import { PoseLayer, type PoseModelLike } from '@/live2d/pose-layer'

const LIST = { Idle: ['idle1'], Tap: ['wave', 'bow'] }

describe('resolveMotion', () => {
  it('按原名 / 别名 / group+index 解析', () => {
    expect(resolveMotion(LIST, { name: 'bow' })).toEqual({ group: 'Tap', index: 1 })
    expect(resolveMotion(LIST, { name: '挥手' }, { wave: '挥手' })).toEqual({ group: 'Tap', index: 0 })
    expect(resolveMotion(LIST, { group: 'Tap' })).toEqual({ group: 'Tap', index: 0 })
    expect(resolveMotion(LIST, { group: 'Tap', index: 1 })).toEqual({ group: 'Tap', index: 1 })
  })
  it('反例：未知名 / 越界 / 未知组 / 空请求 → null', () => {
    expect(resolveMotion(LIST, { name: 'nope' })).toBeNull()
    expect(resolveMotion(LIST, { group: 'Tap', index: 2 })).toBeNull()
    expect(resolveMotion(LIST, { group: 'Nope' })).toBeNull()
    expect(resolveMotion(LIST, {})).toBeNull()
  })
})

describe('handleBodyAct', () => {
  const mkManager = () => ({
    getMotionList: () => LIST,
    playMotion: vi.fn(async () => true),
    hasExpressionPresets: () => false,
    setExpression: vi.fn(async () => true),
    setExpressionPreset: vi.fn(async () => true),
  })
  const asMgr = (m: ReturnType<typeof mkManager>) => () => m as unknown as Live2DManager

  it('motion → playMotion(NORMAL=2)', async () => {
    const m = mkManager()
    expect(await handleBodyAct({ kind: 'motion', name: 'bow' }, { getManager: asMgr(m), loadAliases: async () => ({}) })).toBe(true)
    expect(m.playMotion).toHaveBeenCalledWith('Tap', 1, 2)
  })
  it('无模型 / 未知动作 → false 且不抛', async () => {
    expect(await handleBodyAct({ kind: 'motion', name: 'x' }, { getManager: () => null })).toBe(false)
    const m = mkManager()
    expect(await handleBodyAct({ kind: 'motion', name: 'x' }, { getManager: asMgr(m), loadAliases: async () => ({}) })).toBe(false)
    expect(m.playMotion).not.toHaveBeenCalled()
  })
  it('expression → setExpression；缺 name → false', async () => {
    const m = mkManager()
    expect(await handleBodyAct({ kind: 'expression', name: 'smile' }, { getManager: asMgr(m) })).toBe(true)
    expect(m.setExpression).toHaveBeenCalledWith('smile')
    expect(await handleBodyAct({ kind: 'expression' }, { getManager: asMgr(m) })).toBe(false)
  })
  it('emotion → applyEmotionToModel', async () => {
    expect(await handleBodyAct({ kind: 'emotion', emotion: 'shy' }, { getManager: () => null })).toBe(true)
    expect(applyEmotionMock).toHaveBeenCalledWith('shy')
  })
  it('speak 仅 hub 窗口响应', async () => {
    const speak = vi.fn(async () => {})
    expect(await handleBodyAct({ kind: 'speak', text: 'hi', emotion: 'happy' }, { speak, currentLabel: () => 'hub' })).toBe(true)
    expect(speak).toHaveBeenCalledWith('hi', 'happy')
    speak.mockClear()
    expect(await handleBodyAct({ kind: 'speak', text: 'hi' }, { speak, currentLabel: () => 'deskpet' })).toBe(false)
    expect(speak).not.toHaveBeenCalled()
  })
  // 关怀多通道（Rust delivery.rs）发的是同一事件、同一线格式；这里钉死它与前端处理器对得上
  it('关怀 Tts 通道载荷 {kind:"speak", text} → hub 朗读（emotion 缺省 normal），deskpet 不出声', async () => {
    const carePayload = JSON.parse('{"kind":"speak","text":"该休息一下了"}') as BodyActPayload
    const speak = vi.fn(async () => {})
    expect(await handleBodyAct(carePayload, { speak, currentLabel: () => 'hub' })).toBe(true)
    expect(speak).toHaveBeenCalledWith('该休息一下了', 'normal')
    speak.mockClear()
    expect(await handleBodyAct(carePayload, { speak, currentLabel: () => 'deskpet' })).toBe(false)
    expect(speak).not.toHaveBeenCalled()
  })
  it('关怀 Act 通道载荷 {kind:"emotion", emotion:"sad"} 的情绪是 canonical 情绪', async () => {
    const carePayload = JSON.parse('{"kind":"emotion","emotion":"sad"}') as BodyActPayload
    expect(isCanonicalEmotion(carePayload.emotion ?? '')).toBe(true)
    expect(await handleBodyAct(carePayload, { getManager: () => null })).toBe(true)
    expect(applyEmotionMock).toHaveBeenCalledWith('sad')
  })
})

// parameter 直驱（live2d_act action=parameter）：线格式 {kind,id,value,durationMs}（Rust ParamActPayload）
describe('handleBodyAct · parameter', () => {
  const ids = ['ParamAngleX', 'ParamHairFront', 'ParamMouthOpenY']
  const ranges: Record<string, [number, number, number]> = {
    ParamAngleX: [-30, 0, 30], ParamHairFront: [-1, 0, 1], ParamMouthOpenY: [0, 0, 1],
  }
  const writes: Array<{ id: string; value: number }> = []
  const core = {
    _parameterIds: ids,
    getParameterCount: () => ids.length,
    getParameterMinimumValue: (i: number) => ranges[ids[i]][0],
    getParameterDefaultValue: (i: number) => ranges[ids[i]][1],
    getParameterMaximumValue: (i: number) => ranges[ids[i]][2],
    addParameterValueById: (id: string, value: number) => { writes.push({ id, value }) },
  }
  const model = {
    internalModel: {
      coreModel: core, eyeBlinkIds: [], lipSyncIds: [],
      settings: { json: { Groups: [], FileReferences: {} } }, // 无 url：不探测文件，motionsync 视为 absent
    },
  } as unknown as PoseModelLike
  const layer = new PoseLayer(model, { fetcher: async () => null })
  const mgr = { getModel: () => model } as unknown as Live2DManager
  const wire = (o: object) => JSON.parse(JSON.stringify({ kind: 'parameter', ...o })) as BodyActPayload

  it('合法参数 → 落地为直驱（返回 true），按模型实际范围叠加', async () => {
    await layer.whenReady()
    const p = wire({ id: 'ParamAngleX', value: 1, durationMs: 4000 })
    expect(await handleBodyAct(p, { getManager: () => mgr })).toBe(true)
    expect(layer.isDriving('ParamAngleX')).toBe(true)
    writes.length = 0
    layer.apply(1000, 'idle')
    expect(writes.find((w) => w.id === 'ParamAngleX')?.value).toBeCloseTo(30, 6)
  })

  it('禁写参数（头发物理）/ 无模型 / 缺 id → false，且不写任何参数', async () => {
    writes.length = 0
    expect(await handleBodyAct(wire({ id: 'ParamHairFront', value: 1, durationMs: 1000 }), { getManager: () => mgr })).toBe(false)
    expect(await handleBodyAct(wire({ id: 'ParamAngleX', value: 1 }), { getManager: () => null })).toBe(false)
    expect(await handleBodyAct(wire({ value: 1 }), { getManager: () => mgr })).toBe(false)
    expect(layer.isDriving('ParamHairFront')).toBe(false)
  })
})
