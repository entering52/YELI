<script setup lang="ts">
import type { ParamDef } from '@/core/ParameterRegistry'
import { vRangeFill } from '@/directives/rangeFill'

defineProps<{ def: ParamDef; modelValue: number }>()
const emit = defineEmits<{ 'update:modelValue': [value: number] }>()
</script>

<template>
  <div class="param-slider" :class="def.cssClass">
    <div class="flex-label">
      <label>{{ def.label }}</label>
      <span class="val-badge">{{ modelValue }}{{ def.unit ?? '' }}</span>
    </div>
    <input
      type="range" class="theme-slider" v-range-fill
      :value="modelValue"
      :min="def.min ?? 0" :max="def.max ?? 100" :step="def.step ?? 1"
      @input="emit('update:modelValue', Number(($event.target as HTMLInputElement).value))"
    />
    <div class="range-marks">
      <span>{{ def.min ?? 0 }}</span>
      <span>{{ def.max ?? 100 }}</span>
    </div>
  </div>
</template>

<style scoped>
.param-slider { margin-bottom: 12px; }
.flex-label { display: flex; justify-content: space-between; align-items: center; margin-bottom: 8px; }
.flex-label label { font-size: 12px; color: var(--text-secondary); }
.val-badge {
  font-size: 10px; font-weight: 600; padding: 2px 6px;
  border-radius: 6px; background: var(--interactive-focus); color: var(--interactive-primary);
}
.range-marks { display: flex; justify-content: space-between; font-size: 10px; color: var(--text-tertiary); margin-top: 4px; }
</style>
