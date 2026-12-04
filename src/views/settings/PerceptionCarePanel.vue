<!-- L7 用户可见层 — 设置页「感知关怀」只读面板（PR-12） -->
<!-- 职责: 把感知关怀系统的三张只读视图摊开给用户看——
     ① 今日分档统计（含"被忽略的事件"）② 最近的关怀决策（为什么说 / 为什么不说）③ 延迟素材池
     目的: 系统必须能回答「它为什么不说话」，用户也必须能看到这句回答。 -->
<!-- 规则: R44（禁 any）、R47（无事件订阅，故无 unlisten；刷新为显式拉取）、R59（错误提示人性化，
     不显示错误码）、T0-T6 字号 / 语义 Token（禁硬编码色值）/ 圆角 8-16-pill -->
<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import {
  animaCareDecisions,
  animaDeferredCareList,
  animaPerceptionStats,
  type CareDecisionItem,
  type DeferredCareItem,
  type PerceptionStatsDay,
} from '@/api/perception'

/** 最近决策条数（后端钳制 1..200） */
const DECISIONS_LIMIT = 20

// ── 中文标签（把线格式短码译成人话；未收录的取值给中性兜底，不显示原始码）──
const ROUTE_LABELS: Record<string, string> = {
  ignore: '忽略',
  short_term: '短期',
  memory_candidate: '记忆候选',
  care_llm_queue: '送 LLM',
}
/** 固定四档顺序（后端只返回出现过的档，缺档按 0 显示） */
const ROUTE_ORDER = ['ignore', 'short_term', 'memory_candidate', 'care_llm_queue'] as const
const ROUTE_UNKNOWN = '其他'

const GATE_LABELS: Record<string, string> = {
  allow: '已投递',
  hard_block: '沉浸状态拦截',
  no_viewer: '当时不在电脑前',
  user_chatting: '正在聊天',
  quiet_hours: '勿扰时段',
  cooldown: '冷却中',
  daily_limit: '已达每日上限',
  budget: '已达预算',
  disabled: '关怀未开启',
  fail_closed: '安全检查未通过',
}
/** gate === null（尚未过门）+ 未收录短码的兜底文案 */
const GATE_PENDING = '未过门'
const GATE_UNKNOWN = '未记录的原因'

const MEMORY_LABELS: Record<string, string> = {
  none: '不记',
  short_term: '短期记忆',
  long_term: '长期记忆',
}
const INTERACTION_LABELS: Record<string, string> = {
  none: '不互动',
  now: '现在说',
  later: '稍后说',
}
const TIMING_LABELS: Record<string, string> = {
  now: '此刻',
  later: '稍后',
  next_conversation: '下次对话',
  never: '不说',
}
const KIND_LABELS: Record<string, string> = {
  long_work_session: '长时间工作',
}

function label(map: Record<string, string>, code: string, fallback: string): string {
  return map[code] ?? fallback
}

/** gate：null = 未过门；未收录短码给中性兜底（不把内部短码直接摆给用户） */
function gateLabel(gate: string | null): string {
  if (gate === null) return GATE_PENDING
  return GATE_LABELS[gate] ?? GATE_UNKNOWN
}

// ── 数据装载（三张视图各自独立降级：一个失败不影响另外两个渲染）──
const stats = ref<PerceptionStatsDay | null>(null)
const statsLoading = ref(false)
const statsError = ref('')

const decisions = ref<CareDecisionItem[]>([])
const decisionsLoading = ref(false)
const decisionsError = ref('')

const deferred = ref<DeferredCareItem[]>([])
const deferredLoading = ref(false)
const deferredError = ref('')

/** 剩余有效时间的基准时刻（epoch 秒）——随每次刷新推进，不做秒级定时器 */
const nowSecs = ref(Math.floor(Date.now() / 1000))

/** 人性化失败文案（R59：错误码/堆栈只进日志，不进 UI） */
function humanError(scope: string, err: unknown): string {
  console.error(`[care-panel] ${scope} 加载失败:`, err)
  return '暂时读不到数据，请稍后重试。'
}

async function loadStats(): Promise<void> {
  statsLoading.value = true
  statsError.value = ''
  try {
    stats.value = await animaPerceptionStats()
  } catch (err) {
    stats.value = null
    statsError.value = humanError('今日统计', err)
  } finally {
    statsLoading.value = false
  }
}

async function loadDecisions(): Promise<void> {
  decisionsLoading.value = true
  decisionsError.value = ''
  try {
    decisions.value = await animaCareDecisions(DECISIONS_LIMIT)
  } catch (err) {
    decisions.value = []
    decisionsError.value = humanError('最近决策', err)
  } finally {
    decisionsLoading.value = false
  }
}

async function loadDeferred(): Promise<void> {
  deferredLoading.value = true
  deferredError.value = ''
  try {
    deferred.value = await animaDeferredCareList()
  } catch (err) {
    deferred.value = []
    deferredError.value = humanError('延迟素材池', err)
  } finally {
    deferredLoading.value = false
  }
}

/** 三张视图并行刷新（首屏与手动刷新共用；候选互不依赖，串行会白等） */
async function refresh(): Promise<void> {
  nowSecs.value = Math.floor(Date.now() / 1000)
  await Promise.all([loadStats(), loadDecisions(), loadDeferred()])
}

onMounted(() => {
  void refresh()
})

defineExpose({ refresh })

// ── 展示派生 ──
/** 固定四档 + 兜底「其他」（后端将来新增档位也不至于丢失计数） */
const routeRows = computed<Array<{ route: string; label: string; count: number }>>(() => {
  const counts = new Map<string, number>()
  for (const r of stats.value?.byRoute ?? []) {
    counts.set(r.route, (counts.get(r.route) ?? 0) + r.count)
  }
  const rows: Array<{ route: string; label: string; count: number }> = ROUTE_ORDER.map((route) => ({
    route,
    label: ROUTE_LABELS[route] ?? ROUTE_UNKNOWN,
    count: counts.get(route) ?? 0,
  }))
  let other = 0
  for (const [route, count] of counts) {
    if (!(ROUTE_ORDER as readonly string[]).includes(route)) other += count
  }
  if (other > 0) rows.push({ route: 'other', label: ROUTE_UNKNOWN, count: other })
  return rows
})

const statsEmpty = computed(() => (stats.value?.total ?? 0) === 0)

/** epoch 秒 → 本地「MM-DD HH:mm」 */
function formatStamp(secs: number): string {
  const d = new Date(secs * 1000)
  const mm = String(d.getMonth() + 1).padStart(2, '0')
  const dd = String(d.getDate()).padStart(2, '0')
  const hh = String(d.getHours()).padStart(2, '0')
  const mi = String(d.getMinutes()).padStart(2, '0')
  return `${mm}-${dd} ${hh}:${mi}`
}

/** 剩余有效时间（后端已过滤过期项；<=0 属于刷新间隙，按「即将过期」显示） */
function remaining(expiresAt: number): string {
  const left = expiresAt - nowSecs.value
  if (left <= 0) return '即将过期'
  if (left < 60) return `还剩 ${Math.floor(left)} 秒`
  const mins = Math.floor(left / 60)
  if (mins < 60) return `还剩 ${mins} 分钟`
  const hours = Math.floor(mins / 60)
  const rest = mins % 60
  return rest === 0 ? `还剩 ${hours} 小时` : `还剩 ${hours} 小时 ${rest} 分`
}

function percent(v: number): string {
  return `${Math.round(v * 100)}%`
}
</script>

<template>
  <div class="care-panel">
    <header class="panel-head">
      <div>
        <span class="panel-title">感知关怀</span>
        <p class="panel-desc">她看到了什么、打算做什么、以及为什么最后没说话。</p>
      </div>
      <button class="panel-refresh" @click="refresh">刷新</button>
    </header>

    <!-- ① 今日统计 -->
    <section class="panel-block">
      <div class="block-title">
        今日统计
        <span v-if="stats" class="block-day">{{ stats.day }}</span>
      </div>

      <p v-if="statsLoading" class="block-hint">正在读取…</p>
      <p v-else-if="statsError" class="block-error">{{ statsError }}</p>
      <template v-else-if="stats">
        <p v-if="statsEmpty" class="block-empty">今天还没有需要关心的事</p>
        <div v-else class="stat-row">
          <div class="stat-total">
            <span class="stat-total-value">{{ stats.total }}</span>
            <span class="stat-total-label">今日事件</span>
          </div>
          <div v-for="row in routeRows" :key="row.route" class="stat-cell">
            <span class="stat-cell-value">{{ row.count }}</span>
            <span class="stat-cell-label">{{ row.label }}</span>
          </div>
        </div>
        <p class="block-note">
          计数包含「最终被忽略的事件」——她也要能说清自己为什么没开口。
        </p>
      </template>
    </section>

    <!-- ② 最近决策 -->
    <section class="panel-block">
      <div class="block-title">最近决策<span class="block-day">最近 {{ DECISIONS_LIMIT }} 条</span></div>

      <p v-if="decisionsLoading" class="block-hint">正在读取…</p>
      <p v-else-if="decisionsError" class="block-error">{{ decisionsError }}</p>
      <p v-else-if="decisions.length === 0" class="block-empty">
        还没有决策记录——她暂时没遇到值得开口的时刻
      </p>
      <ul v-else class="care-list">
        <li v-for="d in decisions" :key="d.id" class="care-item">
          <div class="item-top">
            <span class="item-time">{{ formatStamp(d.createdAt) }}</span>
            <span class="item-chip">关心度 {{ percent(d.careLevel) }}</span>
            <span class="item-chip">把握 {{ percent(d.confidence) }}</span>
            <span class="item-gate" :class="{ 'gate-pending': d.gate === null }">{{ gateLabel(d.gate) }}</span>
          </div>
          <div class="item-meta">
            记忆 {{ label(MEMORY_LABELS, d.memory, '不记') }} ·
            互动 {{ label(INTERACTION_LABELS, d.interaction, '不互动') }} ·
            时机 {{ label(TIMING_LABELS, d.timing, '未定') }}
          </div>
          <div class="item-reason">{{ d.reason }}</div>
        </li>
      </ul>
    </section>

    <!-- ③ 延迟素材池 -->
    <section class="panel-block">
      <div class="block-title">延迟素材<span class="block-day">等待合适时机再说</span></div>

      <p v-if="deferredLoading" class="block-hint">正在读取…</p>
      <p v-else-if="deferredError" class="block-error">{{ deferredError }}</p>
      <p v-else-if="deferred.length === 0" class="block-empty">
        素材池是空的——没有攒着没说的话
      </p>
      <ul v-else class="care-list">
        <li v-for="item in deferred" :key="item.id" class="care-item">
          <div class="item-top">
            <span class="item-chip">{{ label(KIND_LABELS, item.kind, item.kind) }}</span>
            <span class="item-chip">重要度 {{ percent(item.importance) }}</span>
            <span class="item-expire">{{ remaining(item.expiresAt) }}</span>
          </div>
          <div class="item-reason">{{ item.payload }}</div>
        </li>
      </ul>
    </section>
  </div>
</template>

<style scoped>
.care-panel {
  margin-top: 12px;
  padding: 12px;
  background: var(--glass-bg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: var(--glass-border);
  border-radius: 14px;
  box-shadow: var(--glass-shadow);
}

.panel-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 8px;
}

.panel-title {
  font-size: 12px;          /* T2 */
  font-weight: 700;
  color: var(--text-primary);
}

.panel-desc {
  font-size: 11px;          /* T3 */
  color: var(--text-tertiary);
  line-height: 1.5;
  margin: 2px 0 0;
}

.panel-refresh {
  flex: none;
  font-size: 11px;          /* T3 */
  color: var(--text-secondary);
  background: transparent;
  border: 0.5px solid var(--border-default);
  border-radius: 999px;
  padding: 3px 12px;
  cursor: pointer;
  font-family: inherit;
  transition: color 0.2s, border-color 0.2s;
}

.panel-refresh:hover {
  color: var(--text-primary);
  border-color: var(--border-strong);
}

.panel-block {
  margin-top: 10px;
  padding-top: 10px;
  border-top: 0.5px solid var(--border-subtle);
}

.block-title {
  display: flex;
  align-items: baseline;
  gap: 8px;
  font-size: 11px;          /* T3 */
  font-weight: 600;
  color: var(--text-secondary);
  letter-spacing: 0.04em;
  margin-bottom: 6px;
}

.block-day {
  font-size: 10px;          /* T4 */
  font-weight: 400;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}

.block-hint,
.block-empty {
  font-size: 11px;          /* T3 */
  color: var(--text-tertiary);
  line-height: 1.5;
  margin: 4px 0;
}

.block-error {
  font-size: 11px;          /* T3 */
  color: var(--clr-error);
  line-height: 1.5;
  margin: 4px 0;
}

.block-note {
  font-size: 10px;          /* T4 */
  color: var(--text-tertiary);
  line-height: 1.5;
  margin: 6px 0 0;
}

.stat-row {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}

.stat-total {
  display: flex;
  align-items: baseline;
  gap: 4px;
  padding: 2px 10px;
  border-radius: 10px;
  background: var(--interactive-hover);
}

.stat-total-value {
  font-size: 13px;          /* T1 */
  font-weight: 700;
  color: var(--text-primary);
  font-variant-numeric: tabular-nums;
}

.stat-total-label {
  font-size: 10px;          /* T4 */
  color: var(--text-tertiary);
}

.stat-cell {
  display: flex;
  align-items: baseline;
  gap: 4px;
}

.stat-cell-value {
  font-size: 12px;          /* T2 */
  font-weight: 600;
  color: var(--text-primary);
  font-variant-numeric: tabular-nums;
}

.stat-cell-label {
  font-size: 11px;          /* T3 */
  color: var(--text-tertiary);
}

.care-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.care-item {
  background: var(--interactive-hover);
  border-radius: 8px;
  padding: 6px 8px;
}

.item-top {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.item-time {
  font-size: 11px;          /* T3 */
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
}

.item-chip {
  font-size: 10px;          /* T4 */
  color: var(--text-secondary);
  background: var(--glass-bg);
  border: 0.5px solid var(--border-subtle);
  border-radius: 999px;
  padding: 1px 8px;
}

.item-gate {
  font-size: 10px;          /* T4 */
  color: var(--interactive-primary);
  font-weight: 600;
  margin-left: auto;
}

/* 未过门：中性灰（不是错误——只是还没轮到裁决） */
.item-gate.gate-pending {
  color: var(--text-tertiary);
  font-weight: 500;
}

.item-expire {
  font-size: 10px;          /* T4 */
  color: var(--text-tertiary);
  margin-left: auto;
  font-variant-numeric: tabular-nums;
}

.item-meta {
  font-size: 10px;          /* T4 */
  color: var(--text-tertiary);
  margin-top: 2px;
}

.item-reason {
  font-size: 11px;          /* T3 */
  color: var(--text-secondary);
  line-height: 1.5;
  margin-top: 2px;
}
</style>
