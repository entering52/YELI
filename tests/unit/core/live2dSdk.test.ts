// live2dSdk：按需、幂等地动态注入 Cubism Core。jsdom 不会真的取脚本，所以用 load / error 事件模拟加载结果。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

type Sdk = typeof import('@/core/live2dSdk')
const SDK_URL = `${import.meta.env.BASE_URL}live2dcubismcore.min.js`
const g = window as unknown as { Live2DCubismCore?: unknown }

/** 模块级 inFlight / sdkFailure 是单例状态：每条用例拿一份全新的模块实例 */
async function freshSdk(): Promise<Sdk> {
  vi.resetModules()
  return import('@/core/live2dSdk')
}
const sdkScripts = () => Array.from(document.head.querySelectorAll<HTMLScriptElement>('script'))
  .filter(s => s.getAttribute('src') === SDK_URL)

describe('loadLive2DSDK（按需动态注入）', () => {
  beforeEach(() => {
    delete g.Live2DCubismCore
    document.head.querySelectorAll('script').forEach(s => s.remove())
    vi.spyOn(console, 'warn').mockImplementation(() => {})
  })
  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
    delete g.Live2DCubismCore
  })

  it('SDK 已存在 ⇒ 直接 resolve，不注入任何脚本，失败原因为 null', async () => {
    g.Live2DCubismCore = {}
    const sdk = await freshSdk()
    await sdk.loadLive2DSDK()
    expect(sdkScripts()).toHaveLength(0)
    expect(sdk.getSdkFailureReason()).toBeNull()
  })

  it('只在被调用时才向 document.head 注入 <script src=BASE_URL/live2dcubismcore.min.js>（模块导入本身零副作用）', async () => {
    const sdk = await freshSdk()
    expect(sdkScripts()).toHaveLength(0)
    const loading = sdk.loadLive2DSDK()
    expect(sdkScripts()).toHaveLength(1)
    expect(sdkScripts()[0].async).toBe(true)
    g.Live2DCubismCore = {}
    sdkScripts()[0].dispatchEvent(new Event('load'))
    await loading
    expect(sdk.getSdkFailureReason()).toBeNull()
  })

  it('并发调用共享同一次脚本加载（只注入一个 <script>），加载完成后再调用不再注入', async () => {
    const sdk = await freshSdk()
    const a = sdk.loadLive2DSDK()
    const b = sdk.loadLive2DSDK()
    expect(b).toBe(a)
    expect(sdkScripts()).toHaveLength(1)
    g.Live2DCubismCore = {}
    sdkScripts()[0].dispatchEvent(new Event('load'))
    await Promise.all([a, b])
    await sdk.loadLive2DSDK()
    expect(sdkScripts()).toHaveLength(1)
  })

  it('脚本加载失败 ⇒ resolve（不 reject，R6.1.3 降级）、记录失败原因、移除失败的 <script>', async () => {
    const sdk = await freshSdk()
    const loading = sdk.loadLive2DSDK()
    sdkScripts()[0].dispatchEvent(new Event('error'))
    await expect(loading).resolves.toBeUndefined()
    expect(sdk.getSdkFailureReason()).toContain('加载失败')
    expect(sdkScripts()).toHaveLength(0)
  })

  it('脚本加载了但没注入 Live2DCubismCore（文件损坏/被替换） ⇒ 同样降级并记录原因', async () => {
    const sdk = await freshSdk()
    const loading = sdk.loadLive2DSDK()
    sdkScripts()[0].dispatchEvent(new Event('load'))
    await expect(loading).resolves.toBeUndefined()
    expect(sdk.getSdkFailureReason()).toContain('未注入')
    expect(sdkScripts()).toHaveLength(0)
  })

  it('加载超时 ⇒ 降级 resolve，不让调用方永远挂起', async () => {
    vi.useFakeTimers()
    const sdk = await freshSdk()
    const loading = sdk.loadLive2DSDK()
    await vi.advanceTimersByTimeAsync(10_000)
    await expect(loading).resolves.toBeUndefined()
    expect(sdk.getSdkFailureReason()).toContain('超时')
    expect(sdkScripts()).toHaveLength(0)
  })

  it('失败之后再次调用会重新尝试（新注入一个 <script>），成功后失败原因清零', async () => {
    const sdk = await freshSdk()
    const first = sdk.loadLive2DSDK()
    sdkScripts()[0].dispatchEvent(new Event('error'))
    await first
    expect(sdk.getSdkFailureReason()).not.toBeNull()

    const retry = sdk.loadLive2DSDK()
    expect(sdkScripts()).toHaveLength(1)
    g.Live2DCubismCore = {}
    sdkScripts()[0].dispatchEvent(new Event('load'))
    await retry
    expect(sdk.getSdkFailureReason()).toBeNull()
  })
})
