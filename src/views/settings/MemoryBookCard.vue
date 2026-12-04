<!-- L7 用户可见层 — 记忆册（PRD §7.2） -->
<!-- 职责: 列表 / 筛选 / 置顶（进出核心画像）/ 更正（保留版本轨迹）/ 删除（软撤销，立即从召回摘除）；内嵌被遗忘权与已撤销恢复 -->
<!-- 规则: R8.6.4, T0-T6 字号 / 语义 Token（禁硬编码色值） -->
<script setup lang="ts">
import { ref, watch, onMounted, onBeforeUnmount } from 'vue'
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

onMounted(() => void resetAndLoad())
onBeforeUnmount(() => {
  if (reloadTimer) clearTimeout(reloadTimer)
  if (keywordTimer) clearTimeout(keywordTimer)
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
  <div class="book">
    <p class="book-summary">
      她现在记着 {{ total }} 条 · 已置顶 {{ pinnedCount }} 条 · 核心画像 {{ profileChars }}/{{ profileMax }} 字
    </p>
    <p class="book-hint">置顶的内容会进入「核心画像」，每轮对话都带上；只适合姓名、称呼、职业、长期沟通偏好这类几乎不会变的信息（单条 ≤ {{ itemMax }} 字）。</p>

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
          <span v-if="e.isPinned && e.inProfile" class="tag tag-pin">📌 核心画像</span>
          <span v-else-if="e.isPinned" class="tag tag-warn" title="核心画像已满，这条已置顶但暂未进入画像">📌 已置顶 · 未进入画像</span>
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
          <p class="book-content">{{ e.content }}</p>
          <div class="book-actions">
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

.btn-danger {
  border-color: var(--clr-error);
  color: var(--clr-error);
}

.btn-danger:hover:not(:disabled) {
  background: var(--clr-error-container);
  border-color: var(--clr-error);
}
</style>
