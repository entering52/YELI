// 批 262 · 刀二（L-1 确认门）：`useConfirm` 的**不可挂死**契约
//
// 缺陷（批 261 在册、批 262 刀二修）：
//   ① `request()` 只建 Promise、**没有任何超时** ⇒ 一旦渲染端不动作，`await confirm()` **永久挂起**；
//   ② `<AppConfirmDialog />` 只挂在 3 个视图（Chat / Settings / AgentSpace），
//      而窗口共 8 个 ⇒ hub / console / deskpet / starmap / float-overlay 里调用即挂死。
//   ③ 更阴的是「挂死后用户回来点按钮没反应」：`settle()` 在 `active` 已清时幂等早返回。
//
// 本文件订的契约（先红 → 修 → 绿）：
//   - **主判据**：本窗口没有渲染端时，`confirm()` **立刻**按「未获授权」结算（false），不等超时；
//   - **兜底**：有渲染端但用户离席 ⇒ 超时后同样按 false 结算，**并且必须清掉 `active`**
//     （否则留下一个「点了没反应」的幽灵弹窗，比一直挂着更糟）；
//   - **`notify()` 不携带返回值**：alert 语义是「已告知」，`auto-true` 等于假装用户点了「知道了」；
//     全线两个调用点都是 `void notify(...)`，没人用它的返回值 ⇒ 让这条假语义**从设计里消失**。
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { readFileSync, readdirSync, statSync } from 'node:fs'
import { dirname, resolve, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../..')

import { useConfirm } from '@/composables/useConfirm'
import AppConfirmDialog from '@/components/AppConfirmDialog.vue'

/** 等微任务，让 `resolve(false)` 的 then 回调有机会跑 */
async function tick() {
  await Promise.resolve()
  await Promise.resolve()
}

describe('批 262 刀二 · useConfirm 不可挂死契约', () => {
  let dialog: ReturnType<typeof mount> | null = null

  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    dialog?.unmount()
    dialog = null
    vi.useRealTimers()
    vi.restoreAllMocks()
  })

  /** 挂一个真实渲染端（组件 onMounted 时向 useConfirm 登记） */
  function mountRenderer() {
    dialog = mount(AppConfirmDialog, { attachTo: document.body })
    return dialog
  }

  it('主判据：本窗口无渲染端 ⇒ confirm() 立刻按「未获授权」结算，不等超时', async () => {
    const { confirm, active } = useConfirm()
    let settled: boolean | null = null
    void confirm({ message: '真的要删吗' }).then((v) => { settled = v })

    await tick()

    expect(settled).toBe(false)          // 今天：null（永久挂起）
    expect(active.value).toBeNull()
  })

  it('主判据：无渲染端时 notify() 不得留下悬挂请求，且返回值不得伪装成「用户看过」', async () => {
    const { notify, active } = useConfirm()
    const ret = notify({ message: '已保存' })
    expect(ret).toBeInstanceOf(Promise)
    // 用哨兵 race 防止今天"永不 settle"把用例挂死：拿到 PENDING 就说明它没结算
    const value = await Promise.race([ret, Promise.resolve('PENDING')])
    expect(value).toBeUndefined()   // 今天：'PENDING'（永不结算）或 true（假装用户点了「知道了」）
    expect(active.value).toBeNull()
  })

  it('兜底：有渲染端但用户离席 ⇒ 超时结算 false，且必须清掉 active（不许留幽灵弹窗）', async () => {
    mountRenderer()
    const { confirm, active } = useConfirm()
    let settled: boolean | null = null
    void confirm({ message: '真的要删吗' }).then((v) => { settled = v })

    await flushPromises()
    expect(active.value).not.toBeNull()   // 有渲染端 ⇒ 正常等待用户
    expect(settled).toBeNull()

    await vi.advanceTimersByTimeAsync(10 * 60_000)
    await tick()

    expect(settled).toBe(false)
    expect(active.value).toBeNull()
  })

  it('回归：有渲染端且用户点了确认 ⇒ resolve(true)，超时不会二次结算', async () => {
    mountRenderer()
    const { confirm, settle, active } = useConfirm()
    let settled: boolean | null = null
    void confirm({ message: '真的要删吗' }).then((v) => { settled = v })

    await flushPromises()
    settle(true)
    await tick()
    expect(settled).toBe(true)

    await vi.advanceTimersByTimeAsync(10 * 60_000)
    await tick()
    expect(settled).toBe(true)            // 幂等，不反转
    expect(active.value).toBeNull()
  })

  it('重复请求：旧的那个按取消结算（既有契约不许丢）', async () => {
    mountRenderer()
    const { confirm } = useConfirm()
    let first: boolean | null = null
    void confirm({ message: '第一次' }).then((v) => { first = v })
    await flushPromises()

    let second: boolean | null = null
    void confirm({ message: '第二次' }).then((v) => { second = v })
    await tick()

    expect(first).toBe(false)
    expect(second).toBeNull()
  })
})

// 结构性守卫（评审官要的「枚举基线」形状）：**窗口外壳挂一次，视图一个都不许挂**。
// 反推式（扫 import 推窗口）会被 `<component :is>` 与条件渲染打穿，所以写成两半：
//   ① App.vue（= 每个窗口的壳，8 个窗口全都经它渲染）必须挂载；
//   ② `src/views/**` 一个都不许挂 —— 否则同窗口两个渲染器共享同一份模块级 `active`，
//      用户会看到**两个一模一样的弹窗**。
describe('批 262 刀二 · 确认门渲染端的挂载位置', () => {
  const app = readFileSync(resolve(ROOT, 'src/App.vue'), 'utf8')

  function vueFilesUnder(dir: string): string[] {
    const out: string[] = []
    for (const name of readdirSync(dir)) {
      const p = join(dir, name)
      if (statSync(p).isDirectory()) out.push(...vueFilesUnder(p))
      else if (name.endsWith('.vue')) out.push(p)
    }
    return out
  }

  it('窗口外壳 App.vue 必须挂载 <AppConfirmDialog />', () => {
    expect(app).toMatch(/<AppConfirmDialog\s*\/>/)
  })

  it('视图层一个都不许再挂（同窗口双挂 = 双弹窗）', () => {
    const offenders = vueFilesUnder(resolve(ROOT, 'src/views'))
      .filter((p) => /<AppConfirmDialog[\s/>]/.test(readFileSync(p, 'utf8')))
      .map((p) => p.replace(ROOT + '\\', '').replace(ROOT + '/', ''))
    expect(offenders).toEqual([])
  })
})
