<script setup lang="ts">
// 历史 Tab：项目 Git 任务树 / 委托会话记录 / 本窗口执行记录 / 自我进化（Harness²：harvest→INV/DOM 提案→计划探针→合成→反思→gate→stage→adopt，Rust 侧执行）。
import { ref } from 'vue'
import { agentMeta, canOpenNative, delegationStatusLabel } from '@/core/delegation/agentMeta'
import { truncateText } from '@/core/text'
import type { useEvolution } from '@/composables/useEvolution'
import type { DelegationRecord, GitProjectTree, WindowHistoryItem } from './types'
import { UI_SPARKLES, UI_BOT, UI_HISTORY, UI_CYCLE } from './icons'
import { formatTime } from './format'

defineProps<{
  gitProjectTree: GitProjectTree
  /** 落盘的委托会话档案（重开窗口/重启应用后仍在，含原生会话指针） */
  records: DelegationRecord[]
  /** 本窗口开启后到达的终态（不等于全量） */
  historyList: WindowHistoryItem[]
  /** 自我进化（useEvolution 的整个返回值：模板里按 evo.xxx.value 读，保持与外壳同一份状态） */
  evo: ReturnType<typeof useEvolution>
}>()

const emit = defineEmits<{
  openNative: [taskId: string]
  /** 切到实时页并选中该任务（失败诊断卡在那里） */
  inspect: [taskId: string]
}>()

/** 失败/超时条目的原因可点击展开全文（key = 列表前缀 + taskId，两个列表互不影响） */
const expanded = ref(new Set<string>())
function toggleSummary(key: string) {
  const next = new Set(expanded.value)
  if (next.has(key)) next.delete(key)
  else next.add(key)
  expanded.value = next
}
const isProblem = (status: string) => ['failed', 'timeout', '失败', '超时'].includes(status)
</script>

<template>
  <div class="content">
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
        <span class="hist-status" :class="r.status === 'completed' ? 'ok' : r.status === 'failed' || r.status === 'timeout' ? 'bad' : 'dim'">{{ delegationStatusLabel(r.status) }}</span>
        <span class="hist-time">{{ formatTime(r.started_at) }}</span>
        <span class="record-acts">
          <button class="dele-act" title="在实时页查看记录与失败原因" @click="emit('inspect', r.task_id)">详情</button>
          <button v-if="canOpenNative(r)" class="dele-act" @click="emit('openNative', r.task_id)">原生界面</button>
        </span>
        <button
          v-if="isProblem(r.status) && r.summary"
          type="button"
          class="hist-summary"
          :class="{ open: expanded.has('r:' + r.task_id) }"
          :aria-expanded="expanded.has('r:' + r.task_id)"
          @click="toggleSummary('r:' + r.task_id)"
        >{{ r.summary }}</button>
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
        <span class="record-acts">
          <button class="dele-act" title="在实时页查看记录与失败原因" @click="emit('inspect', item.id)">详情</button>
        </span>
        <button
          v-if="isProblem(item.status) && item.summary"
          type="button"
          class="hist-summary"
          :class="{ open: expanded.has('w:' + item.id) }"
          :aria-expanded="expanded.has('w:' + item.id)"
          @click="toggleSummary('w:' + item.id)"
        >{{ item.summary }}</button>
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
</template>

<style scoped>
.record-acts .dele-act { min-height: 28px; font-size: 11px; padding: 4px 10px; }

.record-acts { display: flex; gap: 4px; }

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
  background: var(--surface-0);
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
  color: var(--status-info);
  background: color-mix(in srgb, var(--status-info) 9%, transparent);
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
  background: var(--surface-0);
  border: 1px solid var(--border-subtle);
  font-size: 12px;
}

.hist-card .hist-obj { grid-column: 1 / -1; }

.hist-card .hist-time { grid-column: 1; grid-row: 3; }

.hist-card .hist-agent { grid-column: 1; grid-row: 2; justify-self: start; }

.hist-card .hist-status { grid-column: 3; grid-row: 2; }

.hist-card .record-acts { grid-column: 2 / -1; grid-row: 3; justify-content: flex-end; }

/* 失败原因：默认两行截断，点击展开全文（长路径自动换行、可选中复制） */
.hist-summary {
  grid-column: 1 / -1; grid-row: 4;
  display: -webkit-box; -webkit-line-clamp: 2; -webkit-box-orient: vertical; overflow: hidden;
  padding: 6px 8px; text-align: left;
  font: inherit; font-size: 10.5px; line-height: 1.5;
  white-space: pre-wrap; overflow-wrap: anywhere; user-select: text;
  color: var(--clr-error);
  background: color-mix(in srgb, var(--clr-error) 8%, transparent);
  border: 1px solid color-mix(in srgb, var(--clr-error) 18%, transparent);
  border-radius: 6px; cursor: pointer;
}

.hist-summary.open { display: block; -webkit-line-clamp: unset; }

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
  background: var(--surface-0);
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
  background: var(--surface-0);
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
  background: linear-gradient(90deg, var(--yeli-accent), var(--status-info));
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
  color: var(--clr-on-primary);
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
    transparent 0%, var(--clr-on-primary) 45%, var(--status-info) 55%, transparent 100%);
  background-size: 200% 100%;
  animation: evo-run-flow 1.8s linear infinite;
  opacity: 0.85;
}

@keyframes evo-run-flow {
  0% { background-position: 100% 0; }
  100% { background-position: -100% 0; }
}

@media (max-width: 380px) {
  .git-meta { flex-wrap: wrap; }
}
</style>
