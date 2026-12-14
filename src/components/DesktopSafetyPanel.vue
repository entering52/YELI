<script setup lang="ts">
import { computed, ref } from 'vue'
import type { DesktopSafetyStatus } from '@/api/goal'

// 纯展示：登记不等于执行；查询、订阅与取消状态均由 useAgentSpace 管理。
// 本地只有一份纯视图状态：说明气泡是否被点开钉住（hover / 键盘聚焦时 CSS 也会显示，见下方样式）。
const props = defineProps<{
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

/** 急停热键胶囊的语气：可用 = 绿 / 已确认不可用 = 红 / 还没查到 = 黄（未知不能报喜） */
const hotkeyTone = computed(() =>
  props.desktopSafetyCurrent ? (props.desktopSafetyCurrent.available ? 'ok' : 'bad') : 'unknown',
)

// 免责说明收进标题旁的提示图标：点击钉住 / 再点或 Esc 收起；焦点离开整个提示区也收起
const helpOpen = ref(false)
const helpWrap = ref<HTMLElement | null>(null)
function onHelpFocusOut(e: FocusEvent) {
  if (!helpWrap.value?.contains(e.relatedTarget as Node | null)) helpOpen.value = false
}
</script>

<template>
  <section class="desktop-safety" aria-labelledby="desktop-safety-title">
    <div class="desktop-safety-head">
      <h2 id="desktop-safety-title">电脑操作</h2>
      <span
        ref="helpWrap"
        class="desktop-safety-help"
        :class="{ open: helpOpen }"
        @keydown.esc="helpOpen = false"
        @focusout="onHelpFocusOut"
      >
        <button
          type="button"
          class="desktop-safety-info"
          aria-label="电脑操作说明"
          aria-describedby="desktop-safety-tip"
          :aria-expanded="helpOpen"
          @click="helpOpen = !helpOpen"
        >
          <svg viewBox="0 0 256 256" width="14" height="14" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round" stroke-linejoin="round">
            <circle cx="128" cy="128" r="96" />
            <line x1="128" y1="120" x2="128" y2="176" />
            <line x1="128" y1="84" x2="128.01" y2="84" />
          </svg>
        </button>
        <span id="desktop-safety-tip" class="desktop-safety-tip" role="tooltip">
          <span>默认已开启电脑操作，支持物理键鼠抢权与 Ctrl+Alt+F12 急停；此处仅展示状态。</span>
          <span>已登记的电脑操作计划，不等于正在操作；取消或急停均需等待安全检查点。</span>
        </span>
      </span>
      <span class="desktop-safety-switch">{{ desktopSafetyCurrent ? (desktopSafetyCurrent.enabled ? '已开启' : '已关闭') : '状态未知' }}</span>
      <button class="desktop-safety-button desktop-safety-refresh" :aria-busy="desktopSafetyLoading" @click="emit('refresh')">
        {{ desktopSafetyLoading ? '查询中 · 重新查询' : '刷新状态' }}
      </button>
    </div>
    <div aria-live="polite">
      <!-- 急停热键胶囊：整块面板里最需要一眼看到的信息，独占一行并按可用性着色 -->
      <p class="desktop-safety-hotkey" :class="[`tone-${hotkeyTone}`, { 'desktop-safety-warning': !desktopSafetyCurrent?.available }]">
        <kbd>Ctrl+Alt+F12</kbd>
        <span class="desktop-safety-hotkey-msg">
          <template v-if="desktopSafetyCurrent?.available">急停热键可用（已注册）</template>
          <template v-else-if="desktopSafetyCurrent">急停热键不可用，请勿依赖快捷键。{{ desktopSafetyCurrent.reason || '原因未知' }}</template>
          <template v-else>急停可用性未知，请勿依赖快捷键。{{ desktopSafetyLoading ? '正在核实…' : '' }}</template>
        </span>
      </p>
      <p v-if="desktopSafetyError" class="desktop-safety-warning" role="alert">{{ desktopSafetyError }}</p>
      <p v-if="desktopSafetyListenersPending" class="desktop-safety-warning">安全事件监听尚未就绪，状态可能不会自动更新，请手动刷新。</p>
      <p v-for="error in desktopSafetyListenerErrors" :key="error" class="desktop-safety-warning" role="alert">{{ error }}</p>
      <p v-if="desktopEmergencyReceived" class="desktop-safety-warning" role="status">已收到急停请求，等待执行器在安全检查点停止</p>
    </div>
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
  padding: 6px var(--spacing-md);
  border: 1px solid var(--border-default);
  border-radius: var(--radius-xl);
  background: var(--surface-0);
  font: var(--text-body-sm);
  line-height: 1.6;
}
.desktop-safety-head, .desktop-safety-target { display: flex; align-items: center; gap: var(--spacing-sm); flex-wrap: wrap; }
.desktop-safety-head h2 { margin: 0; font: var(--text-label-caps); font-size: 13px; font-weight: 600; }
.desktop-safety-switch {
  padding: 2px 8px; border-radius: var(--radius-full);
  background: var(--interactive-hover); color: var(--text-secondary); font-size: 11px;
}
.desktop-safety-head .desktop-safety-refresh { margin-left: auto; }
.desktop-safety p { margin: var(--spacing-xs) 0 0; overflow-wrap: anywhere; }
.desktop-safety-note { color: var(--text-secondary); }
.desktop-safety-warning { color: var(--status-danger); }

/* ── 提示图标 + 说明气泡：默认只露出一个 14px 的 ⓘ，hover / 键盘聚焦 / 点击钉住才展开 ── */
.desktop-safety-help { position: relative; display: inline-flex; }
.desktop-safety-info {
  display: inline-flex; align-items: center; justify-content: center;
  width: 20px; height: 20px; padding: 0;
  border: none; border-radius: var(--radius-full);
  background: transparent; color: var(--text-tertiary); cursor: pointer;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}
.desktop-safety-info:hover,
.desktop-safety-help.open .desktop-safety-info { background: var(--interactive-hover); color: var(--text-primary); }
.desktop-safety-info:active { transform: scale(var(--press-scale)); }
.desktop-safety-info:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 1px; }
.desktop-safety-tip {
  position: absolute; top: calc(100% + 6px); left: 0; z-index: var(--z-raised);
  display: flex; flex-direction: column; gap: var(--spacing-xs);
  width: max-content; max-width: 260px;
  padding: var(--spacing-sm);
  border: 1px solid var(--border-default); border-radius: var(--radius-md);
  background: var(--clr-surface-container-high); box-shadow: var(--shadow-md);
  color: var(--text-secondary); font-size: 11px; line-height: 1.55;
  /* 仅 opacity + transform；隐藏态不拦截指针（文字仍在 DOM，供 aria-describedby 引用） */
  opacity: 0; transform: translateY(-4px); pointer-events: none;
  transition: opacity var(--duration-fast) var(--ease-out), transform var(--duration-fast) var(--ease-out);
}
.desktop-safety-help:hover .desktop-safety-tip,
.desktop-safety-help:focus-within .desktop-safety-tip,
.desktop-safety-help.open .desktop-safety-tip { opacity: 1; transform: translateY(0); }

/* ── 急停热键胶囊：三态着色，kbd 加粗成键帽，是面板里视觉权重最高的一条 ── */
.desktop-safety-hotkey {
  --tone: var(--status-warning);
  display: flex; align-items: center; gap: var(--spacing-sm);
  padding: 6px 10px;
  border: 1px solid color-mix(in srgb, var(--tone) 45%, transparent);
  border-radius: var(--radius-lg);
  background: color-mix(in srgb, var(--tone) 12%, transparent);
  color: var(--text-primary); font-weight: 500;
}
.desktop-safety-hotkey.tone-ok { --tone: var(--status-success); }
.desktop-safety-hotkey.tone-bad { --tone: var(--status-danger); }
.desktop-safety-hotkey kbd {
  flex-shrink: 0; padding: 2px 8px;
  border: 1px solid color-mix(in srgb, var(--tone) 55%, transparent); border-radius: var(--radius-sm);
  background: var(--surface-0); color: var(--text-primary);
  font-family: var(--font-mono); font-size: 12px; font-weight: 700; letter-spacing: 0.02em;
}
.desktop-safety-hotkey-msg { min-width: 0; }
/* 胶囊自带语义底色，文字不再套危险红（红字落在淡红底上对比不够；颜色由描边与键帽边承担） */
.desktop-safety-hotkey.desktop-safety-warning { color: var(--text-primary); }

.desktop-safety-targets { list-style: none; padding: 0; margin: var(--spacing-xs) 0 0; }
.desktop-safety-target { padding: var(--spacing-xs) 0; border-top: 1px solid var(--border-subtle); }
.desktop-safety-target > span { flex: 1; min-width: 0; overflow-wrap: anywhere; }
.desktop-safety-button {
  min-height: 28px;
  padding: var(--spacing-xs) var(--spacing-sm);
  border: 1px solid var(--border-default);
  border-radius: var(--radius-sm);
  background: var(--interactive-hover);
  color: var(--text-primary);
  font: var(--text-label-caps);
  font-size: 11px;
  cursor: pointer;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}
.desktop-safety-button.danger { color: var(--status-danger); }
.desktop-safety-button:hover:not(:disabled) { background: var(--interactive-secondary); }
.desktop-safety-button:active:not(:disabled) { background: var(--interactive-pressed); transform: scale(var(--press-scale)); }
.desktop-safety-button:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }
.desktop-safety-button:disabled { opacity: 0.6; cursor: not-allowed; }
</style>
