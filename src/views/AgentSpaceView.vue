<script setup lang="ts">
// src/views/AgentSpaceView.vue
// Agent 工作空间 — 显式不静默重设计（420×680 窄纵向窗口）
// 结构：常驻 NOW 卡 → 只读电脑操作安全区 → 目标卡/拆解待确认 → 计划与待办时间线 → 委托执行 → 任务树 → 可用 Agent
// 数据接口与事件订阅与旧版一致（useAgentSpace / useAgentProgress / useAgentState / useEvolution）

import { ref, computed, watch, onMounted, onUnmounted } from 'vue'
import { useAgentSpace } from '@/composables/useAgentSpace'
import { useAgentProgress } from '@/composables/useAgentProgress'
import { useAgentState } from '@/composables/useAgentState'
import { useEvolution } from '@/composables/useEvolution'
import { useDrag } from '@/composables/useDrag'
import { agentMeta, delegationStatusLabel as statusLabel } from '@/core/delegation/agentMeta'
import { truncateText } from '@/core/text'
import TaskTreeNode from '@/components/TaskTreeNode.vue'
import TerminalPanel from '@/components/TerminalPanel.vue'
import DelegationLivePanel from '@/components/DelegationLivePanel.vue'
import DesktopSafetyPanel from '@/components/DesktopSafetyPanel.vue'
import ConfigDegradedBanner from '@/components/ConfigDegradedBanner.vue'
import WindowControls from '@/components/WindowControls.vue'
// 批 262 刀二：确认弹窗改由窗口外壳 App.vue 统一挂载（此处不再挂，否则同窗口双弹窗）
import { useConfirm } from '@/composables/useConfirm'

const { confirm } = useConfirm()

const {
  activeTab, switchTab,
  delegations, historyList,
  records, liveTaskId, liveEvents, pendingTerminalId, selectLiveTask, openNative, openLiveUrl,
  gitProjectTree,
  availableAgents, availableAgentList,
  taskTree, rootTasks, reloadTaskTree,
  todoState,
  todoAdd, todoRemove, todoUpdate, todoClearCompleted, planClear, stopDelegation,
  goalPending, activeGoal, goalStatusLabel, pauseReasonLabel,
  toTodoItems, confirmGoalSteps, editStepTitle, removeStep,
  goalPauseAction, goalResumeAction, goalCancelAction, cancellingGoalIds,
  desktopSafety, desktopSafetyCurrent, desktopSafetyLoading, desktopSafetyError,
  desktopSafetyListenerErrors, desktopSafetyListenersPending, desktopEmergencyReceived,
  refreshDesktopSafety,
} = useAgentSpace()

// ── Agent 任务进度（agent://progress：正在执行第几步 + 当前工具）──
const { step, tool, init: initAgentProgress, destroy: destroyAgentProgress } = useAgentProgress()

// ── Agent 状态（agent://state：顶栏徽章真实状态；静默回合由 progress 兜底）──
const { agentState, init: initAgentState, destroy: destroyAgentState } = useAgentState()

/** 有进度（步骤/工具）或 agent://state 非空闲 → 运行中 */
const agentBusy = computed(() => {
  if (step.value || tool.value) return true
  const s = agentState.value
  return s === 'thinking' || s === 'tool_calling' || s === 'speaking' || s === 'recovering'
})

// ── 窗口状态机：pending（拆解待确认）> busy（运行中）> idle（空闲）──
type WinPhase = 'busy' | 'idle' | 'pending'
const winPhase = computed<WinPhase>(() => {
  if (goalPending.value) return 'pending'
  return agentBusy.value ? 'busy' : 'idle'
})

/** NOW 卡状态 chip：工具调用 / 思考中 / 表达中 / 等待确认 / 空闲 */
const stateChip = computed(() => {
  if (winPhase.value === 'pending') return { text: '等待确认', cls: 'confirm' }
  if (tool.value || agentState.value === 'tool_calling') return { text: '工具调用', cls: 'tooling' }
  if (agentState.value === 'speaking') return { text: '表达中', cls: 'thinking' }
  if (agentBusy.value) return { text: '思考中', cls: 'thinking' }
  return { text: '空闲', cls: 'idle' }
})

/** 顶栏状态文案 */
const topStatusText = computed(() =>
  winPhase.value === 'busy' ? '运行中' : winPhase.value === 'pending' ? '等待确认' : '空闲',
)

// ── NOW 卡实时计时（busy 期间每秒跳动；显式呈现已运行时长）──
const nowTick = ref(Date.now())
const busySince = ref<number | null>(null)
let tickTimer: ReturnType<typeof setInterval> | null = null
watch(agentBusy, (busy) => { busySince.value = busy ? Date.now() : null }, { immediate: true })
const nowElapsed = computed(() =>
  busySince.value == null ? 0 : Math.max(0, Math.floor((nowTick.value - busySince.value) / 1000)),
)

/** m:ss 计时格式（NOW 卡 + 委托卡共用） */
function fmtClock(secs: number): string {
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return `${m}:${String(s).padStart(2, '0')}`
}

/** 分段步骤 pips：stepTotal ≤ 16 每步一格；>16 按比例压到 16 格（保持可读密度） */
const MAX_PIPS = 16
const pips = computed<string[]>(() => {
  const s = step.value
  if (!s || s.stepTotal <= 0) return []
  if (s.stepTotal <= MAX_PIPS) {
    return Array.from({ length: s.stepTotal }, (_, i) =>
      i < s.stepIndex ? 'done' : i === s.stepIndex ? 'current' : '',
    )
  }
  const segs = Array<string>(MAX_PIPS).fill('')
  const doneSegs = Math.min(MAX_PIPS, Math.floor((s.stepIndex / s.stepTotal) * MAX_PIPS))
  for (let i = 0; i < doneSegs; i++) segs[i] = 'done'
  if (doneSegs < MAX_PIPS) segs[doneSegs] = 'current'
  return segs
})

// ── 窗口控制 ──
const { startDrag } = useDrag()
// 按钮本体在 WindowControls 组件（close-action="hide"：与设置/聊天室一致，
// 关闭转 hide 保活 webview，重开走 hub 的缓存激活路径秒开；Rust 侧
// REUSABLE_WINDOW_LABELS 本就含 agent-space，destroy 会让前端按钮与原生关闭语义分叉）

// ── 辅助函数 ──（委托状态标签 statusLabel 来自 core/delegation/agentMeta，与 Hub/实时面板共用）
/** 委托卡状态点颜色类（running→cyan / completed→绿 / failed·timeout→红 / 其余→灰） */
function deleStatusClass(s: string): string {
  switch (s) {
    case 'running': return 'st-run'
    case 'completed': case '已完成': return 'st-done'
    case 'failed': case '失败': case 'timeout': case '超时': return 'st-fail'
    default: return 'st-dim'
  }
}

/** TodoItem 五态附加类（tl-item 修饰类；pending/未知不加额外类） */
function todoStatusClass(s: string): string {
  switch (s) {
    case 'in_progress': return 'running'
    case 'completed': return 'done'
    case 'failed': return 'failed'
    case 'cancelled': return 'cancelled'
    default: return ''
  }
}

function formatTime(ts: number): string {
  const d = new Date(ts)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`
}

/** 从序列化的 SessionUpdate JSON 中提取 tool_call 标题作为进度摘要（解析失败返回 null） */
function progressSummary(raw: string | null): string | null {
  if (!raw) return null
  try {
    const parsed: unknown = JSON.parse(raw)
    if (typeof parsed === 'object' && parsed !== null) {
      const obj = parsed as Record<string, unknown>
      if (typeof obj.title === 'string' && obj.title.trim()) return obj.title
    }
    return null
  } catch {
    return null
  }
}

const evo = useEvolution()

// ── 图标（lucide 风格内联 SVG，与聊天室同一图标体系）──
const UI_SPARKLES = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9.937 15.5A2 2 0 0 0 8.5 14.063l-6.135-1.582a.5.5 0 0 1 0-.962L8.5 9.936A2 2 0 0 0 9.937 8.5l1.582-6.135a.5.5 0 0 1 .963 0L14.063 8.5A2 2 0 0 0 15.5 9.937l6.135 1.581a.5.5 0 0 1 0 .964L15.5 14.063a2 2 0 0 0-1.437 1.437l-1.582 6.135a.5.5 0 0 1-.963 0z"/><path d="M20 3v4"/><path d="M22 5h-4"/><path d="M4 17v2"/><path d="M5 18H3"/></svg>'
const UI_ZAP = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z"/></svg>'
const UI_TARGET = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="12" cy="12" r="10"/><circle cx="12" cy="12" r="6"/><circle cx="12" cy="12" r="2"/></svg>'
const UI_SPLIT = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M16 3h5v5"/><path d="M8 3H3v5"/><path d="M21 3l-7.5 7.5"/><path d="M3 3l7.5 7.5"/><path d="M12 17v4"/></svg>'
const UI_CLIPBOARD = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="8" height="4" x="8" y="2" rx="1" ry="1"/><path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2"/><path d="M12 11h4"/><path d="M12 16h4"/><path d="M8 11h.01"/><path d="M8 16h.01"/></svg>'
const UI_BOT = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 8V4H8"/><rect width="16" height="12" x="4" y="8" rx="2"/><path d="M2 14h2"/><path d="M20 14h2"/><path d="M15 13v2"/><path d="M9 13v2"/></svg>'
const UI_BRANCH = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="6" x2="6" y1="3" y2="15"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/></svg>'
const UI_WRENCH = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z"/></svg>'
const UI_HISTORY = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l4 2"/></svg>'
const UI_TERMINAL = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 17 10 11 4 5"/><line x1="12" x2="20" y1="19" y2="19"/></svg>'
const UI_LINK = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/></svg>'
const UI_X = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>'
const UI_PENCIL = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M21.174 6.812a1 1 0 0 0-3.986-3.987L3.642 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z"/><path d="m15 5 4 4"/></svg>'
const UI_PLUS = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round"><path d="M5 12h14"/><path d="M12 5v14"/></svg>'
const UI_CYCLE = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16"/><path d="M16 16h5v5"/></svg>'

// ── 委托状态计算 ──
const activeCount = computed(() => delegations.value.filter(d => d.status === 'running').length)

/** 委托排序：running 优先，其余按开始时间降序（最新的在上面） */
const sortedDelegations = computed(() => {
  const rank = (s: string) => (s === 'running' ? 0 : 1)
  return [...delegations.value].sort((a, b) => rank(a.status) - rank(b.status) || b.startedAt - a.startedAt)
})

/** 系统任务树折叠（任务清单面板内；默认展开，树大可收起） */
const treeCollapsed = ref(false)

/** TodoStore 统一任务清单：plan steps + todos 合并为一张清单（steps 在前，各自按 order，连续编号） */
const todoBoard = computed(() => {
  const st = todoState.value
  if (!st) return []
  const steps = [...st.steps].sort((a, b) => a.order - b.order)
  const todos = [...st.todos].sort((a, b) => a.order - b.order)
  return [...steps, ...todos].map(item => ({ item }))
})

/** 计划汇总（sec-count 文案 + 堆叠状态条占比） */
const todoStats = computed(() => {
  const total = todoBoard.value.length
  const done = todoBoard.value.filter(r => r.item.status === 'completed').length
  const run = todoBoard.value.filter(r => r.item.status === 'in_progress').length
  const fail = todoBoard.value.filter(r => r.item.status === 'failed').length
  return { total, done, run, fail, rest: Math.max(0, total - done - run - fail) }
})

/** 委托 taskId 绑定的 todo 标题（todo.exec_task_id === taskId，打通 todo ↔ 委托栏） */
function boundTodoTitle(taskId: string): string | null {
  const st = todoState.value
  if (!st) return null
  const hit = [...st.steps, ...st.todos].find(t => t.exec_task_id === taskId)
  return hit?.title ?? null
}

// ── 计划/待办编辑模式（todo_edit：与 LLM 共用 TodoStore，todo://changed 自动回刷）──
/** 编辑模式开关（todoBoard 空态也可进编辑模式添加首条待办） */
const todoEditing = ref(false)
/** 正在编辑标题的条目 id + 草稿 */
const editingId = ref<string | null>(null)
const editingDraft = ref('')
/** 新增待办输入 */
const newTodoTitle = ref('')

function toggleTodoEdit() {
  todoEditing.value = !todoEditing.value
  if (!todoEditing.value) {
    editingId.value = null
    newTodoTitle.value = ''
  }
}

/** 进入标题编辑 */
function startEditTodo(id: string, title: string) {
  editingId.value = id
  editingDraft.value = title
}

/** 保存标题（空标题视为取消；后端没收下就留着编辑器，否则用户白打一遍字） */
async function saveEditTodo(id: string) {
  const title = editingDraft.value.trim()
  if (!title || await todoUpdate(id, { title })) editingId.value = null
}

/** 状态循环切换：pending → in_progress → completed → pending（failed/cancelled 归 pending） */
async function cycleTodoStatus(id: string, status: string) {
  const next =
    status === 'pending' ? 'in_progress'
    : status === 'in_progress' ? 'completed'
    : 'pending'
  await todoUpdate(id, { status: next })
}

/** 新增待办（回车/按钮提交；只有后端收下才清空输入 —— 失败时那行字必须还留在框里） */
async function submitNewTodo() {
  const title = newTodoTitle.value.trim()
  if (!title) return
  if (await todoAdd(title)) newTodoTitle.value = ''
}

/** 是否存在已完结条目（completed/failed/cancelled → 显示「清理已完结」按钮） */
const hasFinishedTodo = computed(() =>
  todoBoard.value.some(r => ['completed', 'failed', 'cancelled'].includes(r.item.status)),
)

// ── 破坏性操作确认（应用内主题弹窗，防误触；见 useConfirm/AppConfirmDialog）──
/** 清理全部已完结条目（不可撤销） */
async function handleClearCompleted() {
  const ok = await confirm({
    title: '清理已完结条目',
    message: `将移除 ${todoStats.value.total - todoStats.value.rest} 条已完成/失败/取消的条目。\n此操作不可撤销。`,
    danger: true,
    confirmText: '清理',
  })
  if (ok) await todoClearCompleted()
}

/** 清空整个计划（含全部待办；后端会先取消运行中的子代理） */
async function handlePlanClear() {
  const ok = await confirm({
    title: '清空计划',
    message: `将清空「${todoState.value?.plan_title ?? '当前计划'}」的全部 ${todoStats.value.total} 条步骤与待办。\n运行中的子代理会被停止，此操作不可撤销。`,
    danger: true,
    confirmText: '清空',
  })
  if (ok) await planClear()
}

/** 停止运行中的委托 */
async function handleStopDelegation(taskId: string) {
  const ok = await confirm({
    title: '停止委托',
    message: '停止后子代理进程将被取消，已产生的输出会保留。\n确定停止这条委托吗？',
    danger: true,
    confirmText: '停止',
  })
  if (ok) await stopDelegation(taskId)
}

// 挂载时加载进化 staging + Agent 任务进度监听 + NOW 卡计时
onMounted(() => {
  evo.init().catch(e => console.warn('[agent-space] evolution init failed:', e))
  initAgentProgress().catch(e => console.warn('[agent-space] progress init failed:', e))
  initAgentState().catch(e => console.warn('[agent-space] agent state init failed:', e))
  tickTimer = setInterval(() => { nowTick.value = Date.now() }, 1000)
})
onUnmounted(() => {
  evo.destroy()
  destroyAgentProgress()
  destroyAgentState()
  if (tickTimer) { clearInterval(tickTimer); tickTimer = null }
})
</script>

<template>
  <div class="agent-space glass-panel window-root" :class="'is-' + winPhase">
    <!-- ConfigManager 降级 banner（避开顶部 36px top-bar 拖拽区） -->
    <ConfigDegradedBanner :top="48" />

    <!-- ═══ 顶栏：品牌 + 窗口级状态 chip + 窗口控制 ═══ -->
    <header class="top-bar">
      <div class="drag-region" @mousedown="startDrag"></div>
      <div class="top-left">
        <span class="brand-badge" aria-hidden="true">
          <span class="icon-wrap" v-html="UI_SPARKLES"></span>
        </span>
        <span class="top-title">Agent 工作空间</span>
        <div class="top-status">
          <span class="dot"></span>
          <span>{{ topStatusText }}</span>
        </div>
      </div>
      <div class="win-btns">
        <WindowControls close-action="hide" />
      </div>
    </header>

    <!-- ═══ Tab: 工作台 ═══ -->
    <div v-if="activeTab === 'tools'" class="content">
      <!-- ── NOW 卡：常驻实时状态（显式不静默核心）── -->
      <div class="now-card">
        <div class="now-head">
          <span class="now-label">
            <span class="icon-wrap" v-html="UI_ZAP"></span>
            <span>{{ winPhase === 'busy' ? 'LIVE' : winPhase === 'pending' ? 'REVIEW' : 'STANDBY' }}</span>
          </span>
          <span class="state-chip" :class="stateChip.cls">{{ stateChip.text }}</span>
          <span v-if="winPhase === 'busy'" class="dele-timer">{{ fmtClock(nowElapsed) }}</span>
        </div>

        <!-- 运行中 / 待确认块 -->
        <div v-if="winPhase !== 'idle'" class="now-busy-block">
          <div v-if="step" class="now-goal">
            <template v-if="step.goalTitle">{{ step.goalTitle }} · </template>
            <template v-if="step.stepTotal > 0">目标步骤 <span class="frac">{{ step.stepIndex + 1 }}/{{ step.stepTotal }}</span></template>
            <template v-else>执行中</template>
          </div>
          <div v-else-if="winPhase === 'pending'" class="now-goal">目标已拆解 · 等待你确认</div>
          <div v-else class="now-goal">正在工作</div>
          <div v-if="step?.stepTitle" class="now-step">{{ step.stepTitle }}</div>
          <div v-if="pips.length" class="pips">
            <i v-for="(p, i) in pips" :key="i" class="pip" :class="p"></i>
          </div>
          <div v-if="tool" class="now-tool">
            <span class="prompt">❯</span>
            <span class="tname">{{ tool.toolName }}</span>
            <span class="targs">{{ tool.toolArgs }}</span>
            <span class="caret"></span>
          </div>
          <div v-else-if="winPhase === 'busy'" class="now-tool">
            <span class="prompt">❯</span>
            <span class="targs">{{ agentState === 'recovering' ? '重试中…' : '思考中…' }}</span>
            <span class="caret"></span>
          </div>
        </div>

        <!-- 空闲块 -->
        <div v-else class="now-idle-block">
          <div class="now-idle-copy">
            <h1 class="now-idle-title">随时待命。</h1>
            <p class="now-idle-line">对夜璃说 <b>「帮我做……」</b><br>计划、委托与进度，在这里清晰呈现。</p>
          </div>
          <div class="standby-mark" aria-hidden="true">
            <span class="icon-wrap" v-html="UI_SPARKLES"></span>
          </div>
        </div>
        <dl class="workspace-stats">
          <div><dt>任务完成</dt><dd>{{ todoStats.done }}<span> / {{ todoStats.total }}</span></dd></div>
          <div><dt>活跃委托</dt><dd>{{ activeCount }}</dd></div>
          <div><dt>可用 Agent</dt><dd>{{ availableAgents.length ? availableAgentList.length : '—' }}</dd></div>
        </dl>
      </div>

      <DesktopSafetyPanel
        :desktop-safety="desktopSafety" :desktop-safety-current="desktopSafetyCurrent"
        :desktop-safety-loading="desktopSafetyLoading" :desktop-safety-error="desktopSafetyError"
        :desktop-safety-listener-errors="desktopSafetyListenerErrors" :desktop-safety-listeners-pending="desktopSafetyListenersPending"
        :desktop-emergency-received="desktopEmergencyReceived" :cancelling-goal-ids="cancellingGoalIds"
        @refresh="refreshDesktopSafety" @cancel="goalCancelAction"
      />

      <!-- ── 目标卡（goal://state 驱动暂停/恢复/取消；暂停态展示 pause_reason 类别与原因）── -->
      <div v-if="activeGoal" class="goal-card">
        <div class="goal-row">
          <span class="goal-icon icon-wrap" v-html="UI_TARGET"></span>
          <span class="goal-name" :title="todoState?.plan_goal ?? '当前目标'">
            {{ todoState?.plan_goal ?? '当前目标' }}
          </span>
          <span
            class="goal-chip"
            :class="activeGoal.status === 'Paused' ? 'paused' : 'running'"
          >{{ goalStatusLabel(activeGoal.status) }}</span>
        </div>
        <div v-if="activeGoal.reason" class="goal-pause-note">
          <span class="tag">{{ pauseReasonLabel(activeGoal.reason.pauseReason) }}</span>
          <span class="msg" :title="activeGoal.reason.message">{{ activeGoal.reason.message }}</span>
        </div>
        <div class="goal-actions">
          <template v-if="activeGoal.status === 'Paused'">
            <button class="gbtn primary" @click="goalResumeAction(activeGoal.goalId)">恢复</button>
          </template>
          <template v-else-if="activeGoal.status === 'Running' || activeGoal.status === 'Active'">
            <button class="gbtn ghost" @click="goalPauseAction(activeGoal.goalId)">暂停</button>
          </template>
          <button
            v-if="activeGoal.status !== 'Completed' && activeGoal.status !== 'Cancelled'"
            class="gbtn danger"
            :disabled="cancellingGoalIds.has(activeGoal.goalId)"
            :aria-busy="cancellingGoalIds.has(activeGoal.goalId)"
            @click="goalCancelAction(activeGoal.goalId)"
          >{{ cancellingGoalIds.has(activeGoal.goalId) ? '请求中…' : '取消' }}</button>
        </div>
      </div>

      <!-- ── 拆解待确认卡（goal://decomposition → 确认/编辑/删除/直接开始）── -->
      <div v-if="goalPending" class="pending-card">
        <div class="pending-head">
          <span class="pending-title">
            <span class="icon-wrap" v-html="UI_SPLIT"></span>
            目标拆解 · 待确认
          </span>
          <span class="pending-count">{{ goalPending.steps.length }} 步</span>
        </div>
        <div class="pending-goal">{{ goalPending.goal }}</div>
        <div class="pending-steps">
          <div v-for="(s, i) in goalPending.steps" :key="s.id" class="pending-step">
            <span class="pending-idx">{{ i + 1 }}</span>
            <input
              class="pending-input"
              :value="s.title"
              :placeholder="`步骤 ${i + 1}`"
              @input="editStepTitle(s, ($event.target as HTMLInputElement).value)"
            />
            <button
              class="pending-del"
              title="删除步骤"
              aria-label="删除步骤"
              @click="removeStep(s.id)"
            >
              <span class="icon-wrap" v-html="UI_X"></span>
            </button>
          </div>
        </div>
        <div class="goal-actions">
          <button
            class="gbtn primary"
            :disabled="goalPending.steps.length === 0"
            @click="confirmGoalSteps(goalPending.goalId, toTodoItems(goalPending.steps), false)"
          >确认执行</button>
          <button
            class="gbtn ghost"
            :disabled="goalPending.steps.length === 0"
            @click="confirmGoalSteps(goalPending.goalId, toTodoItems(goalPending.steps), true)"
          >直接开始</button>
          <button class="gbtn danger" :disabled="cancellingGoalIds.has(goalPending.goalId)" :aria-busy="cancellingGoalIds.has(goalPending.goalId)" @click="goalCancelAction(goalPending.goalId)">{{ cancellingGoalIds.has(goalPending.goalId) ? '请求中…' : '取消' }}</button>
        </div>
      </div>

      <!-- ── 计划与待办：时间线（TodoStore 合一，todo://changed 实时；编辑模式增删改）── -->
      <div v-if="todoBoard.length > 0 || todoEditing" class="sec plan-section" :class="{ editing: todoEditing }">
        <div class="sec-head">
          <span class="sec-title">
            <span class="icon-wrap" v-html="UI_CLIPBOARD"></span>
            {{ todoState?.plan_title ?? '计划与待办' }}
          </span>
          <span class="sec-count" :class="{ hot: todoStats.run > 0 }">
            <template v-if="todoStats.run > 0">{{ todoStats.run }} 执行中 · </template>全部条目 {{ todoStats.done }}/{{ todoStats.total }} 完成
          </span>
          <div class="sec-head-actions">
            <template v-if="todoEditing">
              <button v-if="hasFinishedTodo" class="mini-btn danger" title="清理全部已完成/失败/取消条目" @click="handleClearCompleted()">清理已完结</button>
              <button v-if="todoState?.plan_title" class="mini-btn danger" title="清空整个计划" @click="handlePlanClear()">清空计划</button>
            </template>
            <button class="mini-btn" :class="{ on: todoEditing }" :title="todoEditing ? '退出编辑' : '编辑计划与待办'" @click="toggleTodoEdit()">
              {{ todoEditing ? '完成' : '编辑' }}
            </button>
          </div>
        </div>
        <!-- 堆叠状态条：完成 / 执行中 / 失败 / 待办 占比一目了然 -->
        <div
          v-if="todoStats.total > 0"
          class="stat-bar"
          :title="`完成 ${todoStats.done} · 执行中 ${todoStats.run} · 失败 ${todoStats.fail} · 待办 ${todoStats.rest}`"
        >
          <i class="sb-done" :style="{ flex: todoStats.done }"></i>
          <i class="sb-run" :style="{ flex: todoStats.run }"></i>
          <i class="sb-fail" :style="{ flex: todoStats.fail }"></i>
          <i v-if="todoStats.rest > 0" :style="{ flex: todoStats.rest }"></i>
        </div>

        <div class="tl">
          <div
            v-for="(row, i) in todoBoard"
            :key="row.item.id"
            class="tl-item"
            :class="todoStatusClass(row.item.status)"
          >
            <span class="tl-node"><span class="ring"></span></span>
            <div class="tl-line">
              <input
                v-if="editingId === row.item.id"
                class="tl-title-input"
                v-model="editingDraft"
                @keyup.enter="saveEditTodo(row.item.id)"
                @keyup.esc="editingId = null"
                @blur="saveEditTodo(row.item.id)"
              />
              <span v-else class="tl-title">{{ i + 1 }}. {{ row.item.title }}</span>
              <span v-if="row.item.exec_task_id && row.item.status === 'in_progress'" class="tl-exec-chip">
                <span class="icon-wrap" v-html="UI_LINK"></span>
                子代理执行中
              </span>
              <span v-if="todoEditing" class="tl-acts">
                <button class="tl-act" title="切换状态" aria-label="切换状态" @click="cycleTodoStatus(row.item.id, row.item.status)">
                  <span class="icon-wrap" v-html="UI_CYCLE"></span>
                </button>
                <button v-if="editingId !== row.item.id" class="tl-act" title="编辑标题" aria-label="编辑标题" @click="startEditTodo(row.item.id, row.item.title)">
                  <span class="icon-wrap" v-html="UI_PENCIL"></span>
                </button>
                <button class="tl-act del" title="删除条目" aria-label="删除条目" @click="todoRemove(row.item.id)">
                  <span class="icon-wrap" v-html="UI_X"></span>
                </button>
              </span>
            </div>
            <div v-if="row.item.output" class="tl-output" :title="row.item.output">{{ truncateText(row.item.output ?? '', 80) }}</div>
          </div>
          <!-- 编辑模式：新增行 -->
          <div v-if="todoEditing" class="todo-add">
            <input
              v-model="newTodoTitle"
              placeholder="添加待办，回车确认…"
              @keyup.enter="submitNewTodo()"
            />
            <button class="tl-act add" title="添加待办" aria-label="添加待办" @click="submitNewTodo()">
              <span class="icon-wrap" v-html="UI_PLUS"></span>
            </button>
          </div>
        </div>
      </div>

      <!-- ── 委托执行（ProcessManager 子代理；绑定 todo 的行直接显示 todo 标题，running 优先）── -->
      <div v-if="sortedDelegations.length > 0" class="sec">
        <div class="sec-head">
          <span class="sec-title">
            <span class="icon-wrap" v-html="UI_BOT"></span>
            委托执行
          </span>
          <span class="sec-count" :class="{ hot: activeCount > 0 }">
            {{ activeCount > 0 ? activeCount + ' 活跃' : sortedDelegations.length + ' 条' }}
          </span>
        </div>
        <div
          v-for="d in sortedDelegations"
          :key="d.taskId"
          class="dele-card"
          :class="d.status === 'running' ? 'running' : 'stopped'"
        >
          <div class="dele-row1">
            <span class="dele-avatar" aria-hidden="true">
              <span class="icon-wrap" v-html="agentMeta(d.adapterName).icon === 'terminal' ? UI_TERMINAL : UI_BOT"></span>
            </span>
            <span class="dele-name">{{ agentMeta(d.adapterName).label }}</span>
            <span class="dele-status" :class="deleStatusClass(d.status)">{{ statusLabel(d.status) }}</span>
            <span class="dele-timer">{{ fmtClock(d.elapsedSecs) }}</span>
          </div>
          <div class="dele-objective" :title="boundTodoTitle(d.taskId) ?? d.objective">
            <span class="icon-wrap" v-html="UI_SPARKLES"></span>
            <span>{{ boundTodoTitle(d.taskId) ?? truncateText(d.objective, 34) }}</span>
          </div>
          <div class="dele-activity">
            <template v-if="d.status === 'running'">
              <span class="prompt">❯</span>
              <span class="act-text">来自线程：{{ d.originThreadId || '未绑定' }} · {{ progressSummary(d.progress) ?? '执行中…' }}</span>
            </template>
            <template v-else>
              <span class="prompt dim">·</span>
              <span class="act-text">来自线程：{{ d.originThreadId || '未绑定' }} · {{ d.summary ? truncateText(d.summary, 44) : '已结束 · 输出已保留' }}</span>
            </template>
          </div>
          <div class="dele-actions">
            <button class="dele-act" title="打开该 Agent 的原生工作界面" @click="openNative(d.taskId)">原生界面</button>
            <button v-if="d.status === 'running'" class="dele-stop" title="停止此委托" @click="handleStopDelegation(d.taskId)">停止</button>
          </div>
        </div>
      </div>

      <!-- ── 委托任务树（前端 orchestrator 委托的 task 表，事件溯源；可折叠）── -->
      <div v-if="taskTree.length > 0" class="sec">
        <div
          class="sec-head tree-fold"
          role="button"
          tabindex="0"
          :aria-expanded="!treeCollapsed"
          title="展开/收起"
          @click="treeCollapsed = !treeCollapsed"
          @keydown.enter.prevent="treeCollapsed = !treeCollapsed"
          @keydown.space.prevent="treeCollapsed = !treeCollapsed"
        >
          <span class="sec-title">
            <span class="icon-wrap" v-html="UI_BRANCH"></span>
            委托任务树
          </span>
          <span class="sec-count">
            {{ taskTree.length }} 项
            <svg class="chev" :class="{ collapsed: treeCollapsed }" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="10" height="10">
              <path d="M8 4l8 8-8 8" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round"/>
            </svg>
          </span>
        </div>
        <div v-if="!treeCollapsed" class="tree-body">
          <template v-if="rootTasks.length > 0">
            <TaskTreeNode
              v-for="task in rootTasks"
              :key="task.id"
              :task="task"
              :all-tasks="taskTree"
              :depth="0"
              @deleted="reloadTaskTree()"
            />
          </template>
          <div v-else class="tree-empty">暂无顶级任务</div>
        </div>
      </div>

      <!-- ── 全空态：计划与待办/委托/任务树都没有 → 引导用户下达任务 ── -->
      <div
        v-if="todoBoard.length === 0 && !todoEditing && sortedDelegations.length === 0 && taskTree.length === 0"
        class="empty-state"
      >
        <div class="glyph" aria-hidden="true">
          <span class="icon-wrap" v-html="UI_SPARKLES"></span>
        </div>
        <span class="t1">暂无任务</span>
        <span class="t2">对夜璃说 <b>「帮我做……」</b>，计划与待办会出现在这里</span>
        <button class="mini-btn add-first" @click="toggleTodoEdit()">
          <span class="icon-wrap" aria-hidden="true" v-html="UI_PLUS"></span>
          手动添加待办
        </button>
      </div>

      <!-- ── Agent 可用性（只有后端 available=true 进可用区；未就绪不单列显示，2026-12-01）── -->
      <div v-if="availableAgents.length > 0" class="sec">
        <div class="sec-head">
          <span class="sec-title">
            <span class="icon-wrap" v-html="UI_WRENCH"></span>
            可用 Agent
          </span>
          <span class="sec-count">{{ availableAgentList.length }} 个</span>
        </div>
        <div class="agent-none">仅本机真实检测通过的 Agent 才可用；可用不等于已登录认证。</div>
        <div v-if="availableAgentList.length > 0" class="agents-strip">
          <span v-for="a in availableAgentList" :key="a.name" class="agent-chip" :title="a.command">
            <span class="av-dot"></span>{{ agentMeta(a.name).label }}
          </span>
        </div>
        <div v-else class="agent-none">暂无已就绪 Agent</div>
      </div>
    </div>

    <!-- ═══ Tab: 历史 ═══ -->
    <div v-else-if="activeTab === 'history'" class="content">
      <div class="history-head">
        <div class="page-eyebrow">WORKSPACE / ARCHIVE</div>
        <h1 class="history-title">历史记录</h1>
        <div class="history-sub">项目 Git 任务树 — 委托任务完成后提交本地 Git 的记录（仅本程序参与的项目）</div>
      </div>

      <!-- Git 项目任务树：项目主树 → 委托任务 → commit -->
      <template v-if="gitProjectTree.length > 0">
        <div v-for="proj in gitProjectTree" :key="proj.projectPath" class="git-proj">
          <div class="git-proj-head">
            <svg class="git-branch-icon" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="13" height="13"><path d="M7,3A3,3 0 0,1 10,6A3,3 0 0,1 7.3,9L7.3,9.1C7.7,10.6 8.6,11.7 10.1,12.2C10.7,11.5 11.6,11 12.6,11C14.3,11 15.6,12.3 15.6,14C15.6,15.7 14.3,17 12.6,17C11.6,17 10.7,16.5 10.1,15.8C7.5,15 5.7,13 5.2,10.3A3,3 0 0,1 4,7.3V6A3,3 0 0,1 7,3M20,7A3,3 0 0,0 14,7A3,3 0 0,0 17,10C17,11.9 15.9,13.6 14.3,14.5C14.5,15 14.6,15.5 14.6,16C14.6,16.3 14.6,16.6 14.5,16.9C17.6,15.9 20,13 20,9.5V7Z" fill="currentColor"/></svg>
            <span class="git-proj-name">{{ proj.projectName }}</span>
            <span class="git-proj-count">{{ proj.entries.length }} 次委托</span>
            <span class="git-proj-path" :title="proj.projectPath">{{ truncateText(proj.projectPath, 42) }}</span>
          </div>
          <div class="git-commit-list">
            <div v-for="entry in proj.entries" :key="entry.taskId + entry.commit" class="git-entry">
              <div class="git-entry-row">
                <span class="git-obj" :title="entry.objective">{{ truncateText(entry.objective, 34) }}</span>
                <span class="git-agent">{{ entry.agent }}</span>
                <span class="git-hash" :title="entry.commitMessage">{{ entry.commit.slice(0, 8) }}</span>
                <span v-if="entry.commitsCount > 1" class="git-agent">+{{ entry.commitsCount - 1 }}</span>
              </div>
              <div class="git-meta">
                <span class="msg" v-if="entry.commitMessage">{{ truncateText(entry.commitMessage, 46) }}</span>
                <span class="time">{{ formatTime(entry.finishedAt) }}</span>
              </div>
            </div>
          </div>
        </div>
      </template>
      <div v-else class="empty-state slim">
        <span class="t2">暂无 Git 提交历史 — 委托任务完成并提交本地 Git 后，会按项目生成任务树</span>
      </div>

      <!-- 委托会话记录（落盘档案：重开窗口/重启应用后仍在，含原生会话指针） -->
      <div v-if="records.length > 0" class="sec">
        <div class="sec-head">
          <span class="sec-title">
            <span class="icon-wrap" v-html="UI_BOT"></span>
            委托会话记录
          </span>
          <span class="sec-count">最近 {{ records.length }} 条（上限 100）</span>
        </div>
        <div v-for="r in records" :key="r.task_id" class="hist-card record-card">
          <span class="hist-obj" :title="r.objective">{{ truncateText(r.objective, 26) }}</span>
          <span class="hist-agent">{{ agentMeta(r.adapter_name).label }}</span>
          <span class="hist-status" :class="r.status === 'completed' ? 'ok' : r.status === 'failed' || r.status === 'timeout' ? 'bad' : 'dim'">{{ statusLabel(r.status) }}</span>
          <span class="hist-time">{{ formatTime(r.started_at) }}</span>
          <span class="record-acts">
            <button class="dele-act" @click="openNative(r.task_id)">原生界面</button>
          </span>
        </div>
      </div>

      <!-- 本窗口执行记录（仅窗口开启后到达的终态；不等于全量，落盘档案见上） -->
      <div v-if="historyList.length > 0" class="sec">
        <div class="sec-head">
          <span class="sec-title">
            <span class="icon-wrap" v-html="UI_HISTORY"></span>
            本窗口执行记录
          </span>
          <span class="sec-count">本窗口 {{ historyList.length }} 条</span>
        </div>
        <div v-for="item in historyList" :key="item.id" class="hist-card">
          <span class="hist-obj" :title="item.objective">{{ truncateText(item.objective, 30) }}</span>
          <span class="hist-agent">{{ item.adapterName }}</span>
          <span class="hist-status" :class="item.status === '已完成' ? 'ok' : item.status === '失败' || item.status === '超时' ? 'bad' : 'dim'">{{ item.status }}</span>
          <span class="hist-time">{{ formatTime(item.finishedAt) }}</span>
        </div>
      </div>

      <!-- 自我进化（Harness² 递归：harvest→INV/DOM 提案→计划探针→合成→反思→gate→stage→adopt，Rust 侧执行） -->
      <div class="sec">
        <div class="sec-head">
          <span class="sec-title">
            <span class="icon-wrap" v-html="UI_SPARKLES"></span>
            自我进化 · 待审提案
          </span>
          <span class="sec-count" :class="{ hot: evo.proposals.value.length > 0 }">{{ evo.proposals.value.length }} 待审</span>
        </div>

        <!-- 最近循环报告 -->
        <div v-if="evo.lastReport.value" class="evo-report" :class="{ err: evo.lastReport.value.error }" :title="evo.reportTooltip.value">
          <template v-if="evo.lastReport.value.error">{{ evo.lastReport.value.error }}</template>
          <template v-else>
            {{ evo.reportSummary.value }}
          </template>
        </div>

        <!-- 提案列表 -->
        <template v-if="evo.proposals.value.length > 0">
          <div v-for="p in evo.proposals.value" :key="p.id" class="evo-card">
            <div class="evo-row1">
              <span class="evo-icon">{{ p.action === 'update' ? '✎' : '✦' }}</span>
              <span class="evo-name">{{ p.name }}</span>
              <span class="evo-action-tag">{{ p.action === 'update' ? '更新现有技能' : '新技能' }}</span>
              <span class="evo-conf">{{ (p.confidence * 100).toFixed(0) }}%</span>
            </div>
            <div class="evo-desc">{{ p.description }}</div>
            <div v-if="p.rationale" class="evo-rationale" :title="p.rationale">依据：{{ truncateText(p.rationale, 64) }} · {{ p.sourceTasks.length }} 个任务</div>
            <div class="evo-conf-bar"><i :style="{ width: (p.confidence * 100).toFixed(0) + '%' }"></i></div>
            <div class="evo-acts">
              <button class="gbtn primary slim" :disabled="evo.adopting.value === p.id" @click="evo.adopt(p.id)">
                {{ evo.adopting.value === p.id ? '采纳中…' : '采纳' }}
              </button>
              <button class="gbtn ghost slim" @click="evo.discard(p.id)">放弃</button>
            </div>
          </div>
        </template>
        <div v-else class="empty-state slim">
          <span class="t2">暂无待审提案 — 积累至少 3 条证据（委托任务终结，或夜璃自己回合里的工具失败 / 被你拒绝）后运行进化循环，Harness² 合成的技能会出现在这里，采纳后才生效</span>
        </div>

        <div class="evo-footer">
          <button
            class="evo-run-btn"
            :disabled="evo.loading.value"
            :title="evo.loading.value ? '进化循环执行中（INV/DOM 提案 → 探针 → 合成 → 反思，约 8 次模型调用）' : '用 Harness² 从委托任务与自身回合的失败证据中合成技能提案'"
            @click="evo.runCycle()"
          >
            <span
              class="icon-wrap"
              :class="{ spinning: evo.loading.value }"
              v-html="evo.loading.value ? UI_CYCLE : UI_SPARKLES"
            ></span>
            <span>{{ evo.loading.value ? '进化中…' : '运行进化循环' }}</span>
          </button>
        </div>
      </div>
    </div>

    <div v-else-if="activeTab === 'live'" class="content live-tab">
      <button class="dele-act" @click="switchTab('tools')">返回工作台</button>
      <DelegationLivePanel
        :records="records"
        :live-task-id="liveTaskId"
        :events="liveEvents"
        @select="selectLiveTask"
        @open-native="openNative"
        @open-url="openLiveUrl"
        @stop="handleStopDelegation"
      />
    </div>

    <!-- ═══ Tab: 终端（PTY）═══ -->
    <div v-else-if="activeTab === 'terminal'" class="content term-tab">
      <TerminalPanel :pending-session-id="pendingTerminalId" />
    </div>

    <nav class="bottom-nav" :data-active="activeTab" aria-label="视图切换">
      <button
        class="seg-item"
        :class="{ on: activeTab === 'tools' }"
        :aria-current="activeTab === 'tools' ? 'page' : undefined"
        @click="switchTab('tools')"
      >
        <span class="icon-wrap" v-html="UI_WRENCH"></span>
        <span>工作台</span>
        <!-- 不在工作台时：运行中/待确认打点，提示「那边有事发生」 -->
        <span
          v-if="activeTab !== 'tools' && winPhase !== 'idle'"
          class="seg-dot"
          :class="winPhase"
          :title="winPhase === 'pending' ? '有拆解等待确认' : 'Agent 运行中'"
        ></span>
      </button>
      <button
        class="seg-item"
        :class="{ on: activeTab === 'history' }"
        :aria-current="activeTab === 'history' ? 'page' : undefined"
        @click="switchTab('history')"
      >
        <span class="icon-wrap" v-html="UI_HISTORY"></span>
        <span>历史</span>
        <span
          v-if="activeTab !== 'history' && evo.proposals.value.length > 0"
          class="seg-dot"
          title="有进化提案待审"
        ></span>
      </button>
      <button
        class="seg-item"
        :class="{ on: activeTab === 'terminal' }"
        :aria-current="activeTab === 'terminal' ? 'page' : undefined"
        @click="switchTab('terminal')"
      >
        <span class="icon-wrap" v-html="UI_TERMINAL"></span>
        <span>终端</span>
      </button>
    </nav>
  </div>
</template>

<style scoped>
.agent-space {
  --as-cyan: var(--status-info);
  --as-cyan-soft: color-mix(in srgb, var(--as-cyan) 9%, transparent);
  --as-cyan-line: color-mix(in srgb, var(--as-cyan) 25%, transparent);
  --as-dim: var(--text-tertiary);
  --as-card-bg: var(--surface-0);

  width: 100vw;
  height: 100vh;
  display: flex;
  flex-direction: column;
  position: relative;
  overflow: hidden;
  border-radius: var(--radius-xl);
  background: var(--surface-1);
  color: var(--text-primary);
  font-family: var(--font-family-primary);
  font-size: 12px;
  line-height: 1.6;
}

.agent-space, .agent-space :deep(*) { box-sizing: border-box; }
.icon-wrap { display: flex; width: 14px; height: 14px; flex-shrink: 0; }
.icon-wrap :deep(svg) { width: 100%; height: 100%; }

/* ═══ 顶栏 ═══ */
.top-bar {
  display: flex; justify-content: space-between; align-items: center;
  padding: 0 12px 0 16px; height: 44px; flex-shrink: 0;
  background: var(--surface-1);
  border-bottom: 1px solid var(--border-subtle);
  position: relative; z-index: 10;
}
.drag-region {
  position: absolute; inset: 0; z-index: 0;
}
.top-left { display: flex; align-items: center; gap: 8px; min-width: 0; position: relative; z-index: 1; }
.brand-badge {
  width: 24px; height: 24px; flex-shrink: 0;
  display: grid; place-items: center;
  background: var(--interactive-primary);
  border: 1px solid var(--border-default);
  border-radius: var(--radius-sm);
  color: var(--text-on-accent);
}
.brand-badge .icon-wrap { width: 12px; height: 12px; }
.top-title {
  font-family: var(--font-display);
  font-size: 12px; font-weight: 700; letter-spacing: 0.02em;
  white-space: nowrap;
}

/* 顶栏状态 chip（窗口标题旁即知 agent 状态） */
.top-status {
  display: inline-flex; align-items: center; gap: 5px;
  font-size: 11px; font-weight: 500;
  padding: 2px 7px;
  border-radius: var(--radius-full);
  font-variant-numeric: tabular-nums;
  transition: all 0.3s;
  white-space: nowrap;
}
.top-status .dot {
  width: 5px; height: 5px; border-radius: 50%;
  background: currentColor;
}
.is-busy .top-status {
  color: var(--yeli-text-accent);
  background: color-mix(in srgb, var(--yeli-accent) 14%, transparent);
}
.is-busy .top-status .dot { animation: dot-pulse 1.2s ease-in-out infinite; }
.is-idle .top-status {
  color: var(--as-dim);
  background: var(--interactive-hover);
}
.is-pending .top-status {
  color: var(--status-warning);
  background: color-mix(in srgb, var(--status-warning) 12%, transparent);
}
.is-pending .top-status .dot { animation: dot-pulse 1.6s ease-in-out infinite; }
@keyframes dot-pulse {
  0%, 100% { box-shadow: 0 0 0 0 color-mix(in srgb, var(--yeli-accent) 50%, transparent); }
  50% { box-shadow: 0 0 0 4px transparent; }
}

.win-btns { position: relative; z-index: 1; }
/* 窗口控制按钮样式统一在 WindowControls 组件（主界面同款去边框） */

.content {
  flex: 1; min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
  padding: 16px;
  display: flex;
  flex-direction: column;
  gap: 20px;
  overscroll-behavior: contain;
}
.content > * { flex-shrink: 0; min-width: 0; }
.content::-webkit-scrollbar { width: 4px; }
.content::-webkit-scrollbar-thumb { background: color-mix(in srgb, var(--text-primary) 12%, transparent); border-radius: 2px; }
.content::-webkit-scrollbar-track { background: transparent; }

.gbtn.danger:disabled { opacity: 0.6; cursor: not-allowed; }

/* ═══ NOW 卡（常驻 · 显式不静默核心）═══ */
.now-card {
  position: relative;
  flex-shrink: 0;
  background: var(--as-card-bg);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-xl);
  padding: 20px;
  overflow: hidden;
  box-shadow: var(--shadow-sm);
  transition: border-color var(--duration-normal);
}
.is-busy .now-card {
  border-color: var(--as-cyan-line);
}
.is-busy .now-card::before {
  content: '';
  position: absolute; top: 0; left: 0; right: 0; height: 2px;
  background: linear-gradient(90deg,
    transparent 0%, var(--yeli-accent) 30%, var(--as-cyan) 50%, var(--yeli-accent) 70%, transparent 100%);
  background-size: 200% 100%;
  animation: flow 2.4s linear infinite;
  opacity: 0.9;
}
@keyframes flow {
  0% { background-position: 100% 0; }
  100% { background-position: -100% 0; }
}
.is-pending .now-card {
  border-color: color-mix(in srgb, var(--status-warning) 32%, transparent);
}

.now-head {
  display: flex; align-items: center; gap: 8px;
  margin-bottom: 20px;
}
.now-label {
  display: inline-flex; align-items: center; gap: 6px;
  font-family: var(--font-mono);
  font-size: 10px; font-weight: 500; letter-spacing: 0.12em;
  color: var(--yeli-text-accent);
}
.is-busy .now-label { color: var(--as-cyan); }
.is-idle .now-label { color: var(--as-dim); }
.is-pending .now-label { color: var(--status-warning); }

.state-chip {
  margin-left: auto;
  display: inline-flex; align-items: center; gap: 5px;
  font-size: 11px; font-weight: 600;
  padding: 3px 9px;
  border-radius: var(--radius-full);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.state-chip::before {
  content: '';
  width: 5px; height: 5px; border-radius: 50%;
  background: currentColor;
}
.state-chip.thinking { color: var(--yeli-text-accent); background: color-mix(in srgb, var(--yeli-accent) 13%, transparent); }
.state-chip.tooling {
  color: var(--as-cyan); background: var(--as-cyan-soft);
}
.state-chip.idle { color: var(--as-dim); background: var(--interactive-hover); }
.state-chip.confirm {
  color: var(--status-warning);
  background: color-mix(in srgb, var(--status-warning) 12%, transparent);
}

.now-goal {
  font-family: var(--font-display);
  font-size: 18px; font-weight: 600;
  line-height: 1.5;
  color: var(--text-primary);
  overflow-wrap: anywhere;
  margin-bottom: 8px;
}
.now-goal .frac {
  color: var(--yeli-text-accent);
  font-variant-numeric: tabular-nums;
  font-weight: 700;
}
.now-step {
  font: var(--text-body-sm);
  color: var(--text-secondary);
  overflow-wrap: anywhere;
  margin-bottom: 16px;
}

/* 分段步骤 pips：每步一格，显式标记各步状态 */
.pips {
  display: flex; gap: 3px;
  margin-bottom: 9px;
}
.pip {
  flex: 1; height: 5px;
  border-radius: 2.5px;
  background: color-mix(in srgb, var(--text-primary) 8%, transparent);
  position: relative;
  overflow: hidden;
}
.pip.done { background: var(--yeli-accent); opacity: 0.85; }
.pip.current {
  background: color-mix(in srgb, var(--yeli-accent) 25%, transparent);
}
.pip.current::after {
  content: '';
  position: absolute; inset: 0;
  background: linear-gradient(90deg, transparent, color-mix(in srgb, var(--yeli-accent) 90%, transparent), transparent);
  background-size: 200% 100%;
  animation: pip-slide 1.4s ease-in-out infinite;
}
@keyframes pip-slide {
  0% { background-position: 100% 0; }
  100% { background-position: -100% 0; }
}

/* 当前动作行：mono + 光标闪烁 */
.now-tool {
  display: flex; align-items: center; gap: 6px;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-secondary);
  background: var(--surface-1);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-sm);
  padding: 8px 10px;
  white-space: nowrap; overflow: hidden;
}
.now-tool .prompt { color: var(--as-cyan); flex-shrink: 0; }
.now-tool .tname { color: var(--yeli-text-accent); font-weight: 600; flex-shrink: 0; }
.now-tool .targs { overflow: hidden; text-overflow: ellipsis; opacity: 0.75; }
.now-tool .caret {
  width: 6px; height: 12px; flex-shrink: 0;
  background: var(--yeli-accent);
  animation: caret-blink 1s steps(1) infinite;
}
@keyframes caret-blink { 50% { opacity: 0; } }

.now-idle-block { display: flex; align-items: center; gap: 16px; }
.now-idle-copy { flex: 1; min-width: 0; }
.now-busy-block { display: flex; flex-direction: column; }
.now-idle-title { margin: 0 0 8px; font: var(--text-headline-md); letter-spacing: -0.04em; }
.now-idle-line { margin: 0; font-size: 12px; color: var(--text-secondary); line-height: 1.8; }
.now-idle-line b { color: var(--text-primary); font-weight: 500; }
.standby-mark {
  position: relative; display: grid; place-items: center; flex-shrink: 0;
  width: 64px; height: 64px; border: 1px solid var(--border-default);
  border-radius: 50%; color: var(--text-tertiary);
}
.standby-mark::before {
  content: ''; position: absolute; inset: 8px;
  border: 1px dashed var(--border-strong); border-radius: inherit;
}
.standby-mark .icon-wrap { width: 24px; height: 24px; }
.workspace-stats {
  display: grid; grid-template-columns: repeat(3, minmax(0, 1fr));
  margin: 20px 0 0; padding-top: 16px; border-top: 1px solid var(--border-default);
}
.workspace-stats > div { padding-left: 16px; border-left: 1px solid var(--border-default); }
.workspace-stats > div:first-child { padding-left: 0; border-left: 0; }
.workspace-stats dt { color: var(--text-tertiary); font-size: 11px; }
.workspace-stats dd { margin: 4px 0 0; font: 500 20px/1.3 var(--font-mono); }
.workspace-stats dd span { color: var(--text-tertiary); font-size: 12px; }

/* ═══ 目标卡 ═══ */
.goal-card {
  flex-shrink: 0;
  background: var(--as-card-bg);
  border: 1px solid var(--border-default);
  border-radius: var(--radius-lg);
  padding: 16px;
}
.goal-row {
  display: flex; align-items: center; gap: 8px;
}
.goal-icon { color: var(--yeli-text-accent); flex-shrink: 0; }
.goal-name {
  font-size: 13px; font-weight: 600;
  color: var(--text-secondary);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  flex: 1; min-width: 0;
}
.goal-chip {
  font-size: 10px; font-weight: 700;
  padding: 2px 8px; border-radius: var(--radius-full);
  flex-shrink: 0;
}
.goal-chip.running { color: var(--yeli-text-accent); background: color-mix(in srgb, var(--yeli-accent) 13%, transparent); }
.goal-chip.paused  { color: var(--status-warning); background: color-mix(in srgb, var(--status-warning) 12%, transparent); }

.goal-pause-note {
  display: flex; align-items: center; gap: 6px;
  margin-top: 7px;
  font-size: 10.5px;
  color: var(--status-warning);
}
.goal-pause-note .tag {
  flex-shrink: 0;
  font-weight: 700;
  background: color-mix(in srgb, var(--status-warning) 12%, transparent);
  border-radius: 4px;
  padding: 1px 6px;
}
.goal-pause-note .msg { opacity: 0.8; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

.goal-actions {
  display: flex; gap: 6px;
  margin-top: 8px;
}
.gbtn {
  flex: 1;
  font-family: var(--font-family-primary);
  font-size: 12px; font-weight: 600;
  min-height: 32px;
  padding: 6px 10px;
  border-radius: var(--radius-sm);
  border: 1px solid transparent;
  cursor: pointer;
  transition: all 0.15s;
}
.gbtn.primary {
  background: var(--yeli-accent); color: var(--text-on-accent);
}
.gbtn.primary:hover { filter: brightness(1.12); box-shadow: 0 2px 12px var(--yeli-accent-glow); }
.gbtn.primary:disabled { opacity: 0.45; cursor: not-allowed; box-shadow: none; }
.gbtn.ghost {
  background: var(--interactive-hover);
  color: var(--text-secondary);
  border-color: var(--border-subtle);
}
.gbtn.ghost:hover { background: color-mix(in srgb, var(--text-primary) 9%, transparent); color: var(--text-primary); }
.gbtn.ghost:disabled { opacity: 0.45; cursor: not-allowed; }
.gbtn.danger {
  background: color-mix(in srgb, var(--clr-error) 14%, transparent);
  color: var(--clr-error);
  border-color: color-mix(in srgb, var(--clr-error) 25%, transparent);
  flex: 0 0 64px;
}
.gbtn.danger:hover { background: color-mix(in srgb, var(--clr-error) 25%, transparent); }
.gbtn.slim { flex: 0 0 64px; padding: 4px 0; font-size: 10.5px; }

/* ═══ 拆解待确认卡 ═══ */
.pending-card {
  flex-shrink: 0;
  background: var(--as-card-bg);
  border: 1px solid color-mix(in srgb, var(--status-warning) 30%, transparent);
  border-radius: var(--radius-xl);
  padding: 16px;
}
.pending-head {
  display: flex; align-items: center; gap: 6px; margin-bottom: 7px;
}
.pending-title {
  display: inline-flex; align-items: center; gap: 6px;
  font-size: 12px; font-weight: 600; letter-spacing: 0.02em;
  color: var(--status-warning);
}
.pending-count {
  margin-left: auto;
  font-size: 10px; font-weight: 600;
  color: var(--as-dim);
  font-variant-numeric: tabular-nums;
}
.pending-goal {
  font-size: 13px; font-weight: 600;
  color: var(--text-primary);
  margin-bottom: 8px;
  line-height: 1.5;
}
.pending-steps { display: flex; flex-direction: column; gap: 4px; margin-bottom: 9px; }
.pending-step {
  display: flex; align-items: center; gap: 7px;
}
.pending-idx {
  width: 24px; height: 24px; flex-shrink: 0;
  display: grid; place-items: center;
  font-size: 9.5px; font-weight: 700;
  font-variant-numeric: tabular-nums;
  color: var(--status-warning);
  background: color-mix(in srgb, var(--status-warning) 12%, transparent);
  border-radius: 5px;
}
.pending-input {
  flex: 1; min-width: 0; min-height: 32px;
  font-family: var(--font-family-primary);
  font-size: 12px;
  color: var(--text-primary);
  background: var(--surface-1);
  border: 1px solid var(--border-subtle);
  border-radius: 6px;
  padding: 4px 8px;
  outline: none;
  transition: border-color 0.15s, box-shadow 0.15s;
}
.pending-input:focus {
  border-color: color-mix(in srgb, var(--status-warning) 45%, transparent);
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--status-warning) 10%, transparent);
}
.pending-del {
  width: 28px; height: 28px; flex-shrink: 0;
  display: grid; place-items: center;
  background: transparent; border: none; border-radius: 5px;
  color: var(--text-tertiary);
  cursor: pointer;
  font-size: 11px;
  transition: all 0.15s;
}
.pending-del:hover { color: var(--clr-error); background: color-mix(in srgb, var(--clr-error) 14%, transparent); }

/* ═══ 通用 section ═══ */
.sec {
  flex-shrink: 0;
  display: flex; flex-direction: column; gap: 8px;
}
.sec-head {
  display: flex; align-items: center; gap: 8px; flex-wrap: wrap;
  padding: 0 2px 4px;
}
.plan-section { padding: 16px; border: 1px solid var(--border-default); border-radius: var(--radius-xl); background: var(--as-card-bg); }
.plan-section .sec-head { display: grid; grid-template-columns: minmax(0, 1fr) auto; }
.plan-section .sec-count { grid-row: 2; grid-column: 1 / -1; margin-left: 0; font-weight: 400; }
.plan-section .sec-head-actions { grid-column: 2; grid-row: 1; }
.plan-section.editing .sec-head-actions { grid-row: 3; grid-column: 1 / -1; margin-left: 0; flex-wrap: wrap; }
.sec-title {
  display: inline-flex; align-items: center; gap: 6px;
  font-size: 13px; font-weight: 600; letter-spacing: 0.02em;
  color: var(--text-primary);
  min-width: 0;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.sec-count {
  margin-left: auto;
  font-size: 11px; font-weight: 500;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}
.sec-count.hot { color: var(--yeli-text-accent); }

/* 堆叠状态条：完成 / 执行中 / 失败 占比 */
.stat-bar {
  display: flex; height: 3px; border-radius: 2px; overflow: hidden;
  background: color-mix(in srgb, var(--text-primary) 7%, transparent);
  margin: 1px 2px 9px;
}
.stat-bar i { display: block; height: 100%; }
.stat-bar .sb-done { background: var(--yeli-accent); }
.stat-bar .sb-run   { background: var(--as-cyan); }
.stat-bar .sb-fail  { background: var(--clr-error); }

.sec-head-actions { display: flex; gap: 4px; margin-left: 6px; flex-shrink: 0; }
/* 行内图标按钮（tl-act / pending-del）：SVG 光学尺寸 */
.tl-act .icon-wrap, .pending-del .icon-wrap { width: 11px; height: 11px; }
.mini-btn {
  font-family: var(--font-family-primary);
  font-size: 11px; font-weight: 500;
  color: var(--text-secondary);
  background: var(--interactive-hover);
  border: 1px solid var(--border-default);
  border-radius: var(--radius-sm);
  min-height: 28px;
  padding: 4px 10px;
  cursor: pointer;
  transition: all 0.15s;
  white-space: nowrap;
}
.mini-btn:hover { color: var(--text-primary); background: color-mix(in srgb, var(--text-primary) 9%, transparent); }
.mini-btn.on { color: var(--text-on-accent); background: var(--yeli-accent); border-color: transparent; }
.mini-btn.danger:hover { color: var(--clr-error); background: color-mix(in srgb, var(--clr-error) 14%, transparent); border-color: color-mix(in srgb, var(--clr-error) 25%, transparent); }
.mini-btn.add-first { display: inline-flex; align-items: center; gap: 6px; margin-top: 8px; min-height: 32px; }

/* ═══ 计划与待办：时间线 ═══ */
.tl { position: relative; padding-left: 5px; }
.tl-item {
  position: relative;
  display: flex; flex-direction: column;
  padding: 8px 8px 8px 24px;
  border-radius: var(--radius-sm);
  transition: background 0.15s;
}
.tl-item:hover { background: color-mix(in srgb, var(--text-primary) 3.5%, transparent); }

/* 时间线连接竖线 */
.tl-item::before {
  content: '';
  position: absolute;
  left: 5px; top: 0; bottom: 0;
  width: 1.5px;
  background: color-mix(in srgb, var(--text-primary) 7%, transparent);
}
.tl-item:first-child::before { top: 14px; }
.tl-item:last-child::before { bottom: auto; height: 14px; }

/* 状态节点 */
.tl-node {
  position: absolute;
  left: 0; top: 14px;
  width: 11px; height: 11px;
  display: grid; place-items: center;
  border-radius: 50%;
}
.tl-node .ring {
  width: 8px; height: 8px;
  border-radius: 50%;
  box-sizing: border-box;
  position: relative;
  border: 1.5px solid color-mix(in srgb, var(--text-primary) 28%, transparent);
}
.tl-item.done .ring {
  background: color-mix(in srgb, var(--status-success) 18%, transparent);
  border: 1.5px solid var(--status-success);
}
.tl-item.done .ring::after {
  content: '';
  position: absolute; inset: 1.5px;
  background: var(--status-success);
  clip-path: polygon(18% 52%, 12% 60%, 42% 84%, 88% 28%, 80% 20%, 42% 66%);
}
.tl-item.failed .ring {
  background: color-mix(in srgb, var(--clr-error) 20%, transparent);
  border: 1.5px solid var(--clr-error);
}
.tl-item.failed .ring::after {
  content: '';
  position: absolute; inset: 2px;
  background: var(--clr-error);
  clip-path: polygon(20% 0, 50% 30%, 80% 0, 100% 20%, 70% 50%, 100% 80%, 80% 100%, 50% 70%, 20% 100%, 0 80%, 30% 50%, 0 20%);
}
.tl-item.cancelled .ring { border: 1.5px solid color-mix(in srgb, var(--text-primary) 20%, transparent); }
.tl-item.running .tl-node { top: 14px; }
.tl-item.running .ring {
  width: 10px; height: 10px;
  border: 2px solid color-mix(in srgb, var(--yeli-accent) 30%, transparent);
  border-top-color: var(--yeli-accent);
  border-radius: 50%;
  animation: node-spin 0.9s linear infinite;
}
@keyframes node-spin { to { transform: rotate(360deg); } }

.tl-line {
  display: flex; align-items: center; gap: 6px;
  min-height: 20px;
}
.tl-title {
  font-size: 13px; font-weight: 500;
  color: var(--text-primary);
  overflow-wrap: anywhere;
  flex: 1; min-width: 0;
}
.tl-item.done .tl-title { color: var(--text-tertiary); }
.tl-item.cancelled .tl-title {
  color: var(--text-tertiary);
  text-decoration: line-through;
  text-decoration-color: color-mix(in srgb, var(--text-primary) 30%, transparent);
}
/* 执行中：标题加重 + accent */
.tl-item.running .tl-title { font-weight: 700; color: var(--yeli-text-accent); }
.tl-item.failed .tl-title { color: var(--clr-error); }

/* 标题行内编辑输入框 */
.tl-title-input {
  flex: 1; min-width: 0;
  font-family: var(--font-family-primary);
  font-size: 11.5px;
  color: var(--text-primary);
  background: var(--surface-1);
  border: 1px solid color-mix(in srgb, var(--yeli-accent) 45%, transparent);
  border-radius: 6px;
  padding: 3px 8px;
  outline: none;
}

/* 绑定子代理 chip */
.tl-exec-chip {
  display: inline-flex; align-items: center; gap: 3.5px;
  flex-shrink: 0;
  font-size: 9px; font-weight: 700;
  color: var(--as-cyan);
  background: var(--as-cyan-soft);
  border: 1px solid var(--as-cyan-line);
  border-radius: var(--radius-full);
  padding: 1px 7px;
  white-space: nowrap;
}
.tl-exec-chip .icon-wrap { width: 9px; height: 9px; }

/* 输出预览行 */
.tl-output {
  font-size: 10px;
  color: var(--text-tertiary);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  padding-left: 2px;
  margin-top: 1px;
}
.tl-output::before { content: '↳ '; opacity: 0.6; }

.tl-item.running { background: var(--interactive-hover); }

/* 编辑模式操作 */
.tl-acts {
  display: none;
  gap: 2px; flex-shrink: 0;
}
.sec.editing .tl-acts { display: flex; }
.tl-act {
  width: 28px; height: 28px;
  display: grid; place-items: center;
  background: transparent; border: none; border-radius: 5px;
  color: var(--text-tertiary);
  cursor: pointer;
  font-size: 11px;
  transition: all 0.15s;
}
.tl-act:hover { color: var(--text-primary); background: color-mix(in srgb, var(--text-primary) 8%, transparent); }
.tl-act.del:hover { color: var(--clr-error); background: color-mix(in srgb, var(--clr-error) 14%, transparent); }
.tl-act.add { color: var(--yeli-text-accent); }

.todo-add {
  display: none;
  align-items: center; gap: 4px;
  margin-top: 4px; padding-left: 18px;
}
.sec.editing .todo-add { display: flex; }
.todo-add input {
  flex: 1; min-width: 0;
  font-family: var(--font-family-primary);
  font-size: 11px;
  color: var(--text-primary);
  background: var(--surface-1);
  border: 1px dashed color-mix(in srgb, var(--text-primary) 16%, transparent);
  border-radius: 7px;
  padding: 5px 9px;
  outline: none;
}
.todo-add input:focus { border-color: color-mix(in srgb, var(--yeli-accent) 50%, transparent); border-style: solid; }
.todo-add input::placeholder { color: var(--text-tertiary); }

/* ═══ 委托执行卡 ═══ */
.dele-card {
  position: relative;
  background: var(--as-card-bg);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  padding: 16px;
  overflow: hidden;
  transition: border-color 0.3s;
}
.dele-card.running {
  border-color: var(--as-cyan-line);
}
.dele-card.running::after {
  content: '';
  position: absolute;
  left: 0; right: 0; bottom: 0; height: 2px;
  background: linear-gradient(90deg, transparent, var(--as-cyan), transparent);
  background-size: 50% 100%;
  animation: dele-stream 1.8s linear infinite;
  opacity: 0.7;
}
@keyframes dele-stream {
  0% { background-position: 200% 0; }
  100% { background-position: -200% 0; }
}

.dele-row1 {
  display: flex; align-items: center; gap: 7px;
  margin-bottom: 5px;
}
.dele-avatar {
  width: 32px; height: 32px; flex-shrink: 0;
  display: grid; place-items: center;
  border-radius: 7px;
  font-size: 10px; font-weight: 700;
  border: 1px solid var(--border-subtle);
}
.dele-card.running .dele-avatar {
  color: var(--as-cyan);
  background: var(--as-cyan-soft);
  border-color: var(--as-cyan-line);
}
.dele-card.stopped .dele-avatar {
  color: var(--text-tertiary);
  background: var(--interactive-hover);
}
.dele-name {
  font-size: 13px; font-weight: 600;
  color: var(--text-primary);
  min-width: 0; overflow-wrap: anywhere;
}
.dele-status {
  margin-left: auto;
  display: inline-flex; align-items: center; gap: 4px;
  font-size: 9.5px; font-weight: 700;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.dele-status::before {
  content: '';
  width: 5px; height: 5px; border-radius: 50%;
  background: currentColor;
}
.dele-status.st-run { color: var(--as-cyan); }
.dele-status.st-run::before { animation: dot-pulse 1.2s ease-in-out infinite; }
.dele-status.st-done { color: var(--status-success); }
.dele-status.st-fail { color: var(--clr-error); }
.dele-status.st-dim { color: var(--text-tertiary); }

.dele-timer {
  font-family: var(--font-mono);
  font-size: 10px; font-weight: 500;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}

.dele-objective {
  display: flex; align-items: center; gap: 5px;
  font-size: 11px; font-weight: 600;
  color: var(--text-primary);
  white-space: nowrap; overflow: hidden;
  margin-bottom: 5px;
}
.dele-objective .icon-wrap { color: var(--yeli-text-accent); flex-shrink: 0; width: 10px; height: 10px; }
.dele-objective > span:last-child { overflow: hidden; text-overflow: ellipsis; }

.dele-activity {
  display: flex; align-items: center; gap: 6px;
  font-family: var(--font-mono);
  font-size: 10px;
  color: var(--text-secondary);
  white-space: nowrap; overflow: hidden;
  padding: 6px 0 0;
}
.dele-activity .prompt { color: var(--as-cyan); flex-shrink: 0; }
.dele-activity .prompt.dim { color: var(--text-tertiary); }
.dele-activity .act-text { overflow: hidden; text-overflow: ellipsis; }
.dele-card.stopped .dele-activity { color: var(--text-tertiary); }

.dele-stop {
  position: absolute;
  right: 10px; bottom: 9px;
  font-family: var(--font-family-primary);
  font-size: 9.5px; font-weight: 700;
  color: var(--clr-error);
  background: color-mix(in srgb, var(--clr-error) 12%, transparent);
  border: 1px solid color-mix(in srgb, var(--clr-error) 22%, transparent);
  border-radius: 6px;
  padding: 2.5px 10px;
  cursor: pointer;
  transition: all 0.15s;
}
.dele-stop:hover { background: color-mix(in srgb, var(--clr-error) 24%, transparent); }

/* 委托卡操作组：观察（实时记录）/ 原生界面 / 停止 */
.dele-actions { display: flex; justify-content: flex-end; gap: 8px; margin-top: 12px; padding-top: 10px; border-top: 1px solid var(--border-subtle); }
.dele-actions .dele-stop { position: static; }
.dele-actions :is(.dele-stop, .dele-act), .record-acts .dele-act { min-height: 28px; font-size: 11px; padding: 4px 10px; }
.dele-act {
  font-family: var(--font-family-primary);
  font-size: 9.5px; font-weight: 700;
  color: var(--text-primary);
  background: color-mix(in srgb, var(--text-primary) 8%, transparent);
  border: 1px solid color-mix(in srgb, var(--text-primary) 16%, transparent);
  border-radius: 6px;
  padding: 2.5px 8px;
  cursor: pointer;
}
.dele-act:hover { background: color-mix(in srgb, var(--as-cyan) 18%, transparent); }
.record-acts { display: flex; gap: 4px; }
.live-tab { display: flex; flex-direction: column; min-height: 0; }

/* ═══ 委托任务树（折叠）═══ */
.tree-fold {
  cursor: pointer;
  user-select: none;
}
.chev {
  width: 10px; height: 10px;
  transition: transform 0.25s var(--ease-spring);
}
.chev.collapsed { transform: rotate(-90deg); }
.tree-body {
  display: flex; flex-direction: column; gap: 2px;
  padding-left: 4px;
}
.tree-empty {
  font-size: 10.5px;
  color: var(--text-tertiary);
  padding: 4px 6px;
}

/* ═══ 可用 Agent 条 ═══ */
.agents-strip {
  display: flex; align-items: center; gap: 6px;
  flex-wrap: wrap;
  padding-top: 2px;
}
.agent-chip {
  display: inline-flex; align-items: center; gap: 5px;
  font-family: var(--font-mono);
  font-size: 11px;
  color: var(--text-secondary);
  background: var(--as-card-bg);
  border: 1px solid var(--border-subtle);
  border-radius: 7px;
  padding: 3px 8px;
  white-space: nowrap;
}
.agent-chip .av-dot {
  width: 5px; height: 5px; border-radius: 50%;
  background: var(--status-success);
}
.agent-none { font-size: 11px; color: var(--text-tertiary); line-height: 1.7; }

/* ═══ 空态 ═══ */
.empty-state {
  display: flex; flex-direction: column; align-items: center; gap: 8px;
  padding: 28px 20px;
  border: 1px dashed var(--border-strong);
  border-radius: var(--radius-xl);
  text-align: center;
}
.empty-state.slim { padding: 20px 16px; }
.empty-state .glyph {
  width: 44px; height: 44px;
  display: grid; place-items: center;
  border-radius: 14px;
  color: var(--yeli-text-accent);
  background: var(--yeli-accent-soft);
  border: 1px solid color-mix(in srgb, var(--yeli-accent) 22%, transparent);
  margin-bottom: 4px;
}
.empty-state .glyph .icon-wrap { width: 20px; height: 20px; }
.empty-state .t1 {
  font-size: 13px; font-weight: 700;
  font-family: var(--font-display);
}
.empty-state .t2 {
  font-size: 11px;
  color: var(--text-tertiary);
  line-height: 1.7;
}
.empty-state .t2 b { color: var(--yeli-text-accent); font-weight: 600; }

/* ═══ 历史 Tab ═══ */
.history-head { padding: 4px 2px 0; flex-shrink: 0; }
.page-eyebrow { font: 500 10px/1.6 var(--font-mono); letter-spacing: 0.12em; color: var(--text-tertiary); margin-bottom: 8px; }
.history-title { font: var(--text-headline-md); margin: 0 0 8px; letter-spacing: -0.03em; }
.history-sub {
  font-size: 10.5px;
  color: var(--text-tertiary);
  line-height: 1.6;
}

.git-proj {
  background: var(--as-card-bg);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  padding: 10px 12px;
}
.git-proj-head {
  display: flex; align-items: center; gap: 8px; flex-wrap: wrap;
  margin-bottom: 12px;
}
.git-proj-name { min-width: 0; overflow-wrap: anywhere; }
.git-branch-icon { color: var(--yeli-text-accent); flex-shrink: 0; }
.git-proj-name { font-size: 12px; font-weight: 700; }
.git-proj-count {
  font-size: 9.5px; font-weight: 700;
  color: var(--yeli-text-accent);
  background: var(--yeli-accent-soft);
  border-radius: var(--radius-full);
  padding: 1px 7px;
  white-space: nowrap;
}
.git-proj-path {
  flex-basis: 100%;
  font-family: var(--font-mono);
  font-size: 9px;
  color: var(--text-tertiary);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}

.git-commit-list { display: flex; flex-direction: column; }
.git-entry {
  position: relative;
  padding: 4px 0 8px 16px;
}
.git-entry::before {
  content: '';
  position: absolute;
  left: 3px; top: 0; bottom: 0;
  width: 1.5px;
  background: color-mix(in srgb, var(--text-primary) 7%, transparent);
}
.git-entry:first-child::before { top: 9px; }
.git-entry:last-child::before { height: 9px; bottom: auto; }
.git-entry::after {
  content: '';
  position: absolute;
  left: 0; top: 6px;
  width: 7px; height: 7px;
  border-radius: 50%;
  background: var(--clr-surface-container);
  border: 2px solid var(--yeli-accent);
  box-sizing: border-box;
}
.git-entry-row {
  display: flex; align-items: center; gap: 6px;
}
.git-obj {
  font-size: 11px; font-weight: 600;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  flex: 1; min-width: 0;
}
.git-agent {
  font-size: 9px; font-weight: 700;
  color: var(--text-secondary);
  background: var(--interactive-hover);
  border-radius: 4px;
  padding: 1px 5px;
  flex-shrink: 0;
}
.git-hash {
  font-family: var(--font-mono);
  font-size: 9.5px;
  color: var(--as-cyan);
  background: var(--as-cyan-soft);
  border-radius: 4px;
  padding: 1px 5px;
  flex-shrink: 0;
}
.git-meta {
  display: flex; align-items: center; gap: 8px;
  margin-top: 2.5px;
  font-size: 9.5px;
  color: var(--text-tertiary);
}
.git-meta .msg { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.git-meta .time { margin-left: auto; flex-shrink: 0; font-variant-numeric: tabular-nums; }

/* 执行记录行 */
.hist-card {
  display: grid; grid-template-columns: minmax(0, 1fr) auto auto;
  align-items: center; gap: 8px;
  padding: 12px;
  border-radius: var(--radius-lg);
  background: var(--as-card-bg);
  border: 1px solid var(--border-subtle);
  font-size: 12px;
}
.hist-card .hist-obj { grid-column: 1 / -1; }
.hist-card .hist-time { grid-column: 1; grid-row: 3; }
.hist-card .hist-agent { grid-column: 1; grid-row: 2; justify-self: start; }
.hist-card .hist-status { grid-column: 3; grid-row: 2; }
.hist-card .record-acts { grid-column: 2 / -1; grid-row: 3; justify-content: flex-end; }
.hist-obj {
  flex: 1; min-width: 0;
  font-weight: 600;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.hist-agent {
  font-size: 9px; font-weight: 700;
  color: var(--text-secondary);
  background: var(--interactive-hover);
  border-radius: 4px;
  padding: 1px 5px;
  flex-shrink: 0;
}
.hist-status { font-size: 9.5px; font-weight: 700; flex-shrink: 0; }
.hist-status.ok { color: var(--status-success); }
.hist-status.bad { color: var(--clr-error); }
.hist-status.dim { color: var(--text-tertiary); }
.hist-time {
  font-size: 9.5px;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
  flex-shrink: 0;
}

/* ═══ 自我进化提案 ═══ */
.evo-report {
  font-size: 10px;
  color: var(--text-tertiary);
  background: var(--as-card-bg);
  border: 1px solid var(--border-subtle);
  border-radius: 8px;
  padding: 5px 9px;
  margin-bottom: 6px;
  line-height: 1.6;
}
.evo-report.err {
  color: var(--clr-error);
  border-color: color-mix(in srgb, var(--clr-error) 25%, transparent);
}

.evo-card {
  background: var(--as-card-bg);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  padding: 10px 12px;
  margin-bottom: 6px;
}
.evo-row1 {
  display: flex; align-items: center; gap: 6px; margin-bottom: 4px;
}
.evo-icon {
  width: 18px; height: 18px;
  display: grid; place-items: center;
  border-radius: 6px;
  color: var(--yeli-text-accent);
  background: var(--yeli-accent-soft);
  font-size: 10px;
  flex-shrink: 0;
}
.evo-name {
  font-family: var(--font-mono);
  font-size: 11px; font-weight: 600;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.evo-action-tag {
  font-size: 9px; font-weight: 700;
  color: var(--text-tertiary);
  background: var(--interactive-hover);
  border-radius: 4px; padding: 1px 6px;
  flex-shrink: 0;
}
.evo-conf {
  margin-left: auto;
  font-size: 9.5px; font-weight: 700;
  color: var(--yeli-text-accent);
  font-variant-numeric: tabular-nums;
  flex-shrink: 0;
}
.evo-desc {
  font-size: 10.5px;
  color: var(--text-secondary);
  line-height: 1.6;
  margin-bottom: 4px;
}
.evo-rationale {
  font-size: 9.5px;
  color: var(--text-tertiary);
  margin-bottom: 4px;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.evo-conf-bar {
  height: 3px;
  border-radius: 2px;
  background: color-mix(in srgb, var(--text-primary) 7%, transparent);
  overflow: hidden;
  margin-bottom: 8px;
}
.evo-conf-bar i {
  display: block; height: 100%;
  background: linear-gradient(90deg, var(--yeli-accent), var(--as-cyan));
  border-radius: 2px;
}
.evo-acts { display: flex; gap: 6px; justify-content: flex-end; }
.evo-footer { margin-top: 2px; }

.evo-run-btn {
  position: relative;
  display: flex; align-items: center; justify-content: center; gap: 7px;
  width: 100%;
  font-family: var(--font-family-primary);
  font-size: 11.5px; font-weight: 700;
  letter-spacing: 0.02em;
  line-height: 1;
  color: var(--text-on-accent);
  background: var(--interactive-primary);
  border: 1px solid color-mix(in srgb, var(--yeli-accent) 32%, transparent);
  border-radius: 10px;
  padding: 8.5px 0;
  cursor: pointer;
  overflow: hidden;
  box-shadow: 0 2px 10px color-mix(in srgb, var(--yeli-accent) 16%, transparent);
  transition: filter 0.15s, box-shadow 0.15s, transform 0.1s, opacity 0.2s;
}
.evo-run-btn .icon-wrap { width: 13px; height: 13px; flex-shrink: 0; }
.evo-run-btn:hover:not(:disabled) {
  filter: brightness(1.1);
  box-shadow: 0 3px 14px color-mix(in srgb, var(--yeli-accent) 24%, transparent);
}
.evo-run-btn:active:not(:disabled) { transform: translateY(1px); }
.evo-run-btn:disabled { cursor: wait; opacity: 0.8; }
/* loading：图标旋转 + 顶部流光条（与 NOW 卡/委托卡「运行中」流光同一显式语义） */
.evo-run-btn .icon-wrap.spinning { animation: icon-spin 1s linear infinite; }
@keyframes icon-spin { to { transform: rotate(360deg); } }
.evo-run-btn:disabled::after {
  content: '';
  position: absolute; top: 0; left: 0; right: 0; height: 2px;
  background: linear-gradient(90deg,
    transparent 0%, var(--text-on-accent) 45%, var(--as-cyan) 55%, transparent 100%);
  background-size: 200% 100%;
  animation: evo-run-flow 1.8s linear infinite;
  opacity: 0.85;
}
@keyframes evo-run-flow {
  0% { background-position: 100% 0; }
  100% { background-position: -100% 0; }
}

/* ═══ 终端 Tab：TerminalPanel 撑满剩余高度 ═══ */
.term-tab {
  flex: 1 1 auto;
  min-height: 0;
  padding: 8px;
  overflow: hidden;
}
.term-tab :deep(.terminal-root) { flex: 1 1 0; min-height: 0; }
.agent-space :deep(.desktop-safety) { padding: 16px; border-radius: var(--radius-xl); font-size: 12px; line-height: 1.7; }
.agent-space :deep(.desktop-safety-head h2) { font-size: 13px; font-weight: 600; }
.agent-space :deep(.desktop-safety-switch) { font-size: 11px; padding: 2px 8px; background: var(--interactive-hover); border-radius: var(--radius-full); }
.agent-space :deep(.desktop-safety-button) { min-height: 28px; font-size: 11px; }
.agent-space :deep(.desktop-safety-hotkey kbd) { font-size: 11px; padding: 2px 4px; background: var(--interactive-hover); border: 1px solid var(--border-default); border-radius: 4px; }

.bottom-nav {
  position: relative;
  flex-shrink: 0;
  z-index: 20;
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(0, 1fr);
  gap: 4px;
  margin: 0 16px 12px;
  padding: 4px;
  border-radius: var(--radius-xl);
  background: var(--surface-0);
  border: 1px solid var(--border-default);
  box-shadow: var(--shadow-sm);
  user-select: none;
}

.seg-item {
  position: relative; z-index: 1;
  /* line-height:1 消除 CJK 默认行高的字形下沉；flex 双向居中 */
  display: flex; align-items: center; justify-content: center; gap: 5px;
  justify-self: stretch;
  line-height: 1;
  font-family: var(--font-family-primary);
  font-size: 12px; font-weight: 600;
  color: var(--text-secondary);
  background: transparent;
  border: none;
  border-radius: var(--radius-lg);
  min-height: 36px;
  padding: 8px 12px;
  cursor: pointer;
  transition: color 0.2s;
  white-space: nowrap;
}
/* 指示器药丸 = 按钮自身背景层（::before 铺满按钮，z-index.agent-space {
  --as-cyan: var(--status-info);
  --as-cyan-soft: color-mix(in srgb, var(--as-cyan) 9%, transparent);
  --as-cyan-line: color-mix(in srgb, var(--as-cyan) 25%, transparent);
  --as-dim: var(--text-tertiary);
  --as-card-bg: var(--surface-0); 置于内容下）
   —— 药丸与按钮严格同盒，内容居中即药丸居中，无独立元素的累积错位 */
.seg-item::before {
  content: '';
  position: absolute; inset: 0;
  border-radius: var(--radius-lg);
  background: var(--interactive-primary);
  opacity: 0;
  transform: scale(0.82);
  transition: opacity 0.22s ease, transform 0.38s var(--ease-spring);
  z-index: -1;
}
.seg-item.on::before { opacity: 1; transform: scale(1); }
.seg-item:hover { color: var(--text-primary); }
.seg-item.on { color: var(--text-on-accent); }
/* 按下时图标回弹（触觉反馈） */
.seg-item .icon-wrap { transition: transform 0.25s var(--ease-spring); }
.seg-item:active .icon-wrap { transform: scale(0.82); }

/* 跨 tab 注意力徽标：其他页有活动/待审时，在对应 tab 上打呼吸点 */
.seg-dot {
  position: absolute; top: 4.5px; right: 11px;
  width: 5px; height: 5px; border-radius: 50%;
  background: var(--yeli-accent);
  box-shadow: 0 0 6px var(--yeli-accent-glow);
  animation: dot-blink 1.6s ease-in-out infinite;
}
/* 待确认 = 警告色（需要用户行动，与 NOW 卡 confirm chip 同语义） */
.seg-dot.pending {
  background: var(--status-warning);
  box-shadow: 0 0 6px color-mix(in srgb, var(--status-warning) 55%, transparent);
}
@keyframes dot-blink { 50% { opacity: 0.45; } }

/* ═══ 键盘可达性：统一 focus-visible 焦点环（鼠标点击不触发）═══ */
.agent-space :is(button, [role='button'], input):focus-visible {
  outline: 2px solid color-mix(in srgb, var(--yeli-accent) 65%, transparent);
  outline-offset: 1px;
}
.tree-fold:focus-visible {
  outline: 2px solid color-mix(in srgb, var(--yeli-accent) 65%, transparent);
  outline-offset: -2px;
  border-radius: 8px;
}

@media (max-width: 380px) {
  .content { padding: 12px; gap: 16px; }
  .now-card { padding: 16px; }
  .standby-mark { width: 48px; height: 48px; }
  .workspace-stats > div { padding-left: 12px; }
  .bottom-nav { margin: 0 12px 12px; }
  .top-left { gap: 6px; }
  .top-status { padding: 2px 4px; }
  .tl-line { flex-wrap: wrap; }
  .tl-exec-chip { order: 1; }
  .tl-title { flex-basis: 50%; }
  .git-meta { flex-wrap: wrap; }
}

/* ═══ 减少动态偏好 ═══ */
@media (prefers-reduced-motion: reduce) {
  *, *::before, *::after {
    animation-duration: 0.01ms !important;
    animation-iteration-count: 1 !important;
    transition-duration: 0.01ms !important;
  }
  /* 指示器/图标直接跳位，不做缩放与回弹 */
  .seg-item::before,
  .seg-item .icon-wrap {
    transition: none !important;
  }
}
</style>
