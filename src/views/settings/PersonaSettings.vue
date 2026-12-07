<script setup lang="ts">
import { ref } from 'vue'
import { useRustConfig } from '@/composables/useRustConfig'
import { isConfigDegradedError } from '@/api/rpc'
// 打包内置默认人设（单一真相源：本页初值 + useChatConfig 首次启动 seed 同源）
import { DEFAULT_PERSONA_PROMPT, resolvePersonaPrompt } from '@/core/persona/default'
import type { PersonaConfig } from '@/types/config'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'
import { useSuccessFlash } from '@/composables/useSuccessFlash'
import { vRangeFill } from '@/directives/rangeFill'

const emit = defineEmits<{
  saved: []
}>()

// 创造力温度默认留空（null = 不下发 temperature，由引擎默认值决定）
const personaConfig = ref<{ temperature: number | null; prompt: string }>({ temperature: null, prompt: DEFAULT_PERSONA_PROMPT })
// 保存成功的短暂确认反馈（~1.5s），只在真正保存成功时触发
const { flash, isFlashing } = useSuccessFlash()
/** 未设置时滑块停在中位仅作视觉锚点，不写值；拖动即成为真实值 */
const TEMP_UNSET_KNOB = 1

function setTemperature(e: Event) {
  const v = Number((e.target as HTMLInputElement).value)
  personaConfig.value.temperature = Number.isFinite(v) ? v : null
}

// ── 持久化 ──
const loadPersona = async () => {
  const saved = (await useRustConfig().get<PersonaConfig>('persona')) ?? null
  if (saved) {
    personaConfig.value = {
      // 非 number（null/缺省/脏值）一律视为未设置
      temperature: typeof saved.temperature === 'number' ? saved.temperature : null,
      prompt: resolvePersonaPrompt(saved.prompt),
    }
  }
}

const savePersona = async () => {
  try {
    await useRustConfig().set('persona', personaConfig.value)
    flash('save')
    emit('saved')
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：降级状态由全局 banner 呈现；这里不 flash、不 emit，绝不虚报保存成功
  }
}

defineExpose({ loadPersona })

const UI_SAVE = '<svg viewBox="0 0 256 256"><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M152,208V160a8,8,0,0,0-8-8H112a8,8,0,0,0-8,8v48Zm56-160V192a16,16,0,0,1-16,16H64a16,16,0,0,1-16-16V64A16,16,0,0,1,64,48H176l32,32Z"></path></svg>'
</script>

<template>
  <div class="settings-page">
    <SettingsPageHeader title="人格设定" desc="定制你的 AI 伙伴的人格特质、说话风格与核心记忆。">
      <template #actions>
        <button class="primary-btn flex-center-btn" :class="{ 'is-confirmed': isFlashing('save') }" @click="savePersona">
          <span class="btn-icon" v-html="UI_SAVE"></span> {{ isFlashing('save') ? '已保存' : '保存' }}
        </button>
      </template>
    </SettingsPageHeader>

    <div class="persona-container">




      <!-- 创造力温度 -->
      <div class="persona-section">
        <div class="input-field">
          <div class="flex-label">
            <label>创造力温度 (Temperature)</label>
            <span class="val-badge" :class="{ 'val-badge-empty': personaConfig.temperature === null }">
              {{ personaConfig.temperature ?? '未设置' }}
            </span>
          </div>
          <!-- 未设置（temperature === null）：.is-unset 把填充段和拇指都置灰弱化——拇指停在中位只是视觉锚点，
               不能让轨道在半程高亮填满（那会误导成「已经选了中间值」）。拖动后 class 摘掉，填充色平滑过渡到强调色 -->
          <input
            type="range"
            class="theme-slider"
            :class="{ 'is-unset': personaConfig.temperature === null }"
            v-range-fill
            :value="personaConfig.temperature ?? TEMP_UNSET_KNOB"
            @input="setTemperature"
            min="0" max="2" step="0.1"
          />
          <div class="range-marks">
            <span>绝对严谨</span>
            <span
              v-if="personaConfig.temperature !== null"
              class="range-clear"
              @click="personaConfig.temperature = null"
            >清除（不指定）</span>
            <span>发散跳跃</span>
          </div>
          <p v-if="personaConfig.temperature === null" class="range-hint">
            留空 · 不下发 temperature，由引擎自身默认值决定
          </p>
        </div>
      </div>

      <!-- 人设定制 -->
      <div class="persona-section">
        <h3 class="persona-section-title">人设定制</h3>
        <div class="input-field flex-grow">
          <textarea v-model="personaConfig.prompt" placeholder="在此输入自定义人设提示词，例如：'你是一个热爱科幻电影的极客少女，说话时喜欢引用电影台词'..." class="large-textarea"></textarea>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* ── 创造力温度：留空（未指定）态 ── */
/* scoped 选择器带 data-v 属性，特异性高于 SettingsView 的全局 .val-badge，可安全覆盖 */
.val-badge-empty {
  color: var(--text-tertiary);
  background: var(--surface-1);
}

.range-clear {
  cursor: pointer;
  color: var(--text-tertiary);
  transition: color 0.2s ease;
}

.range-clear:hover {
  color: var(--interactive-primary);
}

.range-hint {
  margin: 6px 0 0;
  font-size: 10px;          /* T4 */
  color: var(--text-tertiary);
}

/* ── Section ── */
.persona-section { margin-bottom: 16px; }
.persona-section-title {
  font-size: 11px;
  font-weight: 600;
  color: var(--text-tertiary);
  margin: 0 0 10px;
  text-transform: uppercase;
  letter-spacing: 0.05em;
}
</style>
