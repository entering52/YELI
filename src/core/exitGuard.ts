// src/core/exitGuard.ts
// L5 — 「退出夜璃」前的运行中任务二次确认（2026-12-10 P1）
//
// 退出走 request_ordered_shutdown：外部 Agent 委托子进程会被一并杀掉、正在执行的目标会被中断。
// 退出前先只读查一次 Rust 的运行状态：
//   · 没有运行中的委托 / 目标 → 直接放行；
//   · 有 → 应用内确认框写明有几个什么在跑，用户确认才退出；
//   · 查询失败（ACL / 状态未就绪 / 响应不完整）→ 不能当成「没有任务」，也不能卡死退出按钮：
//     弹「无法确认」的确认框，由用户决定。
import { getRunningWorkSummary, type RunningWorkSummary } from '@/api/orchestrator'
import type { ConfirmOptions } from '@/composables/useConfirm'

export type AskConfirmFn = (options: ConfirmOptions) => Promise<boolean>

export function describeRunningWork(s: RunningWorkSummary): string {
  const parts: string[] = []
  if (s.runningDelegations > 0) parts.push(`${s.runningDelegations} 个外部 Agent 委托`)
  if (s.activeGoals > 0) parts.push(`${s.activeGoals} 个目标`)
  return parts.join('、')
}

/** true = 可以退出；false = 用户取消（或确认框按「未获授权」结算）。askConfirm 即 useConfirm().confirm（应用内确认框） */
export async function confirmExitIfBusy(askConfirm: AskConfirmFn): Promise<boolean> {
  let summary: RunningWorkSummary
  try {
    summary = await getRunningWorkSummary()
  } catch (error) {
    console.warn('[exit] 运行状态查询失败，改为询问用户:', error)
    return askConfirm({
      title: '无法确认后台任务',
      message: '没能查到当前是否有外部 Agent 委托或目标正在运行。\n退出会中止所有正在运行的任务，仍要退出夜璃吗？',
      confirmText: '仍要退出',
      danger: true,
    })
  }
  const running = describeRunningWork(summary)
  if (!running) return true
  return askConfirm({
    title: '有任务正在运行',
    message: `当前还有 ${running} 正在执行。\n退出夜璃会中止它们（已产生的输出会保留）。确定退出吗？`,
    confirmText: '仍要退出',
    danger: true,
  })
}
