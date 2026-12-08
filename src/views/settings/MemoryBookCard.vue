<!-- L7 用户可见层 — 记忆册（PRD §7.2） -->
<!-- 职责: 列表 / 筛选 / 置顶（进出核心画像）/ 更正（保留版本轨迹）/ 删除（软撤销，立即从召回摘除）；内嵌被遗忘权与已撤销恢复 -->
<!-- 规则: R8.6.4, T0-T6 字号 / 语义 Token（禁硬编码色值） -->
<!-- 2026-12-08 UI 优化 Step 2：超长记忆默认折叠到 4 行；核心画像容量条；
     「活跃记忆总数」与「记忆册可见条数」的统计口径说明；原生 Emoji 换成 SettingsLineIcon。
     2026-12-08 修复：展开/收起改为单段落容器的 height 过渡（原两个互斥 CollapseReveal 会先塌陷再回弹）。 -->
<script setup lang="ts">
import { ref, watch, nextTick, onMounted, onBeforeUnmount } from 'vue'
import {
  animaMemoryBookList,
  animaMemorySetPinned,
  animaMemoryCorrect,
  animaMemoryForget,
  animaMemoryHistory,
  onMemoryRevoked,
  onMemoryRevised,
  onGraphChanged,
} from '@/api/anima'
import type { MemoryEntry, MemoryVersion } from '@/api/anima'
import { useTauriEvents } from '@/composables/useTauriEvents'
import { useConfirm } from '@/composables/useConfirm'
import { getErrorMessage } from '@/core/errors'
import MemoryEraseCard from './MemoryEraseCard.vue'
import SettingsLineIcon from '@/components/SettingsLineIcon.vue'

/** 库内「活跃记忆」总数（anima_stats.active_count）。由宿主传入，用来把两种统计口径并排说清；不传则不显示口径说明。 */
withDefaults(defineProps<{ activeCount?: number | null }>(), { activeCount: null })

// 原生 window.confirm() 在本应用静默返回 true 且没有任何 UI ⇒ 删除必须走应用内确认
const { confirm } = useConfirm()

const PAGE = 30
const TYPE_LABELS: Record<string, string> = { semantic: '事实/偏好', episodic: '经历', procedural: '做法', dream: '梦境' }
const SOURCE_LABELS: Record<string, string> = {
  user: '你说的',
  extracted: '对话提取',
  care: '感知关怀',
  perception: '感知观察',
  dream: '梦境',
}

const items = ref<MemoryEntry[]>([])
const total = ref(0)
const pinnedCount = ref(0)
const profileChars = ref(0)
const profileMax = ref(1200)
const itemMax = ref(200)
const loading = ref(false)
const error = ref('')
const notice = ref('')

const typeFilter = ref('')
const pinFilter = ref<'all' | 'pinned' | 'unpinned'>('all')
const sort = ref<'newest' | 'oldest' | 'importance'>('newest')
const keyword = ref('')

const editingId = ref('')
const editText = ref('')
const saving = ref(false)
const historyOpen = ref<Record<string, boolean>>({})
const histories = ref<Record<string, MemoryVersion[]>>({})
const showErase = ref(false)

// ── 超长记忆折叠（默认 4 行，点「展开全文」单容器高度过渡）──
// 是否「超长」靠实测而不是按字数猜：折叠态下比较 scrollHeight / clientHeight。
// 宽度变化（窗口缩放、子 Tab 从隐藏切回来）靠 ResizeObserver 重测；元素没有布局高度（display:none）时跳过，
// 避免把已知的「超长」误测成「不超长」。
//
// 展开/收起动画：**只有一个段落容器**，对它自己的 height 做单向过渡。
// （原实现是两个互斥的 CollapseReveal 上下叠放：离场走 --duration-fast、进场走 --duration-normal，
//  旧块先快速归零、新块慢速撑开 → 卡片总高度先反向塌陷再回弹，并伴随两段文本交叉闪烁。）
//   展开：先把高度钉死在当前 4 行高度 → 去掉 .book-clamp（高度被钉住，视觉无跳变）→ 过渡到 scrollHeight → 结束后清掉内联高度；
//   收起：先钉在当前完整高度 → 过渡到 4 行高度 → 结束后才挂回 .book-clamp 并清掉内联高度（两者同高，无跳变）。
//   中途再点一次：从「当前实际高度」原地换向，高度始终单向连续变化。
//   结束靠 transitionend，并用计时器兜底（元素被隐藏 / 打断时 transitionend 不保证触发）。
//   prefers-reduced-motion：直接跳到终态，不起过渡。
const CLAMP_LINES = 4 // 与样式里 .book-clamp 的 -webkit-line-clamp 配套：改行数要两处一起改
const expanded = ref<Record<string, boolean>>({}) // 逻辑状态（aria-expanded / 按钮文案），点击立刻翻转
const unclamped = ref<Record<string, boolean>>({}) // 视觉状态：.book-clamp 是否已摘掉（展开开始时摘、收起结束时挂）
const animating = ref<Record<string, boolean>>({}) // 正在过渡：加 .is-animating（overflow:hidden + height 过渡）
const overflowing = ref<Record<string, boolean>>({})
const clampEls = new Map<string, HTMLElement>()
const cancelAnim = new Map<string, () => void>()
const rootEl = ref<HTMLElement | null>(null)
let resizeObs: ResizeObserver | null = null

function setClampEl(id: string, el: unknown): void {
  // 函数式 ref 每次重渲染都会先以 null 再以新 el 重新调用（过渡期间 animating 状态变化也会触发），
  // 所以这里只维护元素表，绝不能在 null 时打断动画；整体清理在 onBeforeUnmount。
  if (el instanceof HTMLElement) clampEls.set(id, el)
  else clampEls.delete(id)
}

function measureClamp(): void {
  for (const [id, el] of clampEls) {
    // 展开态 / 过渡中的元素没有 4 行截断，测了也是假的
    if (unclamped.value[id] || el.clientHeight === 0) continue
    const over = el.scrollHeight > el.clientHeight + 1
    if (over !== !!overflowing.value[id]) overflowing.value[id] = over
  }
}

const prefersReducedMotion = (): boolean =>
  typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches

/** 等高度过渡结束：transitionend 为准，计时器兜底；返回的函数用来打断（不执行 done）。 */
function onHeightSettled(el: HTMLElement, done: () => void): () => void {
  const raw = getComputedStyle(el).transitionDuration // 形如 "0.3s" / "300ms"；jsdom 里是空串 → 用 300ms 兜底
  const parsed = parseFloat(raw) * (/ms\s*$/.test(raw) ? 1 : 1000)
  const ms = Number.isFinite(parsed) && parsed > 0 ? parsed : 300
  let finished = false
  const finish = () => {
    if (finished) return
    finished = true
    cancel()
    done()
  }
  const onEnd = (ev: TransitionEvent) => { if (ev.target === el && ev.propertyName === 'height') finish() }
  const timer = setTimeout(finish, ms + 80)
  const cancel = () => { clearTimeout(timer); el.removeEventListener('transitionend', onEnd) }
  el.addEventListener('transitionend', onEnd)
  return () => { finished = true; cancel() }
}

const animToken = new Map<string, number>() // 连点时作废上一次点击在 await nextTick 之后的续执行

async function toggleExpand(id: string): Promise<void> {
  const el = clampEls.get(id)
  const willExpand = !expanded.value[id]
  expanded.value[id] = willExpand
  const token = (animToken.get(id) ?? 0) + 1
  animToken.set(id, token)
  // 打断上一段未结束的过渡，从它当前的实际高度原地换向（没有过渡时就是当前渲染高度）
  cancelAnim.get(id)?.()
  cancelAnim.delete(id)
  const from = el ? el.getBoundingClientRect().height : 0

  // 没有布局（元素被隐藏）、用户要求减少动态：直接跳到终态
  if (!el || from <= 0 || prefersReducedMotion()) {
    if (el) el.style.height = ''
    unclamped.value[id] = willExpand
    animating.value[id] = false
    await nextTick()
    measureClamp()
    return
  }

  el.style.height = `${from}px` // 钉住起始高度（此刻还没有 transition 声明，不会触发动画）
  animating.value[id] = true
  if (willExpand) unclamped.value[id] = true // 展开：先摘 .book-clamp，高度已被钉住
  await nextTick() // 等 .is-animating / .book-clamp 的变化落到 DOM
  if (animToken.get(id) !== token) return // 期间又点了一次：由那一次接管

  const lineHeight = parseFloat(getComputedStyle(el).lineHeight)
  const to = willExpand ? el.scrollHeight : lineHeight * CLAMP_LINES
  const settle = () => {
    el.style.height = ''
    if (!willExpand) unclamped.value[id] = false // 收起：过渡结束才挂回 .book-clamp（与 4 行高度一致，无跳变）
    animating.value[id] = false
    cancelAnim.delete(id)
    void nextTick(measureClamp)
  }
  if (!Number.isFinite(to) || Math.abs(to - from) < 1) { settle(); return }

  void el.offsetHeight // 强制回流，确保起始高度已生效
  el.style.height = `${to}px`
  cancelAnim.set(id, onHeightSettled(el, settle))
}

let seq = 0 // 丢弃乱序返回的旧请求
let reloadTimer: ReturnType<typeof setTimeout> | null = null
let keywordTimer: ReturnType<typeof setTimeout> | null = null

function hasFilter(): boolean {
  return !!typeFilter.value || pinFilter.value !== 'all' || !!keyword.value.trim()
}

async function fetchPage(offset: number, limit: number) {
  const mine = ++seq
  loading.value = true
  try {
    const page = await animaMemoryBookList({
      memoryType: typeFilter.value || null,
      pinned: pinFilter.value === 'all' ? null : pinFilter.value === 'pinned',
      keyword: keyword.value.trim() || null,
      sort: sort.value,
      limit,
      offset,
    })
    return mine === seq ? page : null
  } catch (e) {
    if (mine === seq) error.value = getErrorMessage(e)
    return null
  } finally {
    if (mine === seq) loading.value = false
  }
}

function summarize(page: { total: number; pinnedCount: number; profileChars: number; profileMaxChars: number; itemMaxChars: number }): void {
  total.value = page.total
  pinnedCount.value = page.pinnedCount
  profileChars.value = page.profileChars
  profileMax.value = page.profileMaxChars
  itemMax.value = page.itemMaxChars
}

/** 回到第一页（筛选 / 排序变化） */
async function resetAndLoad(): Promise<void> {
  const page = await fetchPage(0, PAGE)
  if (!page) return
  items.value = page.items
  summarize(page)
}

/** 保持已加载的条数重新取（增删改之后；不把用户滚到一半的列表重置回第一页） */
async function reload(): Promise<void> {
  const page = await fetchPage(0, Math.max(items.value.length, PAGE))
  if (!page) return
  items.value = page.items
  summarize(page)
}

async function loadMore(): Promise<void> {
  const page = await fetchPage(items.value.length, PAGE)
  if (!page) return
  items.value = [...items.value, ...page.items]
  summarize(page)
}

function scheduleReload(): void {
  if (reloadTimer) clearTimeout(reloadTimer)
  reloadTimer = setTimeout(() => void reload(), 200)
}

function clearMessages(): void {
  error.value = ''
  notice.value = ''
}

async function togglePin(e: MemoryEntry): Promise<void> {
  clearMessages()
  try {
    const r = await animaMemorySetPinned(e.id, !e.isPinned)
    if (r.status === 'ok') {
      notice.value = r.hint || (r.pinned ? '已加入核心画像：之后每轮对话都会带上这条' : '已移出核心画像')
    } else {
      error.value = r.hint || '这条记忆已不存在'
    }
  } catch (err) {
    error.value = getErrorMessage(err)
  }
  await reload()
}

function startEdit(e: MemoryEntry): void {
  clearMessages()
  editingId.value = e.id
  editText.value = e.content
}

function cancelEdit(): void {
  editingId.value = ''
  editText.value = ''
}

async function saveEdit(e: MemoryEntry): Promise<void> {
  clearMessages()
  const text = editText.value.trim()
  if (!text) {
    error.value = '更正内容不能为空'
    return
  }
  saving.value = true
  try {
    const r = await animaMemoryCorrect(e.id, text)
    if (r.status === 'ok') {
      notice.value = `已更正：旧版保留在「版本轨迹」里，不会再被她想起。${r.hint}`.trim()
      cancelEdit()
      delete histories.value[e.id]
      historyOpen.value[e.id] = false
    } else if (r.status === 'unchanged') {
      notice.value = '内容没有变化'
      cancelEdit()
    } else {
      error.value = r.hint || '更正失败'
    }
  } catch (err) {
    error.value = getErrorMessage(err)
  } finally {
    saving.value = false
  }
  await reload()
}

async function remove(e: MemoryEntry): Promise<void> {
  const ok = await confirm({
    title: '删除这条记忆',
    message: `「${e.content.length > 60 ? `${e.content.slice(0, 60)}…` : e.content}」将立即从她的回忆里摘除。\n可以在下方「按条件擦除 / 已撤销记忆」里恢复。`,
    confirmText: '删除',
    danger: true,
  })
  if (!ok) return
  clearMessages()
  try {
    const r = await animaMemoryForget(e.id)
    if (r.status === 'ok') notice.value = '已删除（可在「已撤销记忆」里恢复）'
    else error.value = '这条记忆已不存在'
  } catch (err) {
    error.value = getErrorMessage(err)
  }
  await reload()
}

async function toggleHistory(e: MemoryEntry): Promise<void> {
  const open = !historyOpen.value[e.id]
  historyOpen.value[e.id] = open
  if (!open || histories.value[e.id]) return
  try {
    histories.value[e.id] = await animaMemoryHistory(e.id)
  } catch (err) {
    historyOpen.value[e.id] = false
    error.value = getErrorMessage(err)
  }
}

function versionTag(v: MemoryVersion, currentId: string): string {
  if (v.id === currentId) return '当前'
  return v.isRevoked ? '已取代' : '旧版'
}

function formatTime(secs: number): string {
  const d = new Date(secs * 1000)
  const sameYear = d.getFullYear() === new Date().getFullYear()
  return d.toLocaleString('zh-CN', {
    ...(sameYear ? {} : { year: 'numeric' }),
    month: 'numeric',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  })
}

watch([typeFilter, pinFilter, sort], () => void resetAndLoad())
watch(keyword, () => {
  if (keywordTimer) clearTimeout(keywordTimer)
  keywordTimer = setTimeout(() => void resetAndLoad(), 300)
})
// 列表变了（首屏、加载更多、更正/删除后重取）就重测哪些条目超长
watch(items, () => void nextTick(measureClamp), { flush: 'post' })

onMounted(() => {
  void resetAndLoad()
  if (typeof ResizeObserver !== 'undefined' && rootEl.value) {
    resizeObs = new ResizeObserver(() => measureClamp())
    resizeObs.observe(rootEl.value)
  }
})
onBeforeUnmount(() => {
  if (reloadTimer) clearTimeout(reloadTimer)
  if (keywordTimer) clearTimeout(keywordTimer)
  resizeObs?.disconnect()
  for (const cancel of cancelAnim.values()) cancel()
  cancelAnim.clear()
})

// 对话里说「忘掉 / 更正」、他窗口擦除、记忆写入都会改列表 —— 一律失效重取（不在本地猜哪一行该改）
useTauriEvents(() => [
  onMemoryRevoked(() => scheduleReload()),
  onMemoryRevised(() => scheduleReload()),
  onGraphChanged(() => scheduleReload()),
])

defineExpose({ reload })
</script>

<template>
  <div ref="rootEl" class="book">
    <p class="book-summary">
      记忆册可见 {{ total }} 条<template v-if="hasFilter()">（当前筛选）</template> · 已置顶 {{ pinnedCount }} 条 · 核心画像 {{ profileChars }}/{{ profileMax }} 字
    </p>
    <!-- 核心画像容量条：只用 transform 缩放，接近上限时换危险色 -->
    <div
      class="profile-meter"
      :class="{ 'is-full': profileMax > 0 && profileChars / profileMax >= 0.9 }"
      role="meter"
      aria-label="核心画像容量"
      aria-valuemin="0"
      :aria-valuemax="profileMax"
      :aria-valuenow="profileChars"
    >
      <span class="profile-meter-fill" :style="{ transform: `scaleX(${profileMax > 0 ? Math.min(1, profileChars / profileMax) : 0})` }"></span>
    </div>
    <p class="book-hint">置顶的内容会进入「核心画像」，每轮对话都带上；只适合姓名、称呼、职业、长期沟通偏好这类几乎不会变的信息（单条 ≤ {{ itemMax }} 字）。</p>
    <p v-if="activeCount !== null" class="book-caliber">
      统计口径：库内「活跃记忆」共 {{ activeCount }} 条，包含已过期、已被更正取代的旧版；记忆册只列当前有效的记忆，所以可见条数更少，也会随筛选变化。
    </p>

    <div class="book-filters">
      <select v-model="typeFilter" class="field-input" aria-label="按类型筛选">
        <option value="">全部类型</option>
        <option v-for="(label, key) in TYPE_LABELS" :key="key" :value="key">{{ label }}</option>
      </select>
      <select v-model="pinFilter" class="field-input" aria-label="按置顶筛选">
        <option value="all">全部</option>
        <option value="pinned">仅置顶</option>
        <option value="unpinned">未置顶</option>
      </select>
      <select v-model="sort" class="field-input" aria-label="排序">
        <option value="newest">最新在前</option>
        <option value="oldest">最早在前</option>
        <option value="importance">按重要度</option>
      </select>
      <input v-model="keyword" class="field-input book-search" placeholder="搜索记忆内容" aria-label="搜索记忆内容" />
    </div>

    <p v-if="notice" class="book-notice">{{ notice }}</p>
    <p v-if="error" class="card-error">{{ error }}</p>

    <div v-if="!loading && items.length === 0" class="card-empty">
      {{ hasFilter() ? '没有符合条件的记忆' : '她还没有记住什么' }}
    </div>
    <ul v-else class="book-list">
      <li v-for="e in items" :key="e.id" class="book-item" :class="{ pinned: e.isPinned }">
        <div class="book-meta">
          <span v-if="e.isPinned && e.inProfile" class="tag tag-pin"><SettingsLineIcon name="bookmark" :size="11" /> 核心画像</span>
          <span v-else-if="e.isPinned" class="tag tag-warn" title="核心画像已满，这条已置顶但暂未进入画像"><SettingsLineIcon name="bookmark" :size="11" /> 已置顶 · 未进入画像</span>
          <span v-if="e.isCorrected" class="tag tag-fix">已更正</span>
          <span class="tag">{{ TYPE_LABELS[e.memoryType] ?? e.memoryType }}</span>
          <span class="meta-text">{{ SOURCE_LABELS[e.source] ?? e.source }} · {{ formatTime(e.createdAt) }}</span>
        </div>

        <div v-if="editingId === e.id" class="book-edit">
          <textarea v-model="editText" class="field-input book-textarea" rows="3" aria-label="更正后的内容" />
          <p v-if="e.isPinned && editText.trim().length > itemMax" class="book-warn">超过 {{ itemMax }} 字，保存后会自动取消置顶</p>
          <div class="book-actions">
            <button class="btn btn-sm" :disabled="saving" @click="saveEdit(e)">{{ saving ? '保存中…' : '保存更正' }}</button>
            <button class="btn btn-sm" :disabled="saving" @click="cancelEdit()">取消</button>
          </div>
        </div>
        <template v-else>
          <!-- 正文始终是同一个 <p>：折叠态带 .book-clamp（4 行截断），展开/收起时只对它自己的 height 做过渡（见 toggleExpand）。
               超长实测也用它，所以没有「折叠段 / 全文」两份 DOM、也没有挂载/卸载切换。 -->
          <p
            :id="`book-full-${e.id}`"
            :ref="(el) => setClampEl(e.id, el)"
            class="book-content"
            :class="{ 'book-clamp': !unclamped[e.id], 'is-animating': !!animating[e.id] }"
          >{{ e.content }}</p>
          <div class="book-actions">
            <button
              v-if="overflowing[e.id]"
              class="btn btn-sm btn-link"
              :aria-expanded="!!expanded[e.id]"
              :aria-controls="`book-full-${e.id}`"
              @click="toggleExpand(e.id)"
            >{{ expanded[e.id] ? '收起' : '展开全文' }}</button>
            <button class="btn btn-sm" @click="togglePin(e)">{{ e.isPinned ? '取消置顶' : '置顶' }}</button>
            <button class="btn btn-sm" @click="startEdit(e)">更正</button>
            <button v-if="e.hasHistory" class="btn btn-sm" @click="toggleHistory(e)">{{ historyOpen[e.id] ? '收起轨迹' : '版本轨迹' }}</button>
            <button class="btn btn-sm btn-danger" @click="remove(e)">删除</button>
          </div>
        </template>

        <ul v-if="historyOpen[e.id] && histories[e.id]" class="book-history">
          <li v-for="v in histories[e.id]" :key="v.id" :class="{ current: v.id === e.id }">
            <span class="history-rev">v{{ v.revision }} · {{ versionTag(v, e.id) }}</span>
            <span class="history-text">{{ v.content }}</span>
          </li>
        </ul>
      </li>
    </ul>

    <button v-if="items.length < total" class="btn btn-block" :disabled="loading" @click="loadMore()">
      {{ loading ? '加载中…' : `加载更多（${items.length}/${total}）` }}
    </button>

    <div class="book-erase">
      <button class="btn btn-block" @click="showErase = !showErase">
        {{ showErase ? '收起「按条件擦除 / 已撤销记忆」' : '按条件擦除 / 已撤销记忆' }}
      </button>
      <MemoryEraseCard v-if="showErase" :standalone="false" @restored="reload()" />
    </div>
  </div>
</template>

<style scoped>
.book {
  display: flex;
  flex-direction: column;
  gap: var(--spacing-sm);
  font-family: var(--font-body);
  color: var(--text-primary);
}

.book-summary {
  font-size: 12px;
  font-weight: 600;
  margin: 0;
}

.book-hint {
  font-size: 11px;
  color: var(--text-tertiary);
  margin: 0;
  line-height: 1.4;
}

.book-caliber {
  font-size: 11px;
  color: var(--text-secondary);
  margin: 0;
  line-height: 1.5;
}

/* 核心画像容量条：轨道固定宽度，填充块用 transform: scaleX（只动合成属性，不触发布局） */
.profile-meter {
  height: 4px;
  border-radius: var(--radius-full);
  background: var(--border-default);
  overflow: hidden;
}
.profile-meter-fill {
  display: block;
  height: 100%;
  border-radius: inherit;
  background: var(--yeli-accent);
  transform-origin: left center;
  transition: transform var(--duration-normal) var(--ease-out);
}
.profile-meter.is-full .profile-meter-fill {
  background: var(--status-danger);
}

.book-filters {
  display: grid;
  grid-template-columns: repeat(3, auto) 1fr;
  gap: 6px;
}

.field-input {
  background: var(--input-bg);
  border: 1px solid var(--input-border);
  border-radius: var(--radius-md);
  color: var(--input-text);
  padding: 6px 10px;
  font-family: var(--font-body);
  font-size: 12px;
  outline: none;
  color-scheme: light dark;
  transition: border-color var(--duration-fast) var(--ease-out);
}

.field-input:focus {
  border-color: var(--yeli-accent, var(--clr-primary));
}

.field-input::placeholder {
  color: var(--input-placeholder);
}

.book-search {
  min-width: 0;
}

.book-textarea {
  width: 100%;
  resize: vertical;
  box-sizing: border-box;
  line-height: 1.5;
}

.book-notice {
  font-size: 12px;
  color: var(--status-success);
  margin: 0;
}

.card-error {
  font-size: 12px;
  color: var(--clr-error);
  margin: 0;
}

.card-empty {
  font-size: 12px;
  color: var(--text-tertiary);
  padding: var(--spacing-md) 0;
  text-align: center;
}

.book-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.book-item {
  background: var(--interactive-hover);
  border-radius: var(--radius-md);
  padding: 8px 10px;
  display: flex;
  flex-direction: column;
  gap: 6px;
  border: 1px solid transparent;
}

.book-item.pinned {
  border-color: var(--border-default);
}

.book-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
}

.tag {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  padding: 1px 8px;
  border-radius: var(--radius-full);
  border: 1px solid var(--border-default);
  color: var(--text-secondary);
}

.tag-pin {
  color: var(--text-primary);
  border-color: var(--yeli-accent, var(--clr-primary));
}

.tag-warn {
  color: var(--text-secondary);
  border-style: dashed;
}

.tag-fix {
  color: var(--status-success);
  border-color: var(--status-success);
}

.meta-text {
  font-size: 11px;
  color: var(--text-tertiary);
}

.book-content {
  font-size: 12px;
  line-height: 1.5;
  margin: 0;
  white-space: pre-wrap;
  word-break: break-word;
}

/* 超长记忆默认折叠到 4 行（与脚本里的超长实测配套：改行数只改这一处） */
.book-clamp {
  display: -webkit-box;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 4;
  line-clamp: 4;
  overflow: hidden;
}

/* 展开/收起过渡中：高度由 JS 钉在起始值后再改到终值，这里只负责裁剪 + 过渡声明。
   文字重排高度必须动 height（transform/opacity 做不到让下方内容跟着上下移动），这是这个组件唯一一处布局类过渡；
   时长/缓动走 Token，展开和收起同一个时长（不再一快一慢）；reduced-motion 由 JS 直接跳终态，全局兑底再把时长压到 0.01ms。 */
.book-content.is-animating {
  overflow: hidden;
  transition: height var(--duration-normal) var(--ease-out);
}

.book-warn {
  font-size: 11px;
  color: var(--clr-error);
  margin: 0;
}

.book-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}

.book-edit {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.book-history {
  list-style: none;
  margin: 0;
  padding: 6px 0 0 10px;
  border-top: 1px dashed var(--border-default);
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.book-history li {
  display: flex;
  gap: 8px;
  font-size: 11px;
  color: var(--text-tertiary);
}

.book-history li.current {
  color: var(--text-primary);
}

.history-rev {
  flex-shrink: 0;
}

.history-text {
  word-break: break-word;
}

.book-erase {
  display: flex;
  flex-direction: column;
  gap: var(--spacing-sm);
  margin-top: var(--spacing-sm);
}

.btn {
  font-family: var(--font-body);
  font-size: 12px;
  font-weight: 600;
  padding: 6px 14px;
  border-radius: var(--radius-full);
  border: 1px solid var(--border-default);
  background: var(--btn-glass-bg);
  color: var(--text-primary);
  cursor: pointer;
  transition:
    background var(--duration-fast) var(--ease-out),
    border-color var(--duration-fast) var(--ease-out),
    opacity var(--duration-fast) var(--ease-out);
}

.btn:hover:not(:disabled) {
  background: var(--btn-glass-hover);
  border-color: var(--border-strong);
}

.btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.btn-block {
  width: 100%;
}

.btn-sm {
  padding: 2px 10px;
  font-size: 11px;
}

/* 「展开全文 / 收起」：无边框的文字链接形态，用强调色文字色 */
.btn-link {
  border-color: transparent;
  background: transparent;
  color: var(--yeli-text-accent);
}
.btn-link:hover:not(:disabled) {
  background: var(--interactive-hover);
  border-color: transparent;
}

.btn-danger {
  border-color: var(--clr-error);
  color: var(--clr-error);
}

.btn-danger:hover:not(:disabled) {
  background: var(--clr-error-container);
  border-color: var(--clr-error);
}
</style>
