<script setup lang="ts">
import { ref } from 'vue'
import type { ParamDef } from '@/core/ParameterRegistry'

defineProps<{ missingDefs: ParamDef[] }>()
const emit = defineEmits<{ add: [key: string] }>()

const isOpen = ref(false)

const handleAdd = (key: string) => {
  emit('add', key)
  isOpen.value = false
}
</script>

<template>
  <div v-if="missingDefs.length" class="add-panel">
    <button class="add-panel-trigger" @click="isOpen = !isOpen">
      {{ isOpen ? '收起' : `+ 添加参数 (${missingDefs.length})` }}
    </button>
    <div v-if="isOpen" class="add-panel-dropdown">
      <div v-for="def in missingDefs" :key="def.key" class="add-item" @click="handleAdd(def.key)">
        <span class="add-item-label">{{ def.label }}</span>
        <span v-if="def.description" class="add-item-desc">{{ def.description }}</span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.add-panel { margin-top: 8px; }
.add-panel-trigger {
  background: transparent; border: 0.5px dashed var(--border-default);
  border-radius: 8px; padding: 6px 12px; color: var(--text-tertiary);
  font-size: 11px; cursor: pointer; width: 100%; font-family: inherit;
}
.add-panel-trigger:hover { border-color: var(--interactive-primary); color: var(--interactive-primary); }
.add-panel-dropdown {
  margin-top: 6px; border: 0.5px solid var(--border-default);
  border-radius: 8px; overflow: hidden; background: var(--surface-1);
}
.add-item {
  padding: 8px 12px; cursor: pointer; font-size: 12px;
  border-bottom: 0.5px solid var(--border-subtle); transition: background 0.15s;
}
.add-item:last-child { border-bottom: none; }
.add-item:hover { background: var(--interactive-hover); }
.add-item-label { display: block; color: var(--text-primary); }
.add-item-desc { display: block; font-size: 10px; color: var(--text-tertiary); margin-top: 2px; }
</style>
