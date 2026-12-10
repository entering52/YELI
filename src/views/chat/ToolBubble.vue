<!--
  ToolBubble — 消息流中的工具组卡片（2026-08-22 原型重构）
  位置：用户气泡之后、AI 文本气泡之前；连续工具调用由 MessageList 归并为一组传入。
  头部单行摘要（状态图标 + 标签 + 结果首行 + 步数）；running 期间实时展开时间线，
  用户能看到每步 spinner→✓ 的推进；结束后自动收起（大段工具输出不直接铺开），
  点击头部可再展开完整时间线；每步的完整输出（成功）/ 错误详情（失败）按需再展开。
-->
<script setup lang="ts">
import { ref, computed, watch } from 'vue'
import type { ToolEntry } from '@/core/chatFlow'
import CollapseReveal from '@/components/CollapseReveal.vue'

const props = defineProps<{
  /** 一组连续工具调用（MessageList 渲染段归并，顺序即时间线） */
  tools: ToolEntry[]
}>()

const anyRunning = computed(() => props.tools.some(t => t.status === 'running'))
const anyFailed = computed(() => props.tools.some(t => t.status === 'failed'))
const last = computed(() => props.tools[props.tools.length - 1])

/** 组标签：running 跟踪最后一个工具；结束后给总量概览（原型：N 个工具 · name） */
const label = computed(() =>
  anyRunning.value ? `正在调用 ${last.value.name}` : `${props.tools.length} 个工具 · ${last.value.name}`
)

/** 头部摘要：最后一个工具的结果首行（≤60 字符省略）——大段代码/日志只露一行 */
const headSummary = computed(() => {
  const d = last.value.detail.trim()
  if (!d) return anyFailed.value ? '失败' : '完成'
  const line = d.split('\n')[0].trim()
  return line.length > 60 ? `${line.slice(0, 60)}…` : line
})

/** 每工具行摘要：结果首行（≤60 字符省略） */
const SUMMARY_MAX = 60
const lineSummary = (t: ToolEntry): string => {
  if (t.status === 'running') return ''
  const d = t.detail.trim()
  if (!d) return t.status === 'failed' ? '失败' : '完成'
  const line = d.split('\n')[0].trim()
  return line.length > SUMMARY_MAX ? `${line.slice(0, SUMMARY_MAX)}…` : line
}

/** 结果是否有「摘要行装不下」的部分：多行，或首行超长。成功 / 失败一视同仁——
 *  成功工具的大段输出同样要能展开看，而不是只留一行 */
const hasMoreDetail = (t: ToolEntry): boolean => {
  if (t.status === 'running') return false
  const d = t.detail.trim()
  if (!d) return false
  // 失败详情哪怕只有一行也保留入口（此前行为）；成功输出只在摘要装不下时给入口
  if (t.status === 'failed') return true
  return d.includes('\n') || d.length > SUMMARY_MAX
}
const detailToggleText = (t: ToolEntry): string => {
  const open = detailShown.value.has(t.id)
  if (t.status === 'failed') return open ? '收起错误详情' : '查看错误详情'
  return open ? '收起输出' : '查看输出'
}

// ── 展开/收起 ──
// running 期间实时展开时间线（每步状态可见）；running→结束 自动收起回摘要行。
// 用户在结束后手动展开的，保持其选择不动。
const expanded = ref(false)
watch(anyRunning, (running, was) => {
  if (running) expanded.value = true
  else if (was) expanded.value = false
}, { immediate: true })

const toggle = () => {
  if (!anyRunning.value) expanded.value = !expanded.value
}

/** 详情（成功输出 / 错误详情）展开状态（按工具 id 独立记录） */
const detailShown = ref<Set<string>>(new Set())
const toggleDetail = (id: string) => {
  const next = new Set(detailShown.value)
  if (next.has(id)) next.delete(id)
  else next.add(id)
  detailShown.value = next
}

// ── 图标（lucide 风格内联 SVG）──
const UI_CHECK = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6 9 17l-5-5"/></svg>'
const UI_X = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>'
const UI_CHEVRON_DOWN = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>'
</script>

<template>
  <div class="tool-group">
    <button
      class="tg-head"
      :class="{ 'is-running': anyRunning }"
      @click="toggle"
      :title="anyRunning ? undefined : (expanded ? '收起' : '展开工具详情')"
    >
      <span class="tg-icon">
        <span v-if="anyRunning" class="tg-spinner"></span>
        <span v-else-if="anyFailed" class="icon-wrap is-error" v-html="UI_X"></span>
        <span v-else class="icon-wrap is-ok" v-html="UI_CHECK"></span>
      </span>
      <span class="tg-label">{{ label }}</span>
      <span v-if="anyRunning" class="tg-live shimmer-text">执行中…</span>
      <span v-else class="tg-summary" :class="{ 'is-error': anyFailed }">{{ headSummary }}</span>
      <span v-if="!anyRunning" class="tg-steps">
        <span class="icon-wrap tg-chevron" :class="{ 'is-collapsed': !expanded }" v-html="UI_CHEVRON_DOWN"></span>
        {{ tools.length }} 步
      </span>
    </button>

    <CollapseReveal :open="expanded">
      <div class="tg-body">
        <div v-for="t in tools" :key="t.id" class="tool-line" :class="`tl-${t.status}`">
          <span class="tl-icon">
            <span v-if="t.status === 'running'" class="tg-spinner"></span>
            <span v-else-if="t.status === 'failed'" class="icon-wrap is-error" v-html="UI_X"></span>
            <span v-else class="icon-wrap is-ok" v-html="UI_CHECK"></span>
          </span>
          <div class="tl-content">
            <div class="tl-title">
              <code class="tl-name">{{ t.name }}</code>
              <span v-if="t.argsBrief" class="tl-args">{{ t.argsBrief }}</span>
            </div>
            <div v-if="lineSummary(t)" class="tl-summary" :class="{ 'is-error': t.status === 'failed' }">
              {{ lineSummary(t) }}
            </div>
            <div v-if="hasMoreDetail(t)" class="tl-detail" :class="t.status === 'failed' ? 'is-error' : 'is-ok'">
              <button class="tl-detail-toggle" :aria-expanded="detailShown.has(t.id)" @click="toggleDetail(t.id)">
                {{ detailToggleText(t) }}
              </button>
              <CollapseReveal :open="detailShown.has(t.id)">
                <pre class="code-block">{{ t.detail }}</pre>
              </CollapseReveal>
            </div>
          </div>
        </div>
      </div>
    </CollapseReveal>
  </div>
</template>

<style scoped>
/* ── 组卡片（原型 glass-soft：柔和玻璃层 + 0.5px 描边）── */
.tool-group {
  display: flex; flex-direction: column;
  max-width: 85%;
  padding: 10px 12px;
  border-radius: var(--radius-xl);
  background: var(--chat-tool-bg);
  border: 0.5px solid var(--chat-tool-border);
  color: var(--ai-text-color);
  font-size: 12px; line-height: 1.5;
}

/* 头部：单行摘要（图标 + 标签 + 首行结果 + 步数） */
.tg-head {
  display: flex; align-items: center; gap: 8px;
  width: 100%; text-align: left;
  background: none; border: none; padding: 0;
  color: inherit; font: inherit; cursor: pointer;
}
.tg-head.is-running { cursor: default; }

.tg-icon { flex-shrink: 0; width: 13px; height: 13px; display: flex; align-items: center; justify-content: center; }
.tg-icon .icon-wrap, .tl-icon .icon-wrap { width: 13px; height: 13px; display: flex; }
.tg-icon .icon-wrap svg, .tl-icon .icon-wrap svg { width: 100%; height: 100%; }
.icon-wrap.is-ok { color: var(--status-success); }
.icon-wrap.is-error { color: var(--clr-error); }

.tg-spinner {
  width: 13px; height: 13px;
  border: 1.5px solid var(--border-subtle);
  border-top-color: var(--yeli-accent);
  border-radius: 50%;
  animation: tg-spin 0.8s linear infinite;
}
@keyframes tg-spin { to { transform: rotate(360deg); } }

.tg-label { flex-shrink: 0; font-weight: 600; color: var(--text-secondary); }

/* running 时的「执行中…」流光（原型 shimmer-text） */
.tg-live {
  flex-shrink: 0; font-size: 11px;
  background: linear-gradient(90deg,
    color-mix(in srgb, var(--text-color) 35%, transparent) 25%,
    var(--text-color) 50%,
    color-mix(in srgb, var(--text-color) 35%, transparent) 75%);
  background-size: 200% 100%;
  -webkit-background-clip: text; background-clip: text;
  color: transparent;
  animation: tg-shimmer 1.8s linear infinite;
}
@keyframes tg-shimmer {
  0% { background-position: 200% 0; }
  100% { background-position: -200% 0; }
}

.tg-summary {
  flex: 1; min-width: 0;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  font-size: 11px; color: var(--text-tertiary);
}
.tg-summary.is-error, .tl-summary.is-error { color: var(--clr-error); }

.tg-steps {
  margin-left: auto; flex-shrink: 0;
  display: inline-flex; align-items: center; gap: 2px;
  font-size: 10px; color: var(--text-tertiary);
}
.tg-steps .icon-wrap { width: 12px; height: 12px; display: flex; }
.tg-steps .icon-wrap svg { width: 100%; height: 100%; }
/* 收起态箭头旋转而非换图标，与折叠体的高度揭示共用同一条时间线 */
.tg-chevron { transition: transform var(--duration-fast) var(--ease-out); }
.tg-chevron.is-collapsed { transform: rotate(-90deg); }

/* ── 时间线（原型 tool-line：左缘竖线串联各步，图标骑在线上）── */
.tg-body { margin-top: 8px; }
.tool-line { position: relative; display: flex; gap: 10px; padding: 3px 0 3px 2px; }
.tool-line::before {
  content: ""; position: absolute;
  left: 8px; top: 22px; bottom: -6px; width: 1px;
  background: color-mix(in srgb, var(--text-color) 9%, transparent);
}
.tool-line:last-child::before { display: none; }

.tl-icon {
  position: relative; z-index: 1;
  margin-top: 3px; flex-shrink: 0;
  width: 13px; height: 13px;
  display: flex; align-items: center; justify-content: center;
}
.tl-content { flex: 1; min-width: 0; }

.tl-title { display: flex; align-items: baseline; gap: 8px; min-width: 0; }
.tl-name { flex-shrink: 0; font-family: var(--font-mono); font-size: 11px; color: var(--text-secondary); }
.tl-args {
  flex: 1; min-width: 0;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  font-family: var(--font-mono); font-size: 10px;
  color: var(--text-tertiary); opacity: 0.7;
}
.tl-summary {
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  font-size: 11px; color: var(--text-tertiary);
}

/* ── 详情（成功输出 / 失败错误：toggle + code-block；仅失败态用错误色）── */
.tl-detail-toggle {
  margin-top: 4px; padding: 0;
  background: none; border: none;
  font-size: 10.5px; color: var(--text-tertiary);
  cursor: pointer; text-underline-offset: 2px;
}
.tl-detail-toggle:hover { text-decoration: underline; color: var(--text-secondary); }
.tl-detail.is-error .tl-detail-toggle:hover { color: var(--clr-error); }
.code-block {
  margin: 4px 0 0; padding: 10px 12px;
  background: var(--surface-1);
  border: 0.5px solid var(--border-subtle);
  border-radius: 10px;
  font-family: var(--font-mono); font-size: 11.5px; line-height: 1.6;
  color: var(--text-primary);
  white-space: pre; overflow-x: auto;
  max-height: 240px; overflow-y: auto;
}
.tl-detail.is-error .code-block { color: var(--clr-error); }
@media (prefers-reduced-motion: reduce) {
  .tg-chevron { transition: none; }
}
</style>
