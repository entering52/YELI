import { describe, it, expect, beforeEach, vi } from 'vitest'

const mockInvoke = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/api/core', () => ({
  invoke: mockInvoke,
}))

describe('API: config (rpc_handler)', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
  })

  it('configGet calls rpc_handler with configGet cmd', async () => {
    mockInvoke.mockResolvedValue('dark')
    const { configGet } = await import('@/api/config')
    await configGet('theme')

    const [cmd, args] = mockInvoke.mock.calls[0] as any[]
    expect(cmd).toBe('rpc_handler')
    expect(args.cmd.type).toBe('configGet')
    expect(args.cmd.key).toBe('theme')
  })

  it('configSet calls rpc_handler with configSet cmd', async () => {
    mockInvoke.mockResolvedValue(undefined)
    const { configSet } = await import('@/api/config')
    await configSet('theme', 'light')

    const [cmd, args] = mockInvoke.mock.calls[0] as any[]
    expect(cmd).toBe('rpc_handler')
    expect(args.cmd.type).toBe('configSet')
    expect(args.cmd.key).toBe('theme')
    expect(args.cmd.value).toBe('light')
  })

  it('imGetConfig calls rpc_handler with imGetConfig cmd', async () => {
    mockInvoke.mockResolvedValue({ qq: {}, wechat: {} })
    const { imGetConfig } = await import('@/api/config')
    await imGetConfig()

    const [cmd, args] = mockInvoke.mock.calls[0] as any[]
    expect(cmd).toBe('rpc_handler')
    expect(args.cmd.type).toBe('imGetConfig')
  })

  it('imGetChannelSecrets calls rpc_handler with imGetChannelSecrets cmd', async () => {
    mockInvoke.mockResolvedValue({ qqAppSecret: 'x', qqBotToken: '', wechatBotToken: '', wechatSyncBuf: '' })
    const { imGetChannelSecrets } = await import('@/api/config')
    await imGetChannelSecrets()

    const [cmd, args] = mockInvoke.mock.calls[0] as any[]
    expect(cmd).toBe('rpc_handler')
    expect(args.cmd.type).toBe('imGetChannelSecrets')
  })

  it('configGet 在 CONFIG_UNAVAILABLE 时返回 null 而非 reject（读类降级，onMounted 不中止）', async () => {
    mockInvoke.mockRejectedValue({
      code: 'CONFIG_UNAVAILABLE',
      message: '配置存储不可用（ConfigManager 初始化失败），请检查 yeli_rust.json 或重启应用',
      retryable: false,
    })
    const { configGet } = await import('@/api/config')
    const result = await configGet('theme')
    expect(result).toBeNull()
  })

  it('configSet 在 CONFIG_UNAVAILABLE 时 rethrow（写类不虚报保存成功）', async () => {
    mockInvoke.mockRejectedValue({
      code: 'CONFIG_UNAVAILABLE',
      message: '配置存储不可用（ConfigManager 初始化失败），请检查 yeli_rust.json 或重启应用',
      retryable: false,
    })
    const { configSet } = await import('@/api/config')
    await expect(configSet('theme', 'light')).rejects.toMatchObject({ code: 'CONFIG_UNAVAILABLE' })
  })

  it('configGet 在通用 CONFIG_ERROR（参数非法/门禁拒绝）时 rethrow（非降级不掩盖）', async () => {
    mockInvoke.mockRejectedValue({ code: 'CONFIG_ERROR', message: '配置错误', retryable: false })
    const { configGet } = await import('@/api/config')
    await expect(configGet('theme')).rejects.toMatchObject({ code: 'CONFIG_ERROR' })
  })
})
