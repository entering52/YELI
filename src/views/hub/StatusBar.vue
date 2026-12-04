<script setup lang="ts">
import { ref, computed, onMounted, onUnmounted } from 'vue'
import { useEnvContext } from '@/composables/useEnvContext'
import type { ModelLoadState } from '@/live2d'

const props = defineProps<{
  /** Live2D 五态：空模型/加载中/失败各自有文案，不能都折叠成「未启动」 */
  modelState: ModelLoadState
  mood: string
  // L3 agent 状态感知（agent://state 消费，Rust 侧 stream/tool_loop 广播）
  agentState: string
  agentToolName: string
  // 具身阶段 2 · PR3：屏幕观察常显指示（L2 开启即显示——「被观察必须可见」）
  screenWatch?: boolean
}>()

/** 模型状态 → 状态点配色 + 文案（空态显示「无模型」而不是误导性的「未启动」） */
const MODEL_STYLE: Record<ModelLoadState, { cls: string; text: string }> = {
  idle: { cls: 'gray', text: '未启动' },
  loading: { cls: 'yellow', text: '加载中…' },
  ready: { cls: 'green', text: '运行中' },
  empty: { cls: 'gray', text: '无模型' },
  error: { cls: 'red', text: '加载失败' },
}

const modelDisplay = computed(() => MODEL_STYLE[props.modelState] ?? MODEL_STYLE.idle)

/** agent 状态 → 状态点配色 + 文案（'' / idle 不显示该项） */
const AGENT_STYLE: Record<string, { cls: string; text: string }> = {
  thinking: { cls: 'yellow', text: '思考中…' },
  tool_calling: { cls: 'blue', text: '调用工具' },
  speaking: { cls: 'green', text: '说话中' },
  recovering: { cls: 'yellow', text: '重试中…' },
}

const agentDisplay = computed(() => {
  if (!props.agentState) return null
  const style = AGENT_STYLE[props.agentState]
  if (!style) return null
  const tool = props.agentToolName ? `：${props.agentToolName}` : ''
  return { ...style, text: style.text + tool }
})

const currentTime = ref('')
let boundaryTimer: ReturnType<typeof setTimeout> | null = null
let tickTimer: ReturnType<typeof setInterval> | null = null

// PR-12：当前语境（env://changed）——状态放在 composable 调用内（组件实例级，
// 非模块级），因此多窗口各自订阅、互不影响；卸载时由 composable 内部 unlisten。
const { contextText } = useEnvContext()

const updateTime = () => {
  const now = new Date()
  currentTime.value = `${String(now.getHours()).padStart(2, '0')}:${String(now.getMinutes()).padStart(2, '0')}`
}

// 批 262 P1：挂钟与窗口可见性**解耦**。改前定时器挂在 `watch(paused)` 上，而 `paused` 由
// HubView 的 `isWindowHidden`（失焦即真）驱动 ⇒ hub 是常驻伴侣窗、绝大多数时间不是焦点窗，
// 于是时钟长期停在最后一次聚焦那一刻（真机读到 `00:28`，同刻墙上时间 `00:47`）——**会说谎的
// 状态读数**。本组件不承担省耗（省耗由 document.hidden / visibility 那类机制承担），故不再
// 接收 `paused`；挂钟改为**对齐分钟边界**、每 60s 一跳（改前 1s 轮询 = 60× 冗余）。
const scheduleMinuteTick = () => {
  const now = new Date()
  // 距下一整分的毫秒数（+50ms 容差：避免定时器早触发时读到的仍是上一分钟）
  const msToNextMinute = (60 - now.getSeconds()) * 1000 - now.getMilliseconds() + 50
  boundaryTimer = setTimeout(() => {
    boundaryTimer = null
    updateTime()
    tickTimer = setInterval(updateTime, 60_000)
  }, msToNextMinute)
}

onMounted(() => {
  updateTime()
  scheduleMinuteTick()
})

onUnmounted(() => {
  if (boundaryTimer) clearTimeout(boundaryTimer)
  if (tickTimer) clearInterval(tickTimer)
})
</script>

<template>
  <div class="status-bar">
    <!-- live2d 状态 -->
    <div class="status-item">
      <span class="dot" :class="modelDisplay.cls"></span>
      <span class="label">{{ modelDisplay.text }}</span>
    </div>

    <div class="divider"></div>

    <!-- L3 agent 状态（思考/调用工具/说话/重试） -->
    <div v-if="agentDisplay" class="status-item">
      <span class="dot" :class="agentDisplay.cls"></span>
      <span class="label agent-label">{{ agentDisplay.text }}</span>
    </div>
    <div v-if="agentDisplay" class="divider"></div>

    <!-- 当前语境（PR-12 · env://changed）：contextKind 为空/未知时整行不渲染；
         命中硬否决时只在同一行追加「· 忙碌中」——不弹窗、不变色告警 -->
    <div v-if="contextText" class="status-item" title="夜璃当前感知到的活动语境">
      <span class="label">{{ contextText }}</span>
    </div>
    <div v-if="contextText" class="divider"></div>

    <!-- 屏幕观察指示（具身阶段 2 · PR3）：L2 开启即常显 -->
    <div v-if="screenWatch" class="status-item" title="环境感知·屏幕观察已开启（设置页可关闭）">
      <span class="dot purple"></span>
      <span class="label">屏幕观察中</span>
    </div>
    <div v-if="screenWatch" class="divider"></div>

    <!-- 心情 -->
    <div class="status-item">
      <span class="label mood-label">{{ mood || '—' }}</span>
    </div>

    <div class="divider"></div>

    <!-- 时间 -->
    <div class="status-item time-item">
      <span class="label time-label" title="当前时间" :aria-label="`当前时间 ${currentTime}`">{{ currentTime }}</span>
    </div>
  </div>
</template>

<style scoped>
.status-bar {
  position: absolute;
  top: var(--spacing-md);
  left: var(--spacing-md);
  z-index: 20;
  display: flex;
  align-items: center;
  gap: var(--spacing-sm);
  padding: 0 var(--spacing-md);
  height: 32px;
  background: var(--glass-bg);
  border: 0.5px solid var(--panel-border);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border-radius: var(--radius-full);
  box-shadow:
    var(--panel-shadow-in),
    0 0 10px rgba(255,255,255,0.03),
    var(--panel-shadow-out);
}

.status-item {
  display: flex;
  align-items: center;
  gap: var(--spacing-xs);
}

.divider {
  width: 0.5px;
  height: 10px;
  background: var(--border-sep);
  flex-shrink: 0;
}

.dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  flex-shrink: 0;
}
.dot.green {
  background: var(--status-success);
}
.dot.gray {
  background: var(--text-disabled);
}
.dot.red {
  background: var(--status-danger);
}
.dot.yellow {
  background: var(--status-warning);
  animation: agent-pulse 1.2s ease-in-out infinite;
}
.dot.blue {
  background: var(--accent);
  animation: agent-pulse 0.8s ease-in-out infinite;
}
/* 屏幕观察指示（具身阶段 2 · PR3）：紫色常亮——常显不闪烁（状态指示非活动态） */
.dot.purple {
  background: var(--status-info);
}

@keyframes agent-pulse {
  0%, 100% { opacity: 1; transform: scale(1); }
  50% { opacity: 0.4; transform: scale(0.8); }
}

.label {
  font-size: 10px;
  font-weight: 500;
  color: var(--text-secondary);
  letter-spacing: 0.01em;
  white-space: nowrap;
}

.agent-label {
  color: var(--accent);
  font-weight: 600;
}

.mood-label {
  color: var(--text-primary);
  font-weight: 600;
}

.time-label {
  font-weight: 600;
  color: var(--text-primary);
  font-variant-numeric: tabular-nums;
  font-size: 11px;
}
</style>
