<script setup lang="ts">
// 媒体生成设置（文生图/图生图/多图合成 + 视频）：两组供应商配置各自独立，
// 形态对齐 AiProviderSettings.vue——密钥只进系统密钥链（独立命令），config 里
// 永不存在 key 字段；apiKeyExists 是唯一回显事实，输入框用掩码哨兵呈现。
import { reactive, ref } from 'vue'
import { getErrorMessage } from '@/core/errors'
import { isConfigDegradedError } from '@/api/rpc'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'
import { useSuccessFlash } from '@/composables/useSuccessFlash'
import { useSettingsHydration } from '@/composables/useSettingsHydration'
import {
  mediaGetConfig, mediaSetApiKey, mediaSetConfig, mediaTestImage,
  type MediaBudget, type MediaGroup, type MediaGroupPatch, type MediaGroupView,
  type MediaPresetView, type MediaTestAsset,
} from '@/api/media'

/** apiKeyExists 为 true 时输入框显示的掩码哨兵（真实密钥永不下发前端）。
 *  所有出口（保存/测试）必须剥离哨兵——见 typedKey()。 */
const API_KEY_MASK = '●'.repeat(48)

/** number 输入框的 v-model：Vue 运行时对 type=number 自动转数字（runtime-dom 的
 *  castToNumber），清空后回落 ''——所以模型里只可能是 number | ''，不必再解析字符串 */
type BudgetInput = number | ''

interface GroupForm {
  baseUrl: string
  model: string
  kind: string | null
  presetId: string | null
  enabled: boolean
  apiKeyExists: boolean
  apiKey: string
  budget: { maxCallsPerDay: BudgetInput; maxImagesPerCall: BudgetInput; maxVideoSecondsPerDay: BudgetInput }
}

interface GroupState {
  key: MediaGroup
  title: string
  /** 测试按钮文案：图像组真跑一次生成，视频组只做端点探测（一条视频的成本不该挂在按钮上） */
  testLabel: string
  testingNote: string
  form: GroupForm
  testing: boolean
  saving: boolean
  result: { status: 'idle' | 'success' | 'warning' | 'error'; message: string }
  testAssets: MediaTestAsset[]
}

type BudgetKey = keyof GroupForm['budget']
interface BudgetField { key: BudgetKey; label: string; hint: string }

const CALLS_PER_DAY: BudgetField = { key: 'maxCallsPerDay', label: '每日最多调用次数', hint: '0 = 不限额' }
const IMAGES_PER_CALL: BudgetField = { key: 'maxImagesPerCall', label: '单次最多出图张数', hint: '0 = 不限额' }
const VIDEO_SECONDS_PER_DAY: BudgetField = { key: 'maxVideoSecondsPerDay', label: '每日最多视频秒数', hint: '0 = 不限额' }

/** 预算输入框按组拆开渲染：「出图张数」对视频组没有意义、「视频秒数」对图像组没有意义，
 *  原先两组都渲染全部三项，用户会在不相干的组里填值。
 *  「每日最多调用次数」两组都要渲染：后端 check_budget（media/config.rs）对任何能力都先检查 max_calls_per_day，
 *  视频组也受它约束；不显示就改不了（Step 1 曾误把它从视频组隐藏，2026-12-08 补回）。
 *  ⚠️ 不渲染不等于不写：后端 MediaBudget 是完整的三字段结构，隐藏字段仍带着从配置读回的原值一起保存（见 readBudget），
 *  不会把旧配置里的非零值默默清掉。 */
const BUDGET_FIELDS: Record<MediaGroup, BudgetField[]> = {
  image: [CALLS_PER_DAY, IMAGES_PER_CALL],
  video: [CALLS_PER_DAY, VIDEO_SECONDS_PER_DAY],
}
const ALL_BUDGET_FIELDS: BudgetField[] = [CALLS_PER_DAY, IMAGES_PER_CALL, VIDEO_SECONDS_PER_DAY]

const blankForm = (): GroupForm => ({
  baseUrl: '',
  model: '',
  kind: null,
  presetId: null,
  enabled: false,
  apiKeyExists: false,
  apiKey: '',
  budget: { maxCallsPerDay: 0, maxImagesPerCall: 0, maxVideoSecondsPerDay: 0 },
})

const groups = reactive<GroupState[]>([
  { key: 'image', title: '图像生成', testLabel: '测试', testingNote: '会用上面的配置真实生成一张图（消耗额度）', testing: false, saving: false, result: { status: 'idle', message: '' }, testAssets: [], form: blankForm() },
  { key: 'video', title: '视频生成', testLabel: '连通性测试', testingNote: '只探测端点可达与密钥有效，不提交生成任务', testing: false, saving: false, result: { status: 'idle', message: '' }, testAssets: [], form: blankForm() },
])

// 异步按钮成功态的短暂确认反馈（~1.5s）：key = `<group>:save` / `<group>:test`
const { flash, isFlashing } = useSuccessFlash()

const presets = ref<MediaPresetView[]>([])
const imageGroup = groups[0]
const videoGroup = groups[1]

const presetBaseUrl = (p: MediaPresetView, key: MediaGroup) => (key === 'image' ? p.imageBaseUrl : p.videoBaseUrl)
const presetModels = (p: MediaPresetView, key: MediaGroup) => (key === 'image' ? p.imageModels : p.videoModels)

const fmtBytes = (n: number): string => (n < 1024 * 1024 ? `${Math.round(n / 1024)} KB` : `${(n / 1024 / 1024).toFixed(1)} MB`)
const dimsOf = (a: MediaTestAsset): string =>
  typeof a.width === 'number' && typeof a.height === 'number' && a.width > 0 && a.height > 0
    ? `${a.width}×${a.height}`
    : '尺寸未知'

/** 掩码剥离：全是 ● 即「未改动」（用户部分编辑会改变长度，故按字符集判定而非全等），
 *  返回空串——否则一串圆点会被当成真实密钥写进密钥链。 */
function typedKey(g: GroupState): string {
  const raw = g.form.apiKey ?? ''
  if (raw && !raw.replace(/●/g, '')) return ''
  return raw.trim()
}

function readBudget(g: GroupState): { ok: true; budget: MediaBudget } | { ok: false; message: string } {
  const budget = {} as MediaBudget
  // 三项都要读、都要写：当前组没渲染的那一项就是从配置读回来的原值（fillGroup），原样带回
  for (const f of ALL_BUDGET_FIELDS) {
    const raw = g.form.budget[f.key]
    const n = raw === '' ? 0 : Number(raw)
    if (!Number.isFinite(n) || n < 0) return { ok: false, message: `「${f.label}」需为不小于 0 的整数` }
    budget[f.key] = Math.floor(n)
  }
  return { ok: true, budget }
}

/** 纯本地动作：只按预设填地址/建议模型，绝不发送也不写入任何密钥 */
function applyPreset(g: GroupState, presetId: string) {
  if (!presetId) {
    g.form.presetId = null
    return
  }
  const p = presets.value.find(x => x.id === presetId)
  if (!p) return
  g.form.presetId = p.id
  g.form.kind = p.kind
  g.form.baseUrl = presetBaseUrl(p, g.key)
  g.form.model = presetModels(p, g.key)[0] ?? ''
  // 刻意不碰 g.form.apiKey / apiKeyExists：预设与密钥无关
}

/** 掩码哨兵交互：聚焦时清掉哨兵让用户直接输入新 key，失焦未输入则恢复掩码显示。
 *  只清**完整哨兵**——用户已手输的 key 再次聚焦不应被抹掉（部分编辑过的哨兵由
 *  typedKey() 的字符集判定兜住，不会误写进密钥链） */
function onKeyFocus(g: GroupState) {
  if (g.form.apiKey === API_KEY_MASK) g.form.apiKey = ''
}
function onKeyBlur(g: GroupState) {
  if (!g.form.apiKey && g.form.apiKeyExists) g.form.apiKey = API_KEY_MASK
}

/** 写补丁 = MediaGroupView 去掉 apiKeyExists，**显式列字段**：表单里任何多余键
 *  （含 apiKey 掩码）都不可能混进 payload */
function buildPatch(g: GroupState, budget: MediaBudget): MediaGroupPatch {
  const model = g.form.model.trim()
  return {
    baseUrl: g.form.baseUrl.trim(),
    model: model || null,
    kind: g.form.kind,
    presetId: g.form.presetId,
    enabled: g.form.enabled,
    budget,
  }
}

async function saveGroup(g: GroupState) {
  if (!g.form.baseUrl.trim()) {
    g.result = { status: 'error', message: '请先填写 Base URL' }
    return
  }
  const parsed = readBudget(g)
  if (!parsed.ok) {
    g.result = { status: 'error', message: parsed.message }
    return
  }
  g.saving = true
  g.result = { status: 'idle', message: '' }
  try {
    await mediaSetConfig(g.key, buildPatch(g, parsed.budget))
    const key = typedKey(g)
    if (key) {
      await mediaSetApiKey(g.key, key)
      g.form.apiKeyExists = true
      g.form.apiKey = API_KEY_MASK
    }
    // 只在真正保存成功时确认；失败走下面的 catch，绝不调 flash（不虚报成功）
    flash(`${g.key}:save`)
  } catch (err) {
    // 写路径绝不虚报成功：先呈现失败原因，非降级错误原样抛出（口径同 saveAiProviders）
    g.result = { status: 'error', message: `保存失败: ${getErrorMessage(err)}` }
    if (!isConfigDegradedError(err)) throw err
  } finally {
    g.saving = false
  }
}

async function clearApiKey(g: GroupState) {
  try {
    // 后端回字符串 = "有一层问不到"。这时既不能说"已删除"（评审批次 87 的 B1 就是这句谎），
    // 也不能把 apiKeyExists 翻成 false（那会让界面显示"未配置"，而凭据可能还在那一层里）。
    const warning = await mediaSetApiKey(g.key, '')
    if (!warning) {
      // 只有"确认清干净"才允许把界面落到"未配置"态（哨兵 + apiKeyExists 一起落下）
      g.form.apiKey = ''
      g.form.apiKeyExists = false
    }
    g.result = warning
      ? { status: 'warning', message: `密钥未确认完全清除：${warning}` }
      : { status: 'success', message: '已从系统密钥链删除密钥' }
  } catch (err) {
    g.result = { status: 'error', message: `删除密钥失败: ${getErrorMessage(err)}` }
  }
}

async function runTest(g: GroupState) {
  if (!g.form.baseUrl.trim()) {
    g.result = { status: 'error', message: '请先填写 Base URL' }
    return
  }
  g.testing = true
  g.result = { status: 'idle', message: '' }
  g.testAssets = []
  try {
    const r = await mediaTestImage(g.key)
    if (r.ok) {
      const assets = r.assets ?? []
      g.testAssets = assets
      const detail = assets.length
        ? `· ${assets.length} 个产物（${dimsOf(assets[0])}，${fmtBytes(assets[0].bytes)}）`
        : ''
      g.result = { status: 'success', message: `${r.message || '测试通过'} ${detail}`.trim() }
      flash(`${g.key}:test`)
    } else {
      g.result = { status: 'error', message: r.message || '测试失败' }
    }
  } catch (err) {
    g.result = { status: 'error', message: `测试失败: ${getErrorMessage(err)}` }
  } finally {
    g.testing = false
  }
}

function fillGroup(g: GroupState, v: MediaGroupView) {
  const view = v ?? ({} as MediaGroupView)
  g.form.baseUrl = view.baseUrl ?? ''
  g.form.model = view.model ?? ''
  g.form.kind = view.kind ?? null
  g.form.presetId = view.presetId ?? null
  g.form.enabled = !!view.enabled
  g.form.apiKeyExists = !!view.apiKeyExists
  g.form.apiKey = view.apiKeyExists ? API_KEY_MASK : ''
  g.form.budget = {
    maxCallsPerDay: view.budget?.maxCallsPerDay ?? 0,
    maxImagesPerCall: view.budget?.maxImagesPerCall ?? 0,
    maxVideoSecondsPerDay: view.budget?.maxVideoSecondsPerDay ?? 0,
  }
  g.result = { status: 'idle', message: '' }
  g.testAssets = []
}

// 水合期：配置读回前两组「启用」开关不播过渡动画（g.form.enabled 初值 false，已启用时不会从关滑向开）。
// 读取由外壳（SettingsView）首次访问该 Tab 时经 loadMediaConfig 触发；读不到配置（早退）也算读完。
const { hydrating, hydrate } = useSettingsHydration()

function loadMediaConfig() {
  return hydrate(async () => {
    // 读类降级：mediaGetConfig 内部已给空配置兜底，这里再兜一次网络级异常
    const cfg = await mediaGetConfig().catch(() => null)
    if (!cfg) return
    presets.value = cfg.presets ?? []
    fillGroup(imageGroup, cfg.image)
    fillGroup(videoGroup, cfg.video)
  })
}

defineExpose({ loadMediaConfig })
</script>

<template>
  <div class="settings-page media-gen-settings" :class="{ 'settings-hydrating': hydrating }">
    <SettingsPageHeader title="媒体生成" desc="为夜璃接上文生图 / 图生图 / 多图合成与视频生成的供应商。" />

    <div v-for="g in groups" :key="g.key" class="edit-form-card media-card">
      <div class="media-card-head">
        <div>
          <h3 class="media-title">{{ g.title }}</h3>
          <p class="media-sub">{{ g.key === 'image' ? '文生图 · 图生图 · 多图合成' : '文生视频 · 图生视频' }}</p>
        </div>
        <div class="media-enable">
          <span class="media-enable-label">启用</span>
          <button
            class="toggle-track"
            type="button"
            role="switch"
            :class="{ on: g.form.enabled }"
            :aria-checked="g.form.enabled"
            :aria-label="`${g.title}开关`"
            @click="g.form.enabled = !g.form.enabled"
          >
            <span class="toggle-knob"></span>
          </button>
        </div>
      </div>

      <div class="input-field">
        <label>供应商预设</label>
        <select
          :value="g.form.presetId ?? ''"
          @change="applyPreset(g, ($event.target as HTMLSelectElement).value)"
        >
          <option value="">自定义（不使用预设）</option>
          <option v-for="p in presets" :key="p.id" :value="p.id">{{ p.label }}</option>
        </select>
        <span class="field-hint">选预设只预填接口地址与建议模型——不预填、也不自动写入任何密钥。</span>
      </div>

      <div class="input-field">
        <label>接口地址 (Base URL)</label>
        <input type="text" v-model="g.form.baseUrl" placeholder="https://api.example.com/v1" />
      </div>

      <div class="input-field">
        <label>鉴权密钥 (API Key)</label>
        <input
          type="password"
          v-model="g.form.apiKey"
          placeholder="sk-..."
          @focus="onKeyFocus(g)"
          @blur="onKeyBlur(g)"
        />
        <span class="field-hint">
          {{ g.form.apiKeyExists ? '密钥已存入系统密钥链（出于安全不回显）。' : '密钥只写入系统密钥链，不进配置文件。' }}
          <a
            v-if="g.form.apiKeyExists"
            class="manual-link"
            @click.prevent="clearApiKey(g)"
          >删除已存密钥</a>
        </span>
      </div>

      <div class="input-field">
        <label>模型代码 (Model)</label>
        <input type="text" v-model="g.form.model" placeholder="留空则用预设的建议模型" />
        <span class="field-hint">可留空：解析顺序为「此处填写 → 预设建议模型」，两者都没有时后端会报错而不会瞎猜。</span>
      </div>

      <div class="media-budget">
        <div v-for="f in BUDGET_FIELDS[g.key]" :key="f.key" class="input-field budget-field">
          <label>{{ f.label }}</label>
          <input type="number" min="0" step="1" v-model="g.form.budget[f.key]" />
          <span class="field-hint">{{ f.hint }}</span>
        </div>
      </div>

      <div class="test-section">
        <button
          class="primary-btn"
          :class="{ 'is-confirmed': isFlashing(`${g.key}:save`) }"
          type="button"
          :aria-busy="g.saving"
          :disabled="g.saving"
          @click="saveGroup(g)"
        >
          {{ isFlashing(`${g.key}:save`) ? '已保存 ✓' : '保存' }}
        </button>
        <button
          class="test-btn"
          :class="{ 'is-confirmed': isFlashing(`${g.key}:test`) }"
          type="button"
          :aria-busy="g.testing"
          :disabled="g.testing"
          @click="runTest(g)"
        >
          {{ g.testing ? '请求中...' : g.testLabel }}
        </button>
      </div>
      <!-- 测试说明紧贴按钮行：它解释的是「测试」按钮会做什么，不该被结果条/产物芯片隔开、沉到卡片最底边 -->
      <p class="field-hint media-test-note">{{ g.testingNote }}</p>
      <div v-if="g.result.status !== 'idle'" :class="['test-result', g.result.status]">{{ g.result.message }}</div>
      <div v-if="g.testAssets.length" class="media-assets">
        <span v-for="(a, i) in g.testAssets" :key="a.id" class="media-asset-chip">
          {{ i + 1 }} · {{ dimsOf(a) }} · {{ fmtBytes(a.bytes) }}
        </span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.media-card {
  margin-bottom: 16px;
}
/* 卡片内的测试说明：定义 .field-hint 的 display:block 之外，再保证长句自然换行（不被右侧卡片边缘切掉）、
   并把默认的段落下外边距清零，让卡片底部留白只由卡片自己的 padding 决定。 */
.media-test-note {
  margin: 8px 0 0;
  overflow-wrap: anywhere;
  white-space: normal;
}
.media-test-note + .test-result { margin-top: 8px; }
.media-card-head {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 12px;
}
.media-title {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
  color: var(--text-primary);
}
.media-sub {
  margin: 2px 0 0;
  font-size: 11px;
  color: var(--text-tertiary);
}
/* 开关的几何与配色由 SettingsView 非 scoped 块的 .toggle-track / .toggle-knob 统一
   提供（设置窗口所有开关同一规格），这里只留本行布局 */
.media-enable { display: flex; align-items: center; gap: 8px; flex-shrink: 0; }
.media-enable-label { font-size: 11px; color: var(--text-tertiary); }
.media-budget {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(140px, 1fr));
  gap: 12px;
  padding-top: 4px;
  border-top: 0.5px solid var(--border-subtle);
  margin-top: 4px;
}
.budget-field { margin-bottom: 8px; }
.field-hint {
  display: block;
  margin-top: 4px;
  font-size: 11px;
  color: var(--text-tertiary);
  line-height: 1.5;
}
.field-hint.error {
  color: var(--status-danger);
}
.manual-link {
  color: var(--interactive-primary);
  cursor: pointer;
  text-decoration: underline;
}
.media-assets {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 8px;
}
.media-asset-chip {
  padding: 2px 8px;
  border-radius: var(--radius-full);
  border: 0.5px solid var(--border-subtle);
  font-size: 10.5px;
  color: var(--text-secondary);
  font-variant-numeric: tabular-nums;
}
/* 「无法确认完全清除」必须看得出来（评审批次 89 的 m1）：批 89 新增了 `warning` 这个状态，
   但父级 SettingsView 只定义了 `.success`/`.error` ⇒ 那个状态当时是一行无色文字，跟成功长一样。
   写在本组件的 scoped 块里而不是补进 SettingsView：那块是非 scoped 的（它的范围问题在账本里
   是"待拍板"，不在这里顺手扩）。`.test-result` 的字号/内边距仍由父级全局规则提供。 */
.test-result.warning {
  background: rgba(255, 167, 38, 0.12);
  color: var(--status-warning);
}
</style>
