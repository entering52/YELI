import { describe, it, expect, beforeEach, vi } from 'vitest'
import { invokeRpc, configDegraded, configWriteFailed } from '@/api/rpc'

const mockInvoke = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/api/core', () => ({
  invoke: mockInvoke,
}))

/** 降级态专用码（Rust config_unavailable）：只有它触发降级横幅 + 降级默认值 */
const DEGRADED = {
  code: 'CONFIG_UNAVAILABLE',
  message: '配置存储不可用（ConfigManager 初始化失败），请检查 yeli_rust.json 或重启应用',
  retryable: false,
}

describe('API: rpc 全局 wrapper（CONFIG_UNAVAILABLE 降级统一呈现）', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
    configDegraded.value = false
    configWriteFailed.value = false
  })

  it('CONFIG_UNAVAILABLE 且提供 degraded → 返回降级值并标记 configDegraded（读类不静默中止）', async () => {
    mockInvoke.mockRejectedValue(DEGRADED)
    const result = await invokeRpc<string[]>({ type: 'configGetTtsList' }, [])
    expect(result).toEqual([])
    expect(configDegraded.value).toBe(true)
  })

  it('CONFIG_UNAVAILABLE 但未提供 degraded → rethrow（写类绝不虚报保存成功）', async () => {
    mockInvoke.mockRejectedValue(DEGRADED)
    await expect(
      invokeRpc<void>({ type: 'configSet', key: 'theme', value: 'light' }),
    ).rejects.toMatchObject({ code: 'CONFIG_UNAVAILABLE' })
    expect(configDegraded.value).toBe(true)
  })

  it('字符串形态 CONFIG_UNAVAILABLE 也能识别', async () => {
    mockInvoke.mockRejectedValue('CONFIG_UNAVAILABLE: 配置存储不可用（ConfigManager 初始化失败）')
    const r = await invokeRpc<string>({ type: 'configGet', key: 'theme' }, 'degraded')
    expect(r).toBe('degraded')
    expect(configDegraded.value).toBe(true)
  })

  it('code 缺失但文案是降级文案 → 仍按降级处理（message 兜底）', async () => {
    mockInvoke.mockRejectedValue({ message: '配置存储不可用（ConfigManager 初始化失败）' })
    const r = await invokeRpc<string>({ type: 'configGet', key: 'theme' }, 'degraded')
    expect(r).toBe('degraded')
    expect(configDegraded.value).toBe(true)
  })

  it('非降级错误 → 原样 rethrow（不误吞普通失败）', async () => {
    mockInvoke.mockRejectedValue({ code: 'INTERNAL_ERROR', message: 'boom' })
    await expect(
      invokeRpc<unknown>({ type: 'orchestratorSpawn', adapterName: 'a', briefing: {} }, 'degraded'),
    ).rejects.toMatchObject({ code: 'INTERNAL_ERROR' })
    expect(configDegraded.value).toBe(false)
  })

  it('成功 → 透传结果且透传 invoke 参数形状（vitest mock 兼容）', async () => {
    mockInvoke.mockResolvedValue('dark')
    const r = await invokeRpc<string>({ type: 'configGet', key: 'theme' }, 'fallback')
    expect(r).toBe('dark')
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'configGet', key: 'theme' } })
    expect(configDegraded.value).toBe(false)
  })

  it('写类 CONFIG_UNAVAILABLE（未传 degraded）→ rethrow 且 configWriteFailed 置 true', async () => {
    mockInvoke.mockRejectedValue(DEGRADED)
    await expect(
      invokeRpc<void>({ type: 'configSet', key: 'theme', value: 'light' }),
    ).rejects.toMatchObject({ code: 'CONFIG_UNAVAILABLE' })
    expect(configWriteFailed.value).toBe(true)
  })

  it('写类成功 → 透传结果且 configWriteFailed 清除为 false', async () => {
    configWriteFailed.value = true // 前置为已失败，验证成功分支清除标记
    mockInvoke.mockResolvedValue(undefined)
    await invokeRpc<void>({ type: 'configSet', key: 'theme', value: 'light' })
    expect(configWriteFailed.value).toBe(false)
  })

  it('读类 CONFIG_UNAVAILABLE（传 degraded）→ 返回降级值且 configWriteFailed 保持 false（不受影响）', async () => {
    mockInvoke.mockRejectedValue(DEGRADED)
    const result = await invokeRpc<string[]>({ type: 'configGetTtsList' }, [])
    expect(result).toEqual([])
    expect(configWriteFailed.value).toBe(false)
  })

  it('读类成功（传 degraded）→ 透传结果且 configWriteFailed 保持 false（不受影响）', async () => {
    mockInvoke.mockResolvedValue(['tts-a'])
    const result = await invokeRpc<string[]>({ type: 'configGetTtsList' }, [])
    expect(result).toEqual(['tts-a'])
    expect(configWriteFailed.value).toBe(false)
  })
})

// 2026-09-11 错误码拆分回归：通用 CONFIG_ERROR（AppError::Config：B1 门禁拒绝/参数非法/
// config.rs 写失败）语义是普通失败 —— 绝不能被当成"配置存储不可用"降级，否则前端会点亮
// "ConfigManager 初始化失败"横幅、吞掉真实原因，并把"最近一次保存未生效"误标在无关命令上。
describe('API: 通用 CONFIG_ERROR 不得触发降级', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
    configDegraded.value = false
    configWriteFailed.value = false
  })

  /** ClearHubBackground 门禁拒绝的真实 payload 形状（message 被 to_payload 剥成"配置错误"） */
  const GATE_REJECT = { code: 'CONFIG_ERROR', message: '配置错误', retryable: false }

  it('读类传 degraded：门禁拒绝仍 rethrow（不返回降级值假装成功）', async () => {
    mockInvoke.mockRejectedValue(GATE_REJECT)
    await expect(
      invokeRpc<unknown>({ type: 'configGet', key: 'theme' }, null),
    ).rejects.toMatchObject({ code: 'CONFIG_ERROR' })
    expect(configDegraded.value).toBe(false)
  })

  it('写类（无 degraded）：门禁拒绝 rethrow 且 configWriteFailed 保持 false（不虚报保存未生效）', async () => {
    mockInvoke.mockRejectedValue(GATE_REJECT)
    await expect(
      invokeRpc<boolean>({ type: 'clearHubBackground', imagePath: 'C:/x/hub_bg.1.png' }),
    ).rejects.toMatchObject({ code: 'CONFIG_ERROR' })
    expect(configDegraded.value).toBe(false)
    expect(configWriteFailed.value).toBe(false)
  })

  it('config.rs 写失败（CONFIG_ERROR 同码）同样不降级', async () => {
    mockInvoke.mockRejectedValue({ code: 'CONFIG_ERROR', message: '配置错误', retryable: false })
    await expect(
      invokeRpc<void>({ type: 'configSet', key: 'theme', value: 'light' }),
    ).rejects.toMatchObject({ code: 'CONFIG_ERROR' })
    expect(configDegraded.value).toBe(false)
    expect(configWriteFailed.value).toBe(false)
  })
})
