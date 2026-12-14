<script setup lang="ts">
// L6 表现层 — Live2D 角色语音气泡（v3：hub 与 deskpet 共用，2026-12-10 自 views/hub 迁出）
// 职责: 渲染 AI 短消息/流式文本/工具结果——文本换行保留 + 代码块呈现，随内容自适应宽高
// 规则: R7.1.1（气泡位置自动避让屏幕边缘）、UI DESIGN（玻璃拟态 token，禁硬编码色/字号 14-18px 禁带）
// 定位: 绝对定位在宿主的定位容器内（hub = .model-area，deskpet = 视口），top 用 clamp 落在容器内侧，
//       max-height 按「容器高 − top − 留边」收住，长内容在 .bubble-content 里纵向滚动——不再 top:-10% 伸出容器被裁。
// 交互: 右上角关闭按钮只抛 close，显隐与流式期间的抑制由宿主决定（见 useBubbleDismiss）；
//       hover 事件供 deskpet 在点击穿透模式下临时接管鼠标。
//       拖拽（2026-12-10）：根节点**不再**拦 mousedown——桌宠窗里气泡正好盖在角色头顶，拦掉就按住头部拖不动窗口。
//       `draggable` 时，在普通文字区按下会抛 press，由宿主走与模型同一套 ≥5px 阈值拖拽；
//       关闭按钮、代码块（留给选中复制）、纵向滚动条上按下不抛；滚轮在 .bubble-content 内照常翻看。

import { ref } from 'vue'

interface BubblePart {
  type: 'text' | 'code'
  content: string
  language?: string
}

const props = defineProps<{
  visible: boolean
  message: string
  /** 宿主可以拖动窗口（deskpet）：普通文字区按下抛 press、显示抓手光标 */
  draggable?: boolean
}>()

const emit = defineEmits<{
  /** 用户点了关闭按钮：宿主负责隐藏，并在本轮流式剩余 chunk 到达时保持隐藏 */
  close: []
  /** 鼠标进入 / 离开气泡（deskpet 据此临时关闭 / 恢复点击穿透） */
  hover: [inside: boolean]
  /** 在可拖区域按下左键（仅 draggable）：宿主据此开始「位移 ≥ 阈值才拖」的判定 */
  press: [event: MouseEvent]
}>()

const contentEl = ref<HTMLElement | null>(null)

/** 按在 .bubble-content 自身的纵向滚动条上（点中滚动条时 target 是容器自己，且横坐标落在 clientWidth 之外） */
function onScrollbar(e: MouseEvent): boolean {
  const el = contentEl.value
  if (!el || e.target !== el || el.scrollHeight <= el.clientHeight) return false
  return e.clientX - el.getBoundingClientRect().left >= el.clientWidth
}

function onPress(e: MouseEvent): void {
  if (!props.draggable || e.button !== 0) return
  const target = e.target as Element | null
  if (target?.closest?.('.bubble-close, .bubble-code')) return
  if (onScrollbar(e)) return
  emit('press', e)
}

// 消息分段：```lang\n...``` → code 块；其余 → text（保留换行）。
// 与 ChatView MessageBubble 同款解析语义，但不引入 highlight.js（hub 窗口保持轻量）；
// 代码块样式化呈现，语法高亮留给 chat-room 全屏视图。
function parseMessage(msg: string): BubblePart[] {
  const parts: BubblePart[] = []
  const regex = /```([a-zA-Z0-9+#\-_]*)\s*\n([\s\S]*?)```/g
  let lastIndex = 0
  let m: RegExpExecArray | null
  while ((m = regex.exec(msg)) !== null) {
    if (m.index > lastIndex) parts.push({ type: 'text', content: msg.slice(lastIndex, m.index) })
    const raw = m[2]
    // 去掉代码块末尾多余换行（``` 前常有一个 \n）
    parts.push({
      type: 'code',
      language: m[1].trim() || undefined,
      content: raw.endsWith('\n') ? raw.slice(0, -1) : raw,
    })
    lastIndex = regex.lastIndex
  }
  if (lastIndex < msg.length) parts.push({ type: 'text', content: msg.slice(lastIndex) })
  return parts
}

// Vue 插值自动转义（安全，无 v-html）；空文本兜底
function renderParts(msg: string): BubblePart[] {
  if (!msg) return []
  const parts = parseMessage(msg)
  return parts.filter((p) => p.content.length > 0 || p.type === 'code')
}
</script>

<template>
  <Transition name="bubble-pop" @after-leave="emit('hover', false)">
    <div
      v-if="visible"
      class="yeli-speech-bubble glass-panel"
      :class="{ 'is-draggable': draggable }"
      role="status"
      aria-live="polite"
      @mouseenter="emit('hover', true)"
      @mouseleave="emit('hover', false)"
      @mousedown="onPress"
      @click.stop
      @dblclick.stop
      @contextmenu.stop
    >
      <button type="button" class="bubble-close" aria-label="关闭气泡" title="关闭" @mousedown.stop @click.stop="emit('close')">×</button>
      <div ref="contentEl" class="bubble-content">
        <template v-for="(part, i) in renderParts(message)" :key="i">
          <!-- pre 内必须一行写完：white-space: pre 会把模板缩进与换行原样渲染成首行空格和尾部空行 -->
          <pre v-if="part.type === 'code'" class="bubble-code" @mousedown.stop><code>{{ part.content }}</code></pre>
          <div v-else class="bubble-text">{{ part.content }}</div>
        </template>
      </div>
      <div class="bubble-tail"></div>
    </div>
  </Transition>
</template>

<style scoped>
.yeli-speech-bubble {
  /* 落在定位容器内侧：顶端留出标题栏/拖拽区，高度随容器收缩（R7.1.1 边缘避让） */
  --bubble-top: clamp(44px, 8%, 96px);
  position: absolute;
  top: var(--bubble-top);
  left: 50%;
  transform: translateX(-50%);
  display: flex;
  flex-direction: column;
  box-sizing: border-box;
  width: fit-content;
  min-width: 60px;
  max-width: min(340px, calc(100% - 24px));
  max-height: min(280px, calc(100% - var(--bubble-top) - 24px));
  padding: var(--spacing-sm) var(--spacing-md);
  padding-right: 26px;
  border-radius: var(--radius-lg);
  color: var(--text-primary);
  font-size: 12px;
  line-height: 1.55;
  z-index: 50;
  font-family: var(--font-body);
  letter-spacing: -0.01em;
  pointer-events: auto;
}
/* 可拖宿主：文字区按住即拖窗口，故不做文字选择；代码块保留选择复制 */
.yeli-speech-bubble.is-draggable { cursor: grab; user-select: none; }
.yeli-speech-bubble.is-draggable .bubble-code { cursor: text; user-select: text; }
.bubble-close {
  position: absolute;
  top: 4px;
  right: 4px;
  width: 18px;
  height: 18px;
  padding: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  border: none;
  border-radius: var(--radius-full);
  background: transparent;
  color: var(--text-tertiary);
  font-size: 13px;
  line-height: 1;
  cursor: pointer;
  transition: background-color var(--duration-fast) var(--ease-out), color var(--duration-fast) var(--ease-out);
}
.bubble-close:hover { background: var(--btn-glass-hover); color: var(--text-primary); }
.bubble-close:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 1px; }
.bubble-tail {
  content: '';
  position: absolute;
  bottom: -7px;
  left: 50%;
  transform: translateX(-50%);
  border-width: 7px 7px 0;
  border-style: solid;
  border-color: var(--glass-bg) transparent transparent;
  display: block;
  width: 0;
}
.bubble-content {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  overscroll-behavior: contain;
  text-align: left;
  word-break: break-word;
  padding-right: 4px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
/* 文本段落：pre-wrap 保留换行，不折叠连续空行 */
.bubble-text {
  white-space: pre-wrap;
  word-break: break-word;
  line-height: 1.55;
}
/* 代码块：mono + 深底 + 横向可滚（长行不撑爆气泡） */
.bubble-code {
  flex-shrink: 0;
  margin: 0;
  padding: 8px 10px;
  background: rgba(0, 0, 0, 0.35);
  border: 0.5px solid var(--glass-highlight);
  border-radius: var(--radius-md);
  font-family: var(--font-mono);
  font-size: 10.5px;
  line-height: 1.5;
  overflow-x: auto;
  white-space: pre;
  color: var(--text-primary);
}
.bubble-content::-webkit-scrollbar { width: 2px; }
.bubble-content::-webkit-scrollbar-thumb { background: rgba(128,128,128,0.25); border-radius: 2px; }
.bubble-content::-webkit-scrollbar-track { background: transparent; }

.bubble-pop-enter-active { transition: all var(--duration-normal) var(--ease-spring); }
.bubble-pop-leave-active { transition: all var(--duration-fast) var(--ease-in); }
.bubble-pop-enter-from { opacity: 0; transform: translate(-50%, 12px) scale(0.9); }
.bubble-pop-leave-to { opacity: 0; transform: translate(-50%, -8px) scale(0.95); }
@media (prefers-reduced-motion: reduce) {
  .bubble-pop-enter-active, .bubble-pop-leave-active, .bubble-close { transition: none; }
}
</style>
