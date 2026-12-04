<!-- L7 用户可见层 — 设置页「环境感知 › 关怀」分组（PR-12） -->
<!-- 职责: 关怀总开关（perception.care.enabled）+ 8 项节奏参数（数值输入，带单位）+ 隐私明示（R65） -->
<!-- 规则: R65（上传行为必须显式告知且可关闭）、R44（禁 any）、R73（文件头注释）、
     T0-T6 字号 / 语义 Token（禁硬编码色值）/ 圆角 8-16-pill -->
<!-- 设计约束: ① 总开关关闭时其余项**置灰但可见**（隐藏会让用户不知道有什么可调）；
     ② 「游戏/全屏/演示/会议时禁止弹窗」是编译期常量（Rust Blocker），**有意不可配置**——
     本组件只给只读说明文字，绝不做成 checkbox（有回归测试锚定：本组件仅一个 checkbox）；
     ③ 本组件整体挂在「主动观察」之下（关怀事件唯一生产者 score_and_submit 位于 Rust 侧
     `if cfg.proactive` 块内）——祖先关闭时由父级传 `disabled` 整块置灰，见 core/settingsGates.ts -->
<script setup lang="ts">
import { onMounted, reactive, ref } from 'vue'
import { useRustConfig } from '@/composables/useRustConfig'
import { isConfigDegradedError } from '@/api/rpc'

/** 祖先开关**未**全部开启时由父级传 true → 整组置灰但保留可见（置灰 ≠ 隐藏）。
 *  默认 false：不传 prop 时行为与历史一致（只受自身总开关约束）。 */
const props = withDefaults(defineProps<{ disabled?: boolean }>(), { disabled: false })

/** 关怀总闸（唯一开关；开启即含 LLM 路径） */
const CARE_ENABLED_KEY = 'perception.care.enabled'
/** 投递通道集合（字符串数组；Rust 侧白名单解析，未知项丢弃，空集回落 bubble） */
const CARE_CHANNELS_KEY = 'perception.care.channels'
const CARE_CHANNELS = [
  { id: 'bubble', label: '轻气泡' },
  { id: 'float', label: '浮窗' },
  { id: 'act', label: 'Live2D 动作' },
  { id: 'tts', label: '语音' },
] as const

interface CareNumberItem {
  key: string
  label: string
  desc: string
  /** 单位（展示在输入框右侧，规格要求「给出单位」） */
  unit: string
  min: number
  max: number
  step: number
  /** 与 Rust 侧 `unwrap_or` 默认一致的兜底值（用户从未配置过时显示它） */
  fallback: number
}

/**
 * 8 项数值参数。这里的 `fallback` / `min` / `max` 不是装饰：
 * `fallback` 必须等于 Rust 生效默认（`unwrap_or(…)` 或 `impl Default` 里那个数），
 * `[min,max]` 必须落在 Rust 的 clamp 窗口内 —— 否则滑杆有一段"拖了等于没拖"。
 * 这三条由锚 `scripts/config-keys.test.mjs`（C2/C3，`npm run test:db` 已含）逐键比对，
 * 改任何一端都会红。
 */
const CARE_NUMBERS: CareNumberItem[] = [
  {
    key: 'perception.care.llm.min_interval_secs',
    label: '两次关心的最短间隔',
    desc: '无论发生什么，两次主动关心之间至少隔这么久。',
    unit: '秒', min: 30, max: 3600, step: 30, fallback: 300,
  },
  {
    key: 'perception.care.llm.max_calls_per_hour',
    label: '每小时最多分析',
    desc: '每小时最多请模型分析几次当前活动。',
    unit: '次', min: 1, max: 60, step: 1, fallback: 6,
  },
  {
    key: 'perception.care.llm.max_calls_per_day',
    label: '每天最多分析',
    desc: '每天请模型分析的总次数上限。',
    unit: '次', min: 1, max: 500, step: 1, fallback: 30,
  },
  {
    key: 'perception.care.llm.batch_window_secs',
    label: '合并等待窗口',
    desc: '短时间内的多次变化先攒在一起，避免碎片化打扰。',
    // 下界 1 而非 0：Rust 侧 `.max(1)`（llm_gate.rs:88）会把 0 抬成 1，滑到 0 等于没滑
    unit: '秒', min: 1, max: 600, step: 10, fallback: 60,
  },
  {
    key: 'perception.care.max_proactive_per_day',
    label: '每天最多主动打扰',
    desc: '每天最多主动发起几次对话（含所有渠道）。',
    unit: '次', min: 0, max: 50, step: 1, fallback: 8,
  },
  {
    key: 'perception.activity.min_session_secs',
    label: '活动最短记录时长',
    desc: '短于这个时长的应用切换不会被当成一段活动。',
    unit: '秒', min: 5, max: 1800, step: 5, fallback: 60,
  },
  {
    key: 'perception.activity.min_switch_secs',
    label: '切换去抖',
    desc: '在两个应用间来回切换时，短于此值不重置计时。',
    // 上界 60 不是随手写的：Rust 侧 `.clamp(1, 60)`（snapshot.rs:805）会把更大的值压回 60，
    // 原先的 120 让滑杆右半段成了"拖了没反应"的死区间。
    unit: '秒', min: 1, max: 60, step: 1, fallback: 5,
  },
  {
    key: 'perception.activity.idle_pause_secs',
    label: '空闲暂停',
    desc: '多久没有键鼠输入就暂停计时（回来后可续上）。',
    unit: '秒', min: 30, max: 3600, step: 30, fallback: 120,
  },
]

const rc = useRustConfig()

const loaded = ref(false)
const loadFailed = ref(false)
const careEnabled = ref(true) // 与默认开一致（读取失败时据此显示）
const channels = ref<string[]>(['bubble'])

/**
 * 数值项取值表：**按 CARE_NUMBERS 预填充全部 key** 后再绑定。
 * ⚠️ 不可写成 `reactive({})` 懒加载——模板直接访问 `values[item.key]` 时 key 缺失会取到
 * undefined（CLAUDE.md 反模式「Vue reactive({}) 的懒 key 会炸模板」）；这里全量预置。
 */
const values = reactive<Record<string, number>>(
  Object.fromEntries(CARE_NUMBERS.map((i) => [i.key, i.fallback])),
)

/** 写类：返回是否落库成功（失败回滚 UI，绝不虚报保存成功）；CONFIG_UNAVAILABLE 交给全局横幅 */
async function saveConfig(key: string, value: boolean | number): Promise<boolean> {
  try {
    await rc.set(key, value)
    return true
  } catch (err) {
    if (!isConfigDegradedError(err)) console.error(`[care-settings] 保存 ${key} 失败:`, err)
    return false
  }
}

/** 通道开关：至少保留一个（空集 Rust 侧也会回落 bubble，这里不让 UI 与实际生效值不一致） */
/** 浮窗与轻气泡二选一（同走 show_float、同落一个浮窗，同时出现只会互相覆盖并触发 5s 限流）。
 *  与 Rust `delivery::parse_channels` 同一规则：同时出现时先出现者胜。 */
const EXCLUSIVE_PAIR: Record<string, string> = { float: 'bubble', bubble: 'float' }
function dedupeExclusive(list: string[]): string[] {
  const out: string[] = []
  for (const c of list) {
    if (out.includes(c)) continue
    const rival = EXCLUSIVE_PAIR[c]
    if (rival && out.includes(rival)) continue
    out.push(c)
  }
  return out
}

function onChannelToggle(id: string) {
  const prev = channels.value
  const rival = EXCLUSIVE_PAIR[id]
  // 选中一个 = 自动取消另一个；取消时至少保留一个渠道
  const next = prev.includes(id)
    ? prev.filter((c) => c !== id)
    : [...prev.filter((c) => c !== rival), id]
  if (next.length === 0) return
  channels.value = next
  void rc.set(CARE_CHANNELS_KEY, next).catch((err) => {
    channels.value = prev
    if (!isConfigDegradedError(err)) console.error('[care-settings] 保存通道失败:', err)
  })
}

function onMasterChange(event: Event) {
  const next = (event.target as HTMLInputElement).checked
  const prev = careEnabled.value
  careEnabled.value = next
  void saveConfig(CARE_ENABLED_KEY, next).then((ok) => {
    if (!ok) careEnabled.value = prev
  })
}

/** 非法输入（非数字 / 越界）回滚输入框显示，绝不把脏值写进配置 */
function onNumberChange(item: CareNumberItem, event: Event) {
  const el = event.target as HTMLInputElement
  const parsed = Number.parseInt(el.value, 10)
  if (!Number.isFinite(parsed) || parsed < item.min || parsed > item.max) {
    el.value = String(values[item.key] ?? item.fallback)
    return
  }
  const prev = values[item.key] ?? item.fallback
  if (parsed === prev) return
  values[item.key] = parsed
  void saveConfig(item.key, parsed).then((ok) => {
    if (!ok) values[item.key] = prev
  })
}

onMounted(async () => {
  try {
    const cfg = await rc.getBatch([CARE_ENABLED_KEY, CARE_CHANNELS_KEY, ...CARE_NUMBERS.map((i) => i.key)])
    careEnabled.value = (cfg[CARE_ENABLED_KEY] as boolean | null) ?? true
    // 兜底 ['bubble'] == Rust `deliver` 的 `unwrap_or_else(|| vec!["bubble"])`（config-keys.test.mjs C3 逐字对撞）
    const rawCh = (cfg[CARE_CHANNELS_KEY] as string[] | null) ?? ['bubble']
    const known = Array.isArray(rawCh) ? dedupeExclusive(rawCh.filter((c): c is string => CARE_CHANNELS.some((k) => k.id === c))) : []
    if (known.length > 0) channels.value = known
    for (const item of CARE_NUMBERS) {
      const raw = cfg[item.key]
      // 越界/非数字的存量值不照搬（避免 UI 显示一个后端会拒绝的数字），回落默认
      if (typeof raw === 'number' && Number.isFinite(raw) && raw >= item.min && raw <= item.max) {
        values[item.key] = raw
      }
    }
  } catch (err) {
    // 读类失败：不白屏、不显示错误码，用默认值继续并给出人话提示（R59）
    loadFailed.value = true
    console.error('[care-settings] 读取关怀设置失败:', err)
  } finally {
    loaded.value = true
  }
})
</script>

<template>
  <div v-if="loaded" class="care-group">
    <div class="care-group-label">关怀</div>

    <!-- 总开关：唯一总闸（开启即含 LLM 路径） -->
    <div class="care-row">
      <div class="care-text">
        <span class="care-title">主动关怀</span>
        <div class="care-desc">在合适的时机主动关心你（默认开启，依赖上方「主动观察」——它也默认开启）；随时点右侧开关一键关闭——关闭后只感知、不打扰，也不调用模型。</div>
      </div>
      <label class="switch">
        <input type="checkbox" :disabled="props.disabled" :checked="careEnabled" @change="onMasterChange" />
        <span class="slider"></span>
      </label>
    </div>

    <!-- R65：任何上传行为必须显式告知——此处为可见说明文字（不得藏进 tooltip） -->
    <p class="care-disclosure">
      开启后，夜璃会把压缩后的当前活动上下文（正在用什么应用、用了多久、是否在开会等，<strong>不含窗口标题与内容</strong>）发送给你配置的 LLM 服务。
    </p>

    <p v-if="loadFailed" class="care-note care-note-warn">
      关怀设置读取失败，当前显示默认值；重开设置页可重试。
    </p>

    <!-- 投递通道：多选（用 button 而非 checkbox——本组件的总开关是唯一 checkbox）。
         每个通道在 Rust 侧都各过一次交互门，沉浸状态下全部拦截 -->
    <div class="care-row">
      <div class="care-text">
        <span class="care-title">表达方式</span>
        <div class="care-desc">关心时用哪些方式出现（浮窗与轻气泡二选一，选一个会自动取消另一个）；每种方式都要先通过免打扰判断。</div>
      </div>
      <div class="care-chips">
        <button
          v-for="c in CARE_CHANNELS"
          :key="c.id"
          type="button"
          class="care-chip"
          :class="{ 'care-chip-on': channels.includes(c.id) }"
          :aria-pressed="channels.includes(c.id)"
          :disabled="!careEnabled || props.disabled"
          @click="onChannelToggle(c.id)"
        >{{ c.label }}</button>
      </div>
    </div>

    <!-- 8 项数值参数：总开关关闭时置灰但可见 -->
    <div v-for="item in CARE_NUMBERS" :key="item.key" class="care-row">
      <div class="care-text">
        <span class="care-title">{{ item.label }}</span>
        <div class="care-desc">{{ item.desc }}</div>
      </div>
      <div class="care-number">
        <input
          class="care-input"
          type="number"
          :min="item.min"
          :max="item.max"
          :step="item.step"
          :disabled="!careEnabled || props.disabled"
          :value="values[item.key]"
          @change="onNumberChange(item, $event)"
        />
        <span class="care-unit">{{ item.unit }}</span>
      </div>
    </div>

    <!-- 沉浸状态硬否决为编译期常量（Rust Blocker）：只读说明，绝不做成开关 -->
    <p class="care-note">
      沉浸状态下不会打扰（不可关闭）：玩游戏、全屏、投屏演示、开会、看影音时，她不会弹窗、不会主动说话。
    </p>
  </div>
</template>

<style scoped>
.care-group {
  margin-top: 12px;
  padding-top: 12px;
  border-top: 0.5px solid var(--border-subtle);
}

.care-group-label {
  font-size: 11px;          /* T3 */
  font-weight: 600;
  color: var(--text-tertiary);
  letter-spacing: 0.06em;
  margin-bottom: 4px;
}

.care-row {
  display: flex;
  align-items: center;
  gap: 16px;
  padding: 9px 0;
}

.care-text {
  flex: 1;
  min-width: 0;
}

.care-title {
  font-size: 12px;          /* T2 */
  font-weight: 500;
  color: var(--text-secondary);
}

.care-desc {
  font-size: 11px;          /* T3 */
  color: var(--text-tertiary);
  margin-top: 2px;
  line-height: 1.5;
}

.care-number {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}

.care-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  justify-content: flex-end;
  flex: none;
}

.care-chip {
  font-size: 11px;
  font-family: inherit;
  padding: 2px 10px;
  color: var(--text-tertiary);
  background-color: var(--input-bg);
  border: 0.5px solid var(--input-border);
  border-radius: 8px;
  cursor: pointer;
}

.care-chip-on {
  color: var(--text-primary);
  border-color: var(--border-focus);
}

.care-chip:disabled {
  opacity: 0.5;
  cursor: default;
}

.care-input {
  width: 84px;
  height: 24px;
  padding: 2px 8px;
  font-size: 12px;          /* T2 */
  font-family: inherit;
  text-align: right;
  font-variant-numeric: tabular-nums;
  color: var(--text-primary);
  background-color: var(--input-bg);
  border: 0.5px solid var(--input-border);
  border-radius: 8px;
  box-sizing: border-box;
  outline: none;
  transition: border-color 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}

.care-input:hover:not(:disabled) {
  border-color: var(--border-default);
}

.care-input:focus {
  border-color: var(--border-focus);
  box-shadow: var(--interactive-focus);
}

/* 总开关关闭：置灰但保留可见（用户需要知道有什么可调） */
.care-input:disabled {
  opacity: 0.5;
  cursor: default;
}

.care-unit {
  font-size: 11px;          /* T3 */
  color: var(--text-tertiary);
  width: 28px;
  flex-shrink: 0;
}

/* 隐私明示（R65）：正文级字号 + 次级前景，保证「看得见」而不是脚注 */
.care-disclosure {
  font-size: 11px;          /* T3 */
  line-height: 1.6;
  color: var(--text-secondary);
  background: var(--interactive-hover);
  border-radius: 10px;
  padding: 8px 10px;
  margin: 6px 0;
}

.care-disclosure strong {
  color: var(--text-primary);
  font-weight: 600;
}

.care-note {
  font-size: 11px;          /* T3 */
  line-height: 1.5;
  color: var(--text-tertiary);
  margin: 8px 0 0;
}

.care-note-warn {
  color: var(--status-warning);
}
</style>
