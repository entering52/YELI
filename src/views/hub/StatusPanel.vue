<script setup lang="ts">
import { ref, computed, watch, onMounted, onBeforeUnmount } from 'vue'

const props = defineProps<{
  companionDays: number
  mood: string
  memoryCount: number
  model: { defScale: number; defX: number; defY: number } | null
  isDeskPetActive: boolean
  isMouseTrackingEnabled: boolean
  affectionScore: number
  affectionTier: string
}>()

const emit = defineEmits<{
  showInput: []
  toggleDeskPet: []
  toggleMouseTracking: []
  scaleChange: [value: number]
  posChange: [axis: 'x' | 'y', value: number]
}>()

const tierMap: Record<string, number> = {
  stranger: 1,
  acquaintance: 2,
  companion: 3,
  bonded: 4,
}
const intimacyLevel = computed(() => tierMap[props.affectionTier] ?? 1)
const intimacyProgress = computed(() => props.affectionScore)

// 二级菜单状态
const showMenu = ref(false)
const showTuning = ref(false)
const rootEl = ref<HTMLElement | null>(null)

const menuOpen = computed(() => showMenu.value || showTuning.value)

const closeAll = () => {
  showMenu.value = false
  showTuning.value = false
}

// 点击面板外部时收起（capture 阶段，先于其他点击处理）
const onPointerDown = (e: PointerEvent) => {
  if (!menuOpen.value) return
  if (rootEl.value && !rootEl.value.contains(e.target as Node)) closeAll()
}

// ESC 收起
const onKeydown = (e: KeyboardEvent) => {
  if (e.key === 'Escape' && menuOpen.value) closeAll()
}

// 窗口失焦时收起
const onBlur = () => closeAll()

onMounted(() => {
  document.addEventListener('pointerdown', onPointerDown, true)
  document.addEventListener('keydown', onKeydown, true)
  window.addEventListener('blur', onBlur)
})

onBeforeUnmount(() => {
  document.removeEventListener('pointerdown', onPointerDown, true)
  document.removeEventListener('keydown', onKeydown, true)
  window.removeEventListener('blur', onBlur)
})

const toggleMenu = () => {
  // 任一层展开时点击按钮 = 全部收起（单一开关语义）
  if (menuOpen.value) {
    closeAll()
  } else {
    showMenu.value = true
  }
}

const activateInput = () => {
  closeAll()
  emit('showInput')
}

const activateTuning = () => {
  // 无模型时不可调节：不进入 tuning 状态（否则面板因 v-if 不渲染，
  // 却留下"幽灵展开态"——按钮高亮、点工具变成收起，看似卡死）
  if (!props.model) return
  // 菜单项仅在菜单展开时可见，直接切换到调节面板
  showMenu.value = false
  showTuning.value = true
}

// 调节面板展开期间模型被卸载 → 收起，防止幽灵状态复现
watch(() => props.model, (m) => {
  if (!m && showTuning.value) closeAll()
})

const toggleDeskPet = () => {
  emit('toggleDeskPet')
}

const handleToggleMouseTracking = () => {
  emit('toggleMouseTracking')
}

const onScaleInput = (e: Event) => {
  emit('scaleChange', parseFloat((e.target as HTMLInputElement).value))
}

const onPosXInput = (e: Event) => {
  emit('posChange', 'x', parseFloat((e.target as HTMLInputElement).value))
}

const onPosYInput = (e: Event) => {
  emit('posChange', 'y', parseFloat((e.target as HTMLInputElement).value))
}
</script>

<template>
  <div ref="rootEl" class="left-panel">
    <!-- 状况区域 -->
    <div class="stats-area">
      <div class="stat-row">
        <span class="stat-label">已陪伴</span>
        <span class="stat-value">{{ companionDays }} 日</span>
      </div>

      <div class="stat-row">
        <span class="stat-label">心情</span>
        <span class="stat-value">{{ mood || '—' }}</span>
      </div>

      <div class="stat-row">
        <span class="stat-label">记忆</span>
        <span class="stat-value">{{ memoryCount }} 条</span>
      </div>
    </div>

    <!-- 亲密度 -->
    <div class="intimacy-section">
      <div class="intimacy-header">
        <span class="intimacy-label">亲密度</span>
        <span class="intimacy-level">Lv.{{ intimacyLevel }}</span>
      </div>
      <div class="progress-track">
        <div class="progress-fill" :style="{ width: intimacyProgress + '%' }"></div>
      </div>
    </div>

    <!-- 桌宠开关 -->
    <div class="deskpet-section">
      <button class="deskpet-row" @click="toggleDeskPet">
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="13" height="13">
          <path d="M18.92,6.01C18.72,5.42,18.16,5,17.5,5H15V3H9v2H6.5C5.84,5,5.29,5.42,5.08,6.01L3,12v8c0,0.55,0.45,1,1,1h1c0.55,0,1-0.45,1-1v-1h12v1c0,0.55,0.45,1,1,1h1c0.55,0,1-0.45,1-1v-8L18.92,6.01z M6.5,17C5.67,17,5,16.33,5,15.5S5.67,14,6.5,14S8,14.67,8,15.5S7.33,17,6.5,17z M17.5,17C16.67,17,16,16.33,16,15.5s0.67-1.5,1.5-1.5s1.5,0.67,1.5,1.5S18.33,17,17.5,17z M6,11l1.5-4.5h9L18,11H6z" fill="currentColor"/>
        </svg>
        <span class="deskpet-label">桌宠</span>
        <span class="theme-toggle-track">
          <span class="theme-toggle-thumb" :class="{ on: isDeskPetActive }"></span>
        </span>
      </button>
    </div>

    <!-- 工具按钮 + 二级菜单 -->
    <div class="tools-section">
      <button class="tools-btn" :class="{ active: menuOpen }" @click="toggleMenu">
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="14" height="14">
          <path d="M3,17V19H9V17H3ZM3,5V7H13V5H3ZM7,11V13H21V11H7ZM3,11V13H5V11H3ZM15,5V7H21V5H15Z" fill="currentColor"/>
        </svg>
        <span class="tools-label">工具</span>
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="10" height="10" class="chevron" :class="{ open: menuOpen }">
          <path d="M7,10L12,15L17,10Z" fill="currentColor"/>
        </svg>
      </button>

      <!-- 二级菜单 -->
      <Transition name="menu-fade">
        <div v-if="showMenu" class="sub-menu">
          <button class="menu-item" @click="activateInput">
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="14" height="14">
              <path d="M20,2H4C2.9,2,2,2.9,2,4V22L6,18H20C21.1,18,22,17.1,22,16V4C22,2.9,21.1,2,20,2ZM20,16H5.17L4,17.17V4H20V16ZM7,9H17V11H7V9ZM7,5H17V7H7V5Z" fill="currentColor"/>
            </svg>
            <span>对话</span>
          </button>
          <button class="menu-item" :disabled="!model" :title="model ? '' : '模型未加载'" @click="activateTuning">
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="14" height="14">
              <path d="M12,2C6.48,2,2,6.48,2,12C2,17.52,6.48,22,12,22C17.52,22,22,17.52,22,12C22,6.48,17.52,2,12,2ZM12,20C7.59,20,4,16.41,4,12C4,7.59,7.59,4,12,4C16.41,4,20,7.59,20,12C20,16.41,16.41,20,12,20ZM11,7H13V11H17V13H13V17H11V13H7V11H11V7Z" fill="currentColor"/>
            </svg>
            <span>调节模型</span>
          </button>
          <button class="menu-item" @click="handleToggleMouseTracking">
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="14" height="14">
              <path d="M12,9A3,3 0 0,0 9,12A3,3 0 0,0 12,15A3,3 0 0,0 15,12A3,3 0 0,0 12,9M12,17A5,5 0 0,1 7,12A5,5 0 0,1 12,7A5,5 0 0,1 17,12A5,5 0 0,1 12,17M12,4.5C7,4.5 2.73,7.61 1,12C2.73,16.39 7,19.5 12,19.5C17,19.5 21.27,16.39 23,12C21.27,7.61 17,4.5 12,4.5Z" fill="currentColor"/>
            </svg>
            <span>鼠标追踪</span>
            <span class="menu-toggle-track">
              <span class="menu-toggle-thumb" :class="{ on: isMouseTrackingEnabled }"></span>
            </span>
          </button>
        </div>
      </Transition>

      <!-- 模型调节滑块（内嵌） -->
      <Transition name="tuning-slide">
        <div v-if="showTuning && model" class="tuning-panel">
          <div class="tuning-row">
            <label class="tuning-label">缩放</label>
            <input type="range" :value="model.defScale" min="0.01" max="0.5" step="0.005" @input="onScaleInput" class="tuning-slider" />
            <span class="tuning-val">{{ model.defScale.toFixed(3) }}</span>
          </div>
          <div class="tuning-row">
            <label class="tuning-label">水平 X</label>
            <input type="range" :value="model.defX" min="-500" max="500" step="5" @input="onPosXInput" class="tuning-slider" />
            <span class="tuning-val">{{ model.defX }}</span>
          </div>
          <div class="tuning-row">
            <label class="tuning-label">垂直 Y</label>
            <input type="range" :value="model.defY" min="-500" max="500" step="5" @input="onPosYInput" class="tuning-slider" />
            <span class="tuning-val">{{ model.defY }}</span>
          </div>
        </div>
      </Transition>
    </div>
  </div>
</template>

<style scoped>
.left-panel {
  position: absolute;
  top: 11.6%;
  left: 1.6%;
  z-index: 10;
  width: min(16%, 140px);   /* 宽度为原 2/3（原 min(24%, 210px)），高度随内容不变 */
  display: flex;
  flex-direction: column;
  gap: 0;
  pointer-events: auto;
  padding: 12px 14px;
  background: var(--hud-glass-bg);
  border: 1px solid var(--hud-glass-border);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border-radius: var(--radius-xl);
  box-shadow: var(--hud-glass-shadow);
}

/* ── 状况区域 ── */
.stats-area {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.stat-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  height: 24px;
  padding: 0 2px;
}

.stat-label {
  font-size: 10px;
  font-weight: 400;
  color: var(--hud-text-label);
  line-height: 1;
  letter-spacing: 0.02em;
}

.stat-value {
  font-size: 10px;
  font-weight: 600;
  color: var(--hud-text-primary);
  line-height: 1;
  letter-spacing: -0.01em;
  font-variant-numeric: tabular-nums;
}

/* ── 亲密度进度条 ── */
.intimacy-section {
  margin-top: 16px;
  padding: 0 2px;
}

.intimacy-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  margin-bottom: 8px;
  padding-top: 12px;
  border-top: 0.5px solid var(--hud-glass-border);
}

.intimacy-label {
  font-size: 10px;
  font-weight: 400;
  color: var(--hud-text-label);
  letter-spacing: 0.02em;
}

.intimacy-level {
  font-size: 10px;
  font-weight: 600;
  color: var(--hud-text-primary);
  font-variant-numeric: tabular-nums;
}

.progress-track {
  width: 100%;
  height: 3px;
  background: var(--hud-control-bg);
  border-radius: var(--radius-sm);
  overflow: hidden;
}

.progress-fill {
  height: 100%;
  background: var(--gradient-brand);
  border-radius: var(--radius-sm);
  transition: width var(--duration-slow) var(--ease-smooth);
  box-shadow: var(--shadow-sm);
}

/* ── 桌宠开关行 ── */
.deskpet-section {
  margin-top: 12px;
  padding: 0 2px;
}
.deskpet-row {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  height: 28px;
  padding: 0 8px;
  background: transparent;
  border: 0.5px solid transparent;
  border-radius: var(--radius-md);
  cursor: pointer;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    border-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
  color: var(--hud-text-secondary);
  font-family: inherit;
}
.deskpet-row:hover {
  background: var(--hud-hover-bg);
  border-color: var(--hud-glass-border);
  color: var(--hud-text-primary);
}
.deskpet-row:active {
  transform: scale(var(--press-scale));
}
.deskpet-label {
  flex: 1;
  text-align: left;
  font-size: 10px;
  font-weight: 500;
  line-height: 1;
  letter-spacing: 0.02em;
}

/* ── 工具按钮 + 二级菜单 ── */
.tools-section {
  margin-top: 12px;
  padding-top: 10px;
  border-top: 0.5px solid var(--hud-glass-border);
  position: relative;
}

/* 触发器：毛玻璃底 + 微亮描边（取代原先突兀的实底 --panel-bg），按压缩放与全局 --press-scale 同源 */
.tools-btn {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  height: 28px;
  padding: 0 8px;
  background: var(--hud-control-bg);
  border: 1px solid var(--hud-glass-border);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border-radius: var(--radius-md);
  cursor: pointer;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    border-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
  color: var(--hud-text-secondary);
}
.tools-btn:hover,
.tools-btn.active {
  background: var(--hud-hover-bg);
  color: var(--hud-text-primary);
}
.tools-btn:active {
  transform: scale(var(--press-scale));
}

.tools-label {
  font-size: 10px;
  font-weight: 500;
  flex: 1;
  text-align: left;
}

.chevron {
  transition: transform var(--duration-fast) var(--ease-smooth);
}
.chevron.open {
  transform: rotate(180deg);
}

/* ── 二级菜单（浮层：不改变玻璃面板尺寸，避免 backdrop-filter 重栅格化） ── */
.sub-menu {
  position: absolute;
  top: calc(100% + 4px);
  left: 0;
  right: 0;
  z-index: 20;
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 3px;
  background: var(--hud-glass-bg);
  border: 1px solid var(--hud-glass-border);
  border-radius: var(--radius-md);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  box-shadow: var(--hud-glass-shadow);
  will-change: transform, opacity;
}

.menu-item {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 8px;
  background: transparent;
  border: 0.5px solid transparent;
  border-radius: var(--radius-md);
  cursor: pointer;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    border-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
  color: var(--hud-text-secondary);
  font-size: 10px;
  font-weight: 500;
  font-family: inherit;
}
.menu-item:hover {
  background: var(--hud-hover-bg);
  border-color: var(--hud-glass-border);
  color: var(--hud-text-primary);
}
.menu-item:active {
  transform: scale(var(--press-scale));
}
.menu-item:disabled {
  opacity: 0.4;
  cursor: not-allowed;
  pointer-events: none;
}

/* ── Hub 面板开关（桌宠 / 工具菜单里的鼠标追踪）──
   两者必须外观一致，故共用同一套规则，禁止再拆成两份（拆开后只改一处就会看起来不一样）。
   几何：轨道 28×16 + 0.5px 描边，圆点 10×10。
   ⚠️ 圆点必须 top:50% + translateY(-50%) 垂直居中、左右留边同为 3px；
   写成 top:2px/left:2px 会让上留白 2px、下留白 4px（圆心比中心高 1px，肉眼可见）。 */
.theme-toggle-track,
.menu-toggle-track {
  margin-left: auto;
  width: 28px;
  height: 16px;
  background: var(--hud-control-bg);
  border: 0.5px solid var(--hud-glass-border);
  border-radius: var(--radius-md);
  position: relative;
}
.theme-toggle-thumb,
.menu-toggle-thumb {
  position: absolute;
  top: 50%;
  left: 3px;
  width: 10px;
  height: 10px;
  border-radius: var(--radius-full);
  background: var(--hud-text-secondary);
  transform: translateY(-50%);
  transition:
    transform var(--duration-fast) var(--ease-spring),
    background-color var(--duration-fast) var(--ease-smooth);
}
.theme-toggle-thumb.on,
.menu-toggle-thumb.on {
  transform: translate(12px, -50%);
  background: var(--hud-status-accent);
}

/* ── 模型调节面板（浮层，同上） ──
   独立定宽：不随 left-panel 缩窄（面板收窄后 left/right 锚定会把滑块行
   挤到溢出玻璃背景；浮层可向右伸展覆盖模型区） */
.tuning-panel {
  position: absolute;
  top: calc(100% + 4px);
  left: 0;
  width: 220px;
  z-index: 20;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 8px 6px;
  background: var(--hud-glass-bg);
  border: 1px solid var(--hud-glass-border);
  border-radius: var(--radius-md);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  box-shadow: var(--hud-glass-shadow);
  will-change: transform, opacity;
}

.tuning-row {
  display: flex;
  align-items: center;
  gap: var(--spacing-sm);
}

.tuning-label {
  font-size: 9px;
  font-weight: 500;
  color: var(--hud-text-label);
  width: 36px;
  flex-shrink: 0;
  letter-spacing: 0.02em;
}

.tuning-slider {
  flex: 1;
  min-width: 0;   /* 允许收缩到固有宽度以下，防行溢出 */
  -webkit-appearance: none;
  appearance: none;
  height: 3px;
  background: var(--hud-glass-border);
  border-radius: var(--radius-sm);
  outline: none;
}
.tuning-slider::-webkit-slider-thumb {
  -webkit-appearance: none;
  appearance: none;
  width: 12px;
  height: 12px;
  border-radius: var(--radius-full);
  background: var(--gradient-brand);
  border: 0.5px solid var(--hud-glass-border);
  cursor: pointer;
  box-shadow: var(--shadow-sm);
}

.tuning-val {
  font-size: 9px;
  font-weight: 600;
  color: var(--hud-text-secondary);
  width: 32px;
  text-align: right;
  flex-shrink: 0;
  font-variant-numeric: tabular-nums;
}

/* ── 过渡动画（仅合成器属性：opacity / transform） ── */
/* 二级菜单：从触发按钮所在的顶边生长（原点缩放 + 弹簧曲线）；收起走更短的 ease-in，不拖泥带水 */
.sub-menu { transform-origin: top center; }
.menu-fade-enter-active {
  transition:
    opacity var(--duration-fast) var(--ease-smooth),
    transform var(--duration-normal) var(--ease-spring);
}
.menu-fade-leave-active {
  transition:
    opacity var(--duration-fast) var(--ease-in),
    transform var(--duration-fast) var(--ease-in);
}
.menu-fade-enter-from,
.menu-fade-leave-to {
  opacity: 0;
  transform: scale(0.94);
}
@media (prefers-reduced-motion: reduce) {
  .menu-fade-enter-active, .menu-fade-leave-active { transition: opacity var(--duration-fast) linear; }
  .menu-fade-enter-from, .menu-fade-leave-to { transform: none; }
}

.tuning-slide-enter-active,
.tuning-slide-leave-active {
  transition:
    opacity var(--duration-fast) var(--ease-smooth),
    transform var(--duration-fast) var(--ease-smooth);
}
.tuning-slide-enter-from,
.tuning-slide-leave-to {
  opacity: 0;
  transform: translateY(-6px);
}
</style>
