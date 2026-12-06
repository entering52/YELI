<script setup lang="ts">
import { computed } from 'vue'
// P2: marked / DOMPurify / highlight.js + 19 语言改为懒加载（core/markdownRenderer.ts）
// 首屏不打包数百 KB markdown 依赖；未就绪时 highlightCode/renderMd 返回转义兜底，
// rendererReady 翻转后 parsedParts 重新计算升级为真正高亮/Markdown。
// escapeHtml 与 highlightCode 内部兜底同一份实现（流式未知语言围栏分支用；2026-11-24 收口，原先本组件另有逐字副本）
import { rendererReady, highlightCode, hasLanguage, renderMd, escapeHtml } from '@/core/markdownRenderer'

const props = defineProps<{
  message: { role: string; content: string; timestamp?: number | string; source?: string }
  copiedId: string | null
  /** 消息流全局唯一序号（复制 key 用；parts 模型下传 `${entryId}-${partIndex}`） */
  msgIndex: number | string
  /** raw：流式模式——与固化后同一 Markdown 渲染管线（文本段实时 GFM、未闭合
   *  代码围栏按进行中代码块实时呈现），仅隐藏 meta（时间/复制）与提案卡片 */
  raw?: boolean
  /** P1：该 entry 的回合 id（消息级分叉边界；旧数据无 turn_id = 不可分叉） */
  turnId?: string
  /** P1：是否显示分叉按钮（仅每回合首文本段；流式中隐藏） */
  showFork?: boolean
}>()

const emit = defineEmits<{
  copy: [text: string, id: string]
  previewImage: [url: string]
  startGoal: [goal: string]
  fork: [turnId: string]
}>()

import { parseGoalProposal, stripGoalProposalMarker } from '@/core/goalProposal'
import { useImageRefUrl } from '@/composables/useImageRefs'
const goalProposal = computed(() => parseGoalProposal(props.message.content))

/** M4：剥离 [GOAL_PROPOSAL]...[/GOAL_PROPOSAL] 标记原文，气泡只渲染纯文本（提案卡片在下文） */
const cleanContent = computed(() =>
  stripGoalProposalMarker(props.message.content, !!goalProposal.value),
)

const startGoal = () => {
  if (goalProposal.value) emit('startGoal', goalProposal.value.goal)
}

const UI_COPY = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M216,168h-8V48a8,8,0,0,0-8-8H88V32a8,8,0,0,1,8-8H216a8,8,0,0,1,8,8V160A8,8,0,0,1,216,168Z"></path><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M168,224H40a8,8,0,0,1-8-8V88a8,8,0,0,1,8-8H168a8,8,0,0,1,8,8V216A8,8,0,0,1,168,224Z"></path></svg>'
const UI_FORK = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="5" r="3"/><circle cx="18" cy="11" r="3"/><circle cx="6" cy="19" r="3"/><line x1="6" y1="8" x2="6" y2="16"/><path d="M9.6 15.4a3 3 0 0 0 2.4-1.4l.3-.6a3 3 0 0 1 2.4-1.4"/></svg>'
const UI_CHECK = '<svg viewBox="0 0 256 256"><polyline points="216 72.005 104 184 48 128.005" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></polyline></svg>'
/** AI 头像（原型 lucide sparkles） */
const UI_SPARKLES = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9.937 15.5A2 2 0 0 0 8.5 14.063l-6.135-1.582a.5.5 0 0 1 0-.962L8.5 9.936A2 2 0 0 0 9.937 8.5l1.582-6.135a.5.5 0 0 1 .963 0L14.063 8.5A2 2 0 0 0 15.5 9.937l6.135 1.581a.5.5 0 0 1 0 .964L15.5 14.063a2 2 0 0 0-1.437 1.437l-1.582 6.135a.5.5 0 0 1-.963 0z"/><path d="M20 3v4"/><path d="M22 5h-4"/><path d="M4 17v2"/><path d="M5 18H3"/></svg>'

const isAssistant = computed(() => props.message.role === 'assistant')

/** 尾部未闭合代码围栏定位：行首 ```（允许 ≤3 空格缩进）出现奇数次 → 最后一个是
 *  未闭合围栏开头，返回其下标；否则 -1。行首限定避免把正文里提到的 ``` 误判为围栏 */
function findUnclosedFence(s: string): number {
  let count = 0
  let lastIdx = -1
  const re = /(^|\n)([ \t]{0,3})```/g
  let m: RegExpExecArray | null
  while ((m = re.exec(s)) !== null) {
    count++
    lastIdx = m.index + m[1].length + m[2].length
  }
  return count % 2 === 1 ? lastIdx : -1
}

// 消息解析器：同时支持文本、代码块、图片和视频。
// 流式（raw）与固化同管道——尾部未闭合的 ``` 围栏按「进行中代码块」入列，
// 代码块从围栏出现起即以完整样式呈现并随 delta 增长（而非等闭合后突变）
const parsedParts = computed(() => {
  // 追踪渲染器加载态：未就绪时 highlightCode/renderMd 返回转义兜底，
  // rendererReady 翻转后本 computed 重算，文本段 html / 代码段高亮升级为真正渲染
  void rendererReady.value
  const text = cleanContent.value
  if (!text) return []
  const parts: { type: string; content?: string; html?: string; language?: string; raw?: string; url?: string | null; id?: string }[] = []
  const regex = /(```([a-zA-Z0-9+#\-_]*)\s*\n([\s\S]*?)```)|(!\[.*?\]\((.*?)\))|(\[video\]\((.*?)\))|(\[image:(sha256:[0-9a-f]{16,64})\])/g
  let lastIndex = 0
  let match
  const assistant = isAssistant.value

  while ((match = regex.exec(text)) !== null) {
    if (match.index > lastIndex) {
      const slice = text.slice(lastIndex, match.index)
      parts.push({ type: 'text', content: slice, html: assistant ? renderMd(slice) : undefined })
    }
    if (match[1]) {
      const lang = match[2].trim()
      const rawCode = match[3].trim()
      parts.push({ type: 'code', language: lang || 'plaintext', content: highlightCode(rawCode, lang || null), raw: rawCode })
    } else if (match[4]) {
      parts.push({ type: 'image', url: match[5] })
    } else if (match[6]) {
      parts.push({ type: 'video', url: match[7] })
    } else if (match[8]) {
      // 图片引用标记（2026-08-22 统一附件链路）：用户发图与 vision action=read 工具
      // 共用 [image:sha256:...] 引用，渲染时经 useImageRefs 异步解析为 asset URL。
      // P13: 此处一次解析存入 part.url（缓存是 reactive Map，落定后 computed 自动重算），
      // 避免模板内 3 次调用 useImageRefUrl 的重复查询与反模式
      parts.push({ type: 'imageRef', id: match[9], url: useImageRefUrl(match[9]) })
    }
    lastIndex = regex.lastIndex
  }
  let tail = text.slice(lastIndex)
  // 尾部未闭合围栏（流式中 / 历史残缺）：围栏前文本 → text part；
  // 围栏头 + 已到内容 → code part 实时呈现（闭合后由上方完整分支接管）
  const fenceIdx = findUnclosedFence(tail)
  if (fenceIdx !== -1) {
    const fence = tail.slice(fenceIdx)
    const header = /^```([a-zA-Z0-9+#\-_]*)[ \t]*(?:\n|$)/.exec(fence)
    if (header) {
      if (fenceIdx > 0) {
        const slice = tail.slice(0, fenceIdx)
        parts.push({ type: 'text', content: slice, html: assistant ? renderMd(slice) : undefined })
      }
      const lang = header[1].trim()
      const code = fence.slice(header[0].length)
      // 已知语言实时高亮；未知语言流式期不做 highlightAuto——部分代码误判率高
      // 且逐帧全语言探测开销大，等固化后走上方完整分支再自动探测
      const highlighted = lang && hasLanguage(lang)
        ? highlightCode(code, lang)
        : escapeHtml(code)
      parts.push({ type: 'code', language: lang || 'plaintext', content: highlighted, raw: code })
      tail = ''
    }
    // 围栏头非法（语言位置出现其他字符）→ 整段回落文本，交给 marked 处理
  }
  if (tail) parts.push({ type: 'text', content: tail, html: assistant ? renderMd(tail) : undefined })
  return parts
})

const formatTime = (timeVal?: number | string) => {
  if (!timeVal) return '刚才'
  let d = new Date(timeVal)
  if (isNaN(d.getTime()) && typeof timeVal === 'string') {
    d = new Date(timeVal.replace(/-/g, '/'))
  }
  const now = new Date()
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate())
  const targetDay = new Date(d.getFullYear(), d.getMonth(), d.getDate())
  const diffTime = today.getTime() - targetDay.getTime()
  const diffDays = Math.round(diffTime / (1000 * 60 * 60 * 24))
  const timeStr = d.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' })
  if (diffDays === 0) return timeStr
  if (diffDays === 1) return `昨天 ${timeStr}`
  if (d.getFullYear() === now.getFullYear()) {
    const m = (d.getMonth() + 1).toString().padStart(2, '0')
    const day = d.getDate().toString().padStart(2, '0')
    return `${m}-${day} ${timeStr}`
  }
  return `${d.getFullYear()}-${(d.getMonth()+1).toString().padStart(2,'0')}-${d.getDate().toString().padStart(2,'0')} ${timeStr}`
}

const copyText = (text: string, id: string) => emit('copy', text, id)

// Markdown 渲染（GFM 表格/加粗/列表/引用 → DOMPurify 消毒）已迁至 core/markdownRenderer
// （懒加载）。parsedParts 内对 assistant 文本段预渲染 html，模板直接 v-html="part.html"。
</script>

<template>
  <div :class="['message-row', message.role]">
    <div class="bubble-container">
      <!-- 头像仅 AI 侧（用户气泡按用户要求不带头像），位于气泡左下角 -->
      <span v-if="isAssistant" class="message-avatar ai-avatar" role="img" aria-label="夜璃">
        <span class="icon-wrap" v-html="UI_SPARKLES"></span>
      </span>
      <div class="message-bubble">
        <span v-if="message.source === 'im'" class="source-tag">IM</span>
        <!-- 流式（raw）与固化同一 parts 渲染管线：Markdown/代码块/媒体随输出实时成型；
             raw 仅隐藏下方 meta（时间/复制）与提案卡片 -->
        <!-- P16 说明：parts 为只追加序列（流式尾段原地增长），index key 恰是正确选择——
             内容 key 反而会在每个 token 重建 DOM 节点。此处保持 index 不变是有意为之 -->
        <template v-for="(part, partIndex) in parsedParts" :key="partIndex">
          <!-- assistant 文本段走 Markdown 渲染（html 已在 parsedParts 内预算）；用户消息保持纯文本 -->
          <div
            v-if="part.type === 'text' && message.role === 'assistant'"
            class="md-part"
            v-html="part.html"
          ></div>
          <span v-else-if="part.type === 'text'" class="text-part">{{ part.content }}</span>

          <div v-else-if="part.type === 'code'" class="code-block-wrapper">
            <div class="code-header">
              <span class="code-lang">{{ part.language }}</span>
              <button class="code-copy-btn" @click="copyText(part.raw || '', `${msgIndex}_${partIndex}`)">
                <span class="icon-wrap" v-html="copiedId === `${msgIndex}_${partIndex}` ? UI_CHECK : UI_COPY"></span>
                {{ copiedId === `${msgIndex}_${partIndex}` ? '已复制' : '复制代码' }}
              </button>
            </div>
            <div class="code-content">
              <pre><code class="hljs" v-html="part.content" style="background: transparent; padding: 0;"></code></pre>
            </div>
          </div>

          <div v-else-if="part.type === 'image'" class="media-wrapper">
            <img :src="part.url!" alt="图片" class="chat-media-img" draggable="false" @click="emit('previewImage', part.url!)" />
          </div>

          <div v-else-if="part.type === 'imageRef'" class="media-wrapper">
            <img
              v-if="part.url"
              :src="part.url"
              alt="图片"
              class="chat-media-img"
              draggable="false"
              @click="emit('previewImage', part.url!)"
            />
            <span v-else-if="part.url === null" class="image-ref-missing">图片已失效</span>
          </div>

          <div v-else-if="part.type === 'video'" class="media-wrapper">
            <video :src="part.url!" controls class="chat-media-video"></video>
          </div>
        </template>
      </div>

      <!-- 流式（raw）期间不显示时间/复制 meta；非流式 hover 悬浮显示（原型 group-hover） -->
      <div v-if="!raw" class="bubble-meta">
        <span class="msg-time">{{ formatTime(message.timestamp) }}</span>
        <button v-if="showFork && turnId" class="copy-btn fork-btn" @click="emit('fork', turnId)"
          title="从此处分叉对话" aria-label="从此处分叉对话">
          <span class="icon-wrap" v-html="UI_FORK"></span>
        </button>
        <button class="copy-btn" @click="copyText(message.content, `full_${msgIndex}`)"
          :class="{ 'is-copied': copiedId === `full_${msgIndex}` }"
          :title="message.role === 'assistant' ? '复制回复' : '复制消息'"
          :aria-label="copiedId === `full_${msgIndex}` ? '已复制' : (message.role === 'assistant' ? '复制回复' : '复制消息')">
          <span class="icon-wrap" v-html="copiedId === `full_${msgIndex}` ? UI_CHECK : UI_COPY"></span>
        </button>
      </div>

      <!-- L2：GOAL_PROPOSAL 提案卡片（仅 assistant 非流式；格式错误不渲染） -->
      <div v-if="!raw && goalProposal && message.role === 'assistant'" class="goal-proposal-card">
        <div class="goal-proposal-title">夜璃建议开启一个目标</div>
        <div class="goal-proposal-goal">{{ goalProposal.goal }}</div>
        <button class="goal-start-btn" @click="startGoal">开始目标</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.message-row { display: flex; }
.message-row.assistant { flex-direction: row; align-items: flex-end; gap: 10px; }
.message-row.user { flex-direction: row-reverse; align-items: flex-end; gap: 10px; }

.message-avatar {
  width: 28px; height: 28px; flex: 0 0 28px; display: flex; align-items: center; justify-content: center;
  border-radius: var(--radius-full); background: var(--chat-avatar-bg); border: 1px solid var(--chat-avatar-border);
  color: var(--chat-avatar-color);
}

/* 气泡（2026-08-22 原型重构）：AI 柔和玻璃泡 + 用户 accent 渐变泡，
   差异化圆角（对话侧小圆角）；meta（时间/复制）hover 悬浮。
   （2026-08-15 曾改全宽扁平排版，本次按原型恢复气泡化） */
.bubble-container { display: grid; grid-template-columns: 28px minmax(0, 1fr); column-gap: 8px; max-width: 85%; min-width: 0; }
.assistant .bubble-container { max-width: 90%; }
/* 用户消息无头像：单列网格，气泡不留左侧空缩进 */
.user .bubble-container { grid-template-columns: minmax(0, 1fr); column-gap: 0; }
.user .message-bubble, .user .bubble-meta { grid-column: 1; }
.message-avatar { grid-column: 1; grid-row: 1; align-self: end; margin: 0; }
.message-avatar .icon-wrap { width: 13px; height: 13px; display: flex; }
.message-avatar .icon-wrap svg { width: 100%; height: 100%; }
.message-bubble {
  grid-column: 2; grid-row: 1; min-width: 0;
  padding: 10px 14px; border-radius: var(--bubble-radius);
  line-height: var(--line-height); font-size: var(--font-size);
  word-break: break-word; overflow-wrap: break-word;
}
.assistant .message-bubble {
  background: var(--chat-ai-bubble-bg);
  border: 0.5px solid var(--chat-ai-bubble-border);
  color: var(--ai-text-color);
  border-radius: var(--bubble-radius) var(--bubble-radius) var(--bubble-radius) 4px;
}
.user .message-bubble {
  background: var(--chat-user-bubble-bg);
  border: 0.5px solid var(--chat-user-bubble-border);
  color: var(--chat-user-text-color);
  border-radius: var(--bubble-radius) var(--bubble-radius) 4px var(--bubble-radius);
}

.text-part { white-space: pre-wrap; }
.source-tag { display: inline-block; font-size: 10px; font-weight: 600; padding: 1px 6px; border-radius: 4px; background: var(--btn-glass-bg); color: var(--text-tertiary); margin-bottom: 4px; }

/* ── Markdown 渲染（assistant text 段）：贴合扁平全宽风格的轻量排版 ── */
.md-part { white-space: normal; }
.md-part :deep(p) { margin: 0 0 6px; }
.md-part :deep(img[src^="/stickers/"]) { display: block; width: 120px; max-width: 100%; height: auto; margin: 4px 0; }
.md-part :deep(p:last-child) { margin-bottom: 0; }
.md-part :deep(h1), .md-part :deep(h2), .md-part :deep(h3),
.md-part :deep(h4), .md-part :deep(h5), .md-part :deep(h6) {
  margin: 10px 0 6px; font-weight: 600; line-height: 1.35;
}
.md-part :deep(h1) { font-size: 1.35em; }
.md-part :deep(h2) { font-size: 1.2em; }
.md-part :deep(h3) { font-size: 1.1em; }
.md-part :deep(h4), .md-part :deep(h5), .md-part :deep(h6) { font-size: 1em; }
.md-part :deep(ul), .md-part :deep(ol) { margin: 4px 0 6px; padding-left: 1.4em; }
.md-part :deep(li) { margin: 2px 0; }
.md-part :deep(a) { color: var(--clr-primary); text-decoration: none; }
.md-part :deep(a:hover) { text-decoration: underline; }
.md-part :deep(strong) { font-weight: 600; }
.md-part :deep(blockquote) {
  margin: 6px 0; padding: 2px 12px;
  border-left: 3px solid var(--border-strong);
  color: var(--text-secondary);
}
.md-part :deep(hr) { border: 0; border-top: 0.5px solid var(--border-default); margin: 10px 0; }
.md-part :deep(code) {
  padding: 1px 5px; border-radius: 4px; font-size: 0.92em;
  background: var(--surface-1); font-family: var(--font-mono);
}
.md-part :deep(table) {
  border-collapse: collapse; margin: 8px 0; max-width: 100%;
  display: block; overflow-x: auto; font-size: 0.95em;
}
.md-part :deep(th), .md-part :deep(td) {
  border: 0.5px solid var(--border-default);
  padding: 5px 10px; text-align: left; white-space: nowrap;
}
.md-part :deep(th) { background: var(--surface-1); font-weight: 600; }

.code-block-wrapper { margin: 8px 0; border-radius: 8px; overflow: hidden; border: 0.5px solid var(--border-default); }
.code-header {
  display: flex; justify-content: space-between; align-items: center;
  padding: 6px 12px; background: var(--surface-0);
  font-size: 12px;
}
.code-lang { color: var(--text-tertiary); text-transform: uppercase; }
.code-copy-btn {
  background: transparent; border: 0.5px solid var(--border-strong); color: var(--text-tertiary);
  font-size: 11px; padding: 2px 8px; border-radius: 8px; cursor: pointer;
  display: flex; align-items: center; gap: 4px; transition: 0.2s;
}
.code-copy-btn:hover { background: var(--btn-glass-hover); color: var(--text-primary); }
.code-copy-btn .icon-wrap { width: 14px; height: 14px; display: flex; }
.code-content { max-height: 400px; overflow: auto; }
.code-content pre { margin: 0; padding: 12px; background: var(--surface-1); }

.media-wrapper { margin: 4px 0; }
.chat-media-img { max-width: 100%; max-height: 300px; border-radius: 8px; cursor: pointer; display: block; }
.chat-media-img[src^="/stickers/"] { width: 120px; }
.chat-media-video { max-width: 100%; max-height: 300px; border-radius: 8px; display: block; }
.image-ref-missing { font-size: 12px; color: var(--text-tertiary); opacity: 0.6; font-style: italic; }

/* meta（时间/复制）：默认隐藏，hover 悬浮浮现（原型 group-hover:opacity-100） */
.bubble-meta {
  grid-column: 2;
  display: flex; align-items: center; gap: 4px;
  padding: 2px 0 0; font-size: 10px;
  opacity: 0; transition: opacity 0.2s;
}
.message-row:hover .bubble-meta { opacity: 1; }
/* 用户消息：meta（时间/复制）靠气泡右缘（原型 items-end 列 + pr-1） */
.user .bubble-meta { justify-content: flex-end; }
.msg-time { color: var(--text-tertiary); opacity: 0.6; }
.copy-btn {
  width: 20px; height: 20px;
  display: flex; align-items: center; justify-content: center;
  background: transparent; border: none; color: var(--text-tertiary);
  border-radius: var(--radius-sm); cursor: pointer; transition: 0.15s;
}
.copy-btn:hover { color: var(--text-primary); background: var(--btn-glass-hover); }
.copy-btn .icon-wrap { width: 12px; height: 12px; display: flex; }
.copy-btn .icon-wrap svg { width: 100%; height: 100%; }
.copy-btn.is-copied { color: var(--status-success); }
/* P1 分叉按钮：hover accent 色，与复制按钮同尺寸同布局 */
.fork-btn:hover { color: var(--yeli-accent) !important; }

/* ── L2 目标提案卡片 ── */
.goal-proposal-card {
  margin-top: 6px;
  padding: 10px 12px;
  background: var(--btn-glass-bg);
  border: 0.5px solid var(--border-focus);
  border-radius: var(--radius-md);
  display: flex; flex-direction: column; gap: 4px;
}
.goal-proposal-title { font-size: 10px; font-weight: 600; color: var(--clr-primary); letter-spacing: 0.04em; }
.goal-proposal-goal { font-size: 12px; color: var(--text-primary); line-height: 1.4; }
.goal-start-btn {
  align-self: flex-start;
  margin-top: 2px;
  padding: 4px 12px;
  font-size: 11px; font-weight: 600;
  color: var(--clr-primary);
  background: var(--settings-accent-bg);
  border: 0.5px solid var(--border-focus);
  border-radius: var(--radius-full);
  cursor: pointer;
  transition: all 0.2s;
}
.goal-start-btn:hover { background: var(--interactive-hover); }
.message-row:focus-within .bubble-meta { opacity: 1; }
.msg-time { color: var(--text-secondary); opacity: 1; }
.md-part :deep(a) { text-decoration: underline; text-underline-offset: 3px; }
.md-part :deep(pre) { max-width: 100%; overflow-x: auto; }
</style>
