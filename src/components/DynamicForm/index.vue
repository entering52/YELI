<script setup lang="ts">
import { computed } from 'vue'
import type { Component } from 'vue'
import type { ParamDef } from '@/core/ParameterRegistry'
import ParamInput from './ParamInput.vue'
import ParamSlider from './ParamSlider.vue'
import ParamSelect from './ParamSelect.vue'
import ParamBoolean from './ParamBoolean.vue'
import ParamAddPanel from './ParamAddPanel.vue'

const props = defineProps<{
  defs: ParamDef[]
  data: Record<string, unknown>
}>()

const emit = defineEmits<{
  update: [key: string, value: unknown]
  remove: [key: string]
}>()

const visibleDefs = computed(() => {
  return props.defs.filter(def => {
    if (def.always) return true
    if (def.dependsOn) return def.dependsOn(props.data)
    return props.data[def.key] !== undefined
  })
})

const missingDefs = computed(() => {
  const skipKeys = new Set(['id', 'name', 'engineType'])
  return props.defs.filter(def => {
    if (skipKeys.has(def.key)) return false
    if (def.always) return false
    if (props.data[def.key] !== undefined) return false
    if (def.dependsOn && !def.dependsOn(props.data)) return false
    return true
  })
})

const canRemove = (def: ParamDef) => !def.always && !def.dependsOn

const widgetComponent = (type: string) => {
  const map: Record<string, Component> = {
    text: ParamInput, range: ParamSlider, select: ParamSelect, boolean: ParamBoolean,
  }
  return map[type]
}

const handleAdd = (key: string) => {
  const def = props.defs.find(d => d.key === key)
  emit('update', key, def?.defaultValue ?? '')
}
</script>

<template>
  <div class="dynamic-form">
    <div v-for="def in visibleDefs" :key="def.key" class="param-row" :class="def.cssClass">
      <component
        :is="widgetComponent(def.type)"
        :def="def"
        :modelValue="data[def.key] ?? def.defaultValue ?? ''"
        @update:modelValue="emit('update', def.key, $event)"
      />
      <button v-if="canRemove(def)" class="remove-btn" title="移除参数"
        @click="emit('remove', def.key)">✕</button>
    </div>
    <ParamAddPanel :missingDefs="missingDefs" @add="handleAdd" />
  </div>
</template>

<style scoped>
.dynamic-form { display: flex; flex-direction: column; gap: 4px; }
.param-row { display: flex; align-items: flex-start; gap: 8px; }
.param-row > :first-child { flex: 1; }
.remove-btn {
  background: none; border: none; cursor: pointer;
  color: var(--text-tertiary); font-size: 12px; padding: 6px 4px; margin-top: 18px;
  opacity: 0; transition: opacity 0.15s;
}
.param-row:hover .remove-btn { opacity: 1; }
.remove-btn:hover { color: var(--status-danger); }
</style>
