// 子组件的 props 类型：全部从 useAgentSpace 的返回值推出来，不另抄一份（composable 改字段，这里随之报错）
import type { useAgentSpace } from '@/composables/useAgentSpace'

type Api = ReturnType<typeof useAgentSpace>

/** 窗口状态机：pending（拆解待确认）> busy（运行中）> idle（空闲） */
export type WinPhase = 'busy' | 'idle' | 'pending'
export type AgentTab = Api['activeTab']['value']
export type TodoState = NonNullable<Api['todoState']['value']>
export type TodoRow = { item: TodoState['steps'][number] | TodoState['todos'][number] }
/** 计划汇总（sec-count 文案 + 堆叠状态条占比） */
export interface TodoStats { total: number; done: number; run: number; fail: number; rest: number }
export type DelegationItem = Api['delegations']['value'][number]
export type DelegationRecord = Api['records']['value'][number]
export type WindowHistoryItem = Api['historyList']['value'][number]
export type GitProjectTree = Api['gitProjectTree']['value']
export type ActiveGoal = NonNullable<Api['activeGoal']['value']>
export type GoalPending = NonNullable<Api['goalPending']['value']>
