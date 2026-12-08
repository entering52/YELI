<script setup lang="ts">
// 计划与待办：时间线（TodoStore 合一，todo://changed 实时；编辑模式增删改）。
// 编辑草稿 / 确认弹窗留在本组件；真正写后端的函数由外壳（useAgentSpace）以 props 传入。
import { computed, ref, watch } from 'vue'
import { truncateText } from '@/core/text'
import { useConfirm } from '@/composables/useConfirm'
import type { TodoRow, TodoState, TodoStats } from './types'
import { UI_CLIPBOARD, UI_LINK, UI_X, UI_PENCIL, UI_PLUS, UI_CYCLE } from './icons'
import { todoStatusClass } from './format'

const props = defineProps<{
  todoState: TodoState | null
  /** steps 在前、todos 在后，各自按 order 排好的合一清单 */
  board: TodoRow[]
  stats: TodoStats
  /** 写操作：都返回「后端是否收下」，失败时界面不乐观更新（见 useAgentSpace） */
  add: (title: string) => Promise<boolean>
  remove: (id: string) => Promise<boolean>
  update: (id: string, patch: { title?: string; status?: string }) => Promise<boolean>
  clearCompleted: () => Promise<boolean>
  clearPlan: () => Promise<boolean>
}>()

/** 编辑模式开关（board 空态也可进编辑模式添加首条待办；外壳的全空态按钮也要能打开它，所以走 v-model） */
const editing = defineModel<boolean>('editing', { required: true })

const { confirm } = useConfirm()

/** 正在编辑标题的条目 id + 草稿 */
const editingId = ref<string | null>(null)
const editingDraft = ref('')
/** 新增待办输入 */
const newTodoTitle = ref('')

// 退出编辑模式（含外部把 v-model 置回 false）时丢弃未提交的草稿
watch(editing, (on) => {
  if (!on) { editingId.value = null; newTodoTitle.value = '' }
})

/** 进入标题编辑 */
function startEditTodo(id: string, title: string) {
  editingId.value = id
  editingDraft.value = title
}

/** 保存标题（空标题视为取消；后端没收下就留着编辑器，否则用户白打一遍字） */
async function saveEditTodo(id: string) {
  const title = editingDraft.value.trim()
  if (!title || await props.update(id, { title })) editingId.value = null
}

/** 状态循环切换：pending → in_progress → completed → pending（failed/cancelled 归 pending） */
async function cycleTodoStatus(id: string, status: string) {
  const next =
    status === 'pending' ? 'in_progress'
    : status === 'in_progress' ? 'completed'
    : 'pending'
  await props.update(id, { status: next })
}

/** 新增待办（回车/按钮提交；只有后端收下才清空输入 —— 失败时那行字必须还留在框里） */
async function submitNewTodo() {
  const title = newTodoTitle.value.trim()
  if (!title) return
  if (await props.add(title)) newTodoTitle.value = ''
}

/** 是否存在已完结条目（completed/failed/cancelled → 显示「清理已完结」按钮） */
const hasFinishedTodo = computed(() =>
  props.board.some(r => ['completed', 'failed', 'cancelled'].includes(r.item.status)),
)

// ── 破坏性操作确认（应用内主题弹窗，防误触；见 useConfirm/AppConfirmDialog）──
/** 清理全部已完结条目（不可撤销） */
async function handleClearCompleted() {
  const ok = await confirm({
    title: '清理已完结条目',
    message: `将移除 ${props.stats.total - props.stats.rest} 条已完成/失败/取消的条目。\n此操作不可撤销。`,
    danger: true,
    confirmText: '清理',
  })
  if (ok) await props.clearCompleted()
}

/** 清空整个计划（含全部待办；后端会先取消运行中的子代理） */
async function handlePlanClear() {
  const ok = await confirm({
    title: '清空计划',
    message: `将清空「${props.todoState?.plan_title ?? '当前计划'}」的全部 ${props.stats.total} 条步骤与待办。\n运行中的子代理会被停止，此操作不可撤销。`,
    danger: true,
    confirmText: '清空',
  })
  if (ok) await props.clearPlan()
}
</script>

<template>
  <!-- ── 计划与待办：时间线（TodoStore 合一，todo://changed 实时；编辑模式增删改）── -->
  <div v-if="board.length > 0 || editing" class="sec plan-section" :class="{ editing }">
    <div class="sec-head">
      <span class="sec-title">
        <span class="icon-wrap" v-html="UI_CLIPBOARD"></span>
        {{ todoState?.plan_title ?? '计划与待办' }}
      </span>
      <span class="sec-count" :class="{ hot: stats.run > 0 }">
        <template v-if="stats.run > 0">{{ stats.run }} 执行中 · </template>全部条目 {{ stats.done }}/{{ stats.total }} 完成
      </span>
      <div class="sec-head-actions">
        <template v-if="editing">
          <button v-if="hasFinishedTodo" class="mini-btn danger" title="清理全部已完成/失败/取消条目" @click="handleClearCompleted()">清理已完结</button>
          <button v-if="todoState?.plan_title" class="mini-btn danger" title="清空整个计划" @click="handlePlanClear()">清空计划</button>
        </template>
        <button class="mini-btn" :class="{ on: editing }" :title="editing ? '退出编辑' : '编辑计划与待办'" @click="editing = !editing">
          {{ editing ? '完成' : '编辑' }}
        </button>
      </div>
    </div>
    <!-- 堆叠状态条：完成 / 执行中 / 失败 / 待办 占比一目了然 -->
    <div
      v-if="stats.total > 0"
      class="stat-bar"
      :title="`完成 ${stats.done} · 执行中 ${stats.run} · 失败 ${stats.fail} · 待办 ${stats.rest}`"
    >
      <i class="sb-done" :style="{ flex: stats.done }"></i>
      <i class="sb-run" :style="{ flex: stats.run }"></i>
      <i class="sb-fail" :style="{ flex: stats.fail }"></i>
      <i v-if="stats.rest > 0" :style="{ flex: stats.rest }"></i>
    </div>

    <div class="tl">
      <div
        v-for="(row, i) in board"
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
          <span v-if="editing" class="tl-acts">
            <button class="tl-act" title="切换状态" aria-label="切换状态" @click="cycleTodoStatus(row.item.id, row.item.status)">
              <span class="icon-wrap" v-html="UI_CYCLE"></span>
            </button>
            <button v-if="editingId !== row.item.id" class="tl-act" title="编辑标题" aria-label="编辑标题" @click="startEditTodo(row.item.id, row.item.title)">
              <span class="icon-wrap" v-html="UI_PENCIL"></span>
            </button>
            <button class="tl-act del" title="删除条目" aria-label="删除条目" @click="remove(row.item.id)">
              <span class="icon-wrap" v-html="UI_X"></span>
            </button>
          </span>
        </div>
        <div v-if="row.item.output" class="tl-output" :title="row.item.output">{{ truncateText(row.item.output ?? '', 80) }}</div>
      </div>
      <!-- 编辑模式：新增行 -->
      <div v-if="editing" class="todo-add">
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
</template>

<style scoped>
.plan-section { padding: 16px; border: 1px solid var(--border-default); border-radius: var(--radius-xl); background: var(--surface-0); }

.plan-section .sec-head { display: grid; grid-template-columns: minmax(0, 1fr) auto; }

.plan-section .sec-count { grid-row: 2; grid-column: 1 / -1; margin-left: 0; font-weight: 400; }

.plan-section .sec-head-actions { grid-column: 2; grid-row: 1; }

.plan-section.editing .sec-head-actions { grid-row: 3; grid-column: 1 / -1; margin-left: 0; flex-wrap: wrap; }

/* 堆叠状态条：完成 / 执行中 / 失败 占比 */
.stat-bar {
  display: flex; height: 3px; border-radius: 2px; overflow: hidden;
  background: color-mix(in srgb, var(--text-primary) 7%, transparent);
  margin: 1px 2px 9px;
}

.stat-bar i { display: block; height: 100%; }

.stat-bar .sb-done { background: var(--yeli-accent); }

.stat-bar .sb-run   { background: var(--status-info); }

.stat-bar .sb-fail  { background: var(--clr-error); }

/* 行内图标按钮（tl-act / pending-del）：SVG 光学尺寸 */
.tl-act .icon-wrap { width: 11px; height: 11px; }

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
  color: var(--status-info);
  background: color-mix(in srgb, var(--status-info) 9%, transparent);
  border: 1px solid color-mix(in srgb, var(--status-info) 25%, transparent);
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
  transition: color var(--duration-fast), background-color var(--duration-fast), border-color var(--duration-fast);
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
</style>
