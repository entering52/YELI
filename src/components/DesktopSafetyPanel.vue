<script setup lang="ts">
import type { DesktopSafetyStatus } from '@/api/goal'

// 纯展示：登记不等于执行；查询、订阅与取消状态均由 useAgentSpace 管理。
defineProps<{
  desktopSafety: DesktopSafetyStatus | null
  desktopSafetyCurrent: DesktopSafetyStatus | null
  desktopSafetyLoading: boolean
  desktopSafetyError: string | null
  desktopSafetyListenerErrors: readonly string[]
  desktopSafetyListenersPending: number
  desktopEmergencyReceived: boolean
  cancellingGoalIds: ReadonlySet<string>
}>()
const emit = defineEmits<{
  refresh: []
  cancel: [goalId: string]
}>()
</script>

<template>
  <section class="desktop-safety" aria-labelledby="desktop-safety-title">
    <div class="desktop-safety-head">
      <h2 id="desktop-safety-title">电脑操作</h2>
      <span class="desktop-safety-switch">{{ desktopSafetyCurrent ? (desktopSafetyCurrent.enabled ? '已开启' : '已关闭') : '状态未知' }}</span>
      <button class="desktop-safety-button" :aria-busy="desktopSafetyLoading" @click="emit('refresh')">
        {{ desktopSafetyLoading ? '查询中 · 重新查询' : '刷新状态' }}
      </button>
    </div>
    <p class="desktop-safety-note">默认关闭；此处仅展示状态，不提供开启或白名单编辑。</p>
    <div aria-live="polite">
      <p class="desktop-safety-hotkey" :class="{ 'desktop-safety-warning': !desktopSafetyCurrent?.available }">
        <kbd>Ctrl+Alt+F12</kbd> ·
        <template v-if="desktopSafetyCurrent?.available">急停热键可用（已注册）</template>
        <template v-else-if="desktopSafetyCurrent">急停热键不可用，请勿依赖快捷键。{{ desktopSafetyCurrent.reason || '原因未知' }}</template>
        <template v-else>急停可用性未知，请勿依赖快捷键。{{ desktopSafetyLoading ? '正在核实…' : '' }}</template>
      </p>
      <p v-if="desktopSafetyError" class="desktop-safety-warning" role="alert">{{ desktopSafetyError }}</p>
      <p v-if="desktopSafetyListenersPending" class="desktop-safety-warning">安全事件监听尚未就绪，状态可能不会自动更新，请手动刷新。</p>
      <p v-for="error in desktopSafetyListenerErrors" :key="error" class="desktop-safety-warning" role="alert">{{ error }}</p>
      <p v-if="desktopEmergencyReceived" class="desktop-safety-warning" role="status">已收到急停请求，等待执行器在安全检查点停止</p>
    </div>
    <p class="desktop-safety-note">已登记的电脑操作计划，不等于正在操作；取消或急停均需等待安全检查点。</p>
    <p v-if="desktopSafety && !desktopSafetyCurrent" class="desktop-safety-note">以下为上次查询的登记记录，可能已变化。</p>
    <ul v-if="desktopSafety?.targets.length" class="desktop-safety-targets">
      <li v-for="target in desktopSafety.targets" :key="target.goalId" class="desktop-safety-target">
        <span>{{ target.app?.trim() || '按窗口匹配' }}</span>
        <button
          class="desktop-safety-button danger"
          :disabled="cancellingGoalIds.has(target.goalId)"
          :aria-busy="cancellingGoalIds.has(target.goalId)"
          :aria-label="`取消此桌面目标：${target.app?.trim() || '按窗口匹配'}`"
          @click="emit('cancel', target.goalId)"
        >{{ cancellingGoalIds.has(target.goalId) ? '取消请求中…' : '取消此桌面目标' }}</button>
      </li>
    </ul>
    <p v-else class="desktop-safety-note">{{ desktopSafetyCurrent ? '无登记任务' : '登记任务状态尚未确认' }}</p>
  </section>
</template>

<style scoped>
/* 中性表面与语义警告，不以登记数量暗示执行状态。 */
.desktop-safety {
  flex-shrink: 0;
  padding: var(--spacing-sm);
  border: 1px solid var(--border-default);
  border-radius: var(--radius-lg);
  background: var(--surface-0);
  font: var(--text-body-sm);
}
.desktop-safety-head, .desktop-safety-target { display: flex; align-items: center; gap: var(--spacing-sm); flex-wrap: wrap; }
.desktop-safety-head h2 { margin: 0; font: var(--text-label-caps); }
.desktop-safety-switch { color: var(--text-secondary); }
.desktop-safety-head .desktop-safety-button { margin-left: auto; }
.desktop-safety p { margin: var(--spacing-sm) 0 0; overflow-wrap: anywhere; }
.desktop-safety-note { color: var(--text-secondary); }
.desktop-safety-hotkey { color: var(--text-primary); }
.desktop-safety-hotkey kbd { font-family: var(--font-mono); }
.desktop-safety-warning { color: var(--status-danger); }
.desktop-safety-targets { list-style: none; padding: 0; margin: var(--spacing-sm) 0 0; }
.desktop-safety-target { padding: var(--spacing-sm) 0; border-top: 1px solid var(--border-subtle); }
.desktop-safety-target > span { flex: 1; min-width: 0; overflow-wrap: anywhere; }
.desktop-safety-button {
  padding: var(--spacing-xs) var(--spacing-sm);
  border: 1px solid var(--border-default);
  border-radius: var(--radius-sm);
  background: var(--interactive-hover);
  color: var(--text-primary);
  font: var(--text-label-caps);
  cursor: pointer;
}
.desktop-safety-button.danger { color: var(--status-danger); }
.desktop-safety-button:hover:not(:disabled) { background: var(--interactive-secondary); }
.desktop-safety-button:active:not(:disabled) { background: var(--interactive-pressed); }
.desktop-safety-button:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }
.desktop-safety-button:disabled { opacity: 0.6; cursor: not-allowed; }
</style>
