<!-- L7 用户可见层 — 被遗忘权面板卡片 (v1.6) -->
<!-- 职责: 按 EraseFilter 擦除记忆 + 展示/恢复已撤销记忆 -->
<!-- 规则: R8.6.4, T0-T6 字号 / 语义 Token（禁硬编码色值） -->
<script setup lang="ts">
import { ref, onMounted } from 'vue'
import { animaMemoryErase, animaMemoryRestore, animaMemoryListRevoked, onMemoryRevoked, onMemoryRevised } from '@/api/anima'
import { useTauriEvents } from '@/composables/useTauriEvents'
import { useConfirm } from '@/composables/useConfirm'
import { getErrorMessage } from '@/core/errors'
import SettingsLineIcon from '@/components/SettingsLineIcon.vue'
import type { EraseFilter } from '@/api/anima'

withDefaults(defineProps<{ standalone?: boolean }>(), { standalone: true })
const emit = defineEmits<{ restored: [id: string] }>()

// 原生 window.confirm() 在本应用静默返回 true 且没有任何 UI（判据见 tests/unit/nativeDialogBan.test.ts）
// ⇒ 批量软撤销必须走应用内确认，并把命中范围写在弹窗里。
const { confirm } = useConfirm()

interface RevokedEntry {
  id: string
  content?: string
  revokedAt?: number
  /** 已被更正取代的旧版：有有效的新版接替它，恢复它会让新旧两版同时回到召回里——不提供恢复 */
  superseded?: boolean
}

const subject = ref('')
const beforeDate = ref('')
const afterDate = ref('')
const tagsText = ref('')

const erasing = ref(false)
const error = ref('')
const lastResult = ref('')
const revoked = ref<RevokedEntry[]>([])

/** date input(YYYY-MM-DD) → unix 秒；空串返回 null（Rust Option<i64> 接受 null） */
function dateToSeconds(d: string): number | null {
  if (!d) return null
  const ms = new Date(d).getTime()
  return Number.isNaN(ms) ? null : Math.floor(ms / 1000)
}

function buildFilter(): EraseFilter {
  const tags = tagsText.value
    .split(/[,，]/)
    .map((t) => t.trim())
    .filter(Boolean)
  // before/after 绑定类型为 number，但 Rust 侧为 Option<i64>，null 即"未限定"
  return {
    subject: subject.value.trim() || null,
    before: dateToSeconds(beforeDate.value),
    after: dateToSeconds(afterDate.value),
    tags: tags.length ? tags : null,
  } as EraseFilter
}

/** 把过滤条件写成人话，供确认弹窗展示。
 *  空过滤 = 全部未撤销记忆（Rust `build_erase_where` 只剩 `WHERE is_revoked = 0`），
 *  这一形必须明说 —— 否则四个框都空着点一下就把整个记忆库软撤销，屏幕上却像"没命中任何条件"。 */
function describeFilter(f: EraseFilter): string {
  const parts: string[] = []
  if (f.subject) parts.push(`主体「${f.subject}」`)
  if (f.tags && f.tags.length) parts.push(`含标签 ${f.tags.join('、')}`)
  if (f.after) parts.push(`${new Date(f.after * 1000).toLocaleDateString()} 之后`)
  if (f.before) parts.push(`${new Date(f.before * 1000).toLocaleDateString()} 之前`)
  return parts.length ? parts.join(' · ') : '（未设任何条件 ⇒ 全部未撤销的记忆）'
}

async function refresh(): Promise<void> {
  error.value = ''
  try {
    const rows = await animaMemoryListRevoked()
    revoked.value = rows.map((r) => ({
      id: r.id,
      content: r.content || '',
      revokedAt: undefined,
      superseded: r.isLatest === false,
    }))
  } catch {
    // 命令不存在时静默降级（旧版后端兼容）
  }
}

async function doErase(): Promise<void> {
  // 一次取值、既拿去确认也拿去执行：确认的范围和实际擦除的范围必须是同一个对象
  const filter = buildFilter()
  const ok = await confirm({
    title: '擦除记忆',
    message: `将被软撤销的范围：${describeFilter(filter)}。\n软撤销可以先在下方列表里逐条恢复；范围一旦确认，本次会一次改掉所有命中的记忆。`,
    danger: true,
  })
  if (!ok) return
  erasing.value = true
  error.value = ''
  lastResult.value = ''
  try {
    const count = await animaMemoryErase(filter)
    lastResult.value = `已擦除 ${count} 条记忆（可在下方恢复）`
  } catch (e) {
    error.value = getErrorMessage(e)
  } finally {
    erasing.value = false
  }
}

async function restore(id: string): Promise<void> {
  error.value = ''
  try {
    await animaMemoryRestore(id)
    revoked.value = revoked.value.filter((r) => r.id !== id)
    emit('restored', id)
  } catch (e) {
    error.value = getErrorMessage(e)
  }
}

onMounted(async () => {
  await refresh()
})

// 被遗忘权：撤销事件实时入列（他窗口/后台擦除后同步）——订阅经 useTauriEvents 收口
useTauriEvents(() => [
  onMemoryRevoked((p) => {
    if (revoked.value.some((r) => r.id === p.id)) return
    revoked.value.unshift({
      id: p.id,
      content: p.content || '',
      revokedAt: p.revokedAt,
    })
  }),
  // 记忆修订（v1.6 矛盾→修订链路）：与 revoked 同源的「记忆免疫」事件。修订**不改本列表的
  // 存在性**（旧行不删不 revoke，新行也不 revoked），改的是 `anima_memories` 的版本链三列
  // （supersedes_id / revision / is_latest 派生）——而本卡片的数据源
  // `anima_memory_list_revoked` 返回的正是 MemoryVersion（逐行带 revision / isLatest /
  // effectiveWeight）。前端无法廉价推断哪些行受影响（版本链是连带变更），故**一律失效重取**
  // （同 `onGraphChanged` 在星图的做法），而不是在本地猜哪一行该改。
  // 裁决 Q2：本轮只做「列表失效重取」，不做「已修订/已降权」徽章与版本历史 UI。
  onMemoryRevised((p) => {
    console.info(
      `[被遗忘权] 记忆修订：${p.memoryId} 取代 ${p.supersededId}（revision ${p.revision}，置信度 ${p.confidence}）`,
    )
    void refresh()
  }),
])

defineExpose({ refresh })
</script>

<template>
  <!-- standalone 模式：完整玻璃卡片（容器 + 标题栏 + 正文） -->
  <div v-if="standalone" class="yeli-card">
    <header class="card-head">
      <div>
        <h4 class="card-title"><SettingsLineIcon name="scale" :size="14" /> 被遗忘权</h4>
        <p class="card-desc">按条件擦除记忆，并管理已撤销记录（v1.6）</p>
      </div>
    </header>

    <!-- EraseFilter 表单：左列 subject+tags / 右列日期范围 -->
    <div class="erase-grid">
      <div class="erase-col">
        <label class="field-label">主体 (Subject)</label>
        <input v-model="subject" class="field-input" placeholder="记忆归属者（留空 = 全部）" />

        <label class="field-label">标签 (Tags)</label>
        <input v-model="tagsText" class="field-input" placeholder="逗号分隔，如：工作, 伤心" />
      </div>
      <div class="erase-col">
        <label class="field-label">创建于之前</label>
        <input v-model="beforeDate" type="date" class="field-input" />

        <label class="field-label">创建于之后</label>
        <input v-model="afterDate" type="date" class="field-input" />
      </div>
    </div>

    <button class="btn btn-danger btn-block" :disabled="erasing" @click="doErase">
      {{ erasing ? '擦除中…' : '执行擦除' }}
    </button>
    <p v-if="lastResult" class="erase-result">{{ lastResult }}</p>
    <p v-if="error" class="card-error">{{ error }}</p>

    <!-- 已撤销记忆列表（将来可扩展为详细列表） -->
    <h5 class="revoked-title">已撤销记忆（{{ revoked.length }}）</h5>
    <div v-if="revoked.length === 0" class="card-empty compact">暂无可恢复的已撤销记忆</div>
    <ul v-else class="revoked-list">
      <li v-for="r in revoked" :key="r.id" class="revoked-item">
        <span class="revoked-text" :title="r.content || r.id">{{ r.content || r.id }}</span>
        <span v-if="r.superseded" class="revoked-tag" title="已被更正取代的旧版：需要还原请先删除新版，再恢复这条">旧版 · 已更正</span>
        <button v-else class="btn btn-sm" @click="restore(r.id)">恢复</button>
      </li>
    </ul>
  </div>
  <!-- wrapped 模式：仅正文（容器 / 标题栏 / 内边距由宿主提供：MemoryBookCard 展开区） -->
  <template v-else>
    <!-- EraseFilter 表单：左列 subject+tags / 右列日期范围 -->
    <div class="erase-grid">
      <div class="erase-col">
        <label class="field-label">主体 (Subject)</label>
        <input v-model="subject" class="field-input" placeholder="记忆归属者（留空 = 全部）" />

        <label class="field-label">标签 (Tags)</label>
        <input v-model="tagsText" class="field-input" placeholder="逗号分隔，如：工作, 伤心" />
      </div>
      <div class="erase-col">
        <label class="field-label">创建于之前</label>
        <input v-model="beforeDate" type="date" class="field-input" />

        <label class="field-label">创建于之后</label>
        <input v-model="afterDate" type="date" class="field-input" />
      </div>
    </div>

    <button class="btn btn-danger btn-block" :disabled="erasing" @click="doErase">
      {{ erasing ? '擦除中…' : '执行擦除' }}
    </button>
    <p v-if="lastResult" class="erase-result">{{ lastResult }}</p>
    <p v-if="error" class="card-error">{{ error }}</p>

    <!-- 已撤销记忆列表（将来可扩展为详细列表） -->
    <h5 class="revoked-title">已撤销记忆（{{ revoked.length }}）</h5>
    <div v-if="revoked.length === 0" class="card-empty compact">暂无可恢复的已撤销记忆</div>
    <ul v-else class="revoked-list">
      <li v-for="r in revoked" :key="r.id" class="revoked-item">
        <span class="revoked-text" :title="r.content || r.id">{{ r.content || r.id }}</span>
        <span v-if="r.superseded" class="revoked-tag" title="已被更正取代的旧版：需要还原请先删除新版，再恢复这条">旧版 · 已更正</span>
        <button v-else class="btn btn-sm" @click="restore(r.id)">恢复</button>
      </li>
    </ul>
  </template>
</template>

<style scoped>
.yeli-card {
  --accent: var(--yeli-accent, var(--clr-primary));
  background: var(--glass-bg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: var(--glass-border);
  border-radius: var(--radius-lg);
  box-shadow: var(--glass-shadow);
  padding: var(--spacing-md);
  font-family: var(--font-body);
  color: var(--text-primary);
  margin-bottom: var(--spacing-md);
}

.card-head {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: var(--spacing-sm);
  margin-bottom: var(--spacing-sm);
}

.card-title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 13px;
  font-weight: 700;
  color: var(--text-primary);
  margin: 0;
}

.card-desc {
  font-size: 11px;
  color: var(--text-tertiary);
  margin: 2px 0 0;
  line-height: 1.4;
}

.card-empty {
  font-size: 12px;
  color: var(--text-tertiary);
  padding: var(--spacing-md) 0;
  text-align: center;
}

.card-empty.compact {
  padding: var(--spacing-sm) 0;
  text-align: left;
}

.card-error {
  font-size: 12px;
  color: var(--clr-error);
  margin: var(--spacing-sm) 0 0;
}

/* ── 表单 ── */
.erase-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: var(--spacing-md);
  margin-bottom: var(--spacing-md);
}

.erase-col {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.field-label {
  font-size: 10px;
  font-weight: 600;
  color: var(--text-tertiary);
  text-transform: uppercase;
  letter-spacing: 0.04em;
}

.field-input {
  background: var(--input-bg);
  border: 1px solid var(--input-border);
  border-radius: var(--radius-md);
  color: var(--input-text);
  padding: 7px 10px;
  font-family: var(--font-body);
  font-size: 12px;
  outline: none;
  color-scheme: light dark;
  transition: border-color var(--duration-fast) var(--ease-out);
}

.field-input:focus {
  border-color: var(--accent);
}

.field-input::placeholder {
  color: var(--input-placeholder);
}

.erase-result {
  font-size: 12px;
  color: var(--status-success);
  margin: var(--spacing-sm) 0 0;
}

/* ── 按钮 ── */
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

.btn-danger {
  border-color: var(--clr-error);
  color: var(--clr-error);
}

.btn-danger:hover:not(:disabled) {
  background: var(--clr-error-container);
  border-color: var(--clr-error);
}

.btn-sm {
  padding: 2px 10px;
  font-size: 11px;
  flex-shrink: 0;
}

/* ── 已撤销列表 ── */
.revoked-title {
  font-size: 11px;
  font-weight: 600;
  color: var(--text-secondary);
  text-transform: uppercase;
  letter-spacing: 0.05em;
  margin: var(--spacing-md) 0 var(--spacing-sm);
}

.revoked-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.revoked-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: var(--spacing-sm);
  background: var(--interactive-hover);
  border-radius: var(--radius-md);
  padding: 6px 10px;
  font-size: 12px;
}

.revoked-text {
  flex: 1;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.revoked-tag {
  flex-shrink: 0;
  font-size: 11px;
  color: var(--text-tertiary);
}
</style>
