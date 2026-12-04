<script setup lang="ts">
// 递归任务树节点 — ponytail: one component, renders itself for children
import { ref, computed } from 'vue'
import { deleteTask } from '@/core/task/tree'
import { useConfirm } from '@/composables/useConfirm'
import { getErrorMessage } from '@/core/errors'
import CollapseReveal from './CollapseReveal.vue'
import type { TaskRow } from '@/core/task/types'

const props = defineProps<{
  task: TaskRow
  allTasks: TaskRow[]
  depth: number
}>()

const emit = defineEmits<{
  /** 本节点或后代被删除 → 冒泡到根视图刷新任务树 */
  (e: 'deleted'): void
}>()

const { confirm, notify } = useConfirm()

const expanded = ref(props.depth < 2)

const toggle = () => {
  expanded.value = !expanded.value
}

/** 删除本节点（级联后代）。确认走应用内主题弹窗（AppConfirmDialog 由宿主视图挂载）。 */
async function handleDelete() {
  const label = props.task.summary || props.task.id
  const hasKids = props.allTasks.some(t => t.parentTaskId === props.task.id)
  const ok = await confirm({
    title: '删除任务',
    message: hasKids
      ? `删除任务「${label}」及其全部子任务？\n此操作不可撤销。`
      : `删除任务「${label}」？\n此操作不可撤销。`,
    danger: true,
    confirmText: '删除',
  })
  if (!ok) return
  try {
    await deleteTask(props.task.sessionId, props.task.id)
    emit('deleted')
  } catch (e) {
    // 失败必须上屏：确认弹窗一关、节点仍在原地、屏幕上一句道歉都没有 ⇒ 用户只会再点一次删除
    console.error('[task-tree] deleteTask failed:', e)
    void notify({ title: '删除任务失败', message: getErrorMessage(e) })
  }
}

const children = computed(() =>
  props.allTasks.filter(t => t.parentTaskId === props.task.id)
)

const hasChildren = computed(() => children.value.length > 0)

/* ── 状态图标：lucide 风格内联 SVG（跟随主题 token 着色，替代固定色 emoji）── */
const STATUS_ICONS: Record<string, string> = {
  // circle-check
  done: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="m9 12 2 2 4-4"/></svg>',
  // loader（旋转由 CSS 动画承担）
  in_progress: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2v4"/><path d="m16.2 7.8 2.9-2.9"/><path d="M18 12h4"/><path d="m16.2 16.2 2.9 2.9"/><path d="M12 18v4"/><path d="m4.9 19.1 2.9-2.9"/><path d="M2 12h4"/><path d="m4.9 4.9 2.9 2.9"/></svg>',
  // ban
  blocked: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="m4.9 4.9 14.2 14.2"/></svg>',
  // clock
  open: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><polyline points="12 6 12 12 16 14"/></svg>',
  // circle-x
  abandoned: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="m15 9-6 6"/><path d="m9 9 6 6"/></svg>',
  // refresh-cw
  retrying: '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 0 1 15-6.7L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-15 6.7L3 16"/><path d="M3 21v-5h5"/></svg>',
}

const STATUS_LABELS: Record<string, string> = {
  done: '已完成',
  in_progress: '进行中',
  blocked: '受阻',
  open: '待处理',
  abandoned: '已放弃',
  retrying: '重试中',
}

const statusIcon = computed(() => STATUS_ICONS[props.task.status] ?? '<svg viewBox="0 0 24 24" fill="currentColor" stroke="none"><circle cx="12" cy="12" r="5"/></svg>')
const statusLabel = computed(() => STATUS_LABELS[props.task.status] ?? props.task.status)
const statusClass = computed(() => `status-${props.task.status}`)

const indentPx = computed(() => props.depth * 16)

/** 键盘操作：Enter/Space 切换展开（与点击一致） */
function onKeydownToggle(e: KeyboardEvent) {
  if (e.key === 'Enter' || e.key === ' ') {
    e.preventDefault()
    toggle()
  }
}
</script>

<template>
  <div class="tree-node">
    <div
      class="tree-row"
      :class="statusClass"
      role="button"
      tabindex="0"
      :aria-expanded="hasChildren ? expanded : undefined"
      :aria-label="`${statusLabel}：${task.summary || task.id}`"
      @click="toggle"
      @keydown="onKeydownToggle"
      :style="{ paddingLeft: indentPx + 12 + 'px' }"
    >
      <span class="tree-toggle" v-if="hasChildren">
        <svg
          :class="{ rotated: expanded }"
          xmlns="http://www.w3.org/2000/svg"
          viewBox="0 0 24 24" width="10" height="10"
        >
          <path d="M8 4l8 8-8 8" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round"/>
        </svg>
      </span>
      <span class="tree-toggle placeholder" v-else></span>
      <span class="tree-icon icon-wrap" :title="statusLabel" aria-hidden="true" v-html="statusIcon"></span>
      <span class="tree-label">{{ task.summary || task.id }}</span>
      <span class="tree-id">{{ task.id }}</span>
      <button
        class="tree-del-btn"
        title="删除此任务（含子任务）"
        aria-label="删除此任务（含子任务）"
        @click.stop="handleDelete"
      >
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" width="10" height="10">
          <path d="M18 6 6 18"/><path d="m6 6 12 12"/>
        </svg>
      </button>
    </div>
    <CollapseReveal :open="expanded && hasChildren">
      <div class="tree-children">
        <TaskTreeNode
          v-for="child in children"
          :key="child.id"
          :task="child"
          :all-tasks="allTasks"
          :depth="depth + 1"
          @deleted="$emit('deleted')"
        />
      </div>
    </CollapseReveal>
  </div>
</template>

<style scoped>
.tree-node {
  user-select: none;
}
.tree-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 10px;
  border-radius: 8px;
  cursor: pointer;
  transition: background 0.15s;
  font-size: 12px;
  color: var(--text-secondary);
}
.tree-row:hover {
  background: var(--interactive-hover);
}
.tree-row:focus-visible {
  outline: 2px solid color-mix(in srgb, var(--yeli-accent) 60%, transparent);
  outline-offset: -2px;
}
.tree-row.status-in_progress {
  color: var(--text-primary);
}
.tree-row.status-done {
  opacity: 0.6;
}
.tree-row.status-retrying {
  color: var(--text-primary);
  animation: pulse 2s ease-in-out infinite;
}

@media (prefers-reduced-motion: reduce) {
  .tree-row.status-retrying,
  .tree-icon.icon-spin {
    animation: none;
  }
}
@keyframes pulse {
  0%, 100% { opacity: 1; }
  50% { opacity: 0.5; }
}
.tree-toggle {
  width: 10px; height: 10px;
  display: flex; align-items: center; justify-content: center;
  flex-shrink: 0;
  color: var(--text-tertiary);
}
.tree-toggle svg {
  transition: transform 0.15s;
}
.tree-toggle svg.rotated {
  transform: rotate(90deg);
}
.tree-toggle.placeholder {
  visibility: hidden;
}
/* 状态图标：主题色着色（替代 emoji 固定色），12px 命中区 */
.tree-icon {
  width: 12px; height: 12px; flex-shrink: 0;
  display: flex;
}
.tree-icon svg { width: 100%; height: 100%; }
.tree-row.status-done .tree-icon { color: var(--status-success); }
.tree-row.status-in_progress .tree-icon {
  color: var(--yeli-text-accent);
  animation: icon-spin 1.6s linear infinite;
}
.tree-row.status-blocked .tree-icon { color: var(--status-warning); }
.tree-row.status-open .tree-icon { color: var(--text-tertiary); }
.tree-row.status-abandoned .tree-icon { color: var(--clr-error); }
.tree-row.status-retrying .tree-icon { color: var(--yeli-text-accent); }
@keyframes icon-spin { to { transform: rotate(360deg); } }

.tree-label {
  flex: 1;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.tree-id {
  font-size: 10px;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
  flex-shrink: 0;
  opacity: 0.5;
}
/* 删除按钮：opacity 显隐（保留布局与键盘可达性，focus-visible 时强制可见） */
.tree-del-btn {
  flex-shrink: 0;
  display: inline-flex; align-items: center; justify-content: center;
  font-size: 10px;
  line-height: 1;
  color: var(--text-tertiary);
  background: transparent;
  border: none;
  border-radius: 4px;
  width: 18px;
  height: 18px;
  cursor: pointer;
  padding: 0;
  opacity: 0;
  transition: opacity 0.15s, color 0.15s, background 0.15s;
}
.tree-row:hover .tree-del-btn,
.tree-del-btn:focus-visible {
  opacity: 1;
}
.tree-del-btn:focus-visible {
  outline: 2px solid color-mix(in srgb, var(--clr-error) 60%, transparent);
  outline-offset: -2px;
}
.tree-del-btn:hover { color: var(--status-danger, var(--clr-error)); background: rgba(239,68,68,0.12); }
/* `.tree-children` 的缩进由 depth prop 处理——这里不要补 margin/padding
   （原先是一条空规则占着位置，看着像"已经调过缩进"） */
</style>
