import { describe, it, expect, beforeEach, vi } from 'vitest'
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

import { useRecorder } from '@/composables/useRecorder'

describe('useRecorder', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
    mockAddLog.mockReset()
  })

  it('initial state is idle', () => {
    const r = useRecorder()
    expect(r.isAutoVoiceMode.value).toBe(false)
    expect(r.isListening.value).toBe(false)
    expect(r.isRecording.value).toBe(false)
  })

  it('loadVadConfig reads from ConfigStore with defaults', async () => {
    // mockInvoke returns undefined by default → nullish coalescing uses defaults
    const r = useRecorder()
    expect(r.silenceThreshold.value).toBe(30)
    expect(r.silenceDuration.value).toBe(1500)
    await r.loadVadConfig()
    // loadVadConfig calls useRustConfig().get() twice → invoke
    expect(mockInvoke).toHaveBeenCalledTimes(2)
    // defaults preserved when saved config is null/undefined
    expect(r.silenceThreshold.value).toBe(30)
    expect(r.silenceDuration.value).toBe(1500)
  })

  it('saveVadConfig stores values and logs', async () => {
    mockInvoke.mockResolvedValue(undefined)
    const r = useRecorder()
    await r.saveVadConfig(50, 2000)
    expect(r.silenceThreshold.value).toBe(50)
    expect(r.silenceDuration.value).toBe(2000)
    // saveVadConfig calls useRustConfig().set() twice → each is invoke('rpc_handler', { cmd: { type: 'configSet', key, value } })
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'configSet', key: 'yeli_vad_threshold', value: 50 } })
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'configSet', key: 'yeli_vad_duration', value: 2000 } })
    expect(mockAddLog).toHaveBeenCalledWith('success', 'AudioVAD', expect.stringContaining('VAD'))
  })

  it('stopAutoVoice resets all state', () => {
    const r = useRecorder()
    r.stopAutoVoice()
    expect(r.isAutoVoiceMode.value).toBe(false)
    expect(r.isListening.value).toBe(false)
    expect(r.isRecording.value).toBe(false)
  })

  it('startAutoVoice fails gracefully when getUserMedia fails', async () => {
    const r = useRecorder()
    await r.startAutoVoice(() => {})
    expect(r.isAutoVoiceMode.value).toBe(false)
    expect(mockAddLog).toHaveBeenCalledWith('error', 'AudioVAD', expect.any(String))
  })
})
