// 设置卡片「把捕获到的错误写成一句用户能读的话」——第一百一十九批首测。
// （2026-12-04：性格/作息/关系三张卡随阶段二下线，仅留「被遗忘权」卡的用例。）
//
// 钉的事：`Result<_, ErrorPayload>` 经 invoke reject 出来的是**普通对象**而不是 Error，
// 而 MemoryEraseCard 曾自己抄了一份逐字相同的
//   function errText(e) { return e instanceof Error ? e.message : String(e) }
// 对象走的正是 `String(e)` 那一支 ⇒ 屏幕上就是 `[object Object]`。
// 批次 118 把 `src/core/errors.ts` 的 getErrorMessage 修好了，可这条判断在卡片里另住三处，
// 一处都没跟着修（"同一条尺子不该住两处"在前端的第一次复发）。
//
// 断言一律 `toBe` 而不是 `toContain`：子串满足曾是评审批次 91 抓到的口径缺陷，
// 这里要的是「屏幕上那一句恰好等于后端的 message」。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { defineComponent, h } from 'vue'
import MemoryEraseCard from '@/views/settings/MemoryEraseCard.vue'
import AppConfirmDialog from '@/components/AppConfirmDialog.vue'
import { useConfirm } from '@/composables/useConfirm'
import { mockInvoke } from '../../mocks/tauri-core'

/** 与 Rust `ErrorPayload` 逐字段同形。`detail` 是 `#[serde(skip)]`，不在 wire 上，故这里不出现 */
const payload = (over: Record<string, unknown> = {}) => ({
  code: 'INTERNAL_ERROR',
  message: '记忆库正被另一处写入占用',
  retryable: false,
  ...over,
})

/** 只有列出的命令 reject，其余 resolve null（卡片对 null 都有 v-if / 可选链兜着） */
const rejectOn = (cmds: Record<string, unknown>) =>
  mockInvoke.mockImplementation((cmd: string) =>
    (cmd in cmds ? Promise.reject(cmds[cmd]) : Promise.resolve(null)),
  )

/** 卡片 + 渲染器一起挂：确认框 Teleport 到 body，所以只能从 document 上找，且必须 attachTo body */
const mountEraseFlow = () =>
  mount(defineComponent({
    render() {
      return h('div', [h(MemoryEraseCard), h(AppConfirmDialog)])
    },
  }), { attachTo: document.body })

/** 弹窗里的「确定」/「取消」—— 找不到就抛，别让 null 断言冒充通过 */
const dialogBtn = (which: 'ok' | 'cancel') => {
  const el = document.querySelector(`.confirm-btn.${which}`) as HTMLElement | null
  if (!el) throw new Error(`确认框里没有 .confirm-btn.${which} —— 弹窗没弹出来？`)
  return el
}
const ok = () => dialogBtn('ok')
const cancel = () => dialogBtn('cancel')

describe('设置卡片把 IPC 错误渲染成用户可读的一句话', () => {
  beforeEach(() => {
    // 三张卡片都在 onMounted 里发一次查询；默认让它成功，个别用例再改成 reject
    rejectOn({})
  })

  afterEach(() => {
    // useConfirm 是模块级单例：留着 pending 请求，下一个用例一挂载就会看见上一个的确认框
    useConfirm().settle(false)
    document.querySelectorAll('.confirm-overlay').forEach(n => n.remove())
    vi.restoreAllMocks()
  })

  it('被遗忘权卡：执行擦除失败时，屏幕上不出现 [object Object]', async () => {
    rejectOn({ anima_memory_erase: payload() })
    const w = mountEraseFlow()
    await flushPromises()
    await w.get('.btn-danger').trigger('click')
    await flushPromises()
    ok().click()
    await flushPromises()
    expect(w.get('.card-error').text()).toBe('记忆库正被另一处写入占用')
    w.unmount()
  })

  // 第二百五十批：`window.confirm()` 在本应用静默返回 true（没有 UI），点按钮等于直接擦库。
  // 这三例走**真的** useConfirm + AppConfirmDialog（不 stub），确认链必须问得到、退得回。
  it('擦除前先问，且把命中范围写进确认框：空过滤 = 全部未撤销记忆（不许含糊）', async () => {
    rejectOn({})
    const w = mountEraseFlow()
    await flushPromises()
    await w.get('.btn-danger').trigger('click')
    await flushPromises()
    expect(ok()).toBeTruthy()
    expect(document.querySelector('.confirm-title')!.textContent).toBe('擦除记忆')
    expect(document.querySelector('.confirm-message')!.textContent).toContain('未设任何条件 ⇒ 全部未撤销的记忆')
    expect(mockInvoke.mock.calls.filter(c => c[0] === 'anima_memory_erase')).toHaveLength(0)
    w.unmount()
  })

  it('填了条件就照条件写：主体 + 标签进确认文案，取消则一条都不擦', async () => {
    rejectOn({})
    const w = mountEraseFlow()
    await flushPromises()
    const inputs = w.findAll('.field-input')
    await inputs[0].setValue('夜璃')
    await inputs[1].setValue('工作, 伤心')
    await w.get('.btn-danger').trigger('click')
    await flushPromises()
    const msg = document.querySelector('.confirm-message')!.textContent!
    expect(msg).toContain('主体「夜璃」')
    expect(msg).toContain('含标签 工作、伤心')
    cancel().click()
    await flushPromises()
    expect(mockInvoke.mock.calls.filter(c => c[0] === 'anima_memory_erase')).toHaveLength(0)
    expect(document.querySelector('.confirm-overlay')).toBeNull()
    w.unmount()
  })

  it('确认后执行的就是刚才确认的那份过滤条件', async () => {
    rejectOn({})
    const w = mountEraseFlow()
    await flushPromises()
    await w.findAll('.field-input')[0].setValue('夜璃')
    await w.get('.btn-danger').trigger('click')
    await flushPromises()
    ok().click()
    await flushPromises()
    const call = mockInvoke.mock.calls.find(c => c[0] === 'anima_memory_erase')
    expect(call![1]).toEqual({ filter: { subject: '夜璃', before: null, after: null, tags: null } })
    w.unmount()
  })

  it('retryable=true 时把「可重试」带给用户', async () => {
    rejectOn({ anima_memory_erase: payload({ retryable: true }) })
    const w = mountEraseFlow()
    await flushPromises()
    await w.get('.btn-danger').trigger('click')
    await flushPromises()
    ok().click()
    await flushPromises()
    expect(w.get('.card-error').text()).toBe('记忆库正被另一处写入占用（可重试）')
    w.unmount()
  })

  it('真 Error 仍然只用 message，不被 JSON 化糊到屏幕上', async () => {
    rejectOn({ anima_memory_erase: new Error('连接被中断') })
    const w = mountEraseFlow()
    await flushPromises()
    await w.get('.btn-danger').trigger('click')
    await flushPromises()
    ok().click()
    await flushPromises()
    expect(w.get('.card-error').text()).toBe('连接被中断')
    w.unmount()
  })

  it('后端 reject 出一个字符串时原样显示（不再是 undefined）', async () => {
    rejectOn({ anima_memory_erase: '权限不足：设置窗口未获授权' })
    const w = mountEraseFlow()
    await flushPromises()
    await w.get('.btn-danger').trigger('click')
    await flushPromises()
    ok().click()
    await flushPromises()
    expect(w.get('.card-error').text()).toBe('权限不足：设置窗口未获授权')
    w.unmount()
  })
})
