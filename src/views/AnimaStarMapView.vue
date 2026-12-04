<script setup lang="ts">
//! L7 用户可见层 — 记忆星图窗口（玻璃天文台 v2.0）
//! 职责: 装配 useStarMap 组合式 + 玻璃标题栏/缩放控件/详情卡/自动隐藏时间轴/帮助面板/空状态/加载态
//! 规则: R3.4.3, R5.2.3, R8.6.4, 设计系统 Token（禁硬编码色值/字号）

import { ref, computed, onMounted, onUnmounted } from 'vue'
import type { GraphNode } from '@/api/anima'

import { useStarMap } from '@/composables/useStarMap'
import ConfigDegradedBanner from '@/components/ConfigDegradedBanner.vue'
import WindowControls from '@/components/WindowControls.vue'
import { configDegraded, configWriteFailed } from '@/api/rpc'
import { truncateText } from '@/core/text'

const canvasRef = ref<HTMLCanvasElement | null>(null)
const sm = useStarMap(canvasRef)

// ── 窗口控制 ──
// 按钮本体在 WindowControls 组件（close-action="hide"：重开秒开，保留星图状态）

// ── 派生状态 ──
const detailNode = computed(() => sm.detailNode.value)
const memoryCount = computed(() => sm.nodes.value.length)
// 降级 banner（fixed top=48）出现时给详情卡让位，避免叠压；双行（含「最近一次保存未生效」副行）再让位更多
const detailTop = computed(() => {
  if (!configDegraded.value) return undefined
  return configWriteFailed.value ? 'calc(48px + 72px)' : 'calc(48px + 48px)'
})
const showEmpty = computed(() => sm.nodes.value.length === 0 && !sm.loading.value && !sm.error.value)

const selectedLabel = computed(() =>
  sm.selectedIds.value.length > 0 ? `${sm.selectedIds.value.length} 个节点已选中` : '',
)

const timelinePercent = computed(() => {
  const max = sm.timelineMax.value
  if (max === 0) return 0
  const cutoff = sm.cutoffTime.value
  return cutoff === null ? 100 : Math.round((cutoff / max) * 100)
})

// ── 标题栏交互 ──
function toggleHelp() {
  sm.showHelp.value = !sm.showHelp.value
}
function closeHelp() {
  sm.showHelp.value = false
}
function toggleColorBlind() {
  sm.colorBlind.value = !sm.colorBlind.value
}
function toggleArchive() {
  sm.showArchived.value = !sm.showArchived.value
  sm.reload()
}
function closeDetail() {
  sm.detailNode.value = null
}

/// Esc 关闭帮助面板/取消选中/关闭详情（canvas 失焦时也能生效；
/// 与 useStarMap 的 onKeydown 共用同一批 ref，重复触发幂等无副作用）
function onWindowKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    sm.showHelp.value = false
    sm.selectedIds.value = []
    sm.detailNode.value = null
    sm.focusId.value = ''
  }
}

// ── 时间轴自动隐藏（鼠标靠近底部 40px 显示，离开 3s 后滑出）──
const timelineVisible = ref(false)
const timelineDragging = ref(false)
let timelineHideTimer: ReturnType<typeof setTimeout> | null = null
let wasInZone = false
let lastClientY = window.innerHeight

function showTimeline() {
  if (timelineHideTimer) {
    clearTimeout(timelineHideTimer)
    timelineHideTimer = null
  }
  timelineVisible.value = true
}

function hideTimelineAfterDelay() {
  if (timelineHideTimer) clearTimeout(timelineHideTimer)
  timelineHideTimer = setTimeout(() => {
    // 计时结束时鼠标若仍停留在底部 40px 区域（如拖完滑块未移动）则保持显示
    if (!timelineDragging.value && window.innerHeight - lastClientY > 40) {
      timelineVisible.value = false
    }
  }, 3000)
}

function onStageMouseMove(e: MouseEvent) {
  lastClientY = e.clientY
  const nearBottom = window.innerHeight - e.clientY <= 40
  if (nearBottom) {
    wasInZone = true
    showTimeline()
  } else if (wasInZone) {
    wasInZone = false
    hideTimelineAfterDelay()
  }
}

function onShellMouseLeave() {
  lastClientY = 0 // 视作鼠标在窗口顶部 → 计时结束后必然滑出
  wasInZone = false
  if (!timelineDragging.value) hideTimelineAfterDelay()
}

function onTimelinePointerDown() {
  timelineDragging.value = true
  showTimeline()
}
function onTimelinePointerUp() {
  timelineDragging.value = false
  hideTimelineAfterDelay()
}

// ── 时间轴输入 ──
function onTimelineInput(e: Event) {
  const v = Number((e.target as HTMLInputElement).value)
  sm.scrubTimeline(v)
}

// ── 格式化辅助 ──
function typeLabel(t: string): string {
  switch (t) {
    case 'Episodic':
      return '经历'
    case 'Semantic':
      return '知识'
    case 'Procedural':
      return '技能'
    case 'Dream':
      return '梦境'
    default:
      return t
  }
}

function formatTime(ts: number): string {
  const d = new Date(ts)
  const mm = String(d.getMonth() + 1).padStart(2, '0')
  const dd = String(d.getDate()).padStart(2, '0')
  const hh = String(d.getHours()).padStart(2, '0')
  const mi = String(d.getMinutes()).padStart(2, '0')
  return `${mm}/${dd} ${hh}:${mi}`
}

/// 情绪环形指示器填充比例：valence ∈ [-1,1] → [0,100]%
function emotionRingPercent(n: GraphNode): number {
  return Math.round(((n.valence + 1) / 2) * 100)
}

/// 详情卡正文最多 80 字（服务端已截 60 字，此处兜底）；截断实现统一走 core/text
const truncatedContent = (c: string): string => truncateText(c, 80)

const shortcuts = [
  { keys: '点击节点', label: '选中 · 显示详情' },
  { keys: '双击节点', label: '展开联想涟漪' },
  { keys: '拖拽空白', label: '平移星图' },
  { keys: '滚轮', label: '缩放（光标锚点）' },
  { keys: '双击空白', label: '缩放复位' },
  { keys: 'Shift+拖拽', label: '框选多个节点' },
  { keys: 'Delete', label: '删除选中节点' },
  { keys: 'Esc', label: '取消选中 · 关闭详情' },
  { keys: '方向键', label: '切换焦点节点' },
  { keys: '时间轴', label: '裁剪时间范围' },
]

// ── 生命周期 ──
// 主题切换由 main.ts initTheme 全局维护 html class（每个窗口 bootstrap 时应用并监听
// config://changed）；useStarMap 内部也监听 theme 变化做缓存失效+重绘，此处不再重复。
onMounted(() => {
  window.addEventListener('keydown', onWindowKeydown)
})

onUnmounted(() => {
  window.removeEventListener('keydown', onWindowKeydown)
  if (timelineHideTimer) clearTimeout(timelineHideTimer)
})
</script>

<template>
  <div class="starmap-shell window-root" @mousemove="onStageMouseMove" @mouseleave="onShellMouseLeave">
    <!-- ConfigManager 降级 banner（避开顶部 36px 标题栏，与 Hub/Chat/Console 一致用 48） -->
    <!-- 2026-09-22 起本窗口**确有** config IPC 调用（useStarMap 逐键读 `anima.starmap.*`），
         banner 由「冗余预防」转为必需：ConfigManager 降级时星图会静默回落到内置默认值 -->
    <ConfigDegradedBanner :top="48" />

    <!-- 画布（全屏底层） -->
    <canvas ref="canvasRef" class="starmap-canvas" />

    <!-- 总开关关闭（`anima.starmap.enabled=false`）：只提示、不销毁数据/循环——
         开关是「不打扰」语义，重开需回设置页；此处不做自动关窗（用户可能正在看已加载的图） -->
    <div v-if="!sm.enabled.value" class="disabled-hint">
      <div class="empty-title">记忆星图已关闭</div>
      <div class="empty-sub">在设置 → 记忆 中重新开启「记忆星图」后，此处会自动恢复</div>
    </div>

    <!-- 空状态：三组微弱星座 + 呼唤文案 -->
    <div v-if="showEmpty" class="empty-state">
      <svg class="constellation constellation-a" viewBox="0 0 120 80" aria-hidden="true">
        <line x1="8" y1="44" x2="52" y2="20" />
        <line x1="52" y1="20" x2="92" y2="36" />
        <line x1="52" y1="20" x2="40" y2="62" />
        <line x1="92" y1="36" x2="114" y2="70" />
        <circle cx="8" cy="44" r="2.4" />
        <circle cx="52" cy="20" r="3" />
        <circle cx="92" cy="36" r="2" />
        <circle cx="40" cy="62" r="2.4" />
        <circle cx="114" cy="70" r="1.8" />
      </svg>
      <svg class="constellation constellation-b" viewBox="0 0 110 90" aria-hidden="true">
        <line x1="14" y1="26" x2="58" y2="16" />
        <line x1="58" y1="16" x2="96" y2="40" />
        <line x1="58" y1="16" x2="66" y2="72" />
        <line x1="96" y1="40" x2="78" y2="66" />
        <circle cx="14" cy="26" r="2.2" />
        <circle cx="58" cy="16" r="3.2" />
        <circle cx="96" cy="40" r="2.6" />
        <circle cx="66" cy="72" r="2.2" />
        <circle cx="78" cy="66" r="1.8" />
      </svg>
      <svg class="constellation constellation-c" viewBox="0 0 130 70" aria-hidden="true">
        <line x1="10" y1="30" x2="46" y2="14" />
        <line x1="46" y1="14" x2="88" y2="24" />
        <line x1="46" y1="14" x2="56" y2="58" />
        <line x1="88" y1="24" x2="122" y2="12" />
        <line x1="88" y1="24" x2="108" y2="52" />
        <circle cx="10" cy="30" r="2.2" />
        <circle cx="46" cy="14" r="3" />
        <circle cx="88" cy="24" r="2.6" />
        <circle cx="56" cy="58" r="2.2" />
        <circle cx="122" cy="12" r="2" />
        <circle cx="108" cy="52" r="1.8" />
      </svg>
      <div class="empty-text">
        <div class="empty-title">记忆星空还是一片黑暗</div>
        <div class="empty-sub">与夜璃对话，点亮第一颗星</div>
      </div>
    </div>

    <!-- 加载中：三点呼吸 -->
    <div v-if="sm.loading.value" class="stage-loading" aria-label="正在读取记忆">
      <span class="load-dot" /><span class="load-dot" /><span class="load-dot" />
    </div>

    <!-- 加载失败 -->
    <div v-if="sm.error.value && !sm.loading.value" class="stage-error">
      <div class="empty-title">记忆星图加载失败</div>
      <div class="empty-sub">{{ sm.error.value }}</div>
      <button class="glass-btn stage-error-btn" @click="sm.reload()">重试</button>
    </div>

    <!-- 标题栏（z=20 玻璃） -->
    <header class="starmap-titlebar">
      <div class="titlebar-title">
        <span class="title-dot" />✦ 夜璃 · 记忆星图
      </div>
      <div class="titlebar-actions">
        <span class="count-badge">{{ memoryCount }} 颗记忆</span>
        <span v-if="selectedLabel" class="selection-count">{{ selectedLabel }}</span>
        <button class="glass-btn icon" title="快捷键帮助" aria-label="快捷键帮助" @click="toggleHelp">?</button>
        <button
          class="glass-btn"
          :class="{ active: sm.colorBlind.value }"
          title="色盲友好模式（蓝/橙双极）"
          @click="toggleColorBlind"
        >
          ♿ 色盲
        </button>
        <button
          class="glass-btn"
          :class="{ active: sm.showArchived.value }"
          title="显示已归档记忆"
          @click="toggleArchive"
        >
          归档
        </button>
        <button v-if="sm.selectedIds.value.length > 0" class="glass-btn danger" @click="sm.deleteSelected()">
          删除所选
        </button>
        <button v-if="sm.error.value" class="glass-btn warn" @click="sm.reload()">重试</button>
        <span class="titlebar-sep" />
        <WindowControls maximizable close-action="hide" />
      </div>
    </header>

    <!-- 缩放控件（z=10 右下角） -->
    <div class="zoom-controls">
      <button class="zoom-btn" title="放大" aria-label="放大" @click="sm.zoomIn()">+</button>
      <button class="zoom-btn" title="适配视图" aria-label="适配视图" @click="sm.zoomToFit()">⊙</button>
      <button class="zoom-btn" title="缩小" aria-label="缩小" @click="sm.zoomOut()">−</button>
    </div>

    <!-- 详情卡（z=10 玻璃） -->
    <aside v-if="detailNode" class="detail-card" :style="{ top: detailTop }">
      <div class="detail-accent" />
      <div class="detail-title">{{ truncatedContent(detailNode.content) }}</div>
      <div class="detail-meta">
        <span class="type-chip">{{ typeLabel(detailNode.memoryType) }}</span>
        <span
          class="emotion-ring"
          :style="{ '--ring-fill': emotionRingPercent(detailNode) + '%' }"
          :title="`情绪 ${detailNode.valence.toFixed(2)} / ${detailNode.arousal.toFixed(2)}`"
        >
          <span class="emotion-ring-inner" />
        </span>
        <span class="meta-item">保留度 {{ (detailNode.retention * 100).toFixed(0) }}%</span>
      </div>
      <div v-if="detailNode.tags.length" class="detail-tags">
        <span v-for="t in detailNode.tags" :key="t" class="tag-chip">{{ t }}</span>
      </div>
      <div class="detail-foot">
        <span>访问 {{ detailNode.accessCount }} 次</span>
        <span>连接度 {{ detailNode.degree }}</span>
        <span>{{ formatTime(detailNode.createdAt) }}</span>
      </div>
      <button class="glass-btn close-detail" @click="closeDetail">Esc 关闭</button>
    </aside>

    <!-- 时间轴 grab 手柄（始终可见） -->
    <div class="timeline-grab-handle" :class="{ visible: timelineVisible }" title="时间轴" @mouseenter="showTimeline" />

    <!-- 时间轴（z=5 底部自动隐藏） -->
    <footer
      class="starmap-timeline"
      :class="{ visible: timelineVisible }"
      @pointerdown="onTimelinePointerDown"
      @pointerup="onTimelinePointerUp"
      @pointercancel="onTimelinePointerUp"
    >
      <input
        type="range"
        min="0"
        :max="sm.timelineMax.value || 1"
        step="1"
        :value="timelinePercent === 100 ? sm.timelineMax.value || 1 : sm.cutoffTime.value ?? 0"
        class="timeline-slider"
        @input="onTimelineInput"
      />
      <div class="timeline-labels">
        <span>最早</span>
        <span>{{ timelinePercent }}% 时间范围</span>
        <span>现在</span>
      </div>
    </footer>

    <!-- 帮助面板（z=30 居中玻璃卡） -->
    <div v-if="sm.showHelp.value" class="help-overlay" @click.self="closeHelp">
      <div class="help-panel" role="dialog" aria-label="键盘快捷键">
        <div class="help-title">键盘快捷键</div>
        <div class="help-grid">
          <div v-for="s in shortcuts" :key="s.keys" class="help-item">
            <kbd class="help-key">{{ s.keys }}</kbd>
            <span class="help-label">{{ s.label }}</span>
          </div>
        </div>
        <button class="glass-btn help-close" @click="closeHelp">Esc 关闭</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.starmap-shell {
  position: relative;
  width: 100vw;
  height: 100vh;
  overflow: hidden; /* 裁剪标题栏/画布到圆角形状（需透明窗口） */
  background: var(--starmap-void);
  color: var(--text-primary);
  /* 玻璃窗口边缘：16px 圆角 + 0.5px 描边 + 顶部 rim light + 内阴影（对齐 settings 玻璃卡片） */
  border: 0.5px solid var(--starmap-glass-border);
  border-radius: var(--radius-xl); /* 16px — 对齐 settings 窗口 */
  box-shadow:
    inset 0 0.5px 0 var(--glass-rim-light),
    inset 0 0 18px rgba(0, 0, 0, 0.12);
}

/* ── 画布（全屏底层） ── */
.starmap-canvas {
  position: absolute;
  inset: 0;
  z-index: 0;
  width: 100%;
  height: 100%;
  outline: none;
  cursor: grab;
  touch-action: none;
}
.starmap-canvas:active {
  cursor: grabbing;
}

/* ── 标题栏（z=20 玻璃） ── */
.starmap-titlebar {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  z-index: 20;
  display: flex;
  align-items: center;
  justify-content: space-between;
  height: 36px; /* 对齐 settings/chat 的 top-bar 标准高度 */
  padding: 0 var(--spacing-md);
  background: var(--starmap-glass); /* 0.85 alpha：深色画布上的刻意偏离，保证工具栏可读性（全局玻璃 0.50） */
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border-bottom: 0.5px solid var(--border-subtle);
  -webkit-app-region: drag;
  user-select: none;
}

.titlebar-title {
  display: flex;
  align-items: center;
  gap: var(--spacing-sm);
  font: var(--text-body-sm); /* T1 档标题，对齐 settings top-bar 字号 */
  font-family: var(--font-display);
  font-weight: 600;
  color: var(--text-primary);
  white-space: nowrap;
}

/* 标题圆点脉冲：opacity 0.6→1→0.6，3s 循环 */
.title-dot {
  width: 8px;
  height: 8px;
  border-radius: var(--radius-full);
  background: linear-gradient(135deg, var(--starmap-node-pos), var(--starmap-node-neg));
  animation: titleDotPulse 3s ease-in-out infinite;
}
@keyframes titleDotPulse {
  0%,
  100% {
    opacity: 0.6;
  }
  50% {
    opacity: 1;
  }
}

.titlebar-actions {
  display: flex;
  align-items: center;
  gap: var(--spacing-xs);
  -webkit-app-region: no-drag;
}

.count-badge {
  padding: 2px var(--spacing-sm);
  border-radius: var(--radius-full);
  background: var(--starmap-badge-bg);
  color: var(--starmap-badge-text);
  font: var(--text-body-sm);
  white-space: nowrap;
}

.selection-count {
  font: var(--text-label-sm);
  color: var(--starmap-node-pos);
  margin-right: var(--spacing-xs);
  white-space: nowrap;
}

.titlebar-sep {
  width: 1px;
  height: var(--spacing-md);
  background: var(--border-subtle);
  margin: 0 var(--spacing-xs);
}

/* 窗口控制按钮样式统一在 WindowControls 组件（主界面同款去边框） */

/* ── 玻璃按钮 ── */
.glass-btn {
  border: 0.5px solid var(--panel-border);
  border-radius: var(--radius-md);
  background: var(--btn-glass-bg);
  color: var(--text-secondary);
  font: var(--text-label-caps);
  padding: 3px var(--spacing-sm);
  cursor: pointer;
  white-space: nowrap;
  transition:
    background var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    border-color var(--duration-fast) var(--ease-smooth);
}
.glass-btn:hover {
  background: var(--btn-glass-hover);
  color: var(--text-primary);
}
.glass-btn.active {
  border-color: var(--yeli-accent);
  color: var(--yeli-text-accent);
}
.glass-btn.danger {
  color: var(--clr-error);
}
.glass-btn.danger:hover {
  border-color: var(--clr-error);
}
.glass-btn.warn {
  color: var(--status-warning);
}
.glass-btn.icon {
  min-width: var(--spacing-lg);
  padding: 3px var(--spacing-xs);
  font: var(--text-body-md);
  line-height: 1;
}
.glass-btn:focus-visible,
.zoom-btn:focus-visible {
  outline: 2px solid var(--yeli-accent-glow);
  outline-offset: 2px;
}

/* ── 缩放控件（z=10 右下角） ── */
.zoom-controls {
  position: absolute;
  right: var(--spacing-md);
  bottom: var(--spacing-lg);
  z-index: 10;
  display: flex;
  flex-direction: column;
  gap: var(--spacing-xs);
}
.zoom-btn {
  width: var(--spacing-xl); /* 32px */
  height: var(--spacing-xl);
  border-radius: var(--radius-full);
  border: 0.5px solid var(--panel-border);
  background: var(--starmap-zoom-btn-bg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  color: var(--text-secondary);
  font: var(--text-body-md);
  line-height: 1;
  cursor: pointer;
  display: flex;
  align-items: center;
  justify-content: center;
  transition:
    background var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    box-shadow var(--duration-fast) var(--ease-smooth);
}
.zoom-btn:hover {
  background: var(--starmap-glass-hover);
  color: var(--yeli-text-accent);
  box-shadow: 0 0 12px var(--yeli-accent-glow);
}

/* ── 空状态（z=1） ── */
.empty-state {
  position: absolute;
  inset: 0;
  z-index: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  pointer-events: none;
}

.constellation {
  position: absolute;
  width: 120px;
  height: 80px;
  opacity: 0.15;
  animation: emptyBreath 4s ease-in-out infinite;
}
.constellation line {
  stroke: var(--starmap-empty-glow);
  stroke-width: 1;
}
.constellation circle {
  fill: var(--starmap-empty-star);
}
.constellation-a {
  top: 30%;
  left: 28%;
  transform: translate(-50%, -50%);
}
.constellation-b {
  top: 34%;
  left: 70%;
  width: 110px;
  height: 90px;
  animation-delay: 1.3s;
  transform: translate(-50%, -50%);
}
.constellation-c {
  top: 60%;
  left: 46%;
  width: 130px;
  height: 70px;
  animation-delay: 2.6s;
  transform: translate(-50%, -50%);
}
@keyframes emptyBreath {
  0%,
  100% {
    opacity: 0.15;
  }
  50% {
    opacity: 0.3;
  }
}

.empty-text {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--spacing-xs);
}
.empty-title {
  font: var(--text-body-md);
  font-weight: 600;
  color: var(--text-primary);
  text-align: center;
}
.empty-sub {
  font: var(--text-body-sm);
  color: var(--text-tertiary);
  text-align: center;
}

/* ── 加载态 / 失败态（z=1） ── */
.stage-loading {
  position: absolute;
  top: 50%;
  left: 50%;
  transform: translate(-50%, -50%);
  z-index: 1;
  display: flex;
  align-items: center;
  gap: var(--spacing-sm);
  pointer-events: none;
}
.load-dot {
  width: 6px;
  height: 6px;
  border-radius: var(--radius-full);
  background: var(--yeli-accent);
  animation: loadDotPulse 1.2s ease-in-out infinite;
}
.load-dot:nth-child(2) {
  animation-delay: 0.2s;
}
.load-dot:nth-child(3) {
  animation-delay: 0.4s;
}
@keyframes loadDotPulse {
  0%,
  100% {
    transform: scale(0.6);
    opacity: 0.45;
  }
  50% {
    transform: scale(1);
    opacity: 1;
  }
}

.stage-error {
  position: absolute;
  top: 50%;
  left: 50%;
  transform: translate(-50%, -50%);
  z-index: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--spacing-sm);
  max-width: 320px;
}

/* 总开关关闭提示（z=2：盖住画布但不遮标题栏 z=20 / 时间轴 z=5；
   底色复用画布 token——不硬编码色值，亮/暗主题各自跟随；覆盖已加载星图避免「文字浮在星空上」） */
.disabled-hint {
  position: absolute;
  inset: 0;
  z-index: 2;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: var(--spacing-sm);
  background: var(--starmap-bg);
  pointer-events: none;
}
.stage-error-btn {
  margin-top: var(--spacing-xs);
}

/* ── 详情卡（z=10 玻璃） ── */
.detail-card {
  position: absolute;
  top: calc(36px + var(--spacing-sm)); /* 36px 标题栏下方 8px */
  right: var(--spacing-md);
  z-index: 10;
  width: 280px;
  max-height: 320px;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: var(--spacing-sm);
  padding: var(--spacing-md);
  background: var(--starmap-glass); /* 0.85 alpha：深色画布上的刻意偏离 */
  border: 0.5px solid var(--starmap-glass-border);
  border-radius: var(--radius-lg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  box-shadow: var(--panel-shadow-in), 0 0 10px rgba(255, 255, 255, 0.03), var(--panel-shadow-out);
  animation: detailSlideIn var(--duration-normal) var(--ease-spring);
}
@keyframes detailSlideIn {
  from {
    opacity: 0;
    transform: translateX(12px);
  }
  to {
    opacity: 1;
    transform: translateX(0);
  }
}

/* 顶部 2px accent 渐变线 */
.detail-accent {
  position: absolute;
  top: 0;
  left: var(--spacing-md);
  right: var(--spacing-md);
  height: 2px;
  border-radius: 0 0 var(--radius-sm) var(--radius-sm);
  background: linear-gradient(90deg, var(--starmap-accent-line), transparent);
  pointer-events: none;
}

.detail-title {
  font: var(--text-body-sm);
  line-height: 1.5;
  color: var(--text-primary);
  display: -webkit-box;
  -webkit-line-clamp: 3;
  -webkit-box-orient: vertical;
  overflow: hidden;
  word-break: break-word;
}

.detail-meta {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: var(--spacing-xs);
  font: var(--text-label-sm);
  color: var(--text-secondary);
}

.type-chip,
.tag-chip {
  border-radius: var(--radius-full);
  padding: 1px var(--spacing-sm);
  font: var(--text-label-sm);
  background: var(--interactive-secondary);
  color: var(--text-secondary);
}

/* 情绪环形指示器：conic-gradient 弧长 = valence，中心用玻璃色覆盖 */
.emotion-ring {
  position: relative;
  width: 22px;
  height: 22px;
  border-radius: var(--radius-full);
  background: conic-gradient(var(--yeli-accent) var(--ring-fill, 0%), var(--starmap-glass-border) 0);
  flex-shrink: 0;
}
.emotion-ring-inner {
  position: absolute;
  inset: 3px;
  border-radius: var(--radius-full);
  background: var(--starmap-glass);
}

.detail-tags {
  display: flex;
  flex-wrap: wrap;
  gap: var(--spacing-xs);
}

.detail-foot {
  display: flex;
  flex-wrap: wrap;
  gap: var(--spacing-sm);
  font: var(--text-label-sm);
  color: var(--text-tertiary);
  padding-top: var(--spacing-xs);
  border-top: 0.5px solid var(--border-subtle);
}

.close-detail {
  align-self: flex-end;
}

/* ── 时间轴 grab 手柄（始终可见） ── */
.timeline-grab-handle {
  position: absolute;
  bottom: 6px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 6;
  width: 12px;
  height: 3px;
  border-radius: var(--radius-full);
  background: var(--starmap-timeline-handle);
  cursor: pointer;
  transition: background var(--duration-fast) var(--ease-smooth);
}
.timeline-grab-handle:hover {
  background: var(--icon-secondary);
}

/* ── 时间轴（z=5 底部自动隐藏） ── */
.starmap-timeline {
  position: absolute;
  left: 0;
  right: 0;
  bottom: 0;
  z-index: 5;
  display: flex;
  flex-direction: column;
  gap: var(--spacing-xs);
  padding: var(--spacing-sm) var(--spacing-md) var(--spacing-md);
  background: var(--starmap-glass); /* 0.85 alpha：深色画布上的刻意偏离 */
  border: 0.5px solid var(--starmap-glass-border);
  border-bottom: none;
  border-radius: var(--radius-lg) var(--radius-lg) 0 0;
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  transform: translateY(100%);
  transition: transform 400ms var(--ease-smooth);
}
.starmap-timeline.visible {
  transform: translateY(0);
}

.timeline-slider {
  width: 100%;
  accent-color: var(--yeli-accent);
  cursor: pointer;
}
.timeline-slider:hover {
  accent-color: var(--yeli-text-accent);
}

.timeline-labels {
  display: flex;
  justify-content: space-between;
  font: var(--text-label-sm);
  color: var(--text-tertiary);
}

/* ── 帮助面板（z=30 居中玻璃卡） ── */
.help-overlay {
  position: absolute;
  inset: 0;
  z-index: 30;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--overlay-bg);
}
.help-panel {
  width: 440px;
  max-width: calc(100vw - var(--spacing-2xl));
  max-height: 70vh;
  overflow-y: auto;
  padding: var(--spacing-md) var(--spacing-lg);
  background: var(--starmap-glass); /* 0.85 alpha：深色画布上的刻意偏离 */
  border: 0.5px solid var(--starmap-glass-border);
  border-radius: var(--radius-lg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  box-shadow: var(--panel-shadow-in), 0 0 10px rgba(255, 255, 255, 0.03), var(--panel-shadow-out);
  display: flex;
  flex-direction: column;
  gap: var(--spacing-md);
  animation: helpPopIn var(--duration-normal) var(--ease-spring);
}
@keyframes helpPopIn {
  from {
    opacity: 0;
    transform: scale(0.96);
  }
  to {
    opacity: 1;
    transform: scale(1);
  }
}
.help-title {
  font: var(--text-body-md);
  font-weight: 600;
  color: var(--text-primary);
}
.help-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: var(--spacing-sm) var(--spacing-md);
}
.help-item {
  display: flex;
  align-items: baseline;
  gap: var(--spacing-xs);
  min-width: 0;
}
.help-key {
  flex-shrink: 0;
  padding: 1px var(--spacing-xs);
  border-radius: var(--radius-sm);
  border: 0.5px solid var(--border-subtle);
  background: var(--interactive-secondary);
  color: var(--text-secondary);
  font: var(--text-label-sm);
  font-family: var(--font-mono);
}
.help-label {
  font: var(--text-body-sm);
  color: var(--text-secondary);
  min-width: 0;
}
.help-close {
  align-self: flex-end;
}

/* ── 无障碍：尊重减少动效偏好 ── */
@media (prefers-reduced-motion: reduce) {
  .title-dot,
  .constellation,
  .load-dot,
  .detail-card,
  .help-panel {
    animation: none;
  }
  .starmap-timeline {
    transition: none;
  }
}
</style>

