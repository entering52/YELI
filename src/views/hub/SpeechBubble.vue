<script setup lang="ts">
// L6 表现层 — Live2D 角色语音气泡（v2：富内容 + 自适应尺寸 + 边缘避让）
// 职责: 渲染 AI 短消息/流式文本/工具结果——文本换行保留 + 代码块呈现，随内容自适应宽高
// 规则: R7.1.1（气泡位置自动避让屏幕边缘）、UI DESIGN（玻璃拟态 token，禁硬编码色/字号 14-18px 禁带）

interface BubblePart {
  type: 'text' | 'code'
  content: string
  language?: string
}

defineProps<{
  visible: boolean
  message: string
}>()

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
  <Transition name="bubble-pop">
    <div v-if="visible" class="yeli-speech-bubble glass-panel">
      <div class="bubble-content">
        <template v-for="(part, i) in renderParts(message)" :key="i">
          <pre v-if="part.type === 'code'" class="bubble-code">
            <code>{{ part.content }}</code>
          </pre>
          <div v-else class="bubble-text">{{ part.content }}</div>
        </template>
      </div>
      <div class="bubble-tail"></div>
    </div>
  </Transition>
</template>

<style scoped>
.yeli-speech-bubble {
  /* R7.1.1 边缘避让：fit-content 随内容，max-width 不超视口（min 里扣 40px 留边距） */
  position: absolute;
  top: -10%;
  left: 50%;
  transform: translateX(-50%);
  width: fit-content;
  min-width: 60px;
  max-width: min(340px, calc(100vw - 40px));
  max-height: 280px;
  padding: var(--spacing-sm) var(--spacing-md);
  border-radius: var(--radius-lg);
  color: var(--text-primary);
  font-size: 12px;
  line-height: 1.55;
  z-index: 50;
  font-family: var(--font-body);
  letter-spacing: -0.01em;
  pointer-events: auto;
}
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
  max-height: 260px;
  overflow-y: auto;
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
</style>
