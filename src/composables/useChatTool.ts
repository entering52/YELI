import { useConsole } from '@/composables/useConsole'
import { useDelegationStore } from '@/stores'
import type { ActiveDelegation } from '@/core/persona/delegationBridge'

export function useChatTool() {
  const { addLog } = useConsole()
  const delegationStore = useDelegationStore()

  /**
   * P0（2026-08-22）：委托派发已收口到 Rust 侧（builtin delegate_to_* 直连
   * task action=create：TodoStore 登记 + ProcessManager spawn 同一 task_id）。
   * 前端旧链路（delegateTask → createTask 生成第二个 ID → orchestratorSpawn）
   * 造成 LLM 持有的 task_id 与系统事件 ID 断裂（task action=get「任务不存在」）+
   * 双派发风险，已移除。此处仅用 DelegateRequest 事件携带的同一 task_id
   * 登记本地委托卡（HubView isLocalDispatch 据此更新完成态）。
   */
  async function handleDelegateRequest(taskId: string, name: string, args: string) {
    let objective = taskId
    try {
      const parsed = JSON.parse(args)
      objective = parsed.goal || parsed.objective || taskId
    } catch { /* args 非 JSON：taskId 兜底 */ }
    const adapterName = name.startsWith('delegate_to_') ? name.slice('delegate_to_'.length) : 'opencode'
    const entry: ActiveDelegation = {
      taskId,
      adapterName,
      objective,
      status: 'running',
      startedAt: Date.now(),
      elapsedSecs: 0,
      summary: null,
      progress: null,
    }
    delegationStore.addDelegation(entry)
    addLog('info', 'Delegation', `--- 📤 委托已派发（Rust 直连 task action=create）---\ntask_id: ${taskId}\n目标: ${objective}`)
  }

  return { handleDelegateRequest }
}
