// src/views/settings/clearAllActions.ts — 设置页两个最不可逆的动作（第二百五十一批从 SettingsView 抽出）。
//
// 为什么单独成文件：
// ① `SettingsView.vue` 顶在行数棘轮的个人上限上（`scripts/file-size.test.mjs` 登记 2955，只许不变或变小）
//    ⇒ 这一刀要加的行只能换地方放。
// ② 更要紧的是这两个动作原来的形状：失败只 `console.error`，屏幕上什么都不变。抽成
//    「确认 → 执行 → 失败必须当场说清留了什么」的纯依赖注入函数后，文案能单独测，视图只负责自己的状态。
//
// 契约（都是这一批定下的，改动前请先读同批的两份用例）：
// - 后端 `anima_clear_all` 跑在一个事务里（`yeli-core/src/anima/repository.rs` 的 `clear_all` 用
//   `with_immediate_tx` + `execute_batch`）⇒ **失败就是全没删**，所以文案敢写"一条记忆都没有删除"。
// - 「清除全部数据」分两步且**分开报**：Rust `ClearAllData` 只覆盖记忆/配置/IM，前端表由
//   `clearAllFrontendTables()` 补（双库合并后存于 `data/yeli.db`）。合并成一条 try 会把
//   "什么都没开始就失败"和"后端已删、前端没删"压成同一句话，而后者是一个清了一半的库。
// - 部分失败的提示**必须先让用户读完再刷新**：`window.location.reload()` 会把那句话一起带走。
// - 后端成功那一刻 Rust 就广播 `config://changed {key:"*"}`（早于响应），设置窗**唯一**的整窗 reload
//   站点（`src/main.ts`）靠 `core/clearAllInFlight` 认这次"自己引发的广播"并延后 ⇒ 刷新始终由本流程收尾。
import { animaClearAll } from '@/api/anima'
import { clearAllData } from '@/api/config'
import { beginClearAllInFlight, endClearAllInFlight } from '@/core/clearAllInFlight'
import { getErrorMessage } from '@/core/errors'
import type { ConfirmOptions } from '@/composables/useConfirm'

export interface ClearAllDialogs {
  /** `useConfirm().confirm`：resolve(true) 才动手 */
  confirm: (options: ConfirmOptions) => Promise<boolean>
  /** `useConfirm().notify`：单「知道了」的失败/部分失败通知（返回值只表示流程结束，不表示用户看过） */
  notify: (options: ConfirmOptions) => Promise<void>
}

/** 清除全部记忆的结局：视图只在真清掉时才动自己的列表与日志 */
export type ClearMemoriesOutcome = 'cancelled' | 'failed' | 'cleared'

export async function clearAllMemories(dialogs: ClearAllDialogs): Promise<ClearMemoriesOutcome> {
  const ok = await dialogs.confirm({
    title: '清除全部记忆',
    message: '确定要清除夜璃的全部记忆吗？此操作不可撤销。\n聊天记录不会被删除（对话原文仍可能被历史检索与自发想念参考）；如需一并删除，请使用「清除全部数据」。',
    confirmText: '清除',
    danger: true,
  })
  if (!ok) return 'cancelled'
  try {
    await animaClearAll()
  } catch (e) {
    void dialogs.notify({
      title: '清除全部记忆失败',
      message: `${getErrorMessage(e)}\n\n后端事务已回滚：一条记忆都没有删除，可以重试。`,
      danger: true,
    })
    return 'failed'
  }
  return 'cleared'
}

/** 清除全部数据（后端 + 前端表）。返回即已结束：要么没开始，要么已刷新。 */
export async function clearAllDataAndReload(dialogs: ClearAllDialogs): Promise<void> {
  const ok = await dialogs.confirm({
    title: '清除全部数据',
    message: '将删除：对话历史、全部记忆、AI 配置与 API 密钥、IM 配置。此操作不可撤销，窗口将自动刷新。',
    confirmText: '全部清除',
    danger: true,
  })
  if (!ok) return
  beginClearAllInFlight()
  let starDeferred = false
  try {
    await clearAllData()
  } catch (e) {
    // 后端 reject 也要问一句"期间压掉过广播没有"：`cfg.clear_all()` 成功、后续步骤
    // （app_data_dir 解析 / spawn_blocking join）失败时，配置其实已经清空了。
    starDeferred = endClearAllInFlight()
    await dialogs.notify({
      title: '清除全部数据失败',
      message: `${getErrorMessage(e)}\n\n清除没有完成：记忆、AI 配置与密钥、IM 配置、前端表都可能还在。\n窗口没有刷新，可以再点一次「清除全部数据」。`,
      danger: true,
    })
    if (starDeferred) window.location.reload()
    return
  }
  // 契约：返回「未能清空的表名」（空数组 = 全清干净），数据库打不开时返回全部表名，绝不抛出。
  // 刷新放在 finally：后端已经清空、广播已被我们压掉，这一段再怎么炸（动态 chunk 加载失败）
  // 都不许把窗口留在一份没有配置的界面上继续跑。
  try {
    const { clearAllFrontendTables } = await import('@/core/Database')
    const failedTables = await clearAllFrontendTables()
    if (failedTables.length > 0) {
      await dialogs.notify({
        title: '只清除了一部分',
        message: `后端数据（记忆、AI 配置与密钥、IM 配置）已清除；\n但 ${failedTables.length} 张前端表没清干净：${failedTables.join('、')}。\n`
          + `${failedTables.length === 1 ? '它' : '它们'}可能仍留有聊天记录与任务数据，可以再点一次「清除全部数据」。\n点「知道了」后窗口会刷新。`,
        danger: true,
      })
    }
  } finally {
    window.location.reload()
  }
}
