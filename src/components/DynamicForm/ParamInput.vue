<script setup lang="ts">
import type { ParamDef } from '@/core/ParameterRegistry'

defineProps<{ def: ParamDef; modelValue: string }>()
const emit = defineEmits<{ 'update:modelValue': [value: string] }>()
</script>

<template>
  <div class="input-field" :class="def.cssClass">
    <label>{{ def.label }}</label>
    <input
      type="text"
      :value="modelValue"
      :placeholder="def.description || ''"
      @input="emit('update:modelValue', ($event.target as HTMLInputElement).value)"
    />
    <p v-if="def.description" class="field-desc">{{ def.description }}</p>
  </div>
</template>

<style scoped>
.field-desc { font-size: 10px; color: var(--text-tertiary); margin: 4px 0 0; }
</style>
