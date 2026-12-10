// src/composables/useConfirmQueue.ts
// L5 — 确认弹窗的请求队列与倒计时（ToolConfirmPopup / AskQuestionPopup 共用）
//
// 为什么是队列：tool://confirm-required 可能并发到达（同回合并行的 webfetch、跨会话、后台 Goal、
// 子代理权限）。单槽 pending 会让新请求顶掉旧请求，旧请求在 Rust 侧静默超时被拒——用户根本没见过它。
// 这里按 toolCallId 去重、FIFO 排队：展示队头，应答 / 收到 resolved 后按 id 精确移除。
//
// 为什么倒计时用 receivedAt：Rust 从 emit 那一刻起就开始等（approval.rs / permission_asker.rs），
// 排在后面的请求也在同步流逝。剩余 = receivedAt + timeoutSecs * 1000 - now，而不是「轮到它才开始算」。
// 前端收到时刻略晚于 Rust emit，所以这里的截止时刻只会比 Rust 的晚一点，不会提前。
import { ref, computed, onUnmounted } from 'vue'
import type { ToolConfirmRequiredPayload } from '@/types/events'

export interface QueuedConfirm {
  payload: ToolConfirmRequiredPayload
  /** 本窗口收到事件的时刻（ms）；倒计时以它为起点 */
  receivedAt: number
}

/** 倒计时刷新间隔 */
export const CONFIRM_TICK_MS = 250
/** 剩余 ≤ 该值进入警告态；≤ 一半进入危险态 */
export const CONFIRM_URGENT_MS = 10_000
/** 截止后仍未收到 resolved 的兜底：再等这么久就本地丢弃（Rust 早已按拒绝收尾，避免弹窗挂在 0s） */
export const CONFIRM_EXPIRED_GRACE_MS = 3_000

/** 截止时刻；timeoutSecs 非法（非正数 / 非有限）时返回 null = 不计时、不自动丢弃 */
export function deadlineOf(item: QueuedConfirm): number | null {
  const secs = item.payload.timeoutSecs
  if (!Number.isFinite(secs) || secs <= 0) return null
  return item.receivedAt + secs * 1000
}

export function remainingMs(item: QueuedConfirm, now: number): number | null {
  const deadline = deadlineOf(item)
  return deadline === null ? null : Math.max(0, deadline - now)
}

/** 45s / 9m 30s（向上取整：显示 1s 时确实还剩不到 1 秒，不会显示 0s 却仍可点） */
export function formatRemaining(ms: number): string {
  const secs = Math.ceil(ms / 1000)
  if (secs < 60) return `${secs}s`
  return `${Math.floor(secs / 60)}m ${secs % 60}s`
}

export function useConfirmQueue() {
  const queue = ref<QueuedConfirm[]>([])
  const now = ref(Date.now())
  let timer: ReturnType<typeof setInterval> | null = null

  const current = computed<QueuedConfirm | null>(() => queue.value[0] ?? null)
  /** 队头之外还在等的请求数（徽标「还有 N 个待确认」） */
  const waitingCount = computed(() => Math.max(0, queue.value.length - 1))

  const remaining = computed(() => (current.value ? remainingMs(current.value, now.value) : null))
  const totalMs = computed(() => {
    const secs = current.value?.payload.timeoutSecs
    return secs !== undefined && Number.isFinite(secs) && secs > 0 ? secs * 1000 : null
  })

  /** 同 toolCallId 不重复入队（多次广播 / 重放不产生第二个弹窗）；返回是否真的入队 */
  function enqueue(payload: ToolConfirmRequiredPayload): boolean {
    if (queue.value.some(q => q.payload.toolCallId === payload.toolCallId)) return false
    now.value = Date.now()
    queue.value = [...queue.value, { payload, receivedAt: now.value }]
    syncTimer()
    return true
  }

  /** 按 id 精确移除（应答完成 / 另一窗口已应答 / Rust 超时回播），不动其他请求 */
  function remove(toolCallId: string): void {
    queue.value = queue.value.filter(q => q.payload.toolCallId !== toolCallId)
    syncTimer()
  }

  function tick(): void {
    now.value = Date.now()
    const t = now.value
    const kept = queue.value.filter(q => {
      const deadline = deadlineOf(q)
      return deadline === null || t - deadline < CONFIRM_EXPIRED_GRACE_MS
    })
    if (kept.length !== queue.value.length) queue.value = kept
    syncTimer()
  }

  function stop(): void {
    if (timer !== null) {
      clearInterval(timer)
      timer = null
    }
  }

  /** 只在有请求时计时：空队列不留常驻定时器（同步启停，不依赖 watch 的调度时机） */
  function syncTimer(): void {
    if (queue.value.length > 0) {
      if (timer === null) timer = setInterval(tick, CONFIRM_TICK_MS)
    } else {
      stop()
    }
  }
  onUnmounted(stop)

  return { queue, current, waitingCount, now, remaining, totalMs, enqueue, remove }
}
