<script setup lang="ts">
import { ref } from 'vue'
import { emit, listen } from '@tauri-apps/api/event'
import { useRustConfig } from '@/composables/useRustConfig'
import { useConsole } from '@/composables/useConsole'
import { useSettingsHydration } from '@/composables/useSettingsHydration'
import { isConfigDegradedError } from '@/api/rpc'
import { EVENT } from '@/types/events'
import type { ModelSetting } from '@/types/config'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'

const { addLog } = useConsole()

// 水合期：外壳（SettingsView）分别调用 loadEnhancedScheduler / loadEmotionPrefix 读取真实值，两个都读完才放开开关动画，
// 否则默认值与真实值相反时开关会滑一下（详见 useSettingsHydration）。
const { hydrating, hydrate } = useSettingsHydration(['enhancedScheduler', 'emotionPrefix'])

const localDisplayMotions = ref<Record<string, string[]>>({})
const localDisplayAliases = ref<Record<string, string>>({})
const localExpressions = ref<string[]>([])
const isFetchingMotions = ref(false)
const expandedEmotion = ref<string | null>('happy')
const emotionBindings = ref<Record<string, string[]>>({ happy: [], sad: [], angry: [], shy: [], normal: [] })
const expressionBindings = ref<Record<string, string>>({})

// ── 增强调度开关（live2d.enhanced_scheduler）──
// 关闭 = 固定 30fps + 直接播放动作（历史行为）；开启 = 30/60fps 自适应 + 优先级动作 + 表情独立通道。
// 全部触发源为本地事件（鼠标/点击/情绪联动），不要求 LLM 输出任何额外参数。
const enhancedScheduler = ref(false)

const loadEnhancedScheduler = () => hydrate(async () => {
  enhancedScheduler.value = ((await useRustConfig().get<boolean>('live2d.enhanced_scheduler')) ?? false) === true
}, 'enhancedScheduler')
const toggleEnhancedScheduler = async () => {
  const next = !enhancedScheduler.value
  try {
    await useRustConfig().set('live2d.enhanced_scheduler', next)
    enhancedScheduler.value = next
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：降级状态由全局 banner 呈现，此处吞掉避免未处理拒绝（绝不虚报保存成功）
  }
}

// ── 情绪输出协议开关（emotion.output_prefix，2026-09-20）──
// 开启 = 向 LLM 注入「正文前置情绪头」指令：回复最前一行输出 {"e":"happy","i":0.8}，正文保持纯文本；
// 关闭 = 不注入（模型不会输出情绪头）。
// 注意两点（docs/情绪信号协议改造设计.md）：
//   ① 解析/剥离是**安全网**，与本开关无关——关态下偶发的标签/头仍会被剥离，不会显示或念出来；
//   ② 默认开（2026-10-14 用户决策「auto = 授权自主执行」；Rust 读点 turn.rs `resolve_emotion_prefix`
//      键缺失 → true，用户显式存过的值原样尊重）。一键可关；关态下准则文本与历史版本逐字节相同，
//      开启/关闭只让前缀缓存作废一次。
const emotionPrefix = ref(true)

const loadEmotionPrefix = () => hydrate(async () => {
  emotionPrefix.value = ((await useRustConfig().get<boolean>('emotion.output_prefix')) ?? true) === true
}, 'emotionPrefix')
const toggleEmotionPrefix = async () => {
  const next = !emotionPrefix.value
  try {
    await useRustConfig().set('emotion.output_prefix', next)
    emotionPrefix.value = next
    // Q5：切换留一条可见日志，便于排查"这一轮为什么没有表情"
    addLog('info', 'EmotionProtocol', next
      ? '情绪前缀已开启：下一回合起注入前置情绪头指令'
      : '情绪前缀已关闭：不再注入，模型恢复纯正文输出')
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：降级由全局 banner 呈现，此处吞掉避免未处理拒绝（绝不虚报保存成功）
  }
}

// 从 Rust config 读取当前模型 ID，避免 useLive2D 新实例导致数据不同步
const getActiveModelId = async (): Promise<string | null> => {
  return (await useRustConfig().get<string>('yeli_active_id')) ?? null
}

const loadEmotionBindings = async () => {
  const modelId = await getActiveModelId()
  if (!modelId) return
  const key = `yeli_model_setting_${modelId}`
  const saved = (await useRustConfig().get<ModelSetting>(key)) ?? {}
  emotionBindings.value = { happy: [], sad: [], angry: [], shy: [], normal: [], ...saved.emotionMotions }
  expressionBindings.value = saved.emotionExpressions ?? {}
}

const saveEmotionBindings = async () => {
  try {
    const modelId = await getActiveModelId()
    if (!modelId) return
    const key = `yeli_model_setting_${modelId}`
    const existing = (await useRustConfig().get<ModelSetting>(key)) ?? {}
    await useRustConfig().set(key, { ...existing, emotionMotions: emotionBindings.value, emotionExpressions: expressionBindings.value })
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：toggleMotion fire-and-forget 调用，降级时吞掉避免未处理拒绝；降级状态由全局 banner 呈现
  }
}

// 表情绑定变更（下拉选择，空 = 不绑定）
const setExpressionBinding = (emo: string, expName: string) => {
  if (expName) expressionBindings.value[emo] = expName
  else delete expressionBindings.value[emo]
  saveEmotionBindings()
}

const toggleMotion = (emo: string, motionName: string) => {
  const list = emotionBindings.value[emo] || []
  if (list.includes(motionName)) emotionBindings.value[emo] = list.filter(m => m !== motionName)
  else emotionBindings.value[emo].push(motionName)
  saveEmotionBindings()
}

const fetchMotionsFromMain = async () => {
  isFetchingMotions.value = true
  const unlisten = await listen<{ motions?: Record<string, string[]>; aliases?: Record<string, string>; expressions?: string[] }>(EVENT.REPLY_CURRENT_MOTIONS, (event) => {
    localDisplayMotions.value = event.payload.motions ?? {}
    localDisplayAliases.value = event.payload.aliases ?? {}
    localExpressions.value = event.payload.expressions ?? []
    isFetchingMotions.value = false
    unlisten()
  })
  await emit(EVENT.REQUEST_CURRENT_MOTIONS)
  setTimeout(() => {
    if (isFetchingMotions.value) {
      isFetchingMotions.value = false
      unlisten()
    }
  }, 2000)
}

// toggleEmotionPrefix 一并暴露（2026-09-22）：非降级错误是**故意向上抛**的（绝不虚报保存成功），
// 但走 DOM click 时没人 await 这个 promise → 变成 unhandled rejection。测试需要显式
// `await expect(...).rejects` 接住它，故与 loadEmotionPrefix 一样对外暴露。
defineExpose({ loadEmotionBindings, fetchMotionsFromMain, loadEnhancedScheduler, loadEmotionPrefix, toggleEmotionPrefix })
</script>

<template>
  <div class="settings-page" :class="{ 'settings-hydrating': hydrating }">
    <SettingsPageHeader title="情绪动作联动" desc="设置 AI 在不同情绪下触发的 Live2D 动作。" />

    <!-- 增强调度开关：关闭时与历史行为一致（固定 30fps + 直接播放） -->
    <div class="enhanced-toggle-card" :class="{ enabled: enhancedScheduler }" @click="toggleEnhancedScheduler">
      <div class="toggle-info">
        <div class="toggle-title">Live2D 增强调度</div>
        <div class="toggle-desc">
          {{ enhancedScheduler ? '已开启：30fps 空闲 / 60fps 活动自适应 + 优先级动作调度 + 表情独立通道' : '已关闭：固定 30fps，动作直接播放（与默认行为一致）' }}
        </div>
        <div class="toggle-sub">触发源全部为本地事件（鼠标交互 / 点击 / 情绪联动），不要求 AI 输出额外参数</div>
      </div>
      <div class="toggle-switch toggle-track" :class="{ on: enhancedScheduler }"><div class="knob toggle-knob"></div></div>
    </div>

    <!-- 情绪输出协议开关（emotion.output_prefix）：开 = 注入前置情绪头指令；关 = 纯正文输出。
         复用 .enhanced-toggle-card 的卡片外观（体积/圆角/开关规格由 SettingsView 非 scoped 块统一提供，
         本页不重复写几何）。 -->
    <div class="enhanced-toggle-card emotion-prefix-card" :class="{ enabled: emotionPrefix }" @click="toggleEmotionPrefix">
      <div class="toggle-info">
        <div class="toggle-title">情绪前缀输出</div>
        <div class="toggle-desc">
          {{ emotionPrefix ? '已开启：AI 在每条回复最前一行输出情绪，正文保持纯文本' : '已关闭：不要求 AI 输出情绪，表情由语音情绪与本地绑定驱动' }}
        </div>
        <div class="toggle-sub">关闭时仍会剥离偶发的情绪标签（不会显示或念出来）；切换在下一回合生效</div>
      </div>
      <div class="toggle-switch toggle-track" :class="{ on: emotionPrefix }"><div class="knob toggle-knob"></div></div>
    </div>

    <div v-if="isFetchingMotions" class="loading-state">正在从主窗口拉取动作列表...</div>

    <div v-else-if="Object.keys(localDisplayMotions).length === 0" class="empty-state">
      当前模型暂无可用动作数据，请确认模型已正确加载。
    </div>

    <div v-else class="emotion-link-container">
      <div class="emotion-tabs">
        <button v-for="emo in ['happy', 'sad', 'angry', 'shy', 'normal']" :key="emo"
          :class="['emo-tab', { active: expandedEmotion === emo }]"
          @click="expandedEmotion = expandedEmotion === emo ? null : emo">
          {{ { happy: '😊 开心', sad: '😢 悲伤', angry: '😠 生气', shy: '🥰 害羞', normal: '😐 日常' }[emo] }}
          <span class="badge">{{ (emotionBindings[emo] || []).length }}</span>
        </button>
      </div>

      <Transition name="slide-fade">
        <div v-if="expandedEmotion">
          <!-- 表情独立通道绑定：情绪触发时并行设置表情（8 秒后自动回落，增强模式专用） -->
          <div v-if="enhancedScheduler && localExpressions.length > 0" class="expression-bind-row">
            <span class="exp-label">关联表情（与动作并行，可选）</span>
            <select class="exp-select" :value="expressionBindings[expandedEmotion] || ''"
              @change="setExpressionBinding(expandedEmotion!, ($event.target as HTMLSelectElement).value)">
              <option value="">不绑定表情</option>
              <option v-for="exp in localExpressions" :key="exp" :value="exp">{{ exp }}</option>
            </select>
          </div>

          <div class="motion-grid">
            <div v-for="(motionList, groupName) in localDisplayMotions" :key="groupName" class="motion-group">
              <h4 class="group-name">{{ groupName }}</h4>
              <div class="motion-items">
                <label v-for="(name, index) in motionList" :key="index"
                  :class="['motion-check-item', { checked: (emotionBindings[expandedEmotion] || []).includes(name) }]">
                  <input type="checkbox" :checked="(emotionBindings[expandedEmotion] || []).includes(name)"
                    @change="toggleMotion(expandedEmotion!, name)" />
                  <span>{{ localDisplayAliases[name] || name }}</span>
                </label>
              </div>
            </div>
          </div>
        </div>
      </Transition>
    </div>
  </div>
</template>

<style scoped>
.enhanced-toggle-card {
  display: flex; align-items: center; justify-content: space-between; gap: 16px;
  padding: 14px 16px; margin-bottom: 18px;
  background: var(--surface-1); border: 0.5px solid var(--border-default);
  border-radius: 14px; cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}
.enhanced-toggle-card:hover { background: var(--surface-2); }
.enhanced-toggle-card.enabled { border-color: var(--interactive-primary); }
.toggle-info { flex: 1; min-width: 0; }
.toggle-title { font-size: 13px; font-weight: 600; color: var(--text-primary); margin-bottom: 4px; }
.toggle-desc { font-size: 12px; color: var(--text-secondary); line-height: 1.5; }
.toggle-sub { font-size: 11px; color: var(--text-tertiary); margin-top: 4px; line-height: 1.5; }
/* ── 滑动开关外观由 SettingsView 非 scoped 块的 .toggle-track / .toggle-knob 统一提供
      （设置窗口内所有开关共用一套规格；本页是 div 结构，靠 .on 类判定状态） ── */

.expression-bind-row {
  display: flex; align-items: center; gap: 10px; margin-bottom: 12px;
  padding: 10px 12px; background: var(--surface-1);
  border: 0.5px solid var(--border-default); border-radius: 12px;
}
.exp-label { font-size: 12px; color: var(--text-secondary); }
.exp-select {
  padding: 5px 10px;
  /* 右侧让位给全局 select 基线的自绘箭头（yeli-tokens.css，2026-08-26） */
  padding-right: 26px;
  border-radius: 8px; font-size: 12px; font-family: inherit;
  border: 0.5px solid var(--border-default);
  /* background-color 非 background 简写：保住基线箭头 */
  background-color: var(--input-bg); color: var(--text-primary);
  min-width: 160px;
}
.emotion-tabs { display: flex; gap: 8px; flex-wrap: wrap; margin-bottom: 16px; }
.emo-tab {
  padding: 6px 12px; border-radius: 10px;
  border: 0.5px solid var(--border-default);
  background: var(--surface-1); color: var(--text-tertiary); cursor: pointer;
  font-size: 12px; display: flex; align-items: center; gap: 6px;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  font-family: inherit;
}
.emo-tab:hover { background: var(--surface-2); color: var(--text-secondary); }
.emo-tab.active {
  background: var(--settings-item-active-bg);
  border-color: var(--interactive-primary); color: var(--interactive-primary);
}
.emo-tab .badge {
  background: var(--interactive-hover); padding: 0 6px; border-radius: 8px;
  font-size: 10px; line-height: 18px;
}
.emo-tab.active .badge { background: var(--settings-accent-bg); }

.motion-grid { display: flex; flex-direction: column; gap: 12px; }
.motion-group {
  background: var(--surface-1); border: 0.5px solid var(--border-default);
  border-radius: 14px; padding: 12px;
}
.group-name { margin: 0 0 8px; font-size: 12px; color: var(--text-tertiary); }
.motion-items { display: flex; flex-wrap: wrap; gap: 6px; }
.motion-check-item {
  display: flex; align-items: center; gap: 4px;
  padding: 4px 10px; background: var(--input-bg);
  border: 0.5px solid var(--border-default);
  border-radius: 8px; font-size: 11px; cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  color: var(--text-tertiary); font-family: inherit;
}
.motion-check-item:hover { background: var(--interactive-hover); }
.motion-check-item.checked {
  background: var(--settings-item-active-bg);
  border-color: var(--interactive-primary); color: var(--interactive-primary);
}
.motion-check-item input { display: none; }
.empty-state, .loading-state { padding: 40px; text-align: center; color: var(--text-tertiary); font-size: 12px; }
</style>
