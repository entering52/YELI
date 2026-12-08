// useSettingsHydration：设置页首次读配置期间，开关不播过渡动画（根节点 settings-hydrating）。
// 锁定：① 初值即水合期；② 读完 + nextTick 之后才解除（不是读完立即解除）；③ 多个 keys 全读完才解除；
//      ④ 读取失败原样抛出，且仍计入「读完」；⑤ 解除前强制同步算一次样式（防止与解除类名落在同一帧）；
//      ⑥ 解除后再次 hydrate 重新进入水合期；⑦ 作用域销毁后不再写状态。
import { describe, it, expect, vi, afterEach } from 'vitest'
import { effectScope, nextTick, type EffectScope } from 'vue'
import { flushPromises } from '@vue/test-utils'
import { useSettingsHydration } from '../useSettingsHydration'

let scope: EffectScope | null = null

function setup(keys?: readonly string[]) {
  scope = effectScope()
  return scope.run(() => useSettingsHydration(keys))!
}

/** 可手动完成的异步任务 */
function deferred<T = void>() {
  let resolve!: (v: T) => void
  let reject!: (e: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

afterEach(() => {
  scope?.stop()
  scope = null
  vi.restoreAllMocks()
})

describe('useSettingsHydration', () => {
  it('初值即水合期（首帧就带 settings-hydrating）', () => {
    const { hydrating } = setup()
    expect(hydrating.value).toBe(true)
  })

  it('读取进行中保持水合期；读完且经过 nextTick 才解除', async () => {
    const { hydrating, hydrate } = setup()
    const d = deferred()
    const p = hydrate(() => d.promise)
    expect(hydrating.value).toBe(true)

    d.resolve()
    // task 刚结束的同步时刻：真实值才刚写完、还没提交到 DOM——此刻不能解除
    expect(hydrating.value).toBe(true)
    await p
    await nextTick()
    await flushPromises()
    expect(hydrating.value).toBe(false)
  })

  it('原样返回 task 的结果', async () => {
    const { hydrate } = setup()
    await expect(hydrate(async () => 42)).resolves.toBe(42)
    await expect(hydrate(() => 'sync')).resolves.toBe('sync')
  })

  it('读取失败：错误原样抛出，且仍计入读完（不会永久禁动画）', async () => {
    const { hydrating, hydrate } = setup()
    await expect(hydrate(async () => { throw new Error('boom') })).rejects.toThrow('boom')
    await flushPromises()
    expect(hydrating.value).toBe(false)
  })

  it('多个 keys：全部读完才解除，第一个读完不提前放开（即使两次读取不是同时开始）', async () => {
    const { hydrating, hydrate } = setup(['a', 'b'])

    await hydrate(async () => undefined, 'a')
    await flushPromises()
    expect(hydrating.value).toBe(true) // 只读完 a

    await hydrate(async () => undefined, 'b')
    await flushPromises()
    expect(hydrating.value).toBe(false)
  })

  it('多个 keys 同时在途：最后一个结束才解除', async () => {
    const { hydrating, hydrate } = setup(['a', 'b'])
    const da = deferred()
    const db = deferred()
    const pa = hydrate(() => da.promise, 'a')
    const pb = hydrate(() => db.promise, 'b')

    da.resolve()
    await pa
    await flushPromises()
    expect(hydrating.value).toBe(true)

    db.resolve()
    await pb
    await flushPromises()
    expect(hydrating.value).toBe(false)
  })

  it('解除前强制同步算一次样式（读布局属性），保证真实值先于类名摘除被「带类名」计算一次', async () => {
    const offsetWidth = vi.spyOn(document.documentElement, 'offsetWidth', 'get').mockReturnValue(0)
    const { hydrating, hydrate } = setup()
    await hydrate(async () => undefined)
    await flushPromises()
    expect(offsetWidth).toHaveBeenCalled()
    expect(hydrating.value).toBe(false)
  })

  it('解除之后再次 hydrate（如每次切回 Tab 的刷新）重新进入水合期，读完再放开', async () => {
    const { hydrating, hydrate } = setup()
    await hydrate(async () => undefined)
    await flushPromises()
    expect(hydrating.value).toBe(false)

    const d = deferred()
    const p = hydrate(() => d.promise)
    expect(hydrating.value).toBe(true)
    d.resolve()
    await p
    await flushPromises()
    expect(hydrating.value).toBe(false)
  })

  it('等待解除期间又开始新的读取：旧的解除作废，新读取读完才放开', async () => {
    const { hydrating, hydrate } = setup()
    await hydrate(async () => undefined) // 触发一次待落地的解除
    const d = deferred()
    const p = hydrate(() => d.promise) // 解除落地前又来一次读取
    await flushPromises()
    expect(hydrating.value).toBe(true)

    d.resolve()
    await p
    await flushPromises()
    expect(hydrating.value).toBe(false)
  })

  it('作用域销毁后，迟到的读取完成不再改写状态', async () => {
    const { hydrating, hydrate } = setup()
    const d = deferred()
    const p = hydrate(() => d.promise)
    scope!.stop()
    d.resolve()
    await p
    await flushPromises()
    expect(hydrating.value).toBe(true)
  })
})
