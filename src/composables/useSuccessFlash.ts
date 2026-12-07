import { nextTick, onScopeDispose, reactive } from 'vue'

/**
 * 成功态确认反馈的持续时长（ms）。
 * 与 src/styles/yeli-tokens.css 的 `--duration-confirm` 同值（CSS 光环动画的时长）——改一处要改两处。
 */
export const FLASH_MS = 1500

/**
 * 异步按钮成功态的「短暂确认」：`flash(key)` 之后 `isFlashing(key)` 为真约 1.5 秒，
 * 模板里把它绑到 `:class="{ 'is-confirmed': isFlashing('save') }"`，动效见 yeli-tokens.css 的 `.is-confirmed`。
 *
 * - 以 key 区分同一页的多个按钮（保存 / 测试各自独立）。
 * - 同一个 key 连续成功：先摘后挂，让 CSS 动画重新开始，而不是第二次成功没有任何反馈。
 * - 只在**真的成功**时调用 flash。失败/降级（如 CONFIG_UNAVAILABLE）不得调用——否则就是虚报成功。
 * - 组件卸载时清掉计时器。
 */
export function useSuccessFlash() {
  const flashing = reactive<Record<string, boolean>>({})
  const timers = new Map<string, ReturnType<typeof setTimeout>>()

  function clearTimer(key: string): void {
    const t = timers.get(key)
    if (t !== undefined) {
      clearTimeout(t)
      timers.delete(key)
    }
  }

  function flash(key = 'default'): void {
    clearTimer(key)
    flashing[key] = false
    void nextTick(() => {
      // 两次 flash 紧挨着：前一次的 nextTick 回调先跑，这里要再清一次，免得旧计时器提前把新一轮摘掉
      clearTimer(key)
      flashing[key] = true
      timers.set(
        key,
        setTimeout(() => {
          flashing[key] = false
          timers.delete(key)
        }, FLASH_MS),
      )
    })
  }

  function isFlashing(key = 'default'): boolean {
    return flashing[key] === true
  }

  onScopeDispose(() => {
    for (const t of timers.values()) clearTimeout(t)
    timers.clear()
  })

  return { flash, isFlashing }
}
