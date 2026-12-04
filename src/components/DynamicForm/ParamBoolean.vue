<script setup lang="ts">
import type { ParamDef } from '@/core/ParameterRegistry'

defineProps<{ def: ParamDef; modelValue: boolean }>()
const emit = defineEmits<{ 'update:modelValue': [value: boolean] }>()
</script>

<template>
  <div class="param-toggle" :class="def.cssClass">
    <label class="switch">
      <input type="checkbox" :checked="modelValue"
        @change="emit('update:modelValue', ($event.target as HTMLInputElement).checked)" />
      <span class="slider"></span>
      <span class="toggle-label">{{ def.label }}</span>
    </label>
  </div>
</template>

<style scoped>
.param-toggle { margin-bottom: 12px; }
.switch { display: flex; align-items: center; gap: 10px; cursor: pointer; }
.toggle-label { font-size: 12px; color: var(--text-secondary); }
</style>
