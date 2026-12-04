import type { IMChannelAdapter, InboundIMMessage, OutboundIMMessage } from './types'
import { getErrorMessage } from '@/core/errors'
import { getAdapter } from './channelRegistry'
import { listen, emit } from '@tauri-apps/api/event'
import { useRustConfig } from '@/composables/useRustConfig'
import { OWNER_SESSION_ID } from './sessionNamespace'
import { insertMessage } from '@/core/Database'
import { EVENT, type TurnCompletedPayload } from '@/types/events'
import { getProviders } from '@/api/config'
import { pushImMessage } from '@/api/im'
import { animaRelationInteract } from '@/api/anima'
import { OwnerBinding } from './ownerBinding'
import { PairingManager } from './pairing'

const rc = useRustConfig()

const STREAM_TIMEOUT_MS = 30_000
const DEFAULT_RATE_LIMIT_PER_MINUTE = 10

/**
 * Markdown → 纯文本（IM 出站格式适配，2026-08-15）：
 * QQ/微信等 IM 渠道不渲染 Markdown，模型回复中的标记符号（**、`、#、[]() 等）
 * 会以原文露出。本函数保守转换——只移除标记符号、保留内容与换行/列表结构：
 * - 代码块围栏 ``` 行去掉（内容保留）；行内代码去反引号包裹
 * - 标题 #/## → 去前缀；引用 > → 去前缀；水平线 ---/*** → —
 * - 无序列表（- 或 * 或 + 开头）→ •；有序列表 1. 保留（本身可读）
 * - 粗体/斜体/删除线去包裹；链接 [text](url) → text；图片 ![alt](url) → [图片]
 * - 下划线斜体要求词边界（snake_case 标识符不误伤）
 */
export function markdownToPlain(md: string): string {
  if (!md) return md
  let text = md
  // 1. 代码块围栏行（```lang / ```）→ 去掉围栏本身，内容保留
  text = text.replace(/^```[^\n]*$/gm, '')
  // 2. 图片 → [图片]；链接 [text](url) → text
  text = text.replace(/!\[[^\]]*\]\([^)]*\)/g, '[图片]')
  text = text.replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
  // 3. 行内代码 `x` / ``x`` → x
  text = text.replace(/`+([^`\n]*?)`+/g, '$1')
  // 4. 粗斜体/粗体/斜体/删除线（星号系 + 下划线系；下划线系加词边界防 snake_case 误伤）
  text = text.replace(/(\*\*\*|___)(?=\S)([^\n]+?)(?<=\S)\1/g, '$2')
  text = text.replace(/(\*\*|__)(?=\S)([^\n]+?)(?<=\S)\1/g, '$2')
  text = text.replace(/\*(?=\S)([^\n]+?)(?<=\S)\*/g, '$1')
  text = text.replace(/(?<![A-Za-z0-9])_(?=\S)([^\n]+?)(?<=\S)_(?![A-Za-z0-9])/g, '$1')
  text = text.replace(/~~(?=\S)([^\n]+?)(?<=\S)~~/g, '$1')
  // 5. 标题/引用/水平线/无序列表（逐行前缀）
  return text
    .replace(/^#{1,6}\s+/gm, '')
    .replace(/^>\s?/gm, '')
    .replace(/^\s*(-{3,}|\*{3,}|_{3,})\s*$/gm, '—')
    .replace(/^(\s*)[-*+]\s+/gm, '$1• ')
}

/** SessionLoop 待回复消息：FIFO 队列项 */
interface PendingSessionLoopMessage {
  msg: InboundIMMessage
  adapter: IMChannelAdapter
  timer: ReturnType<typeof setTimeout> | null
}

export class IMRouter {
  private static rateLimitMap = new Map<string, number[]>()
  private static rateLimitCleanupTimer: ReturnType<typeof setInterval> | null = null

  /** I-1 自愈：每 session 一个 FIFO 待回复队列（SessionLoop 路径） */
  private sessionLoopQueue = new Map<string, PendingSessionLoopMessage[]>()
  /** 每 session 共享的 TURN_COMPLETED 监听器 unlisten（队列清空即退订） */
  private sessionLoopUnlisten = new Map<string, () => void>()
  /** 每 session 监听器创建 Promise（并发首次进入时去重，防重复 listen 双发） */
  private sessionLoopListenerPromise = new Map<string, Promise<() => void>>()

  /** Check per-user rate limit. Returns true if allowed, false if rate-limited. */
  private async checkRateLimit(msg: InboundIMMessage): Promise<boolean> {
    const limit = (await rc.get<number>('im.rateLimitPerMinute')) ?? DEFAULT_RATE_LIMIT_PER_MINUTE
    const key = `${msg.channel}:${msg.externalUserId}`
    const now = Date.now()
    const timestamps = IMRouter.rateLimitMap.get(key) ?? []
    const recent = timestamps.filter(t => now - t < 60_000)
    if (recent.length >= limit) {
      console.warn('[im-router] Rate limit exceeded, dropping message:', { key, recentCount: recent.length, limit })
      return false
    }
    recent.push(now)
    IMRouter.rateLimitMap.set(key, recent)

    if (!IMRouter.rateLimitCleanupTimer) {
      IMRouter.rateLimitCleanupTimer = setInterval(() => {
        const cutoff = Date.now() - 60_000
        for (const [k, ts] of IMRouter.rateLimitMap) {
          const remaining = ts.filter(t => t > cutoff)
          if (remaining.length === 0) {
            IMRouter.rateLimitMap.delete(k)
          } else {
            IMRouter.rateLimitMap.set(k, remaining)
          }
        }
        if (IMRouter.rateLimitMap.size === 0 && IMRouter.rateLimitCleanupTimer) {
          clearInterval(IMRouter.rateLimitCleanupTimer)
          IMRouter.rateLimitCleanupTimer = null
        }
      }, 5 * 60_000)
    }

    return true
  }

  async handleMessage(msg: InboundIMMessage): Promise<void> {
    const adapter = getAdapter(msg.channel)
    if (!adapter) return

    // Rate limiting — drop message if exceeded
    if (!await this.checkRateLimit(msg)) return

    // Owner binding enforcement（单用户口径，2026-11-02 加固：委托路径已移除）。
    // 本应用只有一位主人：owner 绑定之外的任何 IM 身份都不进 agent。
    const boundOwner = await OwnerBinding.getBoundOwner(msg.channel)
    if (boundOwner !== msg.externalUserId) {
      if (boundOwner) {
        // 已绑定主人：其他一切身份一律静默丢弃——fail-closed，不给陌生会话
        // 任何可用于探测"这个 bot 活着/会回什么"的反馈
        console.warn('[im-router] Non-owner message dropped:', {
          channel: msg.channel,
          userId: msg.externalUserId,
          textPreview: msg.text?.slice(0, 80),
        })
        return
      }
      // 渠道尚未绑定主人：可能是主人本人的新账号，也可能陌生人——一律先当陌生人。
      // 发配对码挑战，码必须由主人在本机设置页输入确认（显式放行）才绑定 owner；
      // 确认之前该会话的消息绝不进 agent。配对码只确认主人身份，不产生新用户。
      const code = await PairingManager.challengeFor(msg.channel, msg.externalUserId)
      adapter.send(this.reply(adapter, msg, `我还不认识这个账号呢。如果你是我的主人，请在电脑上打开「夜璃 → 设置 → IM 接入」，在「主人配对」里输入配对码 ${code} 确认是你本人（10 分钟内有效）。`))
        .catch(e => console.warn('[im-router] send failed:', e))
      return
    }

    // 非文本消息（图片/语音/文件/视频）：暂不支持解析，友好告知而非静默丢弃
    if (!msg.text) {
      adapter.send(this.reply(adapter, msg, '图片/语音这类消息我还看不懂，发文字给我吧～')).catch(e => console.warn('[im-router] send failed:', e))
      return
    }

    await this.handleChat(msg, adapter)
  }

  private async handleChat(msg: InboundIMMessage, adapter: IMChannelAdapter): Promise<void> {
    // 关系记忆（2026-11-02 收敛）：单用户口径——到达这里的只有主人本人，
    // 交互一律记到 owner 单一关系账户（subject = "local:owner"，与桌面端
    // evolve_local_relation、WorldState 关系行同一账户），不再按渠道+外部 ID 分账。
    // 不传 userName：避免每次 IM 交互覆盖用户在关系卡片里设置的昵称（best-effort，不阻塞聊天）。
    try {
      await animaRelationInteract('local', 'owner')
    } catch (e) {
      console.warn('[im-router] record relation interaction failed:', e)
    }

    const [providers, _active] = await Promise.all([
      getProviders(),
      rc.get<string>('providers.activeId'),
    ])
    const activeAiId = _active ?? ''
    const aiConfig = providers.find((a) => a.id === activeAiId)
    if (!aiConfig) {
      const result = await adapter.send(this.reply(adapter, msg, 'AI 未配置哦！'))
      if (!result.ok) console.error('[im-router] Send failed:', result.error)
      return
    }

    // 单用户口径（2026-11-02 收敛）：owner 消息统一映射到固定会话 im-owner——
    // QQ/微信等通道只是传输方式，换通道不换人，上下文跨通道共享。
    const sessionId = OWNER_SESSION_ID
    try {
      await insertMessage('user', msg.text!, sessionId, 'im')
    } catch (e) {
      console.error('[im-router] message persistence failed:', e)
      const result = await adapter.send(this.reply(adapter, msg, '消息保存失败了，请稍后重试。'))
      if (!result.ok) console.error('[im-router] Send failed:', result.error)
      return
    }

    // 1d 收口（2026-08-14）：IM 消息全量经 SessionLoop 串行驱动——单环不变量
    // （全局同一时刻一个 LLM turn）。旧 startChatStream 直连路径已删除：它绕过
    // SessionLoop 队列，可与其他会话并发打 LLM（成本 + 上下文一致性风险）。
    await this.handleChatViaSessionLoop(msg, adapter, sessionId)
  }

  /**
   * IM 消息经 SessionLoop 串行驱动（唯一路径，2026-08-14 收口）：
   * push_im_message 进队列 → 订阅 turn://completed（按 sessionId 匹配）→ 回复发回原渠道 + 写历史。
   *
   * I-1 自愈：push_im_message 返回 void（前端无从得知预期 turnId），旧路径靠 request_id 防交叉，
   * 新路径改为按 session 维护 FIFO 待回复队列——SessionLoop 按 D6 FIFO 处理消息 → 回复按序到达，
   * 每个 turn://completed 弹出队首待回复消息并一一回发，杜绝「首条回复双发 / 第二条回复丢失」。
   * - 同一 session 只注册一个共享 TURN_COMPLETED 监听器（首个消息创建，并发消息复用，防重复监听双发）；
   * - completed 到达但队列为空（杂散/乱序）→ 忽略（防双发）；
   * - 队列清空 → 退订监听 + 清理定时器（防泄漏）；
   * - 队首消息保留 30s 超时兜底（与直连路径同文案），超时弹出该消息并回发超时文案。
   */
  private async handleChatViaSessionLoop(msg: InboundIMMessage, adapter: IMChannelAdapter, sessionId: string): Promise<void> {
    const item: PendingSessionLoopMessage = { msg, adapter, timer: null }

    try {
      // B1 零窗口：先确保监听已建立再投递（同一 session 的并发消息共享监听器），
      // 避免快回合在监听建立前已完成而漏收 turn://completed
      await this.ensureSessionLoopListener(sessionId)

      const queue = this.sessionLoopQueue.get(sessionId) ?? []
      const isHead = queue.length === 0
      queue.push(item)
      this.sessionLoopQueue.set(sessionId, queue)
      // 队首消息的回合即刻开始 → 启动 30s 超时兜底；非队首等成为队首时再计时
      if (isHead) {
        this.scheduleHeadTimeout(sessionId)
      }

      // delegated wire 参数已移除（2026-11-02）：委托路径随单用户口径加固整体
      // 删除——非 owner 消息在 handleMessage 即被拦下，能到达这里的只有主人本人，
      // 「非机主委托收窄」分支成为不可达代码，参数与 Rust 侧消费一并摘除。
      await pushImMessage(sessionId, msg.externalUserId, msg.text!)
    } catch (e: unknown) {
      // push/listen 异常：该消息未进入 SessionLoop 队列，从本地队列移除（不等待回复），
      // 走旧路径同款错误文案
      this.dequeueItem(sessionId, item)
      console.error('[im-router] SessionLoop IM error:', e)
      let feedback = '网络不太稳定，稍后再试'
      const emsg = getErrorMessage(e)
      if (emsg === 'API_KEY_INVALID') feedback = 'API Key 好像失效了，去设置里看看吧？'
      else if (emsg === 'RATE_LIMIT_REACHED') feedback = '呼... 说得太快了，歇一会儿再聊吧。'
      adapter.send(this.reply(adapter, msg, feedback)).catch(e => console.warn('[im-router] send failed:', e))
    }
  }

  /** 确保该 session 已注册共享的 TURN_COMPLETED 监听器（并发首次进入时去重，只 listen 一次）。 */
  private async ensureSessionLoopListener(sessionId: string): Promise<void> {
    if (this.sessionLoopUnlisten.has(sessionId)) return
    let p = this.sessionLoopListenerPromise.get(sessionId)
    if (!p) {
      p = (async () => {
        const unlisten = await listen<TurnCompletedPayload>(EVENT.TURN_COMPLETED, (event) =>
          // 返回 promise（非 void 丢弃）：调用方 await 监听器回调时可穿透等待异步发送完成
          this.onTurnCompleted(event.payload, sessionId)
            .catch(e => console.warn('[im-router] turn completed handler failed:', e))
        )
        this.sessionLoopUnlisten.set(sessionId, unlisten)
        return unlisten
      })()
      this.sessionLoopListenerPromise.set(sessionId, p)
      // listen 失败：清掉占位，允许下一条消息重试
      p.catch(() => this.sessionLoopListenerPromise.delete(sessionId))
    }
    await p
  }

  /** turn://completed 到达：弹出该 session 队首待回复消息并回发（FIFO 一一对应）。 */
  private async onTurnCompleted(p: TurnCompletedPayload, sessionId: string): Promise<void> {
    if (p.sessionId !== sessionId) return
    const queue = this.sessionLoopQueue.get(sessionId)
    if (!queue || queue.length === 0) {
      // 无待回复消息（杂散/乱序 completed）→ 忽略，防双发
      return
    }
    const item = queue.shift()!
    if (item.timer) {
      clearTimeout(item.timer)
      item.timer = null
    }
    if (queue.length === 0) {
      this.teardownSessionLoop(sessionId)
    } else {
      // 下一条消息成为队首 → 启动其 30s 超时兜底
      this.scheduleHeadTimeout(sessionId)
    }

    if (!p.replyText.trim()) {
      item.adapter.send(this.reply(item.adapter, item.msg, '唔... 大脑一片空白，不知道说什么好了。')).catch(e => console.warn('[im-router] send failed:', e))
      return
    }
    // assistant 落库已由 Rust 侧 persist_turn_history 统一负责（带 parts）——
    // 前端不再重复写库（双写曾致历史加载出现重复气泡，2026-08-15 修复）
    const outgoing = await this.formatOutgoing(p.replyText)
    item.adapter.send(this.reply(item.adapter, item.msg, outgoing)).catch(e => console.warn('[im-router] send failed:', e))
    emit(EVENT.IM_MESSAGE, {
      sessionId,
      channel: item.msg.channel,
      title: `[${item.adapter.label}] ${item.msg.externalUserId}`,
      updatedAt: Date.now(),
    })
  }

  /** 出站格式适配：im.plainTextReply 开启（默认）时剥离 Markdown 标记——IM 渠道不渲染。 */
  private async formatOutgoing(text: string): Promise<string> {
    try {
      const strip = (await rc.get<boolean>('im.plainTextReply')) ?? true
      return strip ? markdownToPlain(text) : text
    } catch {
      return text
    }
  }

  /** 为队首消息启动 30s 超时兜底（该消息的回合开始计时）；队列为空则为 no-op。 */
  private scheduleHeadTimeout(sessionId: string): void {
    const queue = this.sessionLoopQueue.get(sessionId)
    const head = queue?.[0]
    if (!head) return
    if (head.timer) clearTimeout(head.timer)
    head.timer = setTimeout(() => {
      const q = this.sessionLoopQueue.get(sessionId)
      if (!q || q[0] !== head) return // 已收到回复被弹出，此计时器失效
      q.shift()
      head.timer = null
      if (q.length === 0) {
        this.teardownSessionLoop(sessionId)
      } else {
        this.scheduleHeadTimeout(sessionId)
      }
      head.adapter.send(this.reply(head.adapter, head.msg, '这次思考太久了，我有点累了...')).catch(e => console.warn('[im-router] send failed:', e))
    }, STREAM_TIMEOUT_MS)
  }

  /** 从队列移除指定消息（push 失败等无需等待回复的场景），必要时推进队首计时 / 拆除监听。 */
  private dequeueItem(sessionId: string, target: PendingSessionLoopMessage): void {
    const queue = this.sessionLoopQueue.get(sessionId)
    if (!queue) return
    const idx = queue.indexOf(target)
    if (idx < 0) return
    if (target.timer) {
      clearTimeout(target.timer)
      target.timer = null
    }
    queue.splice(idx, 1)
    if (queue.length === 0) {
      this.teardownSessionLoop(sessionId)
    } else if (idx === 0) {
      // 移除的是队首 → 下一条成为队首，重排超时
      this.scheduleHeadTimeout(sessionId)
    }
  }

  /** 队列清空：退订该 session 的 TURN_COMPLETED 监听并清理全部记录（防泄漏）。 */
  private teardownSessionLoop(sessionId: string): void {
    const unlisten = this.sessionLoopUnlisten.get(sessionId)
    if (unlisten) {
      unlisten()
      this.sessionLoopUnlisten.delete(sessionId)
    }
    this.sessionLoopListenerPromise.delete(sessionId)
    const queue = this.sessionLoopQueue.get(sessionId)
    if (queue) {
      for (const item of queue) {
        if (item.timer) clearTimeout(item.timer)
      }
    }
    this.sessionLoopQueue.delete(sessionId)
  }

  private reply(adapter: IMChannelAdapter, msg: InboundIMMessage, text: string): OutboundIMMessage {
    // 被动回复令牌的提取下沉到 adapter（QQ 的 msg_id / 微信的 contextToken，
    // 渠道自有协议细节由各自 adapter 实现，router 渠道无关）
    return {
      channel: msg.channel,
      externalUserId: msg.externalUserId,
      externalConversationId: msg.externalConversationId,
      text,
      replyToken: adapter.extractReplyToken?.(msg.raw),
    }
  }
}