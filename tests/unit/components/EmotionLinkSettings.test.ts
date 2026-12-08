// 设置页「情绪动作联动 › 情绪前缀输出」开关（2026-09-20）
// 设计：docs/情绪信号协议改造设计.md 第 3.5 节 / 验收 A12。
// 覆盖：① 默认**开**（2026-10-14 用户决策「auto = 授权自主执行」：配置缺失/null 按开处理）；
//      **用户显式存过的 false 必须保持关**（只改默认值，不翻转既有选择）；
//      ② 点击写 `emotion.output_prefix` 并即时反映（一键关 = 写 false）；
//      ③ 写失败**不虚报成功**（UI 保持原值）；
//      ④ 降级（CONFIG_UNAVAILABLE）被吞掉而不是抛出未处理拒绝；
//      ⑤ 卡片文案必须说明"关闭时仍会剥离偶发标签"（用户能理解关态语义）。
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { nextTick } from 'vue'
import { mockAddLog } from '../../mocks/tauri-core'

const mocks = vi.hoisted(() => ({
  get: vi.fn(),
  set: vi.fn(),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: mocks.get, set: mocks.set }),
}))
vi.mock('@/composables/useConsole', () => ({
  useConsole: () => ({ addLog: mockAddLog }),
}))

import EmotionLinkSettings from '@/views/settings/EmotionLinkSettings.vue'

const KEY = 'emotion.output_prefix'

/** get 按 key 分发；未列出的键返回 null（模拟未配置） */
function configWith(values: Record<string, unknown> = {}) {
  mocks.get.mockImplementation(async (key: string) => values[key] ?? null)
}

async function mountSettings(values: Record<string, unknown> = {}): Promise<VueWrapper> {
  configWith(values)
  mocks.set.mockResolvedValue(undefined)
  const wrapper = mount(EmotionLinkSettings)
  await flushPromises()
  return wrapper
}

const card = (w: VueWrapper) => w.find('.emotion-prefix-card')

beforeEach(() => {
  vi.clearAllMocks()
})

describe('情绪前缀输出开关', () => {
  it('配置缺失 → 默认开，卡片显示开启态（一键可关）', async () => {
    const w = await mountSettings()
    expect(card(w).classes()).toContain('enabled')
    expect(card(w).find('.toggle-track').classes()).toContain('on')
    await w.vm.$.exposed!.loadEmotionPrefix()
    await flushPromises()
    expect(w.text()).toContain('已开启')
    expect(card(w).classes()).toContain('enabled')
  })

  it('配置为 true → 回显开启态', async () => {
    const w = await mountSettings({ [KEY]: true })
    await (w.vm.$.exposed as { loadEmotionPrefix: () => Promise<void> }).loadEmotionPrefix()
    await flushPromises()
    expect(card(w).classes()).toContain('enabled')
    expect(w.text()).toContain('已开启')
  })

  it('用户显式存过 false → 保持关（默认值变更不得翻转既有选择，也不被 null 兜底误判）', async () => {
    const w = await mountSettings({ [KEY]: false })
    await (w.vm.$.exposed as { loadEmotionPrefix: () => Promise<void> }).loadEmotionPrefix()
    await flushPromises()
    expect(card(w).classes()).not.toContain('enabled')
    expect(w.text()).toContain('已关闭')
  })

  it('默认态点击 → 写 emotion.output_prefix = false（一键关），并留可见日志（Q5）', async () => {
    const w = await mountSettings()
    await card(w).trigger('click')
    await flushPromises()
    expect(mocks.set).toHaveBeenCalledWith(KEY, false)
    expect(card(w).classes()).not.toContain('enabled')
    expect(mockAddLog).toHaveBeenCalled()
  })

  it('关态再次点击 → 写回 true（可逆）', async () => {
    const w = await mountSettings({ [KEY]: false })
    await (w.vm.$.exposed as { loadEmotionPrefix: () => Promise<void> }).loadEmotionPrefix()
    await flushPromises()
    await card(w).trigger('click')
    await flushPromises()
    expect(mocks.set).toHaveBeenCalledWith(KEY, true)
    expect(card(w).classes()).toContain('enabled')
  })

  it('写失败（普通错误）→ UI 保持原值，绝不虚报成功', async () => {
    const w = await mountSettings()
    mocks.set.mockRejectedValue(new Error('disk full'))
    // 组件对「非降级错误」是**故意向上抛**的（绝不虚报保存成功）。这里不走 DOM click：
    // click 触发的 async handler 无人 await，rejection 会飘成 unhandled rejection
    // （用例虽过、套件却报 1 error）。直接调暴露的 handler 并把 rejection 显式接住，
    // 同时保留「必须抛出、不静默吞掉」这条断言。
    const exposed = w.vm.$.exposed as { toggleEmotionPrefix: () => Promise<void> }
    await expect(exposed.toggleEmotionPrefix()).rejects.toThrow('disk full')
    await flushPromises()
    expect(card(w).classes()).toContain('enabled') // 默认开；写失败后仍是开
  })

  it('降级错误（CONFIG_UNAVAILABLE）→ 吞掉，不抛未处理拒绝，状态保持原值', async () => {
    const w = await mountSettings()
    mocks.set.mockRejectedValue({ code: 'CONFIG_UNAVAILABLE', message: '配置存储不可用' })
    await card(w).trigger('click')
    await flushPromises()
    expect(card(w).classes()).toContain('enabled') // 写失败被吞 → 状态保持默认开
  })

  it('文案必须说明"关闭时仍会剥离偶发标签"（关态语义对用户可见）', async () => {
    const w = await mountSettings()
    expect(w.text()).toContain('仍会剥离')
  })
})

// 开关水合期：真实配置读回前不播过渡动画（根节点 settings-hydrating，样式见 styles/settings-shared.css）。
// 外壳 SettingsView 通过 defineExpose 分别调用 loadEnhancedScheduler / loadEmotionPrefix；两个都读完才解除。
describe('开关水合期（settings-hydrating）', () => {
  type Exposed = { loadEmotionPrefix: () => Promise<void>; loadEnhancedScheduler: () => Promise<void> }
  const exposed = (w: VueWrapper) => w.vm.$.exposed as unknown as Exposed
  const hydrating = (w: VueWrapper) => w.classes().includes('settings-hydrating')

  it('初始挂载处于水合期：开关还在默认值上，读取从未开始时不能提前放开', async () => {
    const w = await mountSettings()
    expect(hydrating(w)).toBe(true)
    expect(w.classes()).toContain('settings-page')
  })

  it('只读完一个不解除；loadEmotionPrefix 与 loadEnhancedScheduler 都读完才解除', async () => {
    const w = await mountSettings({ [KEY]: false })

    await exposed(w).loadEmotionPrefix()
    await flushPromises()
    expect(hydrating(w)).toBe(true)

    await exposed(w).loadEnhancedScheduler()
    await flushPromises()
    expect(hydrating(w)).toBe(false)
  })

  it('两个 load 同时在途（外壳的真实调用方式）：读回期间保持水合期，真实值读完并落到 DOM 后才解除', async () => {
    let release!: () => void
    const gate = new Promise<void>((res) => { release = res })
    configWith({ [KEY]: false })
    mocks.get.mockImplementation(async (key: string) => {
      await gate
      return key === KEY ? false : null
    })
    mocks.set.mockResolvedValue(undefined)
    const w = mount(EmotionLinkSettings)
    await flushPromises()

    const loading = Promise.all([exposed(w).loadEnhancedScheduler(), exposed(w).loadEmotionPrefix()])
    await flushPromises()
    expect(hydrating(w)).toBe(true)
    expect(card(w).classes()).toContain('enabled') // 还在默认值（默认开）上

    release()
    await loading
    await flushPromises()
    expect(card(w).classes()).not.toContain('enabled') // 真实值（关）已提交
    expect(hydrating(w)).toBe(false) // 读完、真实值已在 DOM 之后才解除
  })

  it('读取抛错：错误照旧向上抛（不吞），且仍计入读完，不会永久禁动画', async () => {
    const w = await mountSettings()
    mocks.get.mockRejectedValue(new Error('rpc down'))
    await expect(exposed(w).loadEmotionPrefix()).rejects.toThrow('rpc down')
    await expect(exposed(w).loadEnhancedScheduler()).rejects.toThrow('rpc down')
    await flushPromises()
    expect(hydrating(w)).toBe(false)
  })

  it('解除后用户手点不再禁动画；再次刷新（切回 Tab）会重新进入水合期、读完再放开', async () => {
    const w = await mountSettings()
    await Promise.all([exposed(w).loadEnhancedScheduler(), exposed(w).loadEmotionPrefix()])
    await flushPromises()
    expect(hydrating(w)).toBe(false)

    await card(w).trigger('click')
    await flushPromises()
    expect(hydrating(w)).toBe(false) // 点击切换不应触发水合期

    // 再次刷新：用闸门把读取挂住，确保能观察到中间态
    let release!: () => void
    const gate = new Promise<void>((res) => { release = res })
    mocks.get.mockImplementation(async () => {
      await gate
      return null
    })
    const refreshing = exposed(w).loadEmotionPrefix()
    await nextTick()
    await nextTick()
    expect(hydrating(w)).toBe(true)
    release()
    await refreshing
    await flushPromises()
    expect(hydrating(w)).toBe(false)
  })
})
