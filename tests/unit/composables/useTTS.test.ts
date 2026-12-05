import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { mockInvoke } from '../../mocks/tauri-core'
import { mockAddLog } from '../../mocks/tauri-core'

vi.mock('@/composables/useConsole', () => ({
  useConsole: () => ({
    addLog: mockAddLog,
    logs: { value: [] },
    clearLogs: vi.fn(),
    initConsoleListener: vi.fn(),
    hijackNativeConsole: vi.fn(),
  }),
}))

// lipsync 间谍（播放联动断言用；vi.hoisted 保证 vi.mock 工厂可引用）
const lipsyncSpies = vi.hoisted(() => ({
  playVolumes: vi.fn(),
  close: vi.fn(),
  startRandomAnimation: vi.fn(),
  stopRandomAnimation: vi.fn(),
  isRandomAnimating: vi.fn(() => false),
  createController: vi.fn(),
  destroyController: vi.fn(),
  getController: vi.fn(),
}))
vi.mock('@/composables/useLipsync', () => ({
  useLipsync: () => lipsyncSpies,
}))

// Live2DManager 桥间谍（说话态 / 情绪→表情预设联动；方案2/3 集成项）
// 2026-09-20：表情落地改走 useEmotionExpression 统一入口 —— 该入口先问
// hasExpressionPresets() 决定「预设优先 / 旧绑定回退」，故间谍必须提供该方法
// （返回 true = 预设通道就绪，断言仍落在 setExpressionPreset 上）。
const managerSpies = vi.hoisted(() => ({
  hasExpressionPresets: vi.fn(() => true),
  setExpressionPreset: vi.fn(async () => true),
  setExpression: vi.fn(async () => true),
  resetExpressionPreset: vi.fn(),
  resetExpression: vi.fn(),
  getMotionList: vi.fn(() => ({})),
  playMotion: vi.fn(async () => true),
  setInteractionState: vi.fn(),
  beginInteractionAttention: vi.fn(),
}))
const bridgeRef = vi.hoisted(() => ({ current: null as unknown }))
vi.mock('@/live2d/bridge', () => ({
  getActiveManager: () => bridgeRef.current,
  setActiveManager: vi.fn(),
}))

import { useTTS } from '@/composables/useTTS'

describe('useTTS', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
    mockAddLog.mockReset()
  })

  it('initial state is idle', () => {
    const tts = useTTS()
    expect(tts.isPlayingTTS.value).toBe(false)
    expect(tts.isTtsEnabled.value).toBe(false)
    expect(tts.ttsList.value).toEqual([])
    expect(tts.activeTtsId.value).toBe('')
  })

  it('loadTtsConfig reads from ConfigStore with defaults', async () => {
    // mockInvoke returns undefined by default → nullish coalescing falls back to defaults
    const tts = useTTS()
    await tts.loadTtsConfig()
    expect(tts.isTtsEnabled.value).toBe(false)
    expect(tts.ttsList.value).toEqual([])
    expect(tts.activeTtsId.value).toBe('')
  })

  it('loadTtsConfig auto-selects first when list exists but no active ID', async () => {
    mockInvoke
      .mockResolvedValueOnce(false)                                            // tts.enabled
      .mockResolvedValueOnce([{ id: 'v1', name: 'Engine 1' }, { id: 'v2', name: 'Engine 2' }]) // getTtsList()
      .mockResolvedValueOnce('')                                                // tts.activeId
    const tts = useTTS()
    await tts.loadTtsConfig()
    expect(tts.activeTtsId.value).toBe('v1')
  })

  it('saveTtsConfig persists via ConfigStore', async () => {
    mockInvoke.mockResolvedValue(undefined)
    const tts = useTTS()
    tts.ttsList.value = [{ id: 'v1' }]
    tts.activeTtsId.value = 'v1'
    await tts.saveTtsConfig()
    // saveTtsConfig calls rc.set('tts.list', ...), rc.set('tts.activeId', ...), rc.set('tts.enabled', ...)
    // each → configSet → invoke('rpc_handler', { cmd: { type: 'configSet', key, value } })
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'configSet', key: 'tts.list', value: [{ id: 'v1' }] } })
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'configSet', key: 'tts.activeId', value: 'v1' } })
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'configSet', key: 'tts.enabled', value: false } })
  })

  it('stopTTS resets all state', () => {
    const tts = useTTS()
    tts.isPlayingTTS.value = true
    tts.stopTTS()
    expect(tts.isPlayingTTS.value).toBe(false)
  })

  it('speakSentence returns early when TTS disabled', () => {
    const tts = useTTS()
    tts.isTtsEnabled.value = false
    tts.speakSentence('hello')
    expect(tts.isPlayingTTS.value).toBe(false)
  })

  it('speakSentence returns early for empty text', () => {
    const tts = useTTS()
    tts.isTtsEnabled.value = true
    tts.speakSentence('  ')
    expect(tts.isPlayingTTS.value).toBe(false)
  })

  // ── 队列 ↔ lipsync 联动（方案1：后端 volumes 消费，测试规范集成项）──

  beforeEach(() => {
    lipsyncSpies.playVolumes.mockReset()
    lipsyncSpies.close.mockReset()
    lipsyncSpies.startRandomAnimation.mockReset()
    // 兜底停表断言需要干净的调用记录（否则会串到前面用例的调用）
    lipsyncSpies.stopRandomAnimation.mockReset()
    // 桥：默认登记 manager 间谍（无 manager 场景另测）
    bridgeRef.current = managerSpies
    managerSpies.setExpressionPreset.mockClear()
    managerSpies.resetExpressionPreset.mockClear()
    managerSpies.setInteractionState.mockClear()
    // node 环境无 Audio/URL.createObjectURL → 播放路径桩
    class FakeAudio {
      onended: (() => void) | null = null
      onerror: (() => void) | null = null
      src = ''
      play = vi.fn(async () => undefined)
      pause = vi.fn()
    }
    vi.stubGlobal('Audio', FakeAudio as unknown as typeof Audio)
    vi.stubGlobal('URL', {
      createObjectURL: vi.fn(() => 'blob:test'),
      revokeObjectURL: vi.fn(),
    })
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('playSingleSentence: 带 volumes 的合成结果 → playVolumes 驱动口型', async () => {
    const volumes = [0.1, 0.5, 0.9]
    mockInvoke.mockImplementation(async (_cmd: string, payload: { cmd?: { type?: string } }) => {
      if (payload?.cmd?.type === 'ttsSynthesize') {
        return { audioBase64: btoa('fake-wav-bytes'), volumes, sliceMs: 25 }
      }
      return undefined
    })
    const tts = useTTS()
    tts.isTtsEnabled.value = true
    await tts.speakSentence('你好')
    expect(lipsyncSpies.playVolumes).toHaveBeenCalledWith(volumes, 25)
    expect(lipsyncSpies.startRandomAnimation).not.toHaveBeenCalled()
    expect(tts.isPlayingTTS.value).toBe(false)
  })

  it('playSingleSentence: 空 volumes（外部引擎解码失败）→ 降级随机口型', async () => {
    mockInvoke.mockImplementation(async (_cmd: string, payload: { cmd?: { type?: string } }) => {
      if (payload?.cmd?.type === 'ttsSynthesize') {
        return { audioBase64: btoa('fake-wav-bytes'), volumes: [], sliceMs: 25 }
      }
      return undefined
    })
    const tts = useTTS()
    tts.isTtsEnabled.value = true
    await tts.speakSentence('你好')
    expect(lipsyncSpies.playVolumes).not.toHaveBeenCalled()
    expect(lipsyncSpies.startRandomAnimation).toHaveBeenCalled()
  })

  it('stopTTS: 立即归零口型（A2 打断路径）', () => {
    const tts = useTTS()
    tts.stopTTS()
    expect(lipsyncSpies.close).toHaveBeenCalledWith(true)
  })

  // ── 兜底停表（2026-09-20 审计：纯文字模式随机口型无播放门禁）──
  // 保留「纯文字模式主动动嘴」的有意设计，只在所有终止路径补兜底停表，
  // 避免 150ms setInterval 泄漏到下一回合继续写 ParamMouthOpenY。

  it('stopTTS: 兜底停掉随机口型定时器（打断时不得残留）', () => {
    const tts = useTTS()
    tts.stopTTS()
    expect(lipsyncSpies.stopRandomAnimation).toHaveBeenCalled()
  })

  it('纯文字模式 speakSentence：起随机口型（有意设计，不因本次改动失效）', () => {
    const tts = useTTS()
    tts.isTtsEnabled.value = false
    void tts.speakSentence('你好')
    expect(lipsyncSpies.startRandomAnimation).toHaveBeenCalled()
  })

  it('队列正常播完：兜底停随机口型定时器', async () => {
    mockInvoke.mockImplementation(async (_cmd: string, payload: { cmd?: { type?: string } }) => {
      if (payload?.cmd?.type === 'ttsSynthesize') {
        return { audioBase64: btoa('fake-wav-bytes'), volumes: [0.5], sliceMs: 25 }
      }
      return undefined
    })
    const tts = useTTS()
    tts.isTtsEnabled.value = true
    await tts.speakSentence('你好')
    expect(lipsyncSpies.stopRandomAnimation).toHaveBeenCalled()
  })

  it('播放失败收口：兜底停随机口型定时器', async () => {
    // volumes 为空 → 走随机口型分支；随后制造播放异常触发 abortPlayback
    mockInvoke.mockImplementation(async (_cmd: string, payload: { cmd?: { type?: string } }) => {
      if (payload?.cmd?.type === 'ttsSynthesize') {
        return { audioBase64: btoa('fake-wav-bytes'), volumes: [], sliceMs: 25 }
      }
      return undefined
    })
    class FailingAudio {
      onended: (() => void) | null = null
      onerror: (() => void) | null = null
      src = ''
      play = vi.fn(async () => { throw new Error('NotAllowedError') })
      pause = vi.fn()
    }
    vi.stubGlobal('Audio', FailingAudio as unknown as typeof Audio)
    const tts = useTTS()
    tts.isTtsEnabled.value = true
    await tts.speakSentence('你好')
    expect(lipsyncSpies.stopRandomAnimation).toHaveBeenCalled()
  })

  // ── 程序化驱动 / 表情预设联动（方案2 B3 + 方案3 C1）──

  it('播放期间进入说话态，队列播完回落待机（C1）', async () => {
    mockInvoke.mockImplementation(async (_cmd: string, payload: { cmd?: { type?: string } }) => {
      if (payload?.cmd?.type === 'ttsSynthesize') {
        return { audioBase64: btoa('fake-wav-bytes'), volumes: [0.5], sliceMs: 25 }
      }
      return undefined
    })
    const tts = useTTS()
    tts.isTtsEnabled.value = true
    await tts.speakSentence('你好')
    const states = managerSpies.setInteractionState.mock.calls.map(c => c[0])
    expect(states).toEqual(['speaking', 'idle'])
  })

  it('句子情绪 → 表情预设随该句生效（B3）', async () => {
    mockInvoke.mockImplementation(async (_cmd: string, payload: { cmd?: { type?: string } }) => {
      if (payload?.cmd?.type === 'ttsSynthesize') {
        return { audioBase64: btoa('fake-wav-bytes'), volumes: [0.5], sliceMs: 25 }
      }
      return undefined
    })
    const tts = useTTS()
    tts.isTtsEnabled.value = true
    await tts.speakSentence('好开心', 'happy')
    // 2026-09-20：表情落地改走统一入口（先读激活模型配置 → hasExpressionPresets 分流），
    // 比直调多两个 await 跳；断言用 waitFor 等微任务链跑完
    await vi.waitFor(() => expect(managerSpies.setExpressionPreset).toHaveBeenCalledWith('happy'))
  })

  it('normal/无情绪 → 回落默认表情（不触发预设）', async () => {
    mockInvoke.mockImplementation(async (_cmd: string, payload: { cmd?: { type?: string } }) => {
      if (payload?.cmd?.type === 'ttsSynthesize') {
        return { audioBase64: btoa('fake-wav-bytes'), volumes: [0.5], sliceMs: 25 }
      }
      return undefined
    })
    const tts = useTTS()
    tts.isTtsEnabled.value = true
    await tts.speakSentence('平静一句', 'normal')
    expect(managerSpies.setExpressionPreset).not.toHaveBeenCalled()
    expect(managerSpies.resetExpressionPreset).toHaveBeenCalled()
  })

  it('stopTTS: 回到待机并回落表情', () => {
    const tts = useTTS()
    tts.stopTTS()
    expect(managerSpies.setInteractionState).toHaveBeenCalledWith('idle')
    expect(managerSpies.resetExpressionPreset).toHaveBeenCalled()
  })

  it('无 manager（模型未加载）时联动静默跳过，不抛错', async () => {
    bridgeRef.current = null
    mockInvoke.mockImplementation(async (_cmd: string, payload: { cmd?: { type?: string } }) => {
      if (payload?.cmd?.type === 'ttsSynthesize') {
        return { audioBase64: btoa('fake-wav-bytes'), volumes: [0.5], sliceMs: 25 }
      }
      return undefined
    })
    const tts = useTTS()
    tts.isTtsEnabled.value = true
    await expect(tts.speakSentence('你好', 'happy')).resolves.toBeUndefined()
    expect(lipsyncSpies.playVolumes).toHaveBeenCalled()
  })
})
