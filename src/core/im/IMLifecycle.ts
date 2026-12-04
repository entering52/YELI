import { registerAdapter, getAdapter, getAllAdapters, getChannelFactory, listChannelFactories } from './channelRegistry'
import { IMRouter } from './router'
import './channels' // 副作用：注册内置渠道工厂（QQ/微信）
import { OwnerBinding } from './ownerBinding'
import { PairingManager } from './pairing'
import { useRustConfig } from '@/composables/useRustConfig'
import { isConfigDegradedError } from '@/api/rpc'
import { getErrorMessage } from '@/core/errors'
import { imSendResult } from '@/api/im'
import { EVENT } from '@/types/events'
import { isChannelEnabled, isLoginCapable } from './types'
import type { IMChannelAdapter, IMChannelId, IMChannelStatus, IMBootContext, ImConfig, LoginPrompt } from './types'
import type { ImSendRequestPayload } from '@bindings/ImSendRequestPayload'
import type { UnlistenFn } from '@tauri-apps/api/event'

/**
 * IM 渠道生命周期（2026-08-21 渠道开放化重构）：
 * - 不再含任何平台分支：渠道发现经 channelRegistry 工厂，配置装配下沉到 adapter.boot(ctx)
 * - 交互式登录（扫码等）经通用 im://login* 事件驱动，adapter 实现 LoginCapableAdapter 即可接入
 */
export class IMLifecycle {
  private static instance: IMLifecycle
  private router: IMRouter | null = null
  private initialized = false
  /** 每 channel 待确认的登录提示（login 发起 → pollLogin 确认） */
  private pendingPrompts = new Map<IMChannelId, LoginPrompt>()
  private unlisteners: UnlistenFn[] = []

  static getInstance(): IMLifecycle {
    if (!IMLifecycle.instance) {
      IMLifecycle.instance = new IMLifecycle()
    }
    return IMLifecycle.instance
  }

  async init(): Promise<void> {
    if (this.initialized) return
    this.initialized = true
    this.router = new IMRouter()

    // 监听来自其他窗口（如 settings）的 lifecycle 命令。
    // 注册失败 → 回滚初始化状态并清理半开的监听器（原实现失败后单例仍标记已初始化，
    // 后续重试 init() 直接 no-op，IM 永久失效直到重启应用）
    try {
      await this.setupCommandListener()
    } catch (e) {
      this.unlisteners.forEach(fn => fn())
      this.unlisteners.length = 0
      this.pendingPrompts.clear()
      this.initialized = false
      this.router = null
      console.error('[im-lifecycle] 命令监听器注册失败（已回滚，允许下次重试）:', e)
      throw e
    }

    let cfg: ImConfig
    try {
      cfg = await useRustConfig().getImConfig()
    } catch (e) {
      console.error('[im-lifecycle] 读取 IM 配置失败，跳过渠道自动启动:', e)
      return
    }
    for (const factory of listChannelFactories()) {
      if (!isChannelEnabled(cfg, factory.channelId)) continue
      try {
        await this.startChannel(factory.channelId)
      } catch (err) {
        console.error(`[im-lifecycle] start ${factory.channelId} failed:`, err)
      }
    }
  }

  /** boot 上下文：adapter 经此读写配置（persist 统一吞掉配置降级错误，由全局 ConfigDegradedBanner 呈现） */
  private buildBootContext(): IMBootContext {
    const rc = useRustConfig()
    return {
      getConfig: () => rc.getImConfig(),
      getSecrets: () => rc.getImChannelSecrets(),
      get: (key) => rc.get(key),
      persist: async (key, value) => {
        try {
          await rc.set(key, value)
        } catch (err) {
          if (!isConfigDegradedError(err)) {
            console.error(`[im-lifecycle] persist ${key} 失败（非配置降级）:`, err)
          }
          // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）
        }
      },
    }
  }

  private async setupCommandListener(): Promise<void> {
    const { listen, emit } = await import('@tauri-apps/api/event')

    const unlisten_IM_START = await listen<{ channel: IMChannelId }>(EVENT.IM_START, async (e) => {
      try {
        await this.startChannel(e.payload.channel)
      } catch (err) {
        console.error(`[im-lifecycle] start ${e.payload.channel} failed:`, err)
      }
      emit(EVENT.IM_STATUS_CHANGED, { channel: e.payload.channel, status: this.getStatus(e.payload.channel) })
    })
    this.unlisteners.push(unlisten_IM_START)

    const unlisten_IM_STOP = await listen<{ channel: IMChannelId }>(EVENT.IM_STOP, async (e) => {
      try {
        await this.stopChannel(e.payload.channel)
      } catch (err) {
        console.error(`[im-lifecycle] stop ${e.payload.channel} failed:`, err)
      }
      emit(EVENT.IM_STATUS_CHANGED, { channel: e.payload.channel, status: this.getStatus(e.payload.channel) })
    })
    this.unlisteners.push(unlisten_IM_STOP)

    const unlisten_IM_RESTART = await listen<{ channel: IMChannelId }>(EVENT.IM_RESTART, async (e) => {
      try {
        await this.restart(e.payload.channel)
      } catch (err) {
        console.error(`[im-lifecycle] restart ${e.payload.channel} failed:`, err)
      }
      emit(EVENT.IM_STATUS_CHANGED, { channel: e.payload.channel, status: this.getStatus(e.payload.channel) })
    })
    this.unlisteners.push(unlisten_IM_RESTART)

    const unlisten_IM_REQUEST_STATUS = await listen(EVENT.IM_REQUEST_STATUS, async (e) => {
      const channel = (e.payload as { channel?: unknown })?.channel as IMChannelId
      if (channel) {
        emit(EVENT.IM_STATUS_CHANGED, { channel, status: this.getStatus(channel) })
      }
    })
    this.unlisteners.push(unlisten_IM_REQUEST_STATUS)

    // ── im_send 工具主动发送（2026-08-22）：Rust 侧校验（白名单/限流/确认门）通过后到达，
    // 此处仅负责调 adapter.send() 并回执结果（requestId 配对）。
    // 收件人白名单与确认门已在 Rust 侧完成，前端不重复校验（单一信任源）。
    const unlisten_IM_SEND_REQUEST = await listen<ImSendRequestPayload>(EVENT.IM_SEND_REQUEST, async (e) => {
      const { requestId, channel, toUser, text, media } = e.payload
      try {
        // 富媒体（send_sticker 表情）仅 QQ 落地（2026-11-05 裁决：不做跨平台通用抽象）
        if (media && channel !== 'qq') {
          await imSendResult(requestId, false, `渠道 '${channel}' 不支持发送表情（仅 QQ）`)
          return
        }
        const adapter = getAdapter(channel)
        if (!adapter) {
          await imSendResult(requestId, false, `渠道 '${channel}' 未启动（请在设置页开启并登录）`)
          return
        }
        const status = adapter.getStatus()
        if (status !== 'connected') {
          await imSendResult(requestId, false, `渠道 '${channel}' 当前状态为 ${status}，未就绪`)
          return
        }
        const res = await adapter.send({
          channel,
          externalUserId: toUser,
          externalConversationId: toUser,
          text,
          media: media ?? undefined,
        })
        await imSendResult(requestId, res.ok, res.error)
      } catch (err) {
        await imSendResult(requestId, false, getErrorMessage(err)).catch(console.error)
      }
    })
    this.unlisteners.push(unlisten_IM_SEND_REQUEST)

    // ── 通用交互式登录（扫码/授权链接等，渠道无关）──

    // settings 发起登录
    const unlisten_IM_LOGIN = await listen<{ channel: IMChannelId }>(EVENT.IM_LOGIN, async (e) => {
      await this.startLogin(e.payload.channel)
    })
    this.unlisteners.push(unlisten_IM_LOGIN)

    // adapter 主动请求重新登录（如微信会话过期）—— 自动拉起同款登录流程
    const unlisten_IM_LOGIN_REQUIRED = await listen<{ channel: IMChannelId }>(EVENT.IM_LOGIN_REQUIRED, async (e) => {
      await this.startLogin(e.payload.channel)
    })
    this.unlisteners.push(unlisten_IM_LOGIN_REQUIRED)

    // settings 轮询扫码状态
    const unlisten_IM_LOGIN_POLL = await listen<{ channel: IMChannelId }>(EVENT.IM_LOGIN_POLL, async (e) => {
      await this.pollLogin(e.payload.channel)
    })
    this.unlisteners.push(unlisten_IM_LOGIN_POLL)

    // settings 取消登录
    const unlisten_IM_LOGIN_CANCEL = await listen<{ channel: IMChannelId }>(EVENT.IM_LOGIN_CANCEL, (e) => {
      this.pendingPrompts.delete(e.payload.channel)
    })
    this.unlisteners.push(unlisten_IM_LOGIN_CANCEL)

    // settings 提交登录补充输入（如微信配对验证码）→ adapter.submitLoginInput 消费
    const unlisten_IM_LOGIN_INPUT = await listen<{ channel: IMChannelId; input: string }>(EVENT.IM_LOGIN_INPUT, (e) => {
      const adapter = getAdapter(e.payload.channel)
      if (adapter && isLoginCapable(adapter)) adapter.submitLoginInput?.(e.payload.input)
    })
    this.unlisteners.push(unlisten_IM_LOGIN_INPUT)

    // ── 主人配对（2026-11-02 IM 接入安全加固；单用户口径）──
    // settings 的「主人配对」卡片提交 6 位码 → PairingManager.confirm 校验。
    // 码由 router 对未绑定渠道的首条入站消息发出（挑战），只在本机输入才有效
    // （显式放行）；确认通过 = 把该 IM 身份绑定为渠道 owner，不产生任何新用户。
    const unlisten_IM_PAIRING_CONFIRM = await listen<{ channel: IMChannelId; code: string }>(EVENT.IM_PAIRING_CONFIRM, async (e) => {
      const { emit } = await import('@tauri-apps/api/event')
      const { channel, code } = e.payload
      try {
        const result = await PairingManager.confirm(channel, code)
        emit(EVENT.IM_PAIRING_RESULT, {
          channel,
          ok: result.ok,
          externalUserId: result.externalUserId ?? null,
          error: result.error ?? null,
        })
        if (result.ok) {
          // 新绑定的 owner 需要适配器在下一轮状态广播中体现；此处无需重启渠道，
          // router 每条消息都实时读 owner 绑定（ownerBinding 无缓存）
          console.log(`[im-lifecycle] ${channel} owner 经配对码绑定: ${result.externalUserId}`)
        }
      } catch (err) {
        console.error(`[im-lifecycle] ${channel} 配对确认失败:`, err)
        emit(EVENT.IM_PAIRING_RESULT, {
          channel,
          ok: false,
          externalUserId: null,
          error: getErrorMessage(err),
        })
      }
    })
    this.unlisteners.push(unlisten_IM_PAIRING_CONFIRM)

    // Self-cleaning: triggered by Rust ordered_shutdown() before hub window closes
    const unlisten_shutdown = await listen(EVENT.APP_SHUTDOWN, async () => {
      await this.stop()
    })
    this.unlisteners.push(unlisten_shutdown)
  }

  /** 发起交互式登录：按需启动渠道 → login() → 广播登录提示（二维码/授权链接） */
  private async startLogin(channelId: IMChannelId): Promise<void> {
    const { emit } = await import('@tauri-apps/api/event')
    let adapter = getAdapter(channelId)
    // On-demand start: user may click "扫码登录" before IM_RESTART finishes
    // processing, or before init() reaches startChannel for a pre-enabled channel.
    if (!adapter) {
      try {
        await this.startChannel(channelId)
        adapter = getAdapter(channelId)
      } catch (e) {
        console.error(`[im-lifecycle] on-demand ${channelId} start failed:`, e)
        emit(EVENT.IM_LOGIN_FAIL, { channel: channelId, error: `渠道启动失败: ${getErrorMessage(e)}` })
        return
      }
    }
    if (!adapter) {
      emit(EVENT.IM_LOGIN_FAIL, { channel: channelId, error: '渠道未注册' })
      return
    }
    if (!isLoginCapable(adapter)) {
      emit(EVENT.IM_LOGIN_FAIL, { channel: channelId, error: '该渠道不支持交互式登录' })
      return
    }
    try {
      const prompt = await adapter.login()
      this.pendingPrompts.set(channelId, prompt)
      emit(EVENT.IM_LOGIN_PROMPT, { channel: channelId, promptUrl: prompt.promptUrl })
    } catch (e) {
      emit(EVENT.IM_LOGIN_FAIL, { channel: channelId, error: getErrorMessage(e) })
    }
  }

  /** 轮询登录状态：确认后凭据已由 adapter 持久化（pollLogin 内部），重启渠道恢复会话再广播结果 */
  private async pollLogin(channelId: IMChannelId): Promise<void> {
    const { emit } = await import('@tauri-apps/api/event')
    const adapter = getAdapter(channelId)
    const prompt = this.pendingPrompts.get(channelId)
    if (!adapter || !isLoginCapable(adapter) || !prompt) return
    try {
      const outcome = await adapter.pollLogin(prompt)
      if (outcome.confirmed) {
        this.pendingPrompts.delete(channelId)
        await this.restart(channelId)
        // 广播重启后的真实状态：本路径不经 IM_START/IM_STOP/IM_RESTART 三个命令
        // 处理器（各自事后 emit），漏掉这一步会让设置页停在「扫码前」自行置下的
        // connecting——adapter 重启后已 connected，UI 却一直显示「连接中」。
        emit(EVENT.IM_STATUS_CHANGED, { channel: channelId, status: this.getStatus(channelId) })
      } else {
        // 二维码过期自动换码：替换 pending 提示并广播（前端展示新码、继续轮询）
        if (outcome.refreshedPrompt) {
          this.pendingPrompts.set(channelId, outcome.refreshedPrompt)
          emit(EVENT.IM_LOGIN_PROMPT, { channel: channelId, promptUrl: outcome.refreshedPrompt.promptUrl })
        }
        // 需要用户补充输入（如微信配对验证码）：广播提示，前端经 IM_LOGIN_INPUT 提交
        if (outcome.needInput) {
          emit(EVENT.IM_LOGIN_INPUT_REQUIRED, { channel: channelId, hint: outcome.needInput.hint })
        }
      }
      // emit AFTER credential persist（pollLogin 返回即已落库）so settings reads the fresh value
      emit(EVENT.IM_LOGIN_RESULT, { channel: channelId, confirmed: outcome.confirmed })
    } catch (e) {
      emit(EVENT.IM_LOGIN_RESULT, { channel: channelId, confirmed: false, error: getErrorMessage(e) })
    }
  }

  private async startChannel(channelId: IMChannelId): Promise<void> {
    const existing = getAdapter(channelId)
    const adapter: IMChannelAdapter | undefined = existing ?? getChannelFactory(channelId)?.create()
    if (!adapter) {
      console.warn(`[im-lifecycle] 未注册的渠道: ${channelId}`)
      return
    }

    if (!existing) {
      adapter.onMessage((msg) => this.router?.handleMessage(msg))
      registerAdapter(adapter)
    }

    // 状态跃迁统一由 lifecycle 转事件（渠道不自行 emit，事件总线单一归属）：
    // 长轮询/心跳期间的 connecting→connected 恢复、断线→reconnecting→connected
    // 都在渠道内部发生，不上报则设置页徽标停在旧值。每次 restart 重新装配即可
    // （渠道只保留单个 handler）。
    adapter.onStatusChange?.((status) => {
      void this.relayStatus(channelId, status)
    })

    // boot 自装配配置：凭证不全返回 false（跳过启动），失败向上抛（由调用方反馈）
    await adapter.boot(this.buildBootContext())

    // 登录即绑定 owner（渠道无关）：扫码/授权登录者本人即 owner。
    // 仅未绑定时自动写入（不覆盖手动配置）；否则 router 的 owner 校验会把
    // 登录者本人的消息当「非 owner」静默丢弃（微信接入后收不到回复的根因）。
    await this.autoBindOwner(channelId, adapter)
  }

  private async autoBindOwner(channelId: IMChannelId, adapter: IMChannelAdapter): Promise<void> {
    try {
      const accountId = adapter.getLoginAccountId?.()
      if (!accountId) return
      const bound = await OwnerBinding.getBoundOwner(channelId)
      if (bound) return // 已绑定（本人或其他账号）→ 尊重既有配置，不覆盖
      await OwnerBinding.bind(channelId, accountId)
      // 主人已由登录路径绑定 → 作废该渠道的挂起配对挑战（若有的话），
      // 防止旧挑战码再被用于"覆盖"刚绑定的 owner（挑战绑定的 bind 无条件写）
      PairingManager.invalidate(channelId)
      console.log(`[im-lifecycle] ${channelId} owner 自动绑定: ${accountId}`)
    } catch (e) {
      // best-effort：绑定失败不阻塞渠道启动（用户仍可在设置页手动绑定）
      console.warn(`[im-lifecycle] ${channelId} owner 自动绑定失败:`, e)
    }
  }

  async stop(): Promise<void> {
    this.unlisteners.forEach(fn => fn())
    this.unlisteners.length = 0
    this.pendingPrompts.clear()
    this.initialized = false
    this.router = null
    for (const a of getAllAdapters()) {
      await a.stop()
    }
  }

  async stopChannel(channelId: IMChannelId): Promise<void> {
    const existing = getAdapter(channelId)
    if (existing) await existing.stop()
  }

  async restart(channelId: IMChannelId): Promise<void> {
    const existing = getAdapter(channelId)
    if (existing) await existing.stop()
    await this.startChannel(channelId)
  }

  getStatus(channelId: IMChannelId): IMChannelStatus {
    return getAdapter(channelId)?.getStatus() ?? 'disconnected'
  }

  /** 渠道内部状态跃迁 → IM_STATUS_CHANGED（唯一广播出口，见 startChannel 装配处） */
  private async relayStatus(channel: IMChannelId, status: IMChannelStatus): Promise<void> {
    const { emit } = await import('@tauri-apps/api/event')
    emit(EVENT.IM_STATUS_CHANGED, { channel, status })
  }

  isRunning(): boolean {
    return this.initialized
  }
}
