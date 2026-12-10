// src/composables/useAgentSpace.ts
// Agent 工作空间 — 标签页切换 + 委托数据聚合 + 设置持久化

import { ref, computed, watch, onMounted, onUnmounted } from 'vue'
import { useRustConfig } from '@/composables/useRustConfig'
import { useConfirm } from '@/composables/useConfirm'
import { getErrorMessage } from '@/core/errors'
import { useDelegationStore } from '@/stores'
import { subscribeToTaskStatus, subscribeToTaskProgress, subscribeToTaskTranscript, subscribeToTaskSession, listActiveDelegations, cancelDelegation, listDelegationRecords, readDelegationTranscript, openNativeHint } from '@/core/orchestrator/delegation'
import { ptySpawn, ptyWrite, ptyKill, ptyList } from '@/api/pty'
import { openUrl } from '@tauri-apps/plugin-opener'
import { loadAvailableAgents } from '@/core/delegation/agentMeta'
import { listTasks } from '@/core/task/tree'
import type { TaskRow } from '@/core/task/types'
import { getTodoState, todoEdit } from '@/api/tools'
import { getPendingTaskView } from '@/api/orchestrator'
import { goalConfirmSteps, goalPause, goalResume, goalCancel, getDesktopSafetyStatus, type DesktopSafetyStatus } from '@/api/goal'
import { listen, emit, type EventCallback } from '@tauri-apps/api/event'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { invoke } from '@tauri-apps/api/core'
import { EVENT, type TaskViewRequest, type TaskViewResult } from '@/types/events'
import type { TodoState } from '@bindings/TodoState'
import type { TodoChangedPayload } from '@bindings/TodoChangedPayload'
import type { GoalDecompositionPayload } from '@bindings/GoalDecompositionPayload'
import type { GoalStatePayload } from '@bindings/GoalStatePayload'
import type { GoalDecompStepWire } from '@bindings/GoalDecompStepWire'
import type { TodoItem } from '@bindings/TodoItem'

type AgentTab = 'tools' | 'history' | 'terminal' | 'live'

interface LiveOpenResult { ok: boolean; note: string }

/** PowerShell 单引号字面量：内部 ' 写成 ''，杜绝命令注入 */
function quotePs(value: string): string {
  return `'${value.replace(/'/g, "''")}'`
}

/** 历史任务条目 */
interface HistoryEntry {
  id: string
  objective: string
  status: '已完成' | '失败' | '超时' | '已取消'
  adapterName: string
  finishedAt: number
  summary?: string
}

export function useAgentSpace() {
  const activeTab = ref<AgentTab>('tools')

  // ── 委托状态（来自 Pinia store）──
  const delegationStore = useDelegationStore()
  const delegations = computed(() => delegationStore.activeDelegations)

  // ── 委托会话档案 + 实时观察（2026-11-14 多 Agent 升级）──
  const records = computed(() =>
    Object.values(delegationStore.sessionRecords).sort((a, b) => b.started_at - a.started_at),
  )
  const liveTaskId = ref('')
  const liveRecord = computed(() =>
    liveTaskId.value ? (delegationStore.sessionRecords[liveTaskId.value] ?? null) : null,
  )
  const liveEvents = computed(() =>
    liveTaskId.value ? delegationStore.transcriptOf(liveTaskId.value) : [],
  )
  /** 任务选择代次：迟到的磁盘回放不得写进已切走的任务 */
  let liveTaskGen = 0
  /** 每任务只回放一次；事件流与落盘前缀按 seq 在 store 内合并 */
  const replayedTasks = new Set<string>()
  const pendingTerminalId = ref('')
  const nativePtyByTask = new Map<string, string>()
  const nativeInFlight = new Map<string, Promise<boolean>>()
  const nativeNotes = new Map<string, string>()
  const handledViewRequests = new Set<string>()

  let recordsGen = 0

  async function loadRecords() {
    const gen = ++recordsGen
    try {
      const list = await listDelegationRecords(100)
      if (disposed || gen !== recordsGen) return
      delegationStore.setRecords(list)
      if (!liveTaskId.value && list.length > 0) liveTaskId.value = list[0].task_id
    } catch (e) {
      if (gen === recordsGen) console.warn('[agent] loadRecords failed:', e)
    }
  }

  /** 选中一个任务进入实时观察页；首次选中回放落盘 JSONL，并按 seq 与实时流合并 */
  async function selectLiveTask(taskId: string): Promise<LiveOpenResult> {
    const gen = ++liveTaskGen
    liveTaskId.value = taskId
    activeTab.value = 'live'
    const record = delegationStore.sessionRecords[taskId]
    const done: LiveOpenResult = { ok: true, note: record ? `已打开实时记录（${record.status}）` : '已打开实时记录' }
    if (replayedTasks.has(taskId)) return done
    try {
      const replay = await readDelegationTranscript(taskId)
      if (disposed || gen !== liveTaskGen || liveTaskId.value !== taskId) {
        return { ok: false, note: '任务已切换，实时记录未打开' }
      }
      delegationStore.mergeTranscript(taskId, replay)
      replayedTasks.add(taskId)
      return done
    } catch (e) {
      console.warn('[agent] readTranscript failed:', e)
      return record
        ? { ok: true, note: `档案可用，但实时记录回放失败：${getErrorMessage(e)}` }
        : { ok: false, note: `实时记录加载失败：${getErrorMessage(e)}` }
    }
  }

  // 附着或历史续接语义由后端 hint 决定，前端不私自降级。
  async function openNative(taskId: string): Promise<boolean> {
    const inflight = nativeInFlight.get(taskId)
    if (inflight) return inflight
    const run = openNativeOnce(taskId).finally(() => nativeInFlight.delete(taskId))
    nativeInFlight.set(taskId, run)
    return run
  }

  async function openNativeOnce(taskId: string): Promise<boolean> {
    try {
      const hint = await openNativeHint(taskId)
      if (hint.launched) {
        nativeNotes.set(taskId, hint.note || '已打开原生应用')
        void notify({ title: '已打开原生应用', message: hint.note })
        return true
      }
      if (hint.kind === 'terminal' && hint.program) {
        const reused = nativePtyByTask.get(taskId)
        if (reused) {
          const alive = (await ptyList()).some(s => s.id === reused && s.running)
          if (alive) {
            pendingTerminalId.value = reused
            activeTab.value = 'terminal'
            nativeNotes.set(taskId, '已切换到此前打开的终端（复用），未重复启动 CLI')
            void notify({ title: '已打开终端（复用）', message: hint.note })
            return true
          }
          nativePtyByTask.delete(taskId)
        }
        const info = await ptySpawn({
          preferShell: 'powershell.exe',
          cwd: hint.cwd ?? undefined,
          cols: 100,
          rows: 30,
        })
        const line = ['&', quotePs(hint.program), ...hint.args.map(quotePs)].join(' ')
        try {
          await ptyWrite(info.id, `${line}\r`)
        } catch (e) {
          await ptyKill(info.id).catch(error => console.error('[agent] 清理未启动的原生终端失败:', error))
          throw e
        }
        nativePtyByTask.set(taskId, info.id)
        pendingTerminalId.value = info.id
        activeTab.value = 'terminal'
        nativeNotes.set(taskId, `已打开终端并发出命令；CLI 是否成功启动未验证。${hint.note}`)
        void notify({ title: '已打开终端并发出命令', message: hint.note })
        return true
      }
      if (hint.url) {
        await openUrl(hint.url)
        nativeNotes.set(taskId, '已请求系统浏览器打开实时页面（未验证浏览器窗口）')
        return true
      }
      if (liveTaskId.value !== taskId) void selectLiveTask(taskId)
      else activeTab.value = 'live'
      nativeNotes.set(taskId, hint.note || '后端未提供可附着的原生界面')
      void notify({ title: '暂无可附着的原生界面', message: hint.note })
      return false
    } catch (e) {
      nativeNotes.set(taskId, `打开原生界面失败：${getErrorMessage(e)}`)
      return writeFailed('打开原生界面', e)
    }
  }

  /** 内置 task action=view 的窗口侧执行：先落实时页，native 再按 hint 打开；必须回执一次。
   *  同一 request_id 可能经事件与挂载握手（getPendingTaskView）各到一次，只处理首次 */
  async function handleTaskView(payload: TaskViewRequest) {
    const { request_id, task_id, view } = payload
    if (request_id && handledViewRequests.has(request_id)) return
    if (request_id) handledViewRequests.add(request_id)
    let opened = false
    let note = ''
    try {
      if (!request_id || !task_id || (view !== 'live' && view !== 'native')) {
        note = '无效的 task 查看请求（缺 request_id/task_id 或 view 非法）'
      } else {
        const live = await selectLiveTask(task_id)
        if (view === 'native') {
          opened = await openNative(task_id)
          note = nativeNotes.get(task_id)
            ?? (opened ? '已发出原生界面打开动作；CLI 是否成功启动未验证' : '原生界面未打开')
        } else {
          opened = live.ok
          note = live.note
        }
      }
    } catch (e) {
      note = `打开任务视图失败：${getErrorMessage(e)}`
    }
    try {
      await emit(EVENT.TASK_VIEW_RESULT, { request_id, opened, note } satisfies TaskViewResult)
    } catch (e) {
      console.error('[agent] task-view 回执发送失败:', e)
    }
  }

  /** 打开 opencode serve 的回环实时页面（若本次委托上报了地址） */
  async function openLiveUrl(taskId: string): Promise<boolean> {
    try {
      const hint = await openNativeHint(taskId)
      if (!hint.url) {
        void notify({ title: '无实时页面', message: hint.note || '本次委托未上报实时页面地址' })
        return false
      }
      await openUrl(hint.url)
      return true
    } catch (e) {
      return writeFailed('打开实时页面', e)
    }
  }


  // ── 历史任务列表 ──
  const historyList = ref<HistoryEntry[]>([])

  // ── Git 项目任务历史（Rust git_history.rs：仅本程序实际参与的项目）──
  /** 历史节点：项目 → 委托任务 → Agent → commit → 时间 */
  interface GitHistoryEntryView {
    projectPath: string
    projectName: string
    taskId: string
    objective: string
    agent: string
    commit: string
    commitsCount: number
    commitMessage: string
    finishedAt: number
  }
  const gitHistory = ref<GitHistoryEntryView[]>([])
  /** 按项目分组的树：项目主树 → 委托任务节点（时间降序） */
  const gitProjectTree = computed(() => {
    const groups = new Map<string, { projectName: string; projectPath: string; entries: GitHistoryEntryView[] }>()
    for (const e of gitHistory.value) {
      let g = groups.get(e.projectPath)
      if (!g) {
        g = { projectName: e.projectName, projectPath: e.projectPath, entries: [] }
        groups.set(e.projectPath, g)
      }
      g.entries.push(e)
    }
    return [...groups.values()].map(g => ({
      ...g,
      entries: [...g.entries].sort((a, b) => b.finishedAt - a.finishedAt),
      lastAt: g.entries.length ? Math.max(...g.entries.map(e => e.finishedAt)) : 0,
    })).sort((a, b) => b.lastAt - a.lastAt)
  })

  async function loadGitHistory() {
    try {
      gitHistory.value = await invoke<GitHistoryEntryView[]>('git_history_list')
    } catch (e) {
      console.warn('[agent] loadGitHistory failed:', e)
    }
  }

  // ── Agent 可用性（后端 available=true 才进可用区；未就绪项带后端探测失败原因折叠展示，便于排障）──
  const availableAgents = ref<Array<{ name: string; command: string; default_args: string[]; available: boolean; kind: string; install_hint: string; label: string }>>([])
  const availableAgentList = computed(() => availableAgents.value.filter(a => a.available))
  const unavailableAgentList = computed(() => availableAgents.value.filter(a => !a.available))
  let availableAgentsGen = 0

  /** 后端带缓存；窗口打开/tab 切换/focus 时刷新，不做定时轮询 */
  async function refreshAvailableAgents(): Promise<void> {
    if (disposed) return
    const gen = ++availableAgentsGen
    try {
      const list = await loadAvailableAgents()
      if (disposed || gen !== availableAgentsGen) return
      availableAgents.value = list
    } catch (e) {
      if (gen === availableAgentsGen) console.warn('[agent] loadAvailableAgents failed:', e)
    }
  }

  function onWindowFocus() {
    void refreshAvailableAgents()
  }

  // ── 任务树 ──
  const taskTree = ref<TaskRow[]>([])
  const rootTasks = computed(() =>
    taskTree.value.filter(t => t.parentTaskId === null || t.parentTaskId === '')
  )

  /**
   * 重载任务树。两条约定都由批 255 的用例钉住：
   *
   * - **代次守卫**：调用方是六个委托状态事件的 fire-and-forget（见 `onMounted` 里的
   *   `RELOAD_STATES`），发起之间不排队 ⇒ 没有守卫就变成「谁后落地谁说话」，
   *   上一条事件的旧快照可以盖掉下一条的新快照。被取代的那一路既不写状态、也不留失败痕迹。
   * - **失败不 reject、也不清空**：读侧降级静默（R6.2.3），界面保留上一棵已知的树。
   *   原先它把 rejection 抛给 `onMounted` 的**第一个** await ⇒ 任务表一读挂，
   *   委托订阅、Git 历史监听、todo 快照、目标监听、活跃委托回填整条链一起没命，
   *   屏幕上只剩「暂无任务」，且一句解释都没有（异常本身也无人接，只是未处理的 rejection）。
   */
  let taskTreeGen = 0

  async function reloadTaskTree(): Promise<void> {
    const gen = ++taskTreeGen
    try {
      const sessionId = (await useRustConfig().get<string>('session.activeId')) ?? 'default'
      const rows = await listTasks(sessionId)
      if (gen !== taskTreeGen) return
      taskTree.value = rows
    } catch (e) {
      if (gen === taskTreeGen) console.warn('[agent] reloadTaskTree failed:', e)
    }
  }

  // ── todo/plan 计划（只读展示：getTodoState 快照 + todo://changed 增量）──
  const todoState = ref<TodoState | null>(null)

  async function loadTodo() {
    try {
      todoState.value = await getTodoState()
    } catch (e) {
      // 读类降级静默（R6.2.3），不中止挂载
      console.warn('[agent] loadTodo failed:', e)
    }
  }

  // ── 计划/待办用户编辑（Agent 工作空间编辑模式，2026-08-22）──
  // 与 LLM 的 todo/plan/task_* 工具共用 TodoStore；todo_edit 广播 todo://changed
  // → 上方订阅自动刷新 todoState，前端无需本地回写。

  const { notify } = useConfirm()

  /**
   * 写操作失败的唯一出口：console 留痕 + 弹窗上屏，并返回 `false`。
   *
   * 十个动作原先各自 `catch { console.error }` ⇒ 用户点完「添加待办」看到的是文字消失、
   * 列表一动不动、屏幕上一句道歉都没有，只能反复点同一个按钮。弹窗走 `useConfirm()` 的
   * **模块单例**（AppConfirmDialog 渲染的就是这份 `active`，AgentSpaceView 已挂载它），
   * 上屏从此只有这一处口径。
   *
   * 返回值给调用方决定**乐观 UI 要不要回退**：见 `AgentSpaceView.submitNewTodo / saveEditTodo`
   * —— 后端没收下，就绝不能清掉用户刚打进去的那行字。
   */
  function writeFailed(action: string, e: unknown): false {
    console.error(`[agent] ${action} failed:`, e)
    void notify({ title: `${action}失败`, message: getErrorMessage(e) })
    return false
  }

  /** 新增待办 */
  async function todoAdd(title: string): Promise<boolean> {
    try {
      await todoEdit({ op: 'add', title })
      return true
    } catch (e) {
      return writeFailed('新增待办', e)
    }
  }

  /** 移除条目（绑定运行中子代理时后端先取消进程再移除） */
  async function todoRemove(id: string): Promise<boolean> {
    try {
      await todoEdit({ op: 'remove', id })
      return true
    } catch (e) {
      return writeFailed('移除待办', e)
    }
  }

  /** 更新条目标题/状态 */
  async function todoUpdate(id: string, patch: { title?: string; status?: string }): Promise<boolean> {
    try {
      await todoEdit({ op: 'update', id, ...patch })
      return true
    } catch (e) {
      return writeFailed('更新待办', e)
    }
  }

  /** 清理全部已完结（completed/failed/cancelled）条目 */
  async function todoClearCompleted(): Promise<boolean> {
    try {
      await todoEdit({ op: 'clear_completed' })
      return true
    } catch (e) {
      return writeFailed('清理已完结', e)
    }
  }

  /** 清空整个计划（有运行中子代理的步骤后端逐个取消） */
  async function planClear(): Promise<boolean> {
    try {
      await todoEdit({ op: 'plan_clear' })
      return true
    } catch (e) {
      return writeFailed('清空计划', e)
    }
  }

  /** 停止运行中的委托（ProcessManager.cancel → 委托卡终态 + todo://changed） */
  async function stopDelegation(taskId: string): Promise<boolean> {
    try {
      await cancelDelegation(taskId)
      return true
    } catch (e) {
      return writeFailed('停止委托', e)
    }
  }

  // ── L2 GoalEngine：待确认清单 + 活跃目标状态 + 控制动作 ──
  const goalPending = ref<{ goalId: string; goal: string; steps: GoalDecompStepWire[] } | null>(null)
  const activeGoal = ref<{ goalId: string; status: string; reason: { pauseReason: string; message: string } | null } | null>(null)

  /** L2 目标状态中文标签 */
  function goalStatusLabel(s: string): string {
    switch (s) {
      case 'Active': return '待开始'
      case 'Running': return '执行中'
      case 'Paused': return '已暂停'
      case 'Completed': return '已完成'
      case 'Cancelled': return '已取消'
      default: return s
    }
  }

  /** L2 暂停原因类别中文标签 */
  function pauseReasonLabel(r: string): string {
    switch (r) {
      case 'Preempted': return '被新目标抢占'
      case 'UserPaused': return '用户手动暂停'
      case 'FailureBlocked': return '连续失败'
      default: return r
    }
  }

  /** GoalDecompStepWire → TodoItem（goal_confirm_steps 的编辑数组；TodoItem 字段为 snake_case） */
  function toTodoItems(steps: GoalDecompStepWire[]): TodoItem[] {
    return steps.map((s, i) => ({
      id: s.id,
      title: s.title,
      status: 'pending',
      order: i,
      exec_task_id: null,
      output: null,
      remind_at: null,
      reminded_at: null,
    }))
  }

  /** 确认待确认清单（可选编辑后数组；autoStart 直启）。失败时**待确认卡留着**，否则用户以为已提交 */
  async function confirmGoalSteps(goalId: string, steps?: TodoItem[] | null, autoStart = false): Promise<boolean> {
    try {
      await goalConfirmSteps(goalId, steps ?? null, autoStart)
      goalPending.value = null
      return true
    } catch (e) {
      return writeFailed('确认目标清单', e)
    }
  }

  /** 编辑步骤标题（本地，确认时提交） */
  function editStepTitle(step: GoalDecompStepWire, title: string) {
    if (goalPending.value) {
      const s = goalPending.value.steps.find(x => x.id === step.id)
      if (s) s.title = title
    }
  }

  /** 删除步骤（本地，确认时提交） */
  function removeStep(stepId: string) {
    if (goalPending.value) {
      goalPending.value.steps = goalPending.value.steps.filter(s => s.id !== stepId)
    }
  }

  const goalPauseAction = async (goalId: string): Promise<boolean> => {
    try { await goalPause(goalId); return true } catch (e) { return writeFailed('暂停目标', e) }
  }
  const goalResumeAction = async (goalId: string): Promise<boolean> => {
    try { await goalResume(goalId); return true } catch (e) { return writeFailed('恢复目标', e) }
  }
  const cancellingGoalIds = ref(new Set<string>())
  const goalCancelAction = async (goalId: string): Promise<boolean> => {
    if (disposed || cancellingGoalIds.value.has(goalId)) return false
    cancellingGoalIds.value.add(goalId)
    try {
      await goalCancel(goalId)
      if (disposed) return false
      void refreshDesktopSafety()
      return true
    } catch (e) {
      return disposed ? false : writeFailed('取消目标', e)
    } finally {
      if (!disposed) cancellingGoalIds.value.delete(goalId)
    }
  }

  // ── 电脑操作安全：只读快照；目标登记与执行状态是两件事 ──
  let disposed = false
  let desktopSafetyGen = 0
  const desktopSafety = ref<DesktopSafetyStatus | null>(null)
  const desktopSafetyLoading = ref(false)
  const desktopSafetyError = ref<string | null>(null)
  const desktopSafetyListenerErrors = ref<string[]>([])
  const desktopSafetyListenersPending = ref(4)
  const desktopEmergencyReceived = ref(false)
  const desktopSafetyCurrent = computed(() =>
    !desktopSafetyLoading.value && !desktopSafetyError.value ? desktopSafety.value : null,
  )

  async function refreshDesktopSafety(): Promise<void> {
    if (disposed) return
    const gen = ++desktopSafetyGen
    desktopSafetyLoading.value = true
    try {
      const status = await getDesktopSafetyStatus()
      if (disposed || gen !== desktopSafetyGen) return
      desktopSafety.value = status
      desktopSafetyError.value = null
    } catch (e) {
      if (disposed || gen !== desktopSafetyGen) return
      desktopSafetyError.value = `查询失败：${getErrorMessage(e)}。无法确认开关与急停可用性，请勿依赖快捷键。`
      console.warn('[agent] refreshDesktopSafety failed:', e)
      // 保留上次登记列表用于取消，不把读取失败伪装成「无任务」。
    } finally {
      if (!disposed && gen === desktopSafetyGen) desktopSafetyLoading.value = false
    }
  }

  function trackDesktopSafety<T>(event: string, label: string, callback: EventCallback<T>) {
    // 旁路补上可见错误后仍 rethrow 给登记器留痕，不能吞成 undefined unlisten。
    listeners.track(Promise.resolve(listen<T>(event, e => {
      if (!disposed) callback(e)
    })).then(off => {
      if (!disposed && --desktopSafetyListenersPending.value === 0) {
        // 补拉关闭「初始查询已返回、监听尚未注册」的事件窗口。
        void refreshDesktopSafety()
      }
      return off
    }, e => {
      if (!disposed) {
        desktopSafetyListenerErrors.value.push(`${label}监听失败：${getErrorMessage(e)}。状态可能不会自动更新，请手动刷新。`)
        if (--desktopSafetyListenersPending.value === 0) void refreshDesktopSafety()
      }
      throw e
    }))
  }

  // ── 订阅委托事件 ──
  // 委托/todo 等订阅把 Promise 原样交给 `listeners.track()`，不在调用点 await；安全订阅另补可见错误。
  // 登记器本来就收未 resolve 的注册（`Promise.resolve` 归一化、失败走 warn、dispose 后迟到即释放）。
  // 一旦在调用点 await，注册失败就从登记器手里被抢回来、抛进 `onMounted` 这条直线控制流：
  // `listen()` 拒绝（事件 ACL 被拒 / event 插件未就绪 / 窗口正在销毁）⇒ 该点之后的
  // 进度订阅、Git 历史监听、todo 快照、目标监听、活跃委托回填**一行都不执行**，
  // 用户只看到「界面有数据但从此不再刷新」，屏幕上一句解释都没有（批 256）。
  const listeners = createUnlistenRegistry()

  onMounted(async () => {
    // 安全链最先发起，既不等待任务树，也不等待任何监听注册完成。
    trackDesktopSafety<GoalStatePayload>(EVENT.GOAL_STATE, '目标状态', e => {
      activeGoal.value = {
        goalId: e.payload.goalId,
        status: e.payload.status,
        reason: e.payload.reason
          ? { pauseReason: e.payload.reason.pauseReason, message: e.payload.reason.message }
          : null,
      }
      void refreshDesktopSafety()
    })
    trackDesktopSafety(EVENT.CONFIG_CHANGED, '配置变化', () => { void refreshDesktopSafety() })
    trackDesktopSafety(EVENT.CUA_HOTKEY_STATUS, '急停热键', () => { void refreshDesktopSafety() })
    trackDesktopSafety(EVENT.CUA_EMERGENCY, '急停请求', () => {
      desktopEmergencyReceived.value = true
      void refreshDesktopSafety()
    })
    void refreshDesktopSafety()

    // 其余数据链：任务树与 todo 快照互不依赖，一起发起（原先 await 任务树 → ……订阅…… → await todo，两次读库首尾相接）。
    // 两个读都不 reject（读失败降级静默，批 255）。任务树首轮读取不必等：失败在 reloadTaskTree 内部留痕，
    // 迟到事件的重载由代次守卫保证认最新一次。
    void reloadTaskTree()
    const todoLoad = loadTodo()

    // 订阅委托状态变更，自动更新历史 + 任务树
    const RELOAD_STATES = new Set(['completed', 'failed', 'timeout', 'cancelled', 'open', 'retrying'])

    listeners.track(
      subscribeToTaskStatus((event) => {
        // 委托执行卡条目：agent-space 窗口无前端 spawn 写入方（delegationStore 为 per-window 内存态），
        // 从 ProcessManager 全局事件自建条目（前端 delegateTask 与 LLM task action=create 两源同一 ProcessManager）。
        // started → add（去重）；终态 → updateStatus。task_id 与 TodoStore.exec_task_id 同体系，
        // 委托卡据此显示绑定 todo 标题（todo ↔ 委托栏打通）。
        if (event.status === 'started') {
          const exists = delegationStore.activeDelegations.some(d => d.taskId === event.task_id)
          if (!exists) {
            delegationStore.addDelegation({
              taskId: event.task_id,
              adapterName: event.adapter_name,
              objective: event.summary ?? event.task_id,
              status: 'running',
              startedAt: Date.now(),
              elapsedSecs: 0,
              summary: null,
              progress: null,
              originThreadId: event.origin_thread_id,
            })
          }
        } else if (event.status === 'completed' || event.status === 'failed' || event.status === 'timeout' || event.status === 'cancelled') {
          delegationStore.updateStatus(
            event.task_id,
            event.status,
            event.summary,
            event.origin_thread_id,
            event.adapter_name,
          )
        }
        // 仅在关键状态重载任务树，跳过高频中间态（running/progress）
        if (RELOAD_STATES.has(event.status)) {
          reloadTaskTree()
        }
        if (event.status === 'completed' || event.status === 'failed' || event.status === 'timeout' || event.status === 'cancelled') {
          const entry: HistoryEntry = {
            id: event.task_id,
            // 目标取委托本身（档案 / started 事件登记的卡）；终态事件的 summary 是结果或报错，不是目标
            objective: delegationStore.sessionRecords[event.task_id]?.objective
              || delegationStore.activeDelegations.find(d => d.taskId === event.task_id)?.objective
              || event.task_id,
            status: event.status === 'completed' ? '已完成' : event.status === 'failed' ? '失败' : event.status === 'timeout' ? '超时' : '已取消',
            adapterName: event.adapter_name,
            finishedAt: Date.now(),
            summary: event.summary || undefined,
          }
          historyList.value = [entry, ...historyList.value]
        }
      })
    )

    // 订阅委托进度事件（复用 listeners 登记器满足 R47）— v1 只更新最近进度摘要，不做流式渲染
    listeners.track(
      subscribeToTaskProgress((event) => {
        if (event.update_kind === 'tool_call' || event.update_kind === 'tool_call_update') {
          delegationStore.updateProgress(event.task_id, event.payload)
        }
      })
    )

    // 实时记录流 + 会话档案订阅（与任务状态订阅同一登记器，窗口关闭统一释放）
    listeners.track(subscribeToTaskTranscript((event) => delegationStore.appendTranscript(event)))
    listeners.track(subscribeToTaskSession((record) => delegationStore.upsertRecord(record)))
    // 对话 task action=view / 主窗委托面板 → 打开实时/原生视图并回执；窗口由 Rust 负责 show/focus。
    // 订阅就绪后再拉 Rust 暂存：冷启动时早于订阅发出的 task-view 事件已丢，靠这一步补上
    const viewListen = listen<TaskViewRequest>(EVENT.TASK_VIEW, (e) => { void handleTaskView(e.payload) })
    listeners.track(viewListen)
    void Promise.resolve(viewListen).then(() => getPendingTaskView()).then((p) => { if (p && !disposed) void handleTaskView(p) })
      .catch((e) => console.warn('[agent] pending task-view 拉取失败:', e))
    void loadRecords()

    // 只读拉取可用 agent 列表（白名单派生，D.7）；窗口打开即刷新，focus/tab 再刷新
    void refreshAvailableAgents()
    window.addEventListener('focus', onWindowFocus)

    // Git 项目任务历史：启动快照 + 委托提交后增量刷新（Rust record_if_committed 触发）
    loadGitHistory()
    listeners.track(
      listen(EVENT.GIT_HISTORY_CHANGED, () => { loadGitHistory() })
    )

    // todo/plan 快照（读类降级静默，不中止挂载）：与任务树并行发起，这里只等它落地。
    // 必须等 —— ① TODO_CHANGED 订阅要排在快照之后，免得早到的增量被更旧的快照盖掉；
    // ② 下面 listActiveDelegations() 的回调要读 todoState 去绑定委托标题。
    await todoLoad
    if (disposed) return

    // 拉取活跃委托（窗口打开前已运行的子代理：ProcessManager list_active → 委托执行卡；
    // objective 优先取绑定 todo 标题，否则 task_id 兜底；委托卡 boundTodoTitle 会再次关联）
    listActiveDelegations()
      .then((handles) => {
        for (const h of handles) {
          const exists = delegationStore.activeDelegations.some(d => d.taskId === h.task_id)
          if (exists) continue
          const bound = todoState.value
            ? [...todoState.value.steps, ...todoState.value.todos].find(t => t.exec_task_id === h.task_id)
            : undefined
          delegationStore.addDelegation({
            taskId: h.task_id,
            adapterName: h.adapter_name,
            objective: bound?.title ?? h.task_id,
            status: 'running',
            startedAt: h.started_at ?? Date.now(),
            elapsedSecs: 0,
            summary: null,
            progress: null,
          })
        }
      })
      .catch((e) => console.warn('[agent] listActiveDelegations failed:', e))

    // 订阅 todo/plan 变更（增量刷新计划区，随窗口关闭统一清理 R5.2.3）
    listeners.track(
      listen<TodoChangedPayload>(EVENT.TODO_CHANGED, (e) => {
        todoState.value = e.payload.state
      })
    )

    // L2：订阅目标拆解结果 → 待确认清单
    listeners.track(
      listen<GoalDecompositionPayload>(EVENT.GOAL_DECOMPOSITION, (e) => {
        goalPending.value = {
          goalId: e.payload.goalId,
          goal: e.payload.goal,
          steps: e.payload.steps ?? [],
        }
      })
    )
  })

  watch(activeTab, (tab) => {
    if (tab === 'tools') void refreshAvailableAgents()
  })

  onUnmounted(() => {
    disposed = true
    ++desktopSafetyGen
    ++taskTreeGen
    ++recordsGen
    ++liveTaskGen
    ++availableAgentsGen
    window.removeEventListener('focus', onWindowFocus)
    listeners.dispose()
  })

  const switchTab = (tab: AgentTab) => {
    activeTab.value = tab
  }

  return {
    activeTab,
    switchTab,
    delegations,
    records,
    liveTaskId,
    liveRecord,
    liveEvents,
    pendingTerminalId,
    loadRecords,
    selectLiveTask,
    openNative,
    openLiveUrl,
    historyList,
    gitHistory,
    gitProjectTree,
    loadGitHistory,
    availableAgents,
    availableAgentList,
    unavailableAgentList,
    refreshAvailableAgents,
    taskTree,
    rootTasks,
    reloadTaskTree,
    todoState,
    todoAdd,
    todoRemove,
    todoUpdate,
    todoClearCompleted,
    planClear,
    stopDelegation,
    goalPending,
    activeGoal,
    goalStatusLabel,
    pauseReasonLabel,
    toTodoItems,
    confirmGoalSteps,
    editStepTitle,
    removeStep,
    goalPauseAction,
    goalResumeAction,
    goalCancelAction,
    cancellingGoalIds,
    desktopSafety,
    desktopSafetyCurrent,
    desktopSafetyLoading,
    desktopSafetyError,
    desktopSafetyListenerErrors,
    desktopSafetyListenersPending,
    desktopEmergencyReceived,
    refreshDesktopSafety,
  }
}
