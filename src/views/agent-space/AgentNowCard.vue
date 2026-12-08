<script setup lang="ts">
// NOW 卡：常驻实时状态（显式不静默核心）——状态芯片、目标步骤、步骤 pips、当前工具行、工作区统计。
// 纯展示 + 自己的计时器：数据全部由 AgentSpaceView 用 props 喂入。
import { computed, onUnmounted, ref, watch } from 'vue'
import type { AgentStepProgress, AgentToolProgress } from '@/composables/useAgentProgress'
import type { WinPhase } from './types'
import { UI_SPARKLES, UI_ZAP } from './icons'
import { fmtClock } from './format'

const props = defineProps<{
  phase: WinPhase
  /** agent 是否在忙（有进度 / 非空闲状态）：驱动计时与状态芯片 */
  busy: boolean
  step: AgentStepProgress | null
  tool: AgentToolProgress | null
  agentState: string
  doneCount: number
  totalCount: number
  /** 运行中的委托数 */
  activeCount: number
  /** 可用 Agent 数；null = 还没检测到任何 Agent（显示「—」） */
  availableCount: number | null
}>()

/** NOW 卡状态 chip：工具调用 / 思考中 / 表达中 / 等待确认 / 空闲 */
const stateChip = computed(() => {
  if (props.phase === 'pending') return { text: '等待确认', cls: 'confirm' }
  if (props.tool || props.agentState === 'tool_calling') return { text: '工具调用', cls: 'tooling' }
  if (props.agentState === 'speaking') return { text: '表达中', cls: 'thinking' }
  if (props.busy) return { text: '思考中', cls: 'thinking' }
  return { text: '空闲', cls: 'idle' }
})

// ── 实时计时（busy 期间每秒跳动；显式呈现已运行时长；不忙时不起定时器）──
const now = ref(Date.now())
const since = ref<number | null>(null)
let timer: ReturnType<typeof setInterval> | null = null
function stopTimer() { if (timer) { clearInterval(timer); timer = null } }
watch(() => props.busy, (busy) => {
  stopTimer()
  if (busy) {
    since.value = Date.now()
    now.value = since.value
    timer = setInterval(() => { now.value = Date.now() }, 1000)
  } else {
    since.value = null
  }
}, { immediate: true })
onUnmounted(stopTimer)
const elapsed = computed(() => (since.value == null ? 0 : Math.max(0, Math.floor((now.value - since.value) / 1000))))

/** 分段步骤 pips：stepTotal ≤ 16 每步一格；>16 按比例压到 16 格（保持可读密度） */
const MAX_PIPS = 16
const pips = computed<string[]>(() => {
  const s = props.step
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
</script>

<template>
  <div class="now-card" :class="'is-' + phase">
    <div class="now-head">
      <span class="now-label">
        <span class="icon-wrap" v-html="UI_ZAP"></span>
        <span>{{ phase === 'busy' ? 'LIVE' : phase === 'pending' ? 'REVIEW' : 'STANDBY' }}</span>
      </span>
      <span class="state-chip" :class="stateChip.cls">{{ stateChip.text }}</span>
      <span v-if="phase === 'busy'" class="now-timer">{{ fmtClock(elapsed) }}</span>
    </div>

    <!-- 运行中 / 待确认块 -->
    <div v-if="phase !== 'idle'" class="now-busy-block">
      <div v-if="step" class="now-goal">
        <template v-if="step.goalTitle">{{ step.goalTitle }} · </template>
        <template v-if="step.stepTotal > 0">目标步骤 <span class="frac">{{ step.stepIndex + 1 }}/{{ step.stepTotal }}</span></template>
        <template v-else>执行中</template>
      </div>
      <div v-else-if="phase === 'pending'" class="now-goal">目标已拆解 · 等待你确认</div>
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
      <div v-else-if="phase === 'busy'" class="now-tool">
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
      <div><dt>任务完成</dt><dd>{{ doneCount }}<span> / {{ totalCount }}</span></dd></div>
      <div><dt>活跃委托</dt><dd>{{ activeCount }}</dd></div>
      <div><dt>可用 Agent</dt><dd>{{ availableCount ?? '—' }}</dd></div>
    </dl>
  </div>
</template>

<style scoped>
/* ═══ NOW 卡（常驻 · 显式不静默核心）═══ */
.now-card {
  position: relative;
  flex-shrink: 0;
  background: var(--surface-0);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-xl);
  padding: 16px;
  overflow: hidden;
  box-shadow: var(--shadow-sm);
  transition: border-color var(--duration-normal);
}

.now-card.is-busy {
  border-color: color-mix(in srgb, var(--status-info) 25%, transparent);
}

.now-card.is-busy::before {
  content: '';
  position: absolute; top: 0; left: 0; right: 0; height: 2px;
  background: linear-gradient(90deg,
    transparent 0%, var(--yeli-accent) 30%, var(--status-info) 50%, var(--yeli-accent) 70%, transparent 100%);
  background-size: 200% 100%;
  animation: flow 2.4s linear infinite;
  opacity: 0.9;
}

@keyframes flow {
  0% { background-position: 100% 0; }
  100% { background-position: -100% 0; }
}

.now-card.is-pending {
  border-color: color-mix(in srgb, var(--status-warning) 32%, transparent);
}

.now-head {
  display: flex; align-items: center; gap: 8px;
  margin-bottom: 14px;
}

.now-label {
  display: inline-flex; align-items: center; gap: 6px;
  font-family: var(--font-mono);
  font-size: 10px; font-weight: 500; letter-spacing: 0.12em;
  color: var(--yeli-text-accent);
}

.now-card.is-busy .now-label { color: var(--status-info); }

.now-card.is-idle .now-label { color: var(--text-tertiary); }

.now-card.is-pending .now-label { color: var(--status-warning); }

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
  color: var(--status-info); background: color-mix(in srgb, var(--status-info) 9%, transparent);
}

.state-chip.idle { color: var(--text-tertiary); background: var(--interactive-hover); }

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

.now-tool .prompt { color: var(--status-info); flex-shrink: 0; }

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
  margin: 14px 0 0; padding-top: 12px; border-top: 1px solid var(--border-default);
}

.workspace-stats > div { padding-left: 16px; border-left: 1px solid var(--border-default); }

.workspace-stats > div:first-child { padding-left: 0; border-left: 0; }

.workspace-stats dt { color: var(--text-tertiary); font-size: 11px; }

.workspace-stats dd { margin: 4px 0 0; font: 500 20px/1.3 var(--font-mono); }

.workspace-stats dd span { color: var(--text-tertiary); font-size: 12px; }

.now-timer {
  font-family: var(--font-mono);
  font-size: 10px; font-weight: 500;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}

/* 运行中的状态芯片：圆点柔和呼吸（只动 transform / opacity；reduce-motion 由全局基线降级） */
.state-chip.thinking::before,
.state-chip.tooling::before { animation: chip-breathe 2.2s ease-in-out infinite; }
@keyframes chip-breathe {
  0%, 100% { transform: scale(1); opacity: 1; }
  50% { transform: scale(0.7); opacity: 0.45; }
}

@media (max-width: 380px) {
  .now-card { padding: 14px; }
  .standby-mark { width: 48px; height: 48px; }
  .workspace-stats > div { padding-left: 12px; }
}
</style>
