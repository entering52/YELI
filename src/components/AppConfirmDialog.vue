<script setup lang="ts">
// src/components/AppConfirmDialog.vue
// 应用内确认/通知对话框渲染器（useConfirm 的视图端）
// 挂载一次即可（Teleport 到 body）；ESC/遮罩点击=取消，Enter=激活当前焦点按钮
import { watch, ref, onMounted, onUnmounted, nextTick } from 'vue'
import { useConfirm } from '@/composables/useConfirm'

const { active, settle, registerRenderer } = useConfirm()
// 批 262 刀二：向 useConfirm 登记「本窗口有渲染端」。没登记的话 request() 会因
// 「无渲染端」立刻按未获授权结算 —— 这条计数就是「弹窗有人接」的唯一凭据。
let unregisterRenderer: (() => void) | null = null
const confirmBtnRef = ref<HTMLButtonElement | null>(null)
const cancelBtnRef = ref<HTMLButtonElement | null>(null)

// 弹窗打开后决定默认焦点：
// - 危险确认（kind='confirm' 且 danger）⇒ 聚焦「取消」：默认焦点必须落在**不执行动作**的一侧，
//   否则误按一次 Enter 就执行了不可逆操作（批 261 P0，全应用 15+ 处 danger 调用受影响）；
// - 其余情形 ⇒ 聚焦确认按钮（普通确认仍是「回车即确认」，焦点环可见）。
watch(() => active.value, async (v) => {
  if (!v) return
  await nextTick()
  if (v.kind === 'confirm' && v.options.danger === true) {
    cancelBtnRef.value?.focus()
  } else {
    confirmBtnRef.value?.focus()
  }
})

// ⚠️ Enter 刻意**不在**这里拦截：交还给焦点按钮的原生激活语义
// （焦点在「取消」⇒ Enter 取消；焦点在「确认」⇒ Enter 确认；alert 单按钮照常）。
// 历史缺陷：这里曾无条件 `settle(true)` + `preventDefault()`，连焦点按钮的默认激活都被掐掉，
// 导致「把焦点挪到取消」也救不了——按 Enter 一律确认（批 261 修）。
function onKeydown(e: KeyboardEvent) {
  if (!active.value) return
  if (e.key === 'Escape') {
    e.preventDefault()
    settle(false)
  }
}

onMounted(() => {
  unregisterRenderer = registerRenderer()
  window.addEventListener('keydown', onKeydown, true)
})
onUnmounted(() => {
  unregisterRenderer?.()
  unregisterRenderer = null
  window.removeEventListener('keydown', onKeydown, true)
})
</script>

<template>
  <Teleport to="body">
    <Transition name="confirm-fade">
      <div
        v-if="active"
        class="confirm-overlay"
        @mousedown.self="active.kind === 'confirm' && settle(false)"
      >
        <div class="confirm-card" role="alertdialog" :aria-label="active.options.title ?? '确认'">
          <div v-if="active.options.title" class="confirm-title">{{ active.options.title }}</div>
          <div class="confirm-message">{{ active.options.message }}</div>
          <div class="confirm-actions">
            <button
              v-if="active.kind === 'confirm'"
              ref="cancelBtnRef"
              class="confirm-btn cancel"
              @click="settle(false)"
            >{{ active.options.cancelText ?? '取消' }}</button>
            <button
              ref="confirmBtnRef"
              class="confirm-btn ok"
              :class="{ danger: active.options.danger }"
              @click="settle(true)"
            >{{ active.options.confirmText ?? (active.kind === 'alert' ? '知道了' : '确定') }}</button>
          </div>
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.confirm-overlay {
  position: fixed;
  inset: 0;
  z-index: var(--z-dialog);
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--overlay-bg);
  backdrop-filter: blur(4px);
  -webkit-backdrop-filter: blur(4px);
}

.confirm-card {
  width: min(360px, calc(100vw - 48px));
  padding: 20px 22px 18px;
  border-radius: var(--radius-lg);
  background: var(--clr-surface-container-low);
  border: 0.5px solid var(--border-default);
  box-shadow: var(--shadow-xl), var(--panel-shadow-in);
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.confirm-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
  line-height: 1.4;
}

.confirm-message {
  font-size: 13px;
  line-height: 1.65;
  color: var(--text-secondary);
  white-space: pre-wrap;
  word-break: break-word;
  user-select: text;
}

.confirm-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 6px;
}

.confirm-btn {
  min-width: 76px;
  padding: 7px 16px;
  border-radius: var(--radius-md);
  font-size: 12.5px;
  font-family: inherit;
  font-weight: 500;
  cursor: pointer;
  transition: all 0.2s cubic-bezier(0.4, 0, 0.2, 1);
}

.confirm-btn.cancel {
  background: transparent;
  border: 0.5px solid var(--border-default);
  color: var(--text-secondary);
}
.confirm-btn.cancel:hover {
  background: var(--interactive-hover);
  color: var(--text-primary);
}

.confirm-btn.ok {
  background: var(--interactive-secondary);
  border: 0.5px solid var(--border-strong);
  color: var(--text-primary);
}
.confirm-btn.ok:hover {
  background: var(--interactive-pressed);
}

/* 危险操作：确认按钮红色系 */
.confirm-btn.ok.danger {
  background: var(--clr-error);
  border-color: transparent;
  color: var(--clr-on-error);
}
.confirm-btn.ok.danger:hover {
  filter: brightness(1.08);
}

.confirm-btn:focus-visible {
  outline: 2px solid var(--border-focus);
  outline-offset: 2px;
}

/* 进出场：遮罩淡入 + 卡片缩放弹出 */
.confirm-fade-enter-active,
.confirm-fade-leave-active {
  transition: opacity 0.18s ease;
}
.confirm-fade-enter-active .confirm-card,
.confirm-fade-leave-active .confirm-card {
  transition: transform 0.18s var(--ease-spring);
}
.confirm-fade-enter-from,
.confirm-fade-leave-to {
  opacity: 0;
}
.confirm-fade-enter-from .confirm-card,
.confirm-fade-leave-to .confirm-card {
  transform: scale(0.94);
}
</style>
