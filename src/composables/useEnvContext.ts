// L5 前端服务层 — hub 状态栏「当前语境」消费（env://changed，PR-12）
//
// 职责：订阅 `env://changed`，把快照里的 `contextKind` + `sessionDurationSecs`
//   拼成一行人类可读的话（如「在写代码 · 42 分钟」，命中硬否决时追加「· 忙碌中」）。
//
// 状态放哪：**组件实例内**（`useEnvContext()` 每次调用各自一份 `ref`），**不是模块级**。
//   理由：本 app 是多窗口 Tauri 应用，每个窗口独立 JS 上下文，模块级 `ref` 只在初始化
//   它的那个窗口有值（CLAUDE.md 反模式「多窗口 App — 模块级状态在每个窗口独立初始化」，
//   已踩过 TTS / FTS5 两次）。放在 composable 调用内 = 天然 per-window/per-组件，
//   任何窗口直接 `useEnvContext()` 即可用，无需额外的显式初始化调用。
//
// 规则：R44（禁 any）、R47（组件卸载必须 unlisten）、R73（文件头注释）

import { computed, onMounted, onUnmounted, ref, type ComputedRef } from 'vue'
import type { UnlistenFn } from '@tauri-apps/api/event'
import { onEnvChanged } from '@/api/perception'
import type { EnvSnapshotPayload } from '@/types/events'

/**
 * contextKind → 中文短语。**表外的值（含 `unknown`）故意不在这里**——
 * 它们由 `formatEnvContextLine` 回落到进程名（见该函数的说明），
 * 而不是显示一个生造的中文词（那是在猜）。
 */
const CONTEXT_LABELS: Record<string, string> = {
  idle: '空闲中',
  away: '暂时离开',
  locked: '锁屏中',
  working: '在工作中',
  programming: '在写代码',
  gaming: '在玩游戏',
  browsing: '在浏览网页',
  creating: '在创作',
  communicating: '在沟通',
  media: '在看视频',
}

/** 命中硬否决时的后缀（同一行，不弹窗、不变色告警） */
export const BLOCKED_SUFFIX = '忙碌中'

/** 秒 → 人类可读时长（<1 分钟按秒；<1 小时按分钟；否则「N 小时 M 分」） */
export function formatDuration(secs: number): string {
  if (!Number.isFinite(secs) || secs <= 0) return ''
  if (secs < 60) return `${Math.floor(secs)} 秒`
  const mins = Math.floor(secs / 60)
  if (mins < 60) return `${mins} 分钟`
  const hours = Math.floor(mins / 60)
  const rest = mins % 60
  return rest === 0 ? `${hours} 小时` : `${hours} 小时 ${rest} 分`
}

/**
 * 快照 → 状态栏语境行。
 *
 * 取值的**回落顺序**（越靠前越具体）：
 *   ① `contextKind` 的中文标签（「在写代码」——我们**认识**这个应用、也知道在做什么）
 *   ② `fgApp` 的进程名（「workbuddy」——我们**看得见**它在用什么，只是不认识它）
 *   ③ 都没有 → `null`（不显示该行）
 *
 * ★ 为什么必须有第 ② 层（2026-09-14 真机验收暴露）：类别表只收录了 150 个常见进程，
 *   用户在表外应用里操作时 `contextKind` 是 `unknown`，此前**整行不显示**——
 *   用户看到的现象是"状态永远不动"，读起来就是"这功能坏了"。
 *   而那时我们其实**手上有更具体的信息**（进程名），只是没显示出来。
 *   回落顺序保证"显示我们最确定的那一层"，而不是"要么精确、要么什么都不说"。
 *
 * @returns null = 不显示该行（无快照 / 两层都没有内容）
 */
export function formatEnvContextLine(payload: EnvSnapshotPayload | null): string | null {
  if (!payload) return null

  const label = payload.contextKind ? CONTEXT_LABELS[payload.contextKind] : undefined
  // 表外应用（含 unknown）：回落到进程名——它比"什么都不显示"具体得多，
  // 也比任何猜测老实（绝不把"我不认识它"说成"空闲中"）。
  const head = label ?? formatAppName(payload.fgApp)
  if (!head) return null

  const parts = [head]
  if (payload.sessionDurationSecs !== null) {
    const duration = formatDuration(payload.sessionDurationSecs)
    if (duration) parts.push(duration)
  }
  if (payload.blocked) parts.push(BLOCKED_SUFFIX)
  return parts.join(' · ')
}

/** 进程名 → 可显示的短名（去路径与 `.exe` 后缀）。空串 → `undefined`（不显示）。 */
function formatAppName(fgApp: string | null): string | undefined {
  if (!fgApp) return undefined
  const base = fgApp.split(/[\\/]/).pop() ?? fgApp
  const trimmed = base.replace(/\.exe$/i, '').trim()
  return trimmed.length > 0 ? trimmed : undefined
}

/**
 * 订阅 env://changed 并返回语境行（组件内调用；卸载时自动注销监听器）。
 * 事件是 30s tick 的**全量快照**（非增量），因此直接覆盖、无需合并。
 */
export function useEnvContext(): { contextText: ComputedRef<string | null> } {
  const snapshot = ref<EnvSnapshotPayload | null>(null)
  let unlisten: UnlistenFn | null = null
  let disposed = false

  onMounted(() => {
    void onEnvChanged((payload) => {
      snapshot.value = payload
    })
      .then((fn) => {
        // 卸载竞态：await 期间组件已卸载 → 立即注销，绝不泄漏监听器（R47）
        if (disposed) {
          fn()
          return
        }
        unlisten = fn
      })
      .catch((err: unknown) => {
        // 订阅失败不阻断 UI：状态栏少一行而已，但错误必须留痕
        console.warn('[useEnvContext] 订阅 env://changed 失败:', err)
      })
  })

  onUnmounted(() => {
    disposed = true
    unlisten?.()
    unlisten = null
  })

  return { contextText: computed(() => formatEnvContextLine(snapshot.value)) }
}
