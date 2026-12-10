// useBubbleDismiss：手动关闭只藏「这一轮」——流式中关掉后同轮 chunk 不再顶开，新轮 / 新提示照常显示
import { describe, it, expect } from 'vitest'
import { ref, nextTick } from 'vue'
import { useBubbleDismiss } from '@/composables/useBubbleDismiss'

describe('useBubbleDismiss', () => {
  it('无内容不显示；有内容且未关闭时显示', () => {
    const msg = ref('')
    const round = ref<string | null>(null)
    const b = useBubbleDismiss(msg, round)
    expect(b.visible.value).toBe(false)
    msg.value = '主人，欢迎回来！'
    expect(b.visible.value).toBe(true)
  })

  it('流式中关闭：同一轮后续 chunk 保持隐藏；轮次结束后残留的同段文字不闪回；下一轮恢复显示', async () => {
    const msg = ref('今天')
    const round = ref<string | null>('turn-1')
    const b = useBubbleDismiss(msg, round)
    b.dismiss()
    expect(b.visible.value).toBe(false)

    msg.value = '今天天气不错，适合出门'
    await nextTick()
    expect(b.visible.value, '同轮后续 chunk 把气泡重新顶开了').toBe(false)

    // 轮次收尾：键回到 null，那一刻的文字（例如残留的状态提示）不得闪回
    round.value = null
    msg.value = '⚙️ 正在执行：search…'
    await nextTick()
    expect(b.visible.value).toBe(false)

    // 之后任何不同的新气泡照常显示
    msg.value = '委托完成啦'
    await nextTick()
    expect(b.visible.value).toBe(true)
  })

  it('换成新的一轮立即解除抑制', async () => {
    const msg = ref('旧回复')
    const round = ref<string | null>('turn-1')
    const b = useBubbleDismiss(msg, round)
    b.dismiss()
    round.value = 'turn-2'
    msg.value = '新回复'
    await nextTick()
    expect(b.visible.value).toBe(true)
  })

  it('没有轮次的普通提示：关闭后同一段文字不再显示，内容一变就恢复', async () => {
    const msg = ref('摸头会长不高的啦！')
    const round = ref<string | null>(null)
    const b = useBubbleDismiss(msg, round)
    b.dismiss()
    expect(b.visible.value).toBe(false)
    msg.value = '肚子...不许戳！'
    await nextTick()
    expect(b.visible.value).toBe(true)
  })
})
