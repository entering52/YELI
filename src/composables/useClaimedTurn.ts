// L5 前端服务层 — 隐藏回合认领模式（1c 渲染交接）
// 职责: 监听 turn://available → claim_turn 认领 → partial/live/retrofill 渲染（静默，不播 TTS）
// 规则: R5.1.1（invoke 仅在 api 层）, D13（retrofill 不播 TTS）, §7 fail-closed 改写
//
// 设计（docs/SESSIONLOOP_PHASE1_PLAN.md §7 + 2026-08-15 parts 消息模型）：
// - hub/chat-room 监听 `turn://available`（按 session_id 过滤，对齐 useChatConfig.sessionId）
//   → `claim_turn(turn_id, window_label)`。
// - B4 收口后用户回合也走引擎 = claimed 路径——本 composable 是**实时渲染通道**：
//   流事件（TextDelta/Reasoning/ToolCall/ToolResult/ToolError）直接映射结构化 parts
//   （text/tool/reasoning 按序，工具痕迹与思考都不丢），每次 part 创建/变化都经
//   onLiveText 把 parts 快照交给显示层——**创建即渲染**（与 opencode chat store 语义一致）。
// - retrofill / live 收尾：静默入历史，**不播 TTS**（D13）。
// - partial 与 claim await 期间捕获的文本仅在交接点合并；后续 delta 原样追加。
//   无序号协议不能精确消歧同文重传与合法重复，不能对每个 delta 猜测去重。
// - `WindowEvent::Destroyed` 释放认领由 Rust 侧 `on_window_event` 完成（claim 表记录 window_label）；
//   本 composable 的 `destroy` 只清理本地监听与内存态。

import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { claimTurn, turnPoll } from '@/api/chat'
import { EVENT } from '@/types/events'
import type { StreamEvent } from '@/types/config'
import type { TurnAvailablePayload } from '@bindings/TurnAvailablePayload'
import type { TurnClaimResult } from '@bindings/TurnClaimResult'
import { createToolJsonStripper } from '@/composables/useChatStream'
import { appendText, type ChatPart } from '@/core/chatFlow'

export interface ClaimedTurnHandlers {
  /**
   * 认领后实时渲染（partial 或 live delta 追加后的**完整当前文本** + 结构化 parts）——
   * 显示层（chat-room MessageList / hub 气泡）。parts 为当前快照（text/tool/reasoning
   * 按序），调用方直接替换渲染 entry 的 parts 即可实时展示工具痕迹与思考。
   * 第 4 参 sessionId = turn 归属会话（live entry 的 refetch 保护需要）。
   */
  onLiveText: (text: string, turnId: string, parts: ChatPart[], sessionId: string) => void
  /**
   * 一段完整回复（retrofill full_text / live 收尾 full_text）——静默入历史，不播 TTS。
   * parts：live 路径全程维护的结构化 parts（text/tool/reasoning 按序，工具痕迹不丢）；
   * retrofill 路径无工具信息 → parts 为 [text]。
   * N-2：第 3 参 `sessionId` = 该 turn 实际归属会话（认领时记录）——写历史必须用显式会话，
   * 不能用可能滞后的 `cfg.sessionId`（poll IPC 链可能快过 config://changed 同步 → 跨会话错位）。
   * 第 5 参 `isSilent`：隐藏回合（notification/goal 引擎自主发起）为 true——调用方据此跳过 TTS。
   */
  onCompletedText: (text: string, turnId: string, sessionId: string, parts?: ChatPart[], isSilent?: boolean) => void
  /** live 流结束（Finish/Error）——清理显示层（committed 文本已由 onCompletedText 落历史） */
  onStreamEnded: (turnId: string) => void
}

export interface ClaimedTurnOptions {
  /** 当前会话 id（useChatConfig.sessionId；切会话后读最新值） */
  getSessionId: () => string
  /** 本窗口 label（Rust claim 表按此记录，WindowEvent::Destroyed 释放） */
  windowLabel: string
  /**
   * 用户回合归属判定（2026-08-16 用户回合实时渲染）：source='user_message' 的 turn
   * 只允许发起窗口认领（turnId === 本窗口发起的 request_id）——非发起窗口不抢认领，
   * 发起窗口才有 live 渲染权（聊天室工具轨迹/思考/文本创建即渲染）。
   * 隐藏回合（notification/goal）不受此过滤（先到先得）。
   */
  ownsTurn?: (turnId: string) => boolean
  handlers: ClaimedTurnHandlers
}

interface ClaimTurnState {
  /** 该 turn 实际归属会话（认领时记录；N-2 写历史用，避免读/写路径会话不一致） */
  sessionId: string
  /** turn 来源（'user_message' / 'notification:xxx' / 'goal:*'）——隐藏回合据此抑制 TTS */
  source: string
  /** 已渲染文本（partial + live delta；或 retrofill full_text） */
  rendered: string
  /** 结构化 parts（live 路径：text/tool/reasoning 按序，工具痕迹与思考不丢） */
  parts: ChatPart[]
  /** claim 响应已应用（此后 delta 直接追加；此前捕获由 claim 基线校正） */
  baselineApplied: boolean
  /** 是否已提交历史（onCompletedText 只调一次——防 live 流收尾 + claim retrofill 双写） */
  committed: boolean
  finalized: boolean
  /** Finish 可能先于 claim 响应到达，待基线交接完成后再收尾。 */
  finishPending: boolean
}

export function useClaimedTurn(options: ClaimedTurnOptions) {
  const { getSessionId, windowLabel, ownsTurn, handlers } = options
  let unlisteners: UnlistenFn[] = []
  /** 当前认领的 live turn（activeClaimId 分支，独立于 useChatStream 的 isSending 门） */
  let activeClaimId: string | null = null
  /** turn_id → 认领态 */
  const turns = new Map<string, ClaimTurnState>()
  /**
   * I-2 显式会话：切换会话时由 poll(sessionId) 同步设置（不依赖 cfg.sessionId 的 config://changed
   * 异步同步）。turn://available 过滤器与 poll 优先用它；未设置时退回 getSessionId()。
   */
  let explicitSessionId: string | null = null
  let destroyed = false
  let sessionGeneration = 0
  let observedSession = getSessionId()
  let initPromise: Promise<void> | null = null

  function syncSession(): string {
    const session = currentSession()
    if (observedSession !== session) {
      observedSession = session
      sessionGeneration++
      for (const [id, st] of turns) if (!st.finalized) cancel(id)
    }
    return session
  }

  function isCurrent(st: ClaimTurnState, generation: number): boolean {
    return !destroyed && syncSession() === st.sessionId
      && generation === sessionGeneration && !st.finalized
  }

  // ── onLiveText rAF 批处理（2026-08-24 性能优化）──
  // STREAM 事件频率远高于屏幕刷新率（快速流可达每秒上百 chunk），而 onLiveText 的
  // 交付链（snapshotParts 深拷贝 → chatHistory 响应式替换 → MessageList segmentsByEntry
  // 全列表重算 → 全部气泡 vdom diff）是 O(消息数) 的重活。st.parts/st.rendered 同步
  // 累积（非响应式、零渲染成本），交付按帧合并——同帧多个 delta 只做一次快照交付。
  // 收尾不受影响：Finish/Error 同步走 finalizeTurn → onCompletedText（最终 parts），
  // pending flush 对 finalized 轮回自动跳过（无重复/无乱序）。
  let liveFlushHandle: number | null = null
  const pendingLiveTurns = new Set<string>()

  function scheduleLiveFlush(turnId: string): void {
    pendingLiveTurns.add(turnId)
    if (liveFlushHandle !== null) return
    liveFlushHandle = requestAnimationFrame(() => {
      liveFlushHandle = null
      const ids = [...pendingLiveTurns]
      pendingLiveTurns.clear()
      for (const id of ids) {
        const st = turns.get(id)
        if (destroyed || !st || syncSession() !== st.sessionId || st.finalized || !st.baselineApplied) continue
        handlers.onLiveText(st.rendered, id, st.parts, st.sessionId)
      }
    })
  }

  /** 当前生效会话（显式会话优先，未设置退回避退 getSessionId()）。 */
  function currentSession(): string {
    return explicitSessionId ?? getSessionId()
  }

  /**
   * partial 尾部与 live 首 delta 若同 chunk 重叠（同 chunk 广播同时进 Rust 累积与前端 live
   * 监听），去掉重叠前缀（§7「按 partial 长度截断防重复」）。普通续接 delta 无重叠时原样返回。
   */
  function dedupeOverlap(current: string, delta: string): string {
    const max = Math.min(current.length, delta.length)
    let overlap = 0
    for (let i = 1; i <= max; i++) {
      if (current.endsWith(delta.slice(0, i))) overlap = i
    }
    return delta.slice(overlap)
  }

  function getOrCreateState(turnId: string, sessionId?: string, source?: string): ClaimTurnState {
    let st = turns.get(turnId)
    if (!st) {
      st = { sessionId: sessionId ?? '', source: source ?? '', rendered: '', parts: [], baselineApplied: false, committed: false, finalized: false, finishPending: false }
      turns.set(turnId, st)
    } else if (sessionId && !st.sessionId) {
      st.sessionId = sessionId
    }
    return st
  }

  /** 隐藏回合（引擎自主发起，非用户消息）：notification/goal 来源 → 抑制 TTS（D13） */
  function isSilentSource(source: string): boolean {
    return source !== '' && source !== 'user_message'
  }

  /** 只在 claim 交接时校正文本，保留工具/思考及已捕获文本的顺序。 */
  function applyBaseline(st: ClaimTurnState, partial: string) {
    const captured = st.rendered
    if (captured.startsWith(partial)) return
    if (partial.startsWith(captured)) {
      const missing = partial.slice(captured.length)
      const lastText = [...st.parts].reverse().find(p => p.kind === 'text')
      if (lastText?.kind === 'text') lastText.text += missing
      else if (missing) st.parts.unshift({ kind: 'text', text: missing })
      st.rendered = partial
    } else {
      const suffix = dedupeOverlap(partial, captured)
      const prefix = partial.slice(0, partial.length - (captured.length - suffix.length))
      if (prefix) st.parts.unshift({ kind: 'text', text: prefix })
      st.rendered = partial + suffix
    }
  }

  async function claimTurnById(turnId: string, sessionId: string, source: string) {
    if (destroyed || syncSession() !== sessionId || turns.has(turnId)) return
    activeClaimId = turnId
    const st = getOrCreateState(turnId, sessionId, source)
    const generation = sessionGeneration
    try {
      const result = await claimTurn(turnId, windowLabel)
      if (!isCurrent(st, generation)) return
      if (!result.accepted) {
        finalizeTurn(turnId, false)
        return
      }
      if (result.mode === 'retrofill') {
        const full = result.fullText ?? ''
        st.rendered = full
        st.baselineApplied = true
        st.committed = true
        // retrofill 的 fullText 权威；没有结构化历史时由 DB refetch 接管。
        if (full) handlers.onCompletedText(full, turnId, st.sessionId, undefined, true)
        finalizeTurn(turnId, false)
      } else {
        applyBaseline(st, result.partialText ?? '')
        st.baselineApplied = true
        if (st.finishPending) finalizeTurn(turnId, true)
        else if (st.rendered || st.parts.length) scheduleLiveFlush(turnId)
      }
    } catch (err) {
      console.error('[useClaimedTurn] claim_turn 失败:', err)
      if (isCurrent(st, generation)) finalizeTurn(turnId, false)
    }
  }

  function finalizeTurn(turnId: string, commitHistory: boolean) {
    const st = turns.get(turnId)
    if (destroyed || !st || syncSession() !== st.sessionId || st.finalized) return
    if (commitHistory && !st.baselineApplied) {
      st.finishPending = true
      return
    }
    st.finalized = true
    handlers.onStreamEnded(turnId)
    // 提交条件：有文本**或**有结构化 parts（纯工具回合无文本也要落库——工具痕迹是
    // 消息内容，刷新后不能丢；旧条件只看 rendered 导致纯工具回合不落库）
    if (commitHistory && !st.committed && (st.rendered || st.parts.length > 0)) {
      st.committed = true
      // live 路径：结构化 parts（含工具痕迹/思考）随收尾提交；retrofill 无工具信息不传
      handlers.onCompletedText(
        st.rendered,
        turnId,
        st.sessionId,
        st.parts.length > 0 ? st.parts : undefined,
        isSilentSource(st.source),
      )
    }
    if (activeClaimId === turnId) activeClaimId = null
  }

  function init(): Promise<void> {
    if (destroyed) return Promise.resolve()
    return initPromise ??= registerListeners()
  }

  async function registerListeners() {
    // 模型兼容防御：claimed 流同样要剥模型 dump 的 tool_calls/工具定义 JSON 正文
    // （与 useChatStream 用户回合同策略；每实例独立剥离器防并发污染）
    const stripToolJson = createToolJsonStripper()
    const availableUnlisten = await listen<TurnAvailablePayload>(EVENT.TURN_AVAILABLE, (ev) => {
        const p = ev.payload
        // wire camelCase（Rust TurnAvailablePayload #[serde(rename_all="camelCase")]）；
        // I-2/N-1：用显式会话（切换/新建/删除会话时同步设置），避免 config://changed 异步同步窗口读到旧 session
        if (destroyed || p.sessionId !== syncSession()) return
        // 用户回合只由发起窗口认领（live 渲染权归属发起者；非发起窗口等回合完成后
        // refetch 历史即可，抢认领会夺走发起窗口的实时渲染）
        if (p.source === 'user_message' && ownsTurn && !ownsTurn(p.turnId)) return
        void claimTurnById(p.turnId, p.sessionId, p.source ?? '')
      })
    if (destroyed) { availableUnlisten(); return }
    unlisteners.push(availableUnlisten)
    const streamUnlisten = await listen<StreamEvent>(EVENT.STREAM, (ev) => {
        const p = ev.payload
        if (!activeClaimId || p.request_id !== activeClaimId) return
        const turnId = p.request_id
        const st = turns.get(turnId)
        if (destroyed || !st || syncSession() !== st.sessionId || st.finalized || st.finishPending) return
        // 创建即渲染（rAF 合帧交付）：part 的创建/状态变化同步累积进 st.parts，
        // onLiveText 快照按帧合并交付——数据零丢失，渲染每帧最多一次
        if (p.type === 'TextDelta') {
          const delta = stripToolJson(p.content)
          // baselineApplied 后不再按内容猜测重复；每个 delta 都是合法正文（含重复字）。
          st.rendered += delta
          if (delta) {
            appendText({ id: turnId, role: 'assistant', parts: st.parts, timestamp: 0 }, delta)
            scheduleLiveFlush(turnId)
          }
        } else if (p.type === 'ReasoningStart') {
          st.parts.push({ kind: 'reasoning', text: '' })
          scheduleLiveFlush(turnId)
        } else if (p.type === 'ReasoningDelta') {
          const last = st.parts[st.parts.length - 1]
          if (last?.kind === 'reasoning') last.text += p.content
          else st.parts.push({ kind: 'reasoning', text: p.content })
          scheduleLiveFlush(turnId)
        } else if (p.type === 'ToolCall') {
          // 工具痕迹 = tool part（创建即渲染：spinner 气泡立即可见）
          st.parts.push({
            kind: 'tool',
            tool: { id: p.tool_call_id, name: p.name, argsBrief: (p.args || '').slice(0, 120), status: 'running', detail: '' },
          })
          scheduleLiveFlush(turnId)
        } else if (p.type === 'ToolResult') {
          const part = st.parts.find(pp => pp.kind === 'tool' && pp.tool.id === p.tool_call_id)
          if (part && part.kind === 'tool') {
            part.tool.status = 'done'
            part.tool.detail = p.result_value || ''
            scheduleLiveFlush(turnId)
          }
        } else if (p.type === 'ToolError') {
          const part = st.parts.find(pp => pp.kind === 'tool' && pp.tool.id === p.tool_call_id)
          if (part && part.kind === 'tool') {
            part.tool.status = 'failed'
            part.tool.detail = p.error || ''
            scheduleLiveFlush(turnId)
          }
        } else if (p.type === 'Finish') {
          if (p.finish_reason === 'tool_calls') return // 工具循环中间态，继续听流
          finalizeTurn(turnId, true)
        } else if (p.type === 'Error') {
          finalizeTurn(turnId, true)
        }
      })
    if (destroyed) streamUnlisten()
    else unlisteners.push(streamUnlisten)
  }

  /**
   * mount / 切会话时拉未认领 turns（retrofill 补渲染；不播 TTS——由 handlers 静默入历史）。
   * - I-2：`sessionId` 显式传（切换点取，同步设置 explicitSessionId），不等 cfg.sessionId 的
   *   config://changed 异步同步——避免快速切会话后读到旧 session 造成跨会话污染/漏认领。
   * - I-1：命中未认领已完成 turn 后**先 `claim_turn` 认领（先到先得）再渲染写历史**——
   *   两个窗口 poll 同一 turn 时只有先到者 accepted:true 会 commit，另一个 accepted:false
   *   跳过（共享 DB 的 insertMessage 无去重，防重复历史行）。
   */
  async function poll(sessionId?: string) {
    if (destroyed) return
    if (sessionId) explicitSessionId = sessionId
    const current = syncSession()
    const generation = sessionGeneration
    const valid = () => !destroyed && syncSession() === current && generation === sessionGeneration
    if (!current) return
    try {
      const unclaimed = (await turnPoll(current)) ?? []
      if (!valid()) return
      for (const t of unclaimed) {
        if (!valid()) return
        if (!t.fullText || t.sessionId !== current || turns.has(t.turnId)) continue
        const st = getOrCreateState(t.turnId, current)
        if (st.finalized || st.committed) continue
        // I-1：先认领（先到先得）。accepted:false = 已被其它窗口认领 → 本窗口不渲染不写历史。
        let claimed: TurnClaimResult | null = null
        try {
          claimed = await claimTurn(t.turnId, windowLabel)
        } catch (err) {
          // 硬错误（Err 路径）：防御跳过，不渲染不写历史
          console.error('[useClaimedTurn] poll claim_turn 失败:', err)
          if (valid() && !st.finalized) turns.delete(t.turnId)
          continue
        }
        if (!valid() || !isCurrent(st, generation)) return
        if (!claimed.accepted) { st.finalized = true; continue }
        const full = claimed.fullText ?? t.fullText
        if (!full) continue
        // N-2：写历史用显式会话（st.sessionId = poll 的 current），不用可能滞后的 cfg.sessionId
          // D13: poll 补历史也是静默路径，不播 TTS
        handlers.onCompletedText(full, t.turnId, st.sessionId, undefined, true)
        // 本地标记已处理，防重复渲染（poll 与 turn://available 竞态双发）
        st.committed = true
        st.finalized = true
        st.rendered = full
        st.baselineApplied = true
      }
    } catch (err) {
      console.error('[useClaimedTurn] turn_poll 失败:', err)
    }
  }

  /** 取消当前回合：先使本地状态失效，阻止迟到的 rAF/stream/claim 结果污染新回合。 */
  function cancel(turnId?: string) {
    if (turnId === undefined) {
      sessionGeneration++
      for (const [id, st] of turns) if (!st.finalized) cancel(id)
      return
    }
    const id = turnId
    const st = turns.get(id)
    if (!st || st.finalized) return
    st.finalized = true
    pendingLiveTurns.delete(id)
    if (activeClaimId === id) activeClaimId = null
    handlers.onStreamEnded(id)
  }

  function destroy() {
    destroyed = true
    sessionGeneration++
    for (const st of turns.values()) st.finalized = true
    for (const u of unlisteners) u()
    unlisteners = []
    if (liveFlushHandle !== null) {
      cancelAnimationFrame(liveFlushHandle)
      liveFlushHandle = null
    }
    pendingLiveTurns.clear()
    activeClaimId = null
    turns.clear()
  }

  return { init, destroy, poll, cancel }
}
