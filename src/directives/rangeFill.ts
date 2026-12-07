import type { Directive } from 'vue'

/**
 * `v-range-fill`：把 `<input type="range">` 的当前进度（0–100%）写成行内自定义属性 `--range-pct`，
 * 供 SettingsView 的 `.theme-slider` 画「已填充轨道」（原生 range 在 `appearance: none` 之后没有填充段）。
 *
 * 为什么是指令而不是 CSS：WebView2 的 range 轨道没有「已走过的部分」伪元素，只能用渐变在 `--range-pct`
 * 处断开。进度只能从 value/min/max 算出来，所以需要一小段 JS——跟着 input 事件（用户拖动）和组件更新（程序改值）同步。
 */
type RangeEl = HTMLInputElement

function pctOf(el: RangeEl): number {
  const min = el.min === '' ? 0 : Number(el.min)
  const max = el.max === '' ? 100 : Number(el.max)
  const value = Number(el.value)
  const span = max - min
  if (!Number.isFinite(span) || span <= 0 || !Number.isFinite(value)) return 0
  return Math.min(100, Math.max(0, ((value - min) / span) * 100))
}

export function syncRangeFill(el: RangeEl): void {
  el.style.setProperty('--range-pct', `${pctOf(el)}%`)
}

const handlers = new WeakMap<RangeEl, () => void>()

export const vRangeFill: Directive<RangeEl> = {
  mounted(el) {
    const onInput = () => syncRangeFill(el)
    handlers.set(el, onInput)
    el.addEventListener('input', onInput)
    syncRangeFill(el)
    // v-model 在部分声明顺序下晚于本指令写入 value：下一个微任务再对一次
    queueMicrotask(() => syncRangeFill(el))
  },
  updated(el) {
    syncRangeFill(el)
  },
  unmounted(el) {
    const onInput = handlers.get(el)
    if (onInput) el.removeEventListener('input', onInput)
    handlers.delete(el)
  },
}
