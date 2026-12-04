<script setup lang="ts">
import { computed, watch, nextTick, onMounted, onUnmounted, ref } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { convertFileSrc } from '@tauri-apps/api/core'
import MessageBubble from './MessageBubble.vue'
import ToolBubble from './ToolBubble.vue'
import MediaParts from './MediaParts.vue'
import CollapseReveal from '@/components/CollapseReveal.vue'
import type { ChatEntry, ChatPart, MediaPart, StickerPart, ToolEntry } from '@/core/chatFlow'
import { EVENT, type ConfigChangedPayload } from '@/types/events'
import { useRustConfig, readThinkingDisplay } from '@/composables/useRustConfig'
import { useTauriEvents } from '@/composables/useTauriEvents'
import type { ThinkingDisplay } from '@/types/config'

const props = defineProps<{
  /** 渲染模型：ChatEntry[]（parts 按序——text 气泡 / tool 气泡 / reasoning 折叠块，
   *  流式 live entry 的 parts 原地更新，deep reactive） */
  messages: ChatEntry[]
  isThinking: boolean
  copiedId: string | null
  /** 当前流式 entry 的 id：该 entry 的文本段走 MessageBubble raw 模式
   *  （同一 Markdown 渲染管线实时成型，仅隐藏 meta（时间/复制）与提案卡片） */
  liveEntryId?: string | null
}>()

const emit = defineEmits<{
  copy: [text: string, id: string]
  previewImage: [url: string]
  startGoal: [goal: string]
  /** P1 消息级分叉：从指定回合分叉（through_turn 含该回合） */
  forkTurn: [turnId: string]
}>()

const scrollRef = ref<HTMLElement | null>(null)
/** 内容总高度观察节点（滚动区内的内层包裹）：任何子元素高度变化（工具块
 *  展开收起动画逐帧、流式文本、媒体异步加载、content-visibility 行真实化）
 *  都会传导到它 → ResizeObserver 触发跟随，见下方 stickToBottom。 */
const innerRef = ref<HTMLElement | null>(null)

/* ── 智能吸底（2026-11-03 跟随机制重做）──
 * pinned 标志持久保持「贴底态」，规则：
 * - 解除跟随：仅当用户主动上滚（scrollTop 回退）且距底超过阈值。内容增高
 *   导致的漂移不算用户操作——旧实现里程序滚动的 scroll 事件异步送达时内容
 *   又长高了，distance 被误判 >40px → 跟随被永久关掉（本次 bug 根因之一）。
 * - 恢复跟随：距底回到阈值内自动恢复。
 * - 强制贴底：用户发出消息（user entry 入列）/ 回合开始时。 */
const PIN_THRESHOLD = 40
const isPinnedToBottom = ref(true)
let lastScrollTop = -1
const onScroll = () => {
  const el = scrollRef.value
  if (!el) return
  const distance = el.scrollHeight - el.scrollTop - el.clientHeight
  const scrolledUp = lastScrollTop >= 0 && el.scrollTop < lastScrollTop
  lastScrollTop = el.scrollTop
  if (distance < PIN_THRESHOLD) {
    isPinnedToBottom.value = true
  } else if (scrolledUp) {
    isPinnedToBottom.value = false
  } else if (isPinnedToBottom.value) {
    // 加固：自认吸底（pinned）却大幅脱底，且非用户上滚——说明此前有一次漏 stick
    //（如浏览器钳制/迟到的 scroll 事件/容器高度突变），立即补枪回到真正的底部
    el.scrollTop = el.scrollHeight
  }
}

/* 内容高度变化 → 吸底期间持续贴底（本次 bug 根因之二）：
 * 旧实现是事件驱动补一枪：watch parts/文本长度 → nextTick 后 2 帧内
 * scrollTop = scrollHeight。但工具块展开/收起是跨多帧的 CSS transition
 * （CollapseReveal grid-rows 0fr→1fr），补枪时 scrollHeight 还是动画中段的
 * 值；工具 detail 流式更新、content-visibility 离屏行真实化更是不触发任何
 * watch → 滚动停在旧位置。改用 ResizeObserver 观察内容总高度：回调在布局
 * 完成后运行，读到的是最终 scrollHeight，动画逐帧/异步渲染的每次高度变化
 * 都会重新贴底，无需固定帧数猜测。 */
const stickToBottom = () => {
  const el = scrollRef.value
  if (!el || !isPinnedToBottom.value) return
  el.scrollTop = el.scrollHeight
}
let contentRO: ResizeObserver | null = null

const jumpToBottom = () => {
  isPinnedToBottom.value = true
  nextTick(stickToBottom)
}

// ── 聊天显示设置（2026-08-16）──
// chat.showToolTrace：工具轨迹（ToolBubble）显隐——关闭后聊天室不渲染工具气泡
// chat.thinkingDisplay（三态）：hidden=不渲染思考块；collapsed=默认收起；expanded=默认展开
//   （替代旧 chat.showThinking + chat.autoExpandThinking 两开关——语义重叠已合并）
const showToolTrace = ref(true)
const thinkingDisplay = ref<ThinkingDisplay>('expanded')
const cfg = useRustConfig()

onMounted(async () => {
  // 内容高度观察：observe 即刻回调一次（真实 RO 语义）→ 初始历史加载即贴底
  if (innerRef.value) {
    contentRO = new ResizeObserver(stickToBottom)
    contentRO.observe(innerRef.value)
  }
  showToolTrace.value = (await cfg.get<boolean>('chat.showToolTrace')) ?? true
  thinkingDisplay.value = await readThinkingDisplay()
})

// 设置窗口改配置 → 实时生效（config://changed 按 key 过滤）
//（订阅生命周期经 useTauriEvents 收口，卸载必释放）
useTauriEvents(() => [
  listen<ConfigChangedPayload>(EVENT.CONFIG_CHANGED, (e) => {
    if (e.payload.key === 'chat.showToolTrace') {
      cfg.get<boolean>('chat.showToolTrace').then(v => { showToolTrace.value = v ?? true })
    } else if (e.payload.key === 'chat.thinkingDisplay') {
      readThinkingDisplay().then(v => { thinkingDisplay.value = v })
    }
  }),
])
onUnmounted(() => { contentRO?.disconnect() })

/** 用户手动切换过的思考块（key → 展开？）。未切换过的块跟随 thinkingDisplay 默认值 */
const reasoningOverride = ref<Map<string, boolean>>(new Map())

const isReasoningExpanded = (key: string): boolean =>
  reasoningOverride.value.get(key) ?? thinkingDisplay.value === 'expanded'

const toggleReasoning = (key: string) => {
  const next = new Map(reasoningOverride.value)
  next.set(key, !isReasoningExpanded(key))
  reasoningOverride.value = next
}

// ── 渲染分段（2026-08-22 原型重构）：每条 entry 的 parts 归并为渲染段 ──
// 连续的 tool parts 合并为一个「工具组」段（原型：N 个工具合并卡片 + 时间线），
// text / reasoning / media 保持独立段；分段是纯渲染层归并，不改数据模型。
interface RenderSegment {
  key: string
  /** unsupported = parts 里出现本版本不认识的 kind（前端落后于写入方）——
   *  必须显式降级成一句人话，见 computeSegments 的兜底分支 */
  kind: 'text' | 'reasoning' | 'tools' | 'media' | 'sticker' | 'unsupported'
  text?: string
  tools?: ToolEntry[]
  media?: MediaPart
  sticker?: StickerPart
  role?: ChatEntry['role']
  /** entry 内首个 text 段（assistant 显示头像——一条 AI 消息一个头像） */
  firstTextOfEntry?: boolean
  /** entry 的最后一个 part（reasoning 流式中显示 shimmer） */
  isLastPart?: boolean
  /** 预构建的稳定 MessageBubble props（避免模板内联对象字面量导致子组件每帧重渲染） */
  messageProp?: { role: string; content: string; timestamp?: number | string; source?: string }
}

// P4 段落计算缓存：流式期间 live entry 的 parts 引用每 token 变化（snapshotParts 换壳），
// 而历史 entry 的 parts 引用稳定 → 缓存命中跳过重算，避免每 token 全量重算 + 子组件重渲染。
// showToolTrace / thinkingDisplay 切换 → 版本号 +1，整体失效重算（设置变更需重切分段）。
const segCacheVersion = ref(0)
watch([showToolTrace, thinkingDisplay], () => { segCacheVersion.value++ })
const segCache = new WeakMap<ChatEntry, { v: number; partsRef: ChatPart[]; segs: RenderSegment[]; anchored: boolean }>()

/** 内置表情 = 同源静态路径直用；用户表情（app_data/stickers 绝对路径）经 asset 协议 */
function stickerSrc(s: StickerPart): string {
  return s.userAdded ? convertFileSrc(s.url) : s.url
}

type StickerAnchor = { sticker: StickerPart; role: ChatEntry['role'] }

/** 独立表情只认真实 turn/tool 定位；找不到目标时留在原 entry，不猜测落点。 */
function resolveStickerAnchors() {
  const byEntry = new Map<string, Map<string, StickerAnchor[]>>()
  const placed = new Set<StickerPart>()
  const affected = new Set<string>()
  if (!showToolTrace.value) return { byEntry, placed, affected }
  for (const entry of props.messages) {
    for (const part of entry.parts) {
      if (part.kind !== 'sticker' || !part.sticker.placement) continue
      affected.add(entry.id)
      const p = part.sticker.placement
      const target = props.messages.find(e => (e.turnId ?? e.id) === p.turnId
        && e.parts.some(part => part.kind === 'tool' && part.tool.id === p.afterToolId))
      if (!target) continue
      affected.add(target.id)
      let tools = byEntry.get(target.id)
      if (!tools) { tools = new Map(); byEntry.set(target.id, tools) }
      const anchors = tools.get(p.afterToolId) ?? []
      anchors.push({ sticker: part.sticker, role: entry.role })
      tools.set(p.afterToolId, anchors)
      placed.add(part.sticker)
    }
  }
  return { byEntry, placed, affected }
}

function computeSegments(entry: ChatEntry, parts: ChatPart[], anchors?: Map<string, StickerAnchor[]>): RenderSegment[] {
  const segments: RenderSegment[] = []
  let firstTextSeen = false
  let i = 0
  while (i < parts.length) {
    const part = parts[i]
    if (part.kind === 'tool') {
      if (showToolTrace.value) {
        const tools: ToolEntry[] = []
        while (i < parts.length) {
          const p = parts[i]
          if (p.kind !== 'tool') break
          tools.push(p.tool)
          i++
          const attached = anchors?.get(p.tool.id)
          if (attached?.length) {
            segments.push({ key: `${entry.id}-g${segments.length}`, kind: 'tools', tools: tools.splice(0), isLastPart: false })
            for (const a of attached) {
              segments.push({ key: `${entry.id}-a${segments.length}`, kind: 'sticker', sticker: a.sticker, role: a.role, isLastPart: i === parts.length })
            }
          }
        }
        if (tools.length) segments.push({ key: `${entry.id}-g${segments.length}`, kind: 'tools', tools, isLastPart: i === parts.length })
      } else {
        i++
      }
    } else if (part.kind === 'reasoning') {
      if (thinkingDisplay.value !== 'hidden') {
        segments.push({ key: `${entry.id}-r${segments.length}`, kind: 'reasoning', text: part.text, isLastPart: i === parts.length - 1 })
      }
      i++
    } else if (part.kind === 'media') {
      segments.push({ key: `${entry.id}-m${segments.length}`, kind: 'media', media: part.media, isLastPart: i === parts.length - 1 })
      i++
    } else if (part.kind === 'sticker') {
      segments.push({ key: `${entry.id}-s${segments.length}`, kind: 'sticker', sticker: part.sticker, role: entry.role, isLastPart: i === parts.length - 1 })
      i++
    } else if (part.kind === 'text') {
      segments.push({
        key: `${entry.id}-t${segments.length}`,
        kind: 'text',
        text: part.text,
        firstTextOfEntry: !firstTextSeen,
        isLastPart: i === parts.length - 1,
        messageProp: { role: entry.role, content: part.text ?? '', timestamp: entry.timestamp, source: entry.source },
      })
      firstTextSeen = true
      i++
    } else {
      // parts 里出现本版本不认识的 kind（DB 由更新版本的写入方产生时才会到这）：
      // 落到 text 兜底会把原始结构吐成气泡文本，且给 AI 消息挂一个空头像——
      // 这里显式降级为一行占位文案，只带 kind 名（不带内容），不泄漏 JSON。
      const kind = String((part as { kind?: unknown }).kind ?? '').slice(0, 24)
      segments.push({ key: `${entry.id}-x${segments.length}`, kind: 'unsupported', text: kind, isLastPart: i === parts.length - 1 })
      i++
    }
  }
  return segments
}

const segmentsByEntry = computed(() => {
  void segCacheVersion.value // 追踪设置变化，切换时整体失效重算
  const result: { entry: ChatEntry; segments: RenderSegment[] }[] = []
  const anchored = resolveStickerAnchors()
  for (const entry of props.messages) {
    const cached = segCache.get(entry)
    if (cached && cached.v === segCacheVersion.value && cached.partsRef === entry.parts
      && !anchored.affected.has(entry.id) && !cached.anchored) {
      result.push({ entry, segments: cached.segs })
    } else {
      const parts = anchored.placed.size
        ? entry.parts.filter(p => p.kind !== 'sticker' || !anchored.placed.has(p.sticker))
        : entry.parts
      const segs = computeSegments(entry, parts, anchored.byEntry.get(entry.id))
      segCache.set(entry, { v: segCacheVersion.value, partsRef: entry.parts, segs, anchored: anchored.affected.has(entry.id) })
      result.push({ entry, segments: segs })
    }
  }
  return result
})

/** 思考块运行中（shimmer）：live entry 的最后一段且整回合仍在思考 */
const isReasoningRunning = (seg: RenderSegment, entry: ChatEntry): boolean =>
  !!seg.isLastPart && entry.id === props.liveEntryId && props.isThinking

const scrollToBottom = () => {
  // 仅吸底时自动跟随；用户上滚回看历史时不打断（见 onScroll 定义）
  if (!isPinnedToBottom.value) return
  nextTick(stickToBottom)
}

// 滚动触发（数据侧）：user entry 入列（用户发消息）→ 强制重新贴底；
// assistant entry 入列不强制——用户正在上方回看历史时不打断（RO 只在吸底期跟随）。
// 流式文本/工具 detail 增长不再挂 watch：高度变化由 ResizeObserver 统一接管。
const lastEntry = computed(() => props.messages[props.messages.length - 1])
watch(() => props.messages.length, () => {
  if (lastEntry.value?.role === 'user') isPinnedToBottom.value = true
  scrollToBottom()
})
watch(() => props.isThinking, (v) => { if (v) { isPinnedToBottom.value = true; scrollToBottom() } })

// 思考中占位：有流式文本/工具/reasoning 时不显示（它们已是工作指示）
const showThinking = computed(() =>
  props.isThinking && !!lastEntry.value && lastEntry.value.parts.length === 0
)

// ── 图标（lucide 风格内联 SVG）──
const UI_BRAIN = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 5a3 3 0 1 0-5.997.125 4 4 0 0 0-2.526 5.77 4 4 0 0 0 .556 6.588A4 4 0 1 0 12 18Z"/><path d="M12 5a3 3 0 1 1 5.997.125 4 4 0 0 1 2.526 5.77 4 4 0 0 1-.556 6.588A4 4 0 1 1 12 18Z"/><path d="M15 13a4.5 4.5 0 0 1-3-4 4.5 4.5 0 0 1-3 4"/><path d="M17.599 6.5a3 3 0 0 0 .399-1.375"/><path d="M6.003 5.125A3 3 0 0 0 6.401 6.5"/><path d="M3.477 10.896a4 4 0 0 1 .585-.396"/><path d="M19.938 10.5a4 4 0 0 1 .585.396"/><path d="M6 18a4 4 0 0 1-1.967-.516"/><path d="M19.967 17.484A4 4 0 0 1 18 18"/></svg>'
const UI_CHEVRON_DOWN = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>'
</script>

<template>
  <div class="chat-list-shell">
  <div class="chat-scroll-area" ref="scrollRef" @scroll="onScroll">
    <!-- 内层包裹：ResizeObserver 观察它以获得"内容总高度"变化（滚动容器自身
         盒子恒为视口大小，观察不到 scrollHeight 变化），所有消息行移入其中 -->
    <div class="chat-scroll-inner" ref="innerRef">
    <!-- 消息流（分段渲染模型）：每条 entry 的 parts 归并为渲染段——text 气泡 /
         工具组卡片 / reasoning 折叠块按真实顺序交错。流式与固化同一路径。 -->
    <template v-for="{ entry, segments } in segmentsByEntry" :key="entry.id">
      <template v-for="seg in segments" :key="seg.key">
        <!-- 工具组（连续工具段合并；running→done/failed 状态机） -->
        <div v-if="seg.kind === 'tools'" class="message-row tool">
          <ToolBubble :tools="seg.tools!" />
        </div>
        <!-- 思考过程：chat.thinkingDisplay 三态——hidden 不渲染；collapsed/expanded 控制默认折叠 -->
        <div v-else-if="seg.kind === 'reasoning'" class="message-row tool">
          <div class="reasoning-block">
            <button
              class="rb-toggle"
              :class="{ 'rb-expanded': isReasoningExpanded(seg.key) }"
              @click="toggleReasoning(seg.key)"
            >
              <span class="icon-wrap rb-icon" :class="{ 'rb-running': isReasoningRunning(seg, entry) }" v-html="UI_BRAIN"></span>
              <span v-if="isReasoningRunning(seg, entry)" class="rb-label shimmer-text">思考中…</span>
              <span v-else class="rb-label">思考过程</span>
              <span class="icon-wrap rb-chevron" v-html="UI_CHEVRON_DOWN"></span>
            </button>
            <CollapseReveal :open="isReasoningExpanded(seg.key)">
              <div class="rb-body">{{ seg.text }}</div>
            </CollapseReveal>
          </div>
        </div>
        <!-- 生成媒体（media part）：图墙/单图 + 灯箱，与文本气泡同侧无头像 -->
        <div v-else-if="seg.kind === 'media'" class="message-row tool">
          <MediaParts :media="seg.media!" />
        </div>
        <!-- 表情包（sticker part）：独立小图，用户表情经 asset 协议渲染 -->
        <div v-else-if="seg.kind === 'sticker'" class="message-row sticker" :class="seg.role">
          <img
            class="sticker-part-img"
            :src="stickerSrc(seg.sticker!)"
            :alt="seg.sticker!.label"
            :title="seg.sticker!.label"
            draggable="false"
            @click="emit('previewImage', stickerSrc(seg.sticker!))"
          />
        </div>
        <!-- 未知 part kind 的显式降级：不渲染空气泡、不外泄原始 JSON -->
        <div v-else-if="seg.kind === 'unsupported'" class="message-row tool">
          <div class="unsupported-part">
            暂不支持的内容类型{{ seg.text ? `（${seg.text}）` : '' }}，请升级版本查看。
          </div>
        </div>
        <!-- 文本段：完整 MessageBubble（raw 仅流式 live entry——同一 Markdown 管道
             实时渲染，仅隐藏 meta/提案卡片）。firstTextOfEntry：AI 消息首段带头像。 -->
        <MessageBubble
          v-else-if="seg.kind === 'text'"
          :message="seg.messageProp!"
          :copied-id="copiedId"
          :msg-index="entry.id === liveEntryId ? -1 : seg.key"
          :raw="entry.id === liveEntryId"
          :turn-id="entry.turnId"
          :show-fork="!!entry.turnId && entry.id !== liveEntryId && !!seg.firstTextOfEntry"
          @copy="(text: string, id: string) => emit('copy', text, id)"
          @preview-image="(url: string) => emit('previewImage', url)"
          @start-goal="(goal: string) => emit('startGoal', goal)"
          @fork="(turnId: string) => emit('forkTurn', turnId)"
        />
      </template>
    </template>

    <!-- 思考中（有 parts 时不显示——它们已是工作指示） -->
    <div v-if="showThinking" class="message-row assistant">
      <div class="bubble-container">
        <div class="message-bubble thinking-bubble">
          <span class="dot"></span><span class="dot"></span><span class="dot"></span>
        </div>
      </div>
    </div>
    </div>

  </div>

    <!-- 回到底部浮标：脱离滚动内容流（绝对定位于列表外壳），
         否则 sticky 元素本身占据滚动内容高度、并随内容增长漂移 -->
    <transition name="jump-fade">
      <button v-if="!isPinnedToBottom" class="jump-bottom-btn" @click="jumpToBottom"
        title="回到底部" aria-label="回到底部">
        <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 5v14"/><path d="m19 12-7 7-7-7"/></svg>
      </button>
    </transition>
  </div>
</template>

<style scoped>
/* 外壳承载滚动区 + 浮标定位上下文（浮标不再进入滚动内容流） */
.chat-list-shell { position: relative; flex: 1; min-height: 0; display: flex; flex-direction: column; }
.chat-scroll-area {
  flex: 1; overflow-y: auto; padding: 16px 20px;
}
/* 内层内容包裹（ResizeObserver 观察目标）：承载行间 gap 与列布局 */
.chat-scroll-inner { display: flex; flex-direction: column; gap: var(--msg-gap); }
.chat-scroll-area::-webkit-scrollbar { width: 5px; }
.chat-scroll-area::-webkit-scrollbar-thumb { background: var(--border-default); border-radius: 8px; }
.chat-scroll-area::-webkit-scrollbar-thumb:hover { background: var(--border-strong); }
.chat-scroll-area::-webkit-scrollbar-track { background: transparent; }

/* ── 回到底部浮标（绝对定位于列表外壳底缘，不占滚动内容高度）── */
.jump-bottom-btn {
  position: absolute; bottom: 12px; left: 50%; transform: translateX(-50%);
  z-index: 2;
  width: 34px; height: 34px;
  display: flex; align-items: center; justify-content: center;
  border-radius: var(--radius-full);
  background: var(--glass-bg);
  border: 0.5px solid var(--border-default);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  color: var(--text-secondary); cursor: pointer;
  box-shadow: var(--shadow-md);
  transition: all 0.2s;
}
.jump-bottom-btn:hover { color: var(--text-primary); background: var(--btn-glass-hover); border-color: var(--border-strong); }
.jump-fade-enter-active, .jump-fade-leave-active { transition: opacity 0.2s, transform 0.2s; }
/* 进出动效需保留居中位移，否则 transform 覆盖 translateX(-50%) 会让浮标偏左 */
.jump-fade-enter-from, .jump-fade-leave-to { opacity: 0; transform: translateX(-50%) translateY(6px); }
@media (prefers-reduced-motion: reduce) {
  .jump-bottom-btn, .jump-fade-enter-active, .jump-fade-leave-active { transition: none; }
}

.message-row { display: flex; flex-direction: column; }
.message-row.assistant { align-items: flex-start; }
/* 工具活动/思考块：与 AI 气泡同侧（左侧），无头像缩进（原型对齐方式） */
.message-row.tool { align-items: flex-start; }
/* P1: 长会话性能——浏览器跳过屏外消息行的布局/绘制（auto 关键字记忆上次渲染高度，
   滚动条稳定不抖动）。配合 P4 缓存，历史消息既不重算也不重排。 */
.message-row.tool { content-visibility: auto; contain-intrinsic-size: auto 48px; }
/* 媒体行比工具行高一个量级：不覆写离屏估高，回看历史时滚动条会按 48px 估算再跳回真实高 */
.message-row.tool:has(.media-part) { contain-intrinsic-size: auto 220px; }
.message-row.assistant:has(.message-bubble) { content-visibility: auto; contain-intrinsic-size: auto 120px; }
.bubble-container { max-width: 80%; }

.thinking-bubble {
  background: var(--chat-ai-bubble-bg); border-radius: var(--bubble-radius);
  padding: 16px 24px; display: flex; gap: 6px; align-items: center;
}
.dot { width: 8px; height: 8px; border-radius: 50%; background: var(--text-tertiary); animation: dot-pulse 1.4s ease-in-out infinite; }
.dot:nth-child(2) { animation-delay: 0.2s; }
.dot:nth-child(3) { animation-delay: 0.4s; }
@keyframes dot-pulse {
  0%, 60%, 100% { opacity: 0.3; transform: scale(0.8); }
  30% { opacity: 1; transform: scale(1.1); }
}

/* ── 思考过程折叠块（原型：非气泡 toggle 行 + 左缘线正文区）── */
.reasoning-block { max-width: 85%; display: flex; flex-direction: column; }
.rb-toggle {
  display: inline-flex; align-items: center; gap: 6px;
  align-self: flex-start;
  padding: 4px 8px; border-radius: var(--radius-md);
  background: transparent; border: none;
  font-size: 11px; color: var(--text-tertiary);
  cursor: pointer; transition: color 0.15s, background 0.15s;
}
.rb-toggle:hover { color: var(--text-secondary); background: var(--interactive-hover); }
.rb-icon { width: 12px; height: 12px; display: flex; }
.rb-icon svg { width: 100%; height: 100%; }
.rb-icon.rb-running { color: var(--chat-avatar-color); animation: rb-pulse 1.6s ease-in-out infinite; }
@keyframes rb-pulse { 50% { opacity: 0.45; } }
.rb-label { font-size: 11px; }
.rb-chevron {
  width: 11px; height: 11px; display: flex;
  transition: transform 0.2s var(--ease-spring);
}
.rb-chevron svg { width: 100%; height: 100%; }
.rb-expanded .rb-chevron { transform: rotate(180deg); }

/* shimmer：思考中文字流光（原型 shimmer-text） */
.shimmer-text {
  background: linear-gradient(90deg,
    color-mix(in srgb, var(--text-color) 35%, transparent) 25%,
    var(--text-color) 50%,
    color-mix(in srgb, var(--text-color) 35%, transparent) 75%);
  background-size: 200% 100%;
  -webkit-background-clip: text; background-clip: text;
  color: transparent;
  animation: shimmer 1.8s linear infinite;
}
@keyframes shimmer {
  0% { background-position: 200% 0; }
  100% { background-position: -200% 0; }
}

.rb-body {
  margin-top: 4px;
  border-left: 2px solid var(--chat-avatar-border);
  background: var(--interactive-hover);
  border-radius: 0 var(--radius-md) var(--radius-md) 0;
  padding: 8px 12px;
  white-space: pre-wrap; word-break: break-word;
  max-height: 240px; overflow-y: auto;
  font-size: 11.5px; line-height: 1.6;
  color: var(--text-tertiary);
}
.rb-body { color: var(--text-secondary); background: var(--clr-surface-container-low); }

/* 未知 part kind 降级行：与思考块同侧同宽，虚线边框表明「这里本该有内容」 */
.unsupported-part {
  font-size: 11.5px; color: var(--text-tertiary);
  padding: 6px 10px;
  border: 0.5px dashed var(--border-subtle);
  border-radius: var(--radius-md);
}
.shimmer-text { background: none; color: var(--text-secondary); animation: none; }
/* 表情 part：与 MessageBubble 的 /stickers/ markdown 图片同款尺寸 */
.message-row.sticker { content-visibility: auto; contain-intrinsic-size: auto 128px; }
.message-row.sticker.assistant { align-items: flex-start; padding-left: 36px; }
.message-row.sticker.user { align-items: flex-end; }
.sticker-part-img { display: block; width: 120px; max-width: 100%; height: auto; margin: 4px 0; cursor: pointer; border-radius: var(--radius-md); }
.jump-bottom-btn { background: var(--clr-surface-container-lowest); color: var(--text-primary); }
.jump-bottom-btn:hover { background: var(--clr-surface-container-high); }
</style>
