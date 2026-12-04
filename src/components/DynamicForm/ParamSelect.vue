<script setup lang="ts">
import type { ParamDef } from '@/core/ParameterRegistry'

defineProps<{ def: ParamDef; modelValue: string }>()
const emit = defineEmits<{ 'update:modelValue': [value: string] }>()
</script>

<template>
  <div class="input-field" :class="def.cssClass">
    <label>{{ def.label }}</label>
    <select
      :value="modelValue"
      @change="emit('update:modelValue', ($event.target as HTMLSelectElement).value)"
    >
      <option v-for="opt in def.options" :key="opt.value" :value="opt.value">
        {{ opt.label }}
      </option>
    </select>
  </div>
</template>
