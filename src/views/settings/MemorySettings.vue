<script setup lang="ts">
// 设置中心 · 记忆管理页（2026-12-08 UI 优化 Step 2：从 SettingsView.vue 抽出并重构为 3 个子 Tab）。
//   · 记忆册      —— 语义检索（让夜璃回忆）+ 记忆册（置顶 / 更正 / 删除 / 被遗忘权）
//   · 心境与星图  —— 此刻心境 + 统计概览 + 记忆星图入口 + 自我反思与操作记录
//   · 引擎与数据  —— 语义嵌入引擎 + 导出记忆 + 底部独立的「危险操作区」
// 三个子视图都用 v-show 保活：切换子 Tab 不丢检索结果、筛选条件与编辑中的内容。
import { ref, nextTick, onMounted, onUnmounted } from 'vue'
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { listen } from '@tauri-apps/api/event'
import { useRustConfig } from '@/composables/useRustConfig'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { createWebviewWindow } from '@/composables/useWindowManager'
import { WINDOW_LABELS } from '@/core/windowLabels'
import { WINDOW_SIZES } from '@/core/windowSizes'
// 记忆配色唯一来源（Q6(f)）：列表 orb 与星图节点同一函数，防两处手抄公式再次漂移
import { memoryOrbColor, memoryOrbBorder } from '@/core/memoryColor'
import { EVENT } from '@/types/events'
import { getErrorMessage } from '@/core/errors'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'
import SettingsLineIcon from '@/components/SettingsLineIcon.vue'
import MemoryBookCard from './MemoryBookCard.vue'
import EmbeddingSettings from './EmbeddingSettings.vue'
import { clearAllMemories, clearAllDataAndReload } from './clearAllActions'
import { useAnima } from '@/composables/useAnima'
import { animaDeleteMemory, animaRecall, animaExport } from '@/api/anima'
import type { RecalledMemory } from '@/api/anima'
import { useConfirm } from '@/composables/useConfirm'
// 确认弹窗由窗口外壳 App.vue 统一挂载（此处不再挂，否则同窗口双弹窗）

// 应用内确认/通知对话框
const { confirm: confirmDialog, notify: notifyDialog } = useConfirm()

// ── 子 Tab ──
type MemoryTab = 'book' | 'mood' | 'data'
const MEMORY_TABS: { id: MemoryTab; label: string }[] = [
  { id: 'book', label: '记忆册' },
  { id: 'mood', label: '心境与星图' },
  { id: 'data', label: '引擎与数据' },
]
const activeTab = ref<MemoryTab>('book')

/** 子 Tab 的方向键 / Home / End 导航（WAI-ARIA tabs：选中即激活，焦点跟随） */
function onTabKeydown(e: KeyboardEvent) {
  const i = MEMORY_TABS.findIndex((t) => t.id === activeTab.value)
  let next = i
  if (e.key === 'ArrowRight') next = (i + 1) % MEMORY_TABS.length
  else if (e.key === 'ArrowLeft') next = (i - 1 + MEMORY_TABS.length) % MEMORY_TABS.length
  else if (e.key === 'Home') next = 0
  else if (e.key === 'End') next = MEMORY_TABS.length - 1
  else return
  e.preventDefault()
  activeTab.value = MEMORY_TABS[next].id
  void nextTick(() => document.getElementById(`mem-tab-${activeTab.value}`)?.focus())
}

// ── Anima 记忆系统 ──
const anima = useAnima()
const animaQuery = ref('')
const animaResults = ref<RecalledMemory[]>([])
const animaSearchLoading = ref(false)
const animaSearched = ref(false)
const animaLoading = ref(false)
const animaDreams = ref<string[]>([]) // 操作日志（反思/导出/清除的结果行；变量名沿用，梦境功能已下线）
/** 「引擎与数据」页就地回显的最近一次操作结果（导出/清除发生在这一页，用户不该为了看结果跳去另一个 Tab） */
const dataNote = ref('')
const exporting = ref(false)
/** 事件订阅登记器（R47）：onMounted 链中逐条登记，onUnmounted 统一释放；
 *  竞态安全——卸载先于 listen resolve 时迟到的监听器立即释放 */
const listeners = createUnlistenRegistry()

/** 记一行操作记录；fromDataTab 的同时在「引擎与数据」页就地回显 */
function logAction(text: string, fromDataTab = false) {
  animaDreams.value.unshift(text)
  if (fromDataTab) dataNote.value = text
}

/// 列表 orb 配色：**必须**走 core/memoryColor.ts 的同一函数（2026-09-22，裁决 Q6(f)）——
/// 此处原先逐字手抄星图的 hue/sat 公式，且 lightness 与星图不同（60 vs 55），
/// 而文档 §13.6 把「星图和列表里同一条记忆是同一个颜色」称为视觉一致性的底线。
/// 附带收益：色盲分支（`anima.starmap.colorBlindSafe`）此前在列表侧完全缺失，现在一并生效。
function memoryOrbStyle(m: RecalledMemory) {
  const c = memoryOrbColor({
    valence: m.valence,
    arousal: m.arousal,
    retention: m.retention,
    colorBlind: starmapColorBlindSafe.value,
  })
  return {
    borderLeft: memoryOrbBorder(c),
    opacity: c.alpha,
  }
}

async function doAnimaRecall() {
  if (!animaQuery.value.trim()) return
  animaSearchLoading.value = true
  animaSearched.value = true
  try {
    animaResults.value = await animaRecall(animaQuery.value.trim(), 20)
  } catch (e) { console.error('回忆失败:', e) }
  finally { animaSearchLoading.value = false }
}

async function deleteAnimaMemory(id: string) {
  try {
    await animaDeleteMemory(id)
    animaResults.value = animaResults.value.filter(m => m.id !== id)
  } catch (e) { console.error('删除记忆失败:', e) }
}

async function doAnimaReflect() {
  animaLoading.value = true
  try {
    const text = await anima.reflect()
    logAction(`自我反思：${text}`)
  } catch (e) { console.error('反思失败:', e) }
  finally { animaLoading.value = false }
}

async function doClearAllMemories() {
  const outcome = await clearAllMemories({ confirm: confirmDialog, notify: notifyDialog })
  if (outcome !== 'cleared') return
  animaResults.value = []
  logAction('所有记忆已清除', true)
  await anima.refreshStats()
}

async function doClearAllData() {
  await clearAllDataAndReload({ confirm: confirmDialog, notify: notifyDialog })
}

/** 导出全部活跃记忆（后端写 JSONL 文件，返回条数） */
async function doExportMemories() {
  exporting.value = true
  try {
    const { save } = await import('@tauri-apps/plugin-dialog')
    const path = await save({
      title: '导出记忆（JSONL）',
      defaultPath: `yeli-memories-${Date.now()}.jsonl`,
      filters: [{ name: 'JSONL', extensions: ['jsonl'] }],
    })
    if (!path) return // 用户取消
    const count = await animaExport(path)
    logAction(`已导出 ${count} 条记忆 → ${path}`, true)
  } catch (e) {
    console.error('导出记忆失败:', e)
    logAction(`导出记忆失败: ${getErrorMessage(e)}`, true)
  } finally {
    exporting.value = false
  }
}

// ── 星图配置（`anima.starmap.*`，本窗口只关心两键）──
// `enabled=false` → 隐藏「记忆星图」入口（文档 §13.6 语义：设置页隐藏入口 + 窗口显示禁用提示）；
// `colorBlindSafe` → 列表 orb 与星图节点**共用**色盲配色（Q6(f) 的一致性要求，见 memoryOrbStyle）。
// 读类降级（CONFIG_UNAVAILABLE）时 configGet 返回 null → 保持文档默认值（enabled=true / 色盲关）。
const starmapEnabled = ref(true)
const starmapColorBlindSafe = ref(false)
async function refreshStarmapConfig() {
  const cfg = useRustConfig()
  try {
    const [enabled, cbSafe] = await Promise.all([
      cfg.get<boolean>('anima.starmap.enabled'),
      cfg.get<boolean>('anima.starmap.colorBlindSafe'),
    ])
    if (typeof enabled === 'boolean') starmapEnabled.value = enabled
    if (typeof cbSafe === 'boolean') starmapColorBlindSafe.value = cbSafe
  } catch { /* 读失败保持现值（不把用户配置打回默认） */ }
}
void refreshStarmapConfig()

/** v1.3 记忆星图 — 独立可视化窗口（透明圆角 + 深色画布 + 首帧后统一 show 防白闪） */
const openStarmap = async () => {
  try {
    const existing = await WebviewWindow.getByLabel(WINDOW_LABELS.animaStarmap)
    if (existing) {
      // 统一恢复链（2026-08-26）：unminimize→show→focus；死句柄关掉重建
      try {
        await existing.unminimize().catch((e) => { console.warn('[settings] 记忆星图 unminimize 失败，继续走 show/focus:', e); })
        await existing.show()
        await existing.setFocus()
        return
      } catch (e) { console.warn('[settings] 记忆星图句柄已死且 close 也失败：窗口既没恢复也没销毁:', e); await existing.close().catch((e2) => { console.error('[settings] 记忆星图 close 失败:', e2); }); }
    }
    // 同日志中心：位置恢复由收口在 created 后统一执行，视图层不再自己抢跑
    const win = await createWebviewWindow(WINDOW_LABELS.animaStarmap, {
      url: '/', title: '夜璃 · 记忆星图',
      ...WINDOW_SIZES.animaStarmap,
      decorations: false, transparent: true,
      resizable: true, center: true, visible: false,
      shadow: false, // 玻璃圆角窗口：禁用系统阴影（对齐 hub/settings/chat 透明窗口）
    })
    setTimeout(() => { void win.setShadow(false).catch((e) => { console.warn('[settings] 记忆星图 setShadow(false) 失败，可能残留系统阴影边框:', e); }) }, 100)
  } catch (e) { console.warn('获取记忆星图窗口失败:', e) }
}

onMounted(async () => {
  // 启动 Anima 轮询（只在记忆管理页存在期间轮询；离开该页即停）
  anima.startPolling()
  anima.initEmbeddingEvents()
  anima.refreshEmbeddingStatus()

  // 星图配置热更新：`enabled` 决定入口按钮的显隐、`colorBlindSafe` 决定列表 orb 配色分支。
  // `theme` / `*` 不在这里处理：入口 main.ts 已为每个窗口监听它们。
  listeners.track(await listen<{ key: string }>(EVENT.CONFIG_CHANGED, async (event) => {
    if (event.payload.key.startsWith('anima.starmap.')) await refreshStarmapConfig()
  }))
})

onUnmounted(() => {
  anima.stopPolling()
  listeners.dispose()
})
</script>

<template>
  <div class="settings-page memory-page">
    <!-- 页头 + 子 Tab 一起固定在滚动区顶部：向下滚动长子视图（如「引擎与数据」）时它们不再被上边缘裁掉一半 -->
    <div class="memory-head">
      <SettingsPageHeader title="记忆管理" desc="管理夜璃的 Anima 记忆系统——查看、搜索与反思。" />

      <!-- 子 Tab：沿用设置窗的分段控件，选中态走品牌强调色；切换渐入见 .memory-panel -->
      <div class="seg-group memory-tabs" role="tablist" aria-label="记忆管理分区" @keydown="onTabKeydown">
        <button
          v-for="t in MEMORY_TABS"
          :id="`mem-tab-${t.id}`"
          :key="t.id"
          type="button"
          role="tab"
          class="seg-btn"
          :class="{ active: activeTab === t.id }"
          :aria-selected="activeTab === t.id"
          :aria-controls="`mem-panel-${t.id}`"
          :tabindex="activeTab === t.id ? 0 : -1"
          @click="activeTab = t.id"
        >{{ t.label }}</button>
      </div>
    </div>

    <!-- ── 子视图 1：记忆册 ── -->
    <section v-show="activeTab === 'book'" id="mem-panel-book" class="memory-panel" role="tabpanel" aria-labelledby="mem-tab-book">
      <div class="settings-section">
        <div class="section-label"><SettingsLineIcon name="search" :size="13" /> 让夜璃回忆</div>
        <div class="recall-row">
          <input class="setting-input" v-model="animaQuery" placeholder="输入关键词，让夜璃回忆..." aria-label="让夜璃回忆的关键词" @keyup.enter="doAnimaRecall()" />
          <button class="primary-btn" :disabled="animaSearchLoading" @click="doAnimaRecall()">
            <SettingsLineIcon name="search" />
            {{ animaSearchLoading ? '回忆中...' : '回忆' }}
          </button>
        </div>

        <div v-if="animaSearched && animaResults.length === 0" class="empty-state">
          没有找到相关的记忆
        </div>
        <div v-else-if="animaResults.length > 0" class="orb-list">
          <div
            v-for="m in animaResults"
            :key="m.id"
            class="memory-orb"
            :style="memoryOrbStyle(m)"
          >
            <div class="orb-content">
              <span class="orb-text">{{ m.content }}</span>
              <span class="orb-feeling">{{ m.feeling }}</span>
            </div>
            <div class="orb-meta">
              <span>鲜活度 {{ (m.retention * 100).toFixed(0) }}%</span>
              <span>回忆 {{ m.access_count }} 次</span>
              <span>相关度 {{ (m.relevance * 100).toFixed(0) }}%</span>
              <span v-if="m.memory_type === 'Dream'" class="orb-dream"><SettingsLineIcon name="sparkle" :size="11" /> 梦中感悟</span>
            </div>
            <button class="action-pill-btn orb-delete" title="删除此记忆" aria-label="删除此记忆" @click="deleteAnimaMemory(m.id)">
              <SettingsLineIcon name="trash" :size="12" />
            </button>
          </div>
        </div>
      </div>

      <div class="settings-section">
        <div class="section-label"><SettingsLineIcon name="book" :size="13" /> 记忆册</div>
        <MemoryBookCard :active-count="anima.stats.value?.active_count ?? null" />
      </div>
    </section>

    <!-- ── 子视图 2：心境与星图 ── -->
    <section v-show="activeTab === 'mood'" id="mem-panel-mood" class="memory-panel" role="tabpanel" aria-labelledby="mem-tab-mood">
      <div class="settings-section">
        <div class="section-label"><SettingsLineIcon name="moon" :size="13" /> 此刻心境</div>
        <div class="mood-card">
          <span class="mood-label">{{ anima.mood.value.description }}</span>
          <span class="mood-meta">效价 {{ anima.mood.value.valence.toFixed(2) }} · 唤醒 {{ anima.mood.value.arousal.toFixed(2) }}</span>
        </div>
      </div>

      <div v-if="anima.stats.value" class="settings-section">
        <div class="section-label"><SettingsLineIcon name="chart" :size="13" /> 统计概览</div>
        <div class="stat-grid">
          <div class="stat-tile">
            <span class="stat-value">{{ anima.stats.value.active_count }}</span>
            <span class="stat-label">活跃记忆</span>
          </div>
          <div class="stat-tile">
            <span class="stat-value">{{ anima.stats.value.dream_insights }}</span>
            <span class="stat-label">梦境感悟</span>
          </div>
          <div class="stat-tile">
            <span class="stat-value">{{ (anima.stats.value.avg_retention * 100).toFixed(0) }}%</span>
            <span class="stat-label">平均鲜活度</span>
          </div>
        </div>
        <p class="stat-note">
          「活跃记忆」统计记忆库里所有未撤销的记录，包含已过期、已被更正取代的旧版；
          「记忆册」只列当前有效的记忆，可见条数会更少，也会随筛选变化——两者口径不同，不是漏了。
        </p>
      </div>

      <div v-if="starmapEnabled" class="settings-section">
        <div class="section-label">记忆星图</div>
        <div class="action-row">
          <button class="primary-btn outline" @click="openStarmap()">
            <svg width="14" height="14" viewBox="0 0 256 256" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round" aria-hidden="true"><circle cx="128" cy="128" r="40"/><circle cx="200" cy="56" r="12"/><circle cx="56" cy="200" r="12"/><circle cx="200" cy="200" r="12"/><circle cx="56" cy="56" r="12"/></svg>
            打开记忆星图
          </button>
          <span class="action-hint">在独立窗口里浏览记忆之间的关联。</span>
        </div>
      </div>

      <div class="settings-section">
        <div class="section-label"><SettingsLineIcon name="mirror" :size="13" /> 自我反思与操作记录</div>
        <div class="action-row">
          <button class="primary-btn outline" :disabled="animaLoading" @click="doAnimaReflect()">
            <SettingsLineIcon name="mirror" />
            自我反思
          </button>
          <span class="action-hint">让夜璃回看近期记忆，写下一段感悟。</span>
        </div>
        <div v-if="animaDreams.length > 0" class="dream-log">
          <div v-for="(d, i) in animaDreams" :key="i" class="dream-entry">{{ d }}</div>
        </div>
        <div v-else class="empty-state compact">暂无操作记录。</div>
      </div>
    </section>

    <!-- ── 子视图 3：引擎与数据 ── -->
    <section v-show="activeTab === 'data'" id="mem-panel-data" class="memory-panel" role="tabpanel" aria-labelledby="mem-tab-data">
      <EmbeddingSettings :anima="anima" />

      <div class="settings-section">
        <div class="section-label">导出</div>
        <div class="action-row">
          <button class="primary-btn outline" :disabled="exporting" @click="doExportMemories()">
            <svg width="14" height="14" viewBox="0 0 256 256" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="176 88 128 40 80 88"/><line x1="128" y1="136" x2="128" y2="216"/><line x1="40" y1="216" x2="216" y2="216"/></svg>
            {{ exporting ? '导出中...' : '导出记忆' }}
          </button>
          <span class="action-hint">把全部活跃记忆写成 JSONL 文件，便于备份或迁移。</span>
        </div>
        <p v-if="dataNote" class="data-note" role="status" aria-live="polite">{{ dataNote }}</p>
      </div>

      <!-- 危险操作区：细虚线警戒边框与导出等日常操作隔开；两枚按钮都是描边危险按钮，不用高亮实心底 -->
      <div class="danger-zone" role="group" aria-labelledby="mem-danger-title">
        <div id="mem-danger-title" class="danger-head"><SettingsLineIcon name="warning" :size="13" /> 危险操作区</div>
        <p class="danger-desc">以下操作都不可撤销，执行前会再确认一次。</p>
        <div class="danger-item">
          <div class="danger-text">
            <span class="danger-title">清除全部记忆</span>
            <span class="danger-hint">删除夜璃的全部记忆；聊天记录保留。</span>
          </div>
          <button class="primary-btn danger outline" @click="doClearAllMemories()">
            <SettingsLineIcon name="trash" />
            清除全部记忆
          </button>
        </div>
        <div class="danger-item">
          <div class="danger-text">
            <span class="danger-title">清除全部数据</span>
            <span class="danger-hint">删除对话历史、全部记忆、AI 配置与 API 密钥、IM 配置，随后刷新窗口。</span>
          </div>
          <button class="primary-btn danger outline" @click="doClearAllData()">
            <SettingsLineIcon name="trash" />
            清除全部数据
          </button>
        </div>
      </div>
    </section>
  </div>
</template>

<style scoped>
/* 布局：页头固定在上，只有当前子面板滚动。
   ① SettingsView 在「记忆管理」页给 .settings-content 加 .is-locked（纵向 flex、overflow:hidden，不再整页滚动）；
   ② 本页 .memory-page 撑满剩余高度（flex:1 + min-height:0，缺一不可，否则子面板会把页面撑穿）；
   ③ .memory-head 是普通块（flex-shrink:0），永远在滚动区外面的上方，不用 sticky、不压任何内容；
   ④ .memory-panel 是唯一的滚动容器（设置窗右侧仍只有一条滚动条）。 */
.memory-page {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.memory-head {
  flex-shrink: 0;
  max-width: 720px; /* 列宽与其他设置页一致（.settings-page-inner 在锁高模式下不再限宽） */
}

/* 子 Tab 条：沿用共享的 .seg-group / .seg-btn（settings-shared.css），这里只管和页头、内容的间距 */
.memory-tabs {
  margin-bottom: 16px;
}

/* 子视图切换的渐入微位移（opacity + translateY 4px，仅 transform/opacity）。
   v-show 从 display:none 切回显示时动画自动重新开始，所以不用 JS、不用 <Transition>，也不会销毁重建子视图。
   ⚠️ 不要加 fill-mode: both/forwards —— 见 yeli-tokens.css 里 @keyframes yeli-fade-rise 的说明。
   prefers-reduced-motion 由 yeli-tokens.css 的全局兜底规则降级为瞬时。 */
.memory-panel {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  /* 滚动条位置与其他页面一致：滚动容器向右撑过 .settings-content 的 32px 右内边距、贴到窗口右缘，
     文字列再用 padding-right 收回到 720px（窄窗口时 max() 为 0，只剩那 32px）；
     左侧留 4px 再用负 margin 抵消，焦点环 / 阴影不会被 overflow 裁掉；底部 24px 留白放在这里，滚动条走到窗口底边。 */
  margin: 0 -32px 0 -4px;
  padding: 0 calc(32px + max(0px, 100% - 720px)) 24px 4px;
  animation: yeli-fade-rise var(--duration-fast) var(--ease-out);
}

/* 与 .settings-content 同款 2px 细滚动条 */
.memory-panel::-webkit-scrollbar {
  width: 2px;
}
.memory-panel::-webkit-scrollbar-track {
  background: transparent;
}
.memory-panel::-webkit-scrollbar-thumb {
  background: var(--border-subtle);
  border-radius: 2px;
}

.recall-row {
  display: flex;
  gap: 8px;
  margin-bottom: 10px;
}

.orb-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.mood-card {
  display: flex; flex-direction: column; gap: 4px;
  padding: 12px 16px; border-radius: 10px;
  background: var(--clr-surface-container-high);
}
.mood-label {
  font-size: 15px; font-weight: 600;
  color: var(--text-primary);
}
.mood-meta {
  font-size: 11px; color: var(--text-secondary);
}

.stat-grid {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 8px;
}
.stat-tile {
  display: flex; flex-direction: column; gap: 2px;
  padding: 10px 14px; border-radius: 10px;
  background: var(--clr-surface-container);
  border: 0.5px solid var(--border-subtle);
}
.stat-value {
  font-size: 18px; font-weight: 600;
  color: var(--text-primary);
  font-variant-numeric: tabular-nums;
}
.stat-label {
  font-size: 11px; color: var(--text-secondary);
}
.stat-note {
  margin: 8px 0 0;
  font-size: 11px; line-height: 1.5;
  color: var(--text-secondary);
}

.action-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px 12px;
}
.action-hint {
  font-size: 11px;
  color: var(--text-secondary);
}

.memory-orb {
  position: relative;
  display: flex; flex-direction: column; gap: 6px;
  padding: 12px 16px; border-radius: 10px;
  background: var(--clr-surface-container);
  transition: opacity 0.6s ease;
}
.orb-content {
  display: flex; flex-direction: column; gap: 2px;
  /* 给右上角删除钮让位 */
  padding-right: 28px;
}
.orb-text {
  font-size: 13px; color: var(--text-primary);
  line-height: 1.4;
}
.orb-feeling {
  font-size: 11px; color: var(--text-secondary);
  font-style: italic;
}
.orb-meta {
  display: flex; gap: 12px; flex-wrap: wrap; align-items: center;
  font-size: 10px; color: var(--text-secondary);
}
.orb-dream {
  display: inline-flex; align-items: center; gap: 3px;
  color: var(--yeli-text-accent);
}
.orb-delete {
  position: absolute;
  top: 8px;
  right: 8px;
  padding: 4px;
}

.dream-log {
  margin-top: 10px;
  max-height: 200px; overflow-y: auto;
  display: flex; flex-direction: column; gap: 4px;
}
.dream-entry {
  font-size: 12px; color: var(--text-secondary);
  padding: 4px 8px; border-radius: 6px;
  background: var(--clr-surface-container);
}
.empty-state.compact {
  padding: 12px;
}

.data-note {
  margin: 8px 0 0;
  font-size: 12px;
  color: var(--text-secondary);
  overflow-wrap: anywhere;
}

/* 危险操作区：细虚线警戒边框，与上面的日常操作隔开 */
.danger-zone {
  margin-top: 28px;
  padding: 14px 16px 6px;
  border: 1px dashed var(--status-danger-edge);
  border-radius: var(--radius-lg);
}
.danger-head {
  display: flex; align-items: center; gap: 6px;
  font-size: 12px; font-weight: 600;
  color: var(--status-danger);
}
.danger-desc {
  margin: 4px 0 6px;
  font-size: 11px;
  color: var(--text-secondary);
}
.danger-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 16px;
  padding: 10px 0;
}
.danger-item + .danger-item {
  border-top: 0.5px dashed var(--status-danger-edge);
}
.danger-text {
  display: flex; flex-direction: column; gap: 2px;
  flex: 1; min-width: 200px;
}
.danger-title {
  font-size: 12px; font-weight: 500;
  color: var(--text-primary);
}
.danger-hint {
  font-size: 11px;
  color: var(--text-secondary);
  line-height: 1.5;
}
</style>
