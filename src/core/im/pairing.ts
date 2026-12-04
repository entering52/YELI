import { emit } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { OwnerBinding } from './ownerBinding'
import type { IMChannelId } from './types'

/**
 * 主人配对码管理（2026-11-02 IM 接入安全加固）。
 *
 * 单用户口径（设计前提）：本应用只有一位主人，不存在多用户/多租户。
 * 配对码的语义是**确认"正在发消息的这个 IM 身份"就是主人本人**——确认后
 * 把该身份绑定到对应渠道的 owner 位；它绝不产生任何新用户、新权限。
 * owner 绑定之外的会话一律不进 agent（见 router.ts 非 owner 分支）。
 *
 * 挑战-应答模型：router 收到未绑定渠道的入站消息 → challengeFor() 发 6 位
 * 数字码（回复到原会话）→ 主人在**本机**设置页输入该码 → IMLifecycle 监听
 * IM_PAIRING_CONFIRM 调 confirm() → 码对上才绑定 owner。远程方只能拿到码，
 * 放行动作必须发生在本机——这就是"显式放行"。
 *
 * 配对码只在内存（模块级 Map），不落盘：重启即失效，无凭据残留。
 */

/** 配对码有效期：10 分钟（扫码场景主人可能不在电脑前） */
const CODE_TTL_MS = 10 * 60_000
/** 确认尝试上限：防在线穷举 6 位码（配合此上限，爆破面 ≤ 5 次/挑战期） */
const MAX_CONFIRM_ATTEMPTS = 5

interface PendingPairing {
  /** 6 位数字配对码 */
  code: string
  /** 发起挑战的 IM 身份（确认后绑定到 owner 位的就是它） */
  externalUserId: string
  /** 过期时间戳（Date.now() 毫秒） */
  expiresAt: number
  /** 已失败确认次数（达到 MAX_CONFIRM_ATTEMPTS 作废本次挑战） */
  attempts: number
}

/** 每渠道一个挂起挑战（单用户：一个渠道只有一个 owner 位，无需多路挂起） */
const pending = new Map<IMChannelId, PendingPairing>()

/** CSPRNG 生成 6 位数字码（padStart 保证定宽，"012345" 也是合法码） */
function randomCode(): string {
  const buf = new Uint32Array(1)
  crypto.getRandomValues(buf)
  return String(buf[0] % 1_000_000).padStart(6, '0')
}

export const PairingManager = {
  /**
   * 对 channel 上 externalUserId 发起（或复用）配对挑战，返回应在 IM 会话里
   * 回复给对方的配对码。同一用户在有效期内重复触发复用同一码（免得主人连发
   * 几条消息收到一堆不同码）；不同用户触发则**替换**挑战——单用户口径下，
   * 后来的陌生身份不该保住先前的挑战。
   */
  async challengeFor(channel: IMChannelId, externalUserId: string): Promise<string> {
    const existing = pending.get(channel)
    const now = Date.now()
    if (existing && existing.externalUserId === externalUserId && existing.expiresAt > now) {
      return existing.code
    }
    const entry: PendingPairing = {
      code: randomCode(),
      externalUserId,
      expiresAt: now + CODE_TTL_MS,
      attempts: 0,
    }
    pending.set(channel, entry)
    emit(EVENT.IM_PAIRING_PENDING, { channel, externalUserId, expiresAt: entry.expiresAt })
    return entry.code
  },

  /**
   * 校验本机提交的配对码；码对上 → 把挑战发起者绑定为本渠道 owner。
   * 过期 / 无挂起 / 错误码超限 → 拒绝（错误文案不区分具体原因，防探测）。
   */
  async confirm(channel: IMChannelId, code: string): Promise<{ ok: boolean; externalUserId?: string; error?: string }> {
    const entry = pending.get(channel)
    if (!entry || entry.expiresAt <= Date.now()) {
      pending.delete(channel)
      return { ok: false, error: '配对码已过期，请在 IM 上重新发一条消息触发新的配对' }
    }
    if (entry.attempts >= MAX_CONFIRM_ATTEMPTS) {
      pending.delete(channel)
      return { ok: false, error: '尝试次数过多，本次配对已作废，请重新发起' }
    }
    if (code.trim() !== entry.code) {
      entry.attempts += 1
      if (entry.attempts >= MAX_CONFIRM_ATTEMPTS) pending.delete(channel)
      return { ok: false, error: '配对码不对' }
    }
    // 码对上：绑定 owner（这就是唯一的"放行"动作）
    await OwnerBinding.bind(channel, entry.externalUserId)
    pending.delete(channel)
    return { ok: true, externalUserId: entry.externalUserId }
  },

  /** 作废 channel 的挂起挑战（owner 经其它路径绑定时调用，如扫码自动绑定） */
  invalidate(channel: IMChannelId): void {
    pending.delete(channel)
  },

  /** 仅供测试：清空全部挂起状态 */
  resetForTest(): void {
    pending.clear()
  },
}
