import { describe, it, expect, vi, beforeEach } from 'vitest'
import { OwnerBinding } from '@/core/im/ownerBinding'

const mockGet = vi.fn()
const mockSet = vi.fn()
const mockGetImConfig = vi.fn()

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({
    get: mockGet,
    set: mockSet,
    getImConfig: mockGetImConfig,
  }),
}))

describe('OwnerBinding（渠道无关 owner 配置键）', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('isOwner returns false when no owner bound', async () => {
    mockGetImConfig.mockResolvedValue({
      qq: { ownerOpenId: null },
      wechat: { ownerIlinkUserId: null },
    })
    expect(await OwnerBinding.isOwner('qq', 'user1')).toBe(false)
  })

  it('isOwner returns true when user matches bound owner', async () => {
    mockGetImConfig.mockResolvedValue({
      qq: { ownerOpenId: 'owner123' },
      wechat: { ownerIlinkUserId: null },
    })
    expect(await OwnerBinding.isOwner('qq', 'owner123')).toBe(true)
  })

  // ── 回归：微信接入后「收到消息但不回复」的真根因 ──
  // im.qq / im.wechat 属 config.rs SENSITIVE_KEY_PREFIXES，rpc.rs 读侧 ConfigGet
  // 对匹配前缀一律返回 Null（与写侧对 im.qq/im.wechat 的豁免不对称）。owner 校验
  // 若走 configGet，读回恒为 null → isOwner 恒 false → router 静默丢弃所有消息。
  // owner 值必须经 imGetConfig（Rust 结构体，与 settings 页同源）读取。
  it('回归：configGet 对 im.wechat 返回 null 时，owner 仍需经 imGetConfig 正确校验', async () => {
    const owner = 'o9cq80_9ia8xodnCueNLKgUoNW5g@im.wechat'
    mockGet.mockResolvedValue(null) // 真实门禁行为：敏感前缀读回 Null
    mockGetImConfig.mockResolvedValue({
      qq: { ownerOpenId: null },
      wechat: { ownerIlinkUserId: owner },
    })
    expect(await OwnerBinding.isOwner('wechat', owner)).toBe(true)
    expect(await OwnerBinding.getBoundOwner('wechat')).toBe(owner)
  })

  it('回归：configGet 对 im.qq 返回 null 时，owner 仍需经 imGetConfig 正确校验', async () => {
    mockGet.mockResolvedValue(null)
    mockGetImConfig.mockResolvedValue({
      qq: { ownerOpenId: 'owner_open_1' },
      wechat: { ownerIlinkUserId: null },
    })
    expect(await OwnerBinding.isOwner('qq', 'owner_open_1')).toBe(true)
  })

  it('imGetConfig 返回 null owner → getBoundOwner 归 null（非 undefined）', async () => {
    mockGetImConfig.mockResolvedValue({
      qq: { ownerOpenId: null },
      wechat: { ownerIlinkUserId: null },
    })
    expect(await OwnerBinding.getBoundOwner('wechat')).toBe(null)
    expect(await OwnerBinding.getBoundOwner('qq')).toBe(null)
  })

  it('未知渠道默认 im.<channel>.ownerId 键（新渠道零配置接入）', async () => {
    mockGet.mockResolvedValue('tg_owner')
    expect(await OwnerBinding.isOwner('telegram', 'tg_owner')).toBe(true)
    expect(mockGet).toHaveBeenCalledWith('im.telegram.ownerId')

    await OwnerBinding.bind('telegram', 'tg_owner')
    expect(mockSet).toHaveBeenCalledWith('im.telegram.ownerId', 'tg_owner')

    await OwnerBinding.unbind('telegram')
    expect(mockSet).toHaveBeenCalledWith('im.telegram.ownerId', null)

    // 未知渠道不得走 imGetConfig（结构体只覆盖 qq/wechat）
    expect(mockGetImConfig).not.toHaveBeenCalled()
  })

  it('binds owner', async () => {
    await OwnerBinding.bind('qq', 'owner123')
    expect(mockSet).toHaveBeenCalledWith('im.qq.ownerOpenId', 'owner123')
  })

  it('unbinds owner', async () => {
    await OwnerBinding.unbind('qq')
    expect(mockSet).toHaveBeenCalledWith('im.qq.ownerOpenId', null)
  })

  // isDelegationEnabled / im.delegationViaIm 已随 2026-11-02 IM 接入安全加固移除
  // （单用户口径：非 owner 消息不再有"委托"旁路，一律丢弃或走配对确认）。
})
