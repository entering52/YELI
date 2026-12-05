// AppConfirmDialog —— 危险确认门的「默认焦点」与「Enter 语义」（批 261 · P0）
// 现症（改前）：打开即 focus 确认按钮；window capture 上 Enter 无条件 settle(true)
// ⇒ 全应用 15+ 处 `danger` 确认（删会话 / 记忆擦除 / 删模型 / 清空供应商…）
//    **按一下 Enter 就等于点了确认**，而 danger 只改了颜色。
// 判据来源：作战计划 §0 透镜 2「危险操作保护：确认门默认焦点在『取消』吗？」
// ⚠️ 焦点断言必须 attachTo document.body —— 游离节点上 jsdom 的 focus() 是 no-op，
//    会得到 activeElement === body 的假阴性（见 ToolConfirmPopup.test.ts 同款注释）。
// ⚠️ Enter 语义只在受控 DOM 里断言：真机不会在真实危险框上按 Enter（那会真删用户数据）。
import { describe, it, expect, afterEach } from 'vitest'
import { mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import AppConfirmDialog from '@/components/AppConfirmDialog.vue'
import { useConfirm } from '@/composables/useConfirm'

const { confirm, notify, settle, active } = useConfirm()

/** 挂载渲染器（已挂到 body，焦点断言才有效） */
function mountDialog() {
  return mount(AppConfirmDialog, { attachTo: document.body })
}

/** 发起一个 confirm 请求并等 DOM 落地，返回结果探针 */
async function openConfirm(options: { danger?: boolean; kind?: 'confirm' }) {
  const result: { value: boolean | null } = { value: null }
  void confirm({ message: '确认删除？', ...options }).then((v) => {
    result.value = v
  })
  await nextTick()
  await nextTick()
  return result
}

afterEach(() => {
  // 模块级单例：每个用例后必须把残留请求结算掉，否则污染下一个用例
  if (active.value) settle(false)
  document.body.innerHTML = ''
})

describe('AppConfirmDialog · 危险确认门的默认焦点', () => {
  it('danger:true 的 confirm 打开后，焦点必须落在「取消」，不是「确认」', async () => {
    const wrapper = mountDialog()
    await openConfirm({ danger: true })

    const focused = document.activeElement as HTMLButtonElement | null
    expect(focused, '没有元素获得焦点 —— 键盘用户将直接落在默认按钮上').toBeTruthy()
    expect(
      focused?.textContent?.trim(),
      '危险确认门的默认焦点落在「确认」上：一次误按 Enter 就会执行不可逆操作',
    ).toBe('取消')

    wrapper.unmount()
  })

  it('非 danger 的 confirm 仍聚焦「确认」（普通确认不受本改动影响）', async () => {
    const wrapper = mountDialog()
    await openConfirm({ danger: false })

    const focused = document.activeElement as HTMLButtonElement | null
    expect(focused?.textContent?.trim()).toBe('确定')

    wrapper.unmount()
  })
})

describe('AppConfirmDialog · Enter 语义', () => {
  it('焦点在「取消」时按 Enter，不得 resolve(true)', async () => {
    const wrapper = mountDialog()
    const result = await openConfirm({ danger: true })

    // 隔离：本用例只验 Enter 语义，**显式**把焦点放到「取消」，
    // 不依赖上一条用例（焦点修复）是否已落地 —— 否则「只改 focus」就能把它带绿，
    // 而 Enter 那条真缺陷还留着（这正是本批要防的假绿）。
    // ⚠️ 组件 Teleport 到 body ⇒ 按钮不在 wrapper.element 内，必须从 document 查。
    const cancelBtn = document.querySelector(
      '.confirm-actions .confirm-btn.cancel',
    ) as HTMLButtonElement | null
    expect(cancelBtn, '危险确认门缺少「取消」按钮').toBeTruthy()
    cancelBtn!.focus()
    await nextTick()
    expect((document.activeElement as HTMLElement)?.textContent?.trim()).toBe('取消')

    // window capture 上的处理器：改前会无条件 settle(true)
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    await nextTick()

    expect(
      result.value,
      'Enter 把危险确认门当成了「确认」：用户按 Esc 的习惯性回退动作会变成执行删除',
    ).not.toBe(true)

    wrapper.unmount()
  })

  it('Esc 仍然等于取消（既有正确行为不许回退）', async () => {
    const wrapper = mountDialog()
    const result = await openConfirm({ danger: true })

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    await nextTick()

    expect(result.value).toBe(false)

    wrapper.unmount()
  })

  it('无焦点时按 Enter 不产生任何结算（删掉全局 Enter 后的安全方向，必须钉住）', async () => {
    const wrapper = mountDialog()
    const result = await openConfirm({ danger: true })

    // 模拟「焦点没落上」：窗口未聚焦时程序化 focus() 可能不生效
    ;(document.activeElement as HTMLElement | null)?.blur()
    expect(document.activeElement === document.body || document.activeElement === null).toBe(true)

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    await nextTick()

    // 无焦点 ⇒ 无操作。**不许**改成「兜底 settle(true)」——那等于把旧缺陷请回来。
    // 这条断言的存在意义：防止下一轮有人把「Enter 没反应」当 bug 又加回全局 Enter 分支。
    expect(result.value, '无焦点却被 Enter 结算了 —— 全局 Enter 兜底复活').toBe(null)

    wrapper.unmount()
  })
})

describe('AppConfirmDialog · alert（notify）路径', () => {
  it('alert 打开后焦点落在唯一按钮上（原生激活的前提条件）', async () => {
    const wrapper = mountDialog()
    void notify({ title: '提示', message: '已保存' })
    await nextTick()
    await nextTick()

    const focused = document.activeElement as HTMLButtonElement | null
    expect(focused?.textContent?.trim()).toBe('知道了')

    // ⚠️ 本仓用 jsdom：它**不实现**「按钮获焦时按 Enter 触发 click」的默认动作
    // （隐式提交/默认激活是浏览器行为，jsdom 没有）。所以断言分两层：
    //   ① 前置条件：焦点在唯一按钮上（真浏览器里它才让 Enter 可用）；
    //   ② **可观测的实质**：Enter 的 keydown 不得被 preventDefault ——
    //      旧实现全局拦截 Enter 并 preventDefault（连按钮原生激活都被掐），
    //      新实现不拦 ⇒ `defaultPrevented === false`。这条**只在改后才绿**。
    // 正向行为（Enter 真的关掉 alert）改由真机承担，不在单测里伪造 click。
    const ev = new KeyboardEvent('keydown', {
      key: 'Enter',
      bubbles: true,
      cancelable: true,
    })
    ;(document.activeElement as HTMLElement).dispatchEvent(ev)
    expect(
      ev.defaultPrevented,
      'Enter 仍被全局拦截：按钮的原生激活权没有交还给浏览器',
    ).toBe(false)

    settle(false)
    wrapper.unmount()
  })
})
