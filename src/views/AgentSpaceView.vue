<script setup lang="ts">
// src/views/AgentSpaceView.vue
// Agent 工作空间外壳 — 显式不静默重设计（420×680 窄纵向窗口）
// 结构：顶栏 → 工作台（NOW 卡 → 只读电脑操作安全区 → 目标卡/拆解待确认 → 计划与待办 → 委托执行 → 任务树 → 可用 Agent）
//       / 历史 / 实时 / 终端 → 底部分段导航
// 2026-12-08（UI 优化 Step 3 · 阶段二 2.3 收口）：各卡片拆到 views/agent-space/（AgentNowCard / AgentGoalCards /
// AgentTodoBoard / AgentDelegationList / AgentHistoryTab / AgentBottomNav），共享样式在 styles/agent-space-shared.css；
// 本文件只剩外壳 + 窗口状态机 + 与 useAgentSpace 的接线。
// 数据接口与事件订阅与旧版一致（useAgentSpace / useAgentProgress / useAgentState / useEvolution）

import { ref, computed, onMounted, onUnmounted } from 'vue'
import { useAgentSpace } from '@/composables/useAgentSpace'
import { useAgentProgress } from '@/composables/useAgentProgress'
import { useAgentState } from '@/composables/useAgentState'
import { useEvolution } from '@/composables/useEvolution'
import { useDrag } from '@/composables/useDrag'
import { agentMeta } from '@/core/delegation/agentMeta'
import TaskTreeNode from '@/components/TaskTreeNode.vue'
import TerminalPanel from '@/components/TerminalPanel.vue'
import DelegationLivePanel from '@/components/DelegationLivePanel.vue'
import DesktopSafetyPanel from '@/components/DesktopSafetyPanel.vue'
import ConfigDegradedBanner from '@/components/ConfigDegradedBanner.vue'
import WindowControls from '@/components/WindowControls.vue'
import AgentNowCard from './agent-space/AgentNowCard.vue'
import AgentGoalCards from './agent-space/AgentGoalCards.vue'
import AgentTodoBoard from './agent-space/AgentTodoBoard.vue'
import AgentDelegationList from './agent-space/AgentDelegationList.vue'
import AgentHistoryTab from './agent-space/AgentHistoryTab.vue'
import AgentBottomNav from './agent-space/AgentBottomNav.vue'
import { UI_SPARKLES, UI_BRANCH, UI_WRENCH, UI_PLUS } from './agent-space/icons'
import type { TodoRow, TodoStats, WinPhase } from './agent-space/types'
import '@/styles/agent-space-shared.css'
// 批 262 刀二：确认弹窗改由窗口外壳 App.vue 统一挂载（此处不再挂，否则同窗口双弹窗）
import { useConfirm } from '@/composables/useConfirm'

const { confirm } = useConfirm()

const {
  activeTab, switchTab,
  delegations, historyList,
  records, liveTaskId, liveEvents, pendingTerminalId, selectLiveTask, openNative, openLiveUrl,
  gitProjectTree,
  availableAgents, availableAgentList, unavailableAgentList,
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

// ── Agent 状态（agent://state：顶栏状态点真实状态；静默回合由 progress 兜底）──
const { agentState, init: initAgentState, destroy: destroyAgentState } = useAgentState()

/** 有进度（步骤/工具）或 agent://state 非空闲 → 运行中 */
const agentBusy = computed(() => {
  if (step.value || tool.value) return true
  const s = agentState.value
  return s === 'thinking' || s === 'tool_calling' || s === 'speaking' || s === 'recovering'
})

// ── 窗口状态机：pending（拆解待确认）> busy（运行中）> idle（空闲）──
const winPhase = computed<WinPhase>(() => {
  if (goalPending.value) return 'pending'
  return agentBusy.value ? 'busy' : 'idle'
})

/** 顶栏状态点的 tooltip / 读屏文案（顶栏不再显示文字：状态芯片只在 NOW 卡里出现一次） */
const topStatusText = computed(() =>
  winPhase.value === 'busy' ? '运行中' : winPhase.value === 'pending' ? '等待确认' : '待命',
)

// ── 窗口控制 ──
const { startDrag } = useDrag()
// 按钮本体在 WindowControls 组件（close-action="hide"：与设置/聊天室一致，
// 关闭转 hide 保活 webview，重开走 hub 的缓存激活路径秒开；Rust 侧
// REUSABLE_WINDOW_LABELS 本就含 agent-space，destroy 会让前端按钮与原生关闭语义分叉）

const evo = useEvolution()

const activeDelegationCount = computed(() => delegations.value.filter(d => d.status === 'running').length)

/** 系统任务树折叠（任务清单面板内；默认展开，树大可收起） */
const treeCollapsed = ref(false)

/** TodoStore 统一任务清单：plan steps + todos 合并为一张清单（steps 在前，各自按 order，连续编号） */
const todoBoard = computed<TodoRow[]>(() => {
  const st = todoState.value
  if (!st) return []
  const steps = [...st.steps].sort((a, b) => a.order - b.order)
  const todos = [...st.todos].sort((a, b) => a.order - b.order)
  return [...steps, ...todos].map(item => ({ item }))
})

/** 计划汇总（NOW 卡统计 + 计划面板的 sec-count 文案 / 堆叠状态条占比） */
const todoStats = computed<TodoStats>(() => {
  const total = todoBoard.value.length
  const done = todoBoard.value.filter(r => r.item.status === 'completed').length
  const run = todoBoard.value.filter(r => r.item.status === 'in_progress').length
  const fail = todoBoard.value.filter(r => r.item.status === 'failed').length
  return { total, done, run, fail, rest: Math.max(0, total - done - run - fail) }
})

/** 计划/待办编辑模式（todo_edit：与 LLM 共用 TodoStore）。放在外壳是因为全空态的「手动添加待办」也要能打开它 */
const todoEditing = ref(false)

/** 停止运行中的委托（工作台的委托卡与实时 Tab 共用这一条确认 + 停止） */
async function handleStopDelegation(taskId: string) {
  const ok = await confirm({
    title: '停止委托',
    message: '停止后子代理进程将被取消，已产生的输出会保留。\n确定停止这条委托吗？',
    danger: true,
    confirmText: '停止',
  })
  if (ok) await stopDelegation(taskId)
}

// 挂载时加载进化 staging + Agent 任务进度监听
onMounted(() => {
  evo.init().catch(e => console.warn('[agent-space] evolution init failed:', e))
  initAgentProgress().catch(e => console.warn('[agent-space] progress init failed:', e))
  initAgentState().catch(e => console.warn('[agent-space] agent state init failed:', e))
})
onUnmounted(() => {
  evo.destroy()
  destroyAgentProgress()
  destroyAgentState()
})
</script>

<template>
  <div class="agent-space glass-panel window-root" :class="'is-' + winPhase">
    <!-- ConfigManager 降级 banner（避开顶部 36px top-bar 拖拽区） -->
    <ConfigDegradedBanner :top="48" />

    <!-- ═══ 顶栏：品牌 + 窗口级状态点 + 窗口控制 ═══ -->
    <header class="top-bar">
      <div class="drag-region" @mousedown="startDrag"></div>
      <div class="top-left">
        <span class="brand-badge" aria-hidden="true">
          <span class="icon-wrap" v-html="UI_SPARKLES"></span>
        </span>
        <span class="top-title">Agent 工作空间</span>
        <!-- 只留状态点（待命常亮 / 运行中呼吸 / 待确认警告）；文字状态在工作台 NOW 卡的芯片里，这里不重复 -->
        <span class="top-status" role="status" :aria-label="`Agent 状态：${topStatusText}`" :title="topStatusText">
          <span class="dot"></span>
        </span>
      </div>
      <div class="win-btns">
        <WindowControls close-action="hide" />
      </div>
    </header>

    <!-- ═══ Tab: 工作台 ═══ -->
    <div v-if="activeTab === 'tools'" class="content">
      <AgentNowCard
        :phase="winPhase" :busy="agentBusy" :step="step" :tool="tool" :agent-state="agentState"
        :done-count="todoStats.done" :total-count="todoStats.total" :active-count="activeDelegationCount"
        :available-count="availableAgents.length ? availableAgentList.length : null"
      />

      <DesktopSafetyPanel
        :desktop-safety="desktopSafety" :desktop-safety-current="desktopSafetyCurrent"
        :desktop-safety-loading="desktopSafetyLoading" :desktop-safety-error="desktopSafetyError"
        :desktop-safety-listener-errors="desktopSafetyListenerErrors" :desktop-safety-listeners-pending="desktopSafetyListenersPending"
        :desktop-emergency-received="desktopEmergencyReceived" :cancelling-goal-ids="cancellingGoalIds"
        @refresh="refreshDesktopSafety" @cancel="goalCancelAction"
      />

      <!-- 目标卡 / 拆解待确认卡（确认时提交编辑后的步骤数组） -->
      <AgentGoalCards
        :active-goal="activeGoal" :goal-pending="goalPending" :plan-goal="todoState?.plan_goal ?? null"
        :cancelling-goal-ids="cancellingGoalIds" :status-label="goalStatusLabel" :reason-label="pauseReasonLabel"
        @pause="goalPauseAction" @resume="goalResumeAction" @cancel="goalCancelAction"
        @edit-step="editStepTitle" @remove-step="removeStep"
        @confirm="(auto: boolean) => goalPending && confirmGoalSteps(goalPending.goalId, toTodoItems(goalPending.steps), auto)"
      />

      <!-- 计划与待办：时间线（TodoStore 合一，todo://changed 实时；编辑模式增删改） -->
      <AgentTodoBoard
        v-model:editing="todoEditing"
        :todo-state="todoState" :board="todoBoard" :stats="todoStats"
        :add="todoAdd" :remove="todoRemove" :update="todoUpdate"
        :clear-completed="todoClearCompleted" :clear-plan="planClear"
      />

      <!-- 委托执行（ProcessManager 子代理；绑定 todo 的行直接显示 todo 标题，running 优先） -->
      <AgentDelegationList
        :delegations="delegations" :todo-state="todoState" :records="records"
        @open-native="openNative" @inspect="selectLiveTask" @stop="handleStopDelegation"
      />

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
        v-if="todoBoard.length === 0 && !todoEditing && delegations.length === 0 && taskTree.length === 0"
        class="empty-state"
      >
        <div class="glyph" aria-hidden="true">
          <span class="icon-wrap" v-html="UI_SPARKLES"></span>
        </div>
        <span class="t1">暂无任务</span>
        <span class="t2">对夜璃说 <b>「帮我做……」</b>，计划与待办会出现在这里</span>
        <button class="mini-btn add-first" @click="todoEditing = true">
          <span class="icon-wrap" aria-hidden="true" v-html="UI_PLUS"></span>
          手动添加待办
        </button>
      </div>

      <!-- ── Agent 可用性（只有后端 available=true 进可用区；未就绪项折叠展示实际探测失败原因与安装提示）── -->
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
        <details v-if="unavailableAgentList.length > 0" class="agent-unavail">
          <summary>未就绪 {{ unavailableAgentList.length }} 个 · 展开查看原因</summary>
          <ul>
            <li v-for="a in unavailableAgentList" :key="a.name" class="agent-unavail-row">
              <span class="agent-chip off"><span class="av-dot"></span>{{ agentMeta(a.name).label }}</span>
              <span class="agent-reason">{{ a.install_hint || '未通过本机检测（后端未给出原因）' }}</span>
            </li>
          </ul>
        </details>
      </div>
    </div>

    <!-- ═══ Tab: 历史 ═══ -->
    <AgentHistoryTab
      v-else-if="activeTab === 'history'"
      :git-project-tree="gitProjectTree" :records="records" :history-list="historyList" :evo="evo"
      @open-native="openNative" @inspect="selectLiveTask"
    />

    <!-- ═══ Tab: 实时（委托会话的实时观察）═══ -->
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

    <AgentBottomNav
      :active="activeTab" :phase="winPhase" :evo-pending="evo.proposals.value.length"
      @switch="switchTab"
    />
  </div>
</template>

<style scoped>
.agent-space {
  /* 底部分段导航占位：nav 自身 46px（内边距 4×2 + 按钮 36 + 描边 2）+ 外边距 12px；工作台 .content 底部据此预留 */
  --as-nav-h: 46px;
  --as-nav-gap: 12px;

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
  color: var(--clr-on-primary);
}

.brand-badge .icon-wrap { width: 12px; height: 12px; }

.top-title {
  font-family: var(--font-display);
  font-size: 12px; font-weight: 700; letter-spacing: 0.02em;
  white-space: nowrap;
}

.win-btns { position: relative; z-index: 1; }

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
  background: var(--surface-0);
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

/* 未就绪 Agent：折叠展示后端探测失败原因（可选中复制，长路径自动换行） */
.agent-unavail { margin-top: 8px; font-size: 11px; color: var(--text-tertiary); }

.agent-unavail summary { cursor: pointer; line-height: 1.7; user-select: none; }

.agent-unavail summary:hover { color: var(--text-secondary); }

.agent-unavail ul { list-style: none; margin: 6px 0 0; padding: 0; display: flex; flex-direction: column; gap: 6px; }

.agent-unavail-row { display: flex; align-items: flex-start; gap: 8px; }

.agent-chip.off { color: var(--text-tertiary); flex-shrink: 0; }

.agent-chip.off .av-dot { background: var(--text-tertiary); }

.agent-reason {
  min-width: 0;
  line-height: 1.6;
  color: var(--text-secondary);
  overflow-wrap: anywhere;
  white-space: pre-wrap;
  user-select: text;
}

/* ═══ 终端 Tab：TerminalPanel 撑满剩余高度 ═══ */
.term-tab {
  flex: 1 1 auto;
  min-height: 0;
  padding: 8px;
  overflow: hidden;
}

.term-tab :deep(.terminal-root) { flex: 1 1 0; min-height: 0; }

.tree-fold:focus-visible {
  outline: 2px solid color-mix(in srgb, var(--yeli-accent) 65%, transparent);
  outline-offset: -2px;
  border-radius: 8px;
}

/* ═══ 顶栏状态点（2026-12-08：只留图形；文案统一由工作台 NOW 卡的状态芯片表达，避免同一状态说两遍）═══
   待命 = 常亮绿点；运行中 = 品牌强调色点 + 呼吸光环；待确认 = 警告色点。光环只动 transform / opacity。 */
.top-status {
  display: inline-flex; align-items: center; justify-content: center;
  width: 14px; height: 14px; flex-shrink: 0;
}
.top-status .dot {
  position: relative;
  width: 7px; height: 7px; border-radius: 50%;
  background: var(--status-success);
}
.top-status .dot::after {
  content: ''; position: absolute; inset: 0;
  border-radius: 50%; background: inherit; opacity: 0;
}
.is-busy .top-status .dot { background: var(--yeli-accent); }
.is-busy .top-status .dot::after { animation: dot-breathe 2.2s ease-out infinite; }
.is-pending .top-status .dot { background: var(--status-warning); }
.is-pending .top-status .dot::after { animation: dot-breathe 1.6s ease-out infinite; }
@keyframes dot-breathe {
  0% { transform: scale(1); opacity: 0.55; }
  70%, 100% { transform: scale(2.6); opacity: 0; }
}

@media (max-width: 380px) {
  .top-left { gap: 6px; }
}
</style>
