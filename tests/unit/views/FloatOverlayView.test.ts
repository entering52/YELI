// 屏幕浮窗（float-overlay）前端：图文一体卡片 + 「提交新卡片后再 show()」的显示时序 + 就绪握手。
// 覆盖：
//  ① 握手顺序：先订阅 float://show，再调 get_pending_float（Rust 以此为「监听就绪」信号）；
//  ② 左图右文：有 image 时渲染固定宽高的表情贴纸，不再有「夜」字灰方块；无 image / 不安全 image 不渲染；
//  ③ 时序：win.show() 被调用时，DOM 里已是新内容且尚未淡入（不露出旧内容/空白），show 之后才淡入；
//  ④ 新弹窗到来使上一次尚未完成的显示作废；冷启动事件 + 暂存载荷同一份只显示一次；
//  ⑤ 到点淡出、再隐藏窗口；图片迟迟不加载也不阻塞弹窗；
//  ⑥ 样式：只用设计 token、无字面量颜色 / transition: all，且尊重 prefers-reduced-motion。
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { mockInvoke, mockConvertFileSrc } from '../../mocks/tauri-core'
import { mockListen } from '../../mocks/tauri-event'
import { mockGetCurrentWindow } from '../../mocks/tauri-window'

const theme = vi.hoisted(() => ({ applyTheme: vi.fn() }))
vi.mock('@/core/theme', () => ({ applyTheme: theme.applyTheme }))

import FloatOverlayView from '@/views/FloatOverlayView.vue'
import { EVENT, type FloatShowPayload } from '@/types/events'

const SRC = readFileSync(resolve(process.cwd(), 'src/views/FloatOverlayView.vue'), 'utf8').replace(/\r\n/g, '\n')

interface FakeWindow { show: ReturnType<typeof vi.fn>; hide: ReturnType<typeof vi.fn> }

let win: FakeWindow
let emitFloat: (p: FloatShowPayload) => void
let pending: FloatShowPayload | null
let callOrder: string[]
let wrapper: VueWrapper | null

const payload = (over: Partial<FloatShowPayload> = {}): FloatShowPayload => ({
  content: '喝口水吧',
  style: 'notice',
  durationSecs: 6,
  theme: 'dark',
  image: '/stickers/s3.png',
  ...over,
})

async function mountView(): Promise<VueWrapper> {
  wrapper = mount(FloatOverlayView)
  await flushPromises()
  return wrapper
}

const card = () => wrapper!.find('.notice-card')

beforeEach(() => {
  win = { show: vi.fn(async () => undefined), hide: vi.fn(async () => undefined) }
  pending = null
  callOrder = []
  wrapper = null
  mockGetCurrentWindow.mockReturnValue(win as never)
  mockConvertFileSrc.mockImplementation((p: string) => `asset-url:${p}`)
  mockListen.mockImplementation(((name: string, cb: (e: { payload: FloatShowPayload }) => void) => {
    callOrder.push(`listen:${name}`)
    if (name === EVENT.FLOAT_SHOW) emitFloat = (p) => cb({ payload: p })
    return Promise.resolve(vi.fn())
  }) as never)
  mockInvoke.mockImplementation((async (cmd: string) => {
    callOrder.push(`invoke:${cmd}`)
    return cmd === 'get_pending_float' ? pending : undefined
  }) as never)
  // 确定性图片：load / decode 立即完成（jsdom 默认不加载图片）
  vi.stubGlobal('Image', class {
    onload: (() => void) | null = null
    onerror: (() => void) | null = null
    set src(_v: string) { queueMicrotask(() => this.onload?.()) }
    decode() { return Promise.resolve() }
  })
  theme.applyTheme.mockReset()
})

afterEach(() => {
  wrapper?.unmount()
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe('就绪握手', () => {
  it('先订阅 float://show，再调 get_pending_float（调用本身即「监听已就绪」的信号）', async () => {
    await mountView()
    const iListen = callOrder.indexOf(`listen:${EVENT.FLOAT_SHOW}`)
    const iPull = callOrder.indexOf('invoke:get_pending_float')
    expect(iListen).toBeGreaterThanOrEqual(0)
    expect(iPull).toBeGreaterThan(iListen)
  })

  it('冷启动暂存载荷：取到后正常显示', async () => {
    pending = payload({ content: '冷启动提醒' })
    await mountView()
    expect(card().text()).toContain('冷启动提醒')
    expect(win.show).toHaveBeenCalledTimes(1)
    expect(card().classes()).toContain('shown')
  })

  it('同一份载荷经事件与暂存各送一次（冷启动边缘）只显示一次', async () => {
    const p = payload({ content: '只显示一次' })
    pending = p
    // 事件在握手之前到达：订阅完成后、get_pending_float 之前就发
    mockInvoke.mockImplementation((async (cmd: string) => {
      callOrder.push(`invoke:${cmd}`)
      if (cmd === 'get_pending_float') {
        emitFloat(p)
        await flushPromises()
        return p
      }
      return undefined
    }) as never)
    await mountView()
    expect(win.show).toHaveBeenCalledTimes(1)
  })
})

describe('图文一体卡片', () => {
  it('带 image：左侧渲染表情贴纸（固定尺寸类 + 装饰性无障碍），不再有「夜」字灰方块', async () => {
    await mountView()
    emitFloat(payload())
    await flushPromises()
    const img = card().find('img.card-sticker')
    expect(img.exists()).toBe(true)
    expect(img.attributes('src')).toBe('/stickers/s3.png')
    expect(img.attributes('alt')).toBe('')
    expect(img.attributes('aria-hidden')).toBe('true')
    expect(card().classes()).toContain('has-image')
    expect(wrapper!.find('.card-avatar').exists()).toBe(false)
    expect(card().text()).not.toContain('夜')
    expect(card().text()).toContain('喝口水吧')
  })

  it('conversation / workspace 同样左图右文；workspace 文案走等宽', async () => {
    await mountView()
    emitFloat(payload({ style: 'conversation', content: '聊聊' }))
    await flushPromises()
    expect(wrapper!.find('.float-root').classes()).toContain('style-conversation')
    expect(card().find('img.card-sticker').exists()).toBe(true)
    emitFloat(payload({ style: 'workspace', content: '$ ls' }))
    await flushPromises()
    expect(card().find('.card-text').classes()).toContain('mono')
    expect(card().find('img.card-sticker').exists()).toBe(true)
  })

  it('无 image → 纯文字卡片，不留空位', async () => {
    await mountView()
    emitFloat(payload({ image: undefined }))
    await flushPromises()
    expect(card().find('img').exists()).toBe(false)
    expect(card().classes()).not.toContain('has-image')
  })

  it('不安全的 image（带协议头）一律不渲染', async () => {
    await mountView()
    emitFloat(payload({ image: 'https://evil.example/x.png' }))
    await flushPromises()
    expect(card().find('img').exists()).toBe(false)
  })

  it('用户表情（绝对路径）经 convertFileSrc 渲染', async () => {
    await mountView()
    emitFloat(payload({ image: 'C:/Users/me/AppData/stickers/mine.webp' }))
    await flushPromises()
    expect(card().find('img.card-sticker').attributes('src')).toBe('asset-url:C:/Users/me/AppData/stickers/mine.webp')
  })

  it('图片加载失败 → 收起贴纸，文字照常', async () => {
    await mountView()
    emitFloat(payload())
    await flushPromises()
    await card().find('img.card-sticker').trigger('error')
    expect(card().find('img').exists()).toBe(false)
    expect(card().text()).toContain('喝口水吧')
  })

  it('presence 极简圆点与 sticker 纯大图保持原样', async () => {
    await mountView()
    emitFloat(payload({ style: 'presence', image: undefined }))
    await flushPromises()
    expect(wrapper!.find('.presence-dot').exists()).toBe(true)
    expect(wrapper!.find('.notice-card').exists()).toBe(false)
    emitFloat(payload({ style: 'sticker', content: '晚安', image: '/stickers/s17.png' }))
    await flushPromises()
    expect(wrapper!.find('.sticker-card img.sticker-img').attributes('src')).toBe('/stickers/s17.png')
  })

  it('主题随载荷应用', async () => {
    await mountView()
    emitFloat(payload({ theme: 'light' }))
    await flushPromises()
    expect(theme.applyTheme).toHaveBeenCalledWith('light')
  })
})

describe('显示时序：提交新卡片 → show() → 淡入', () => {
  it('win.show() 被调用时，DOM 已是新内容且尚未淡入；show 之后才加 .shown', async () => {
    await mountView()
    emitFloat(payload({ content: '第一条' }))
    await flushPromises()
    expect(card().classes()).toContain('shown')

    const seen: Array<{ text: string; shown: boolean }> = []
    win.show.mockImplementation(async () => {
      seen.push({ text: card().text(), shown: card().classes().includes('shown') })
    })
    emitFloat(payload({ content: '第二条' }))
    await flushPromises()

    expect(seen).toEqual([{ text: '第二条', shown: false }])
    expect(card().text()).toContain('第二条')
    expect(card().classes()).toContain('shown')
  })

  it('新弹窗到来使上一次未完成的显示作废：只有最新一条淡入并计时', async () => {
    await mountView()
    let release!: () => void
    win.show.mockImplementationOnce(() => new Promise<void>((res) => { release = res }))
    emitFloat(payload({ content: '旧的' }))
    await flushPromises()
    emitFloat(payload({ content: '新的' }))
    await flushPromises()
    release()
    await flushPromises()
    expect(card().text()).toContain('新的')
    expect(card().text()).not.toContain('旧的')
    expect(card().classes()).toContain('shown')
  })

  it('win.show() 失败只 warn，卡片仍照常淡入', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    await mountView()
    win.show.mockRejectedValueOnce(new Error('denied'))
    emitFloat(payload())
    await flushPromises()
    expect(warn).toHaveBeenCalled()
    expect(card().classes()).toContain('shown')
    warn.mockRestore()
  })

  it('图片迟迟不加载：最多等 250ms，不阻塞弹窗', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    vi.stubGlobal('Image', class {
      onload: (() => void) | null = null
      onerror: (() => void) | null = null
      set src(_v: string) { /* 永不触发 */ }
    })
    await mountView()
    emitFloat(payload())
    await flushPromises()
    expect(win.show).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(250)
    await flushPromises()
    expect(win.show).toHaveBeenCalledTimes(1)
    expect(card().classes()).toContain('shown')
  })

  it('到点先淡出（去掉 .shown），再过渡结束隐藏窗口', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    await mountView()
    emitFloat(payload({ durationSecs: 6 }))
    await flushPromises()
    expect(card().classes()).toContain('shown')
    await vi.advanceTimersByTimeAsync(5999)
    expect(card().classes()).toContain('shown')
    await vi.advanceTimersByTimeAsync(1)
    await flushPromises()
    expect(card().classes()).not.toContain('shown')
    expect(win.hide).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(260)
    expect(win.hide).toHaveBeenCalledTimes(1)
  })
})

describe('样式约定', () => {
  const style = SRC.slice(SRC.indexOf('<style'))
  const css = style.replace(/\/\*[\s\S]*?\*\//g, '')

  it('只用设计 token：无字面量颜色（#hex / rgb / hsl）', () => {
    expect(css).not.toMatch(/#[0-9a-fA-F]{3,8}\b/)
    expect(css).not.toMatch(/\b(rgb|rgba|hsl|hsla)\(/)
  })

  it('不用 transition: all，也不做昂贵滤镜动画（filter 只用静态 drop-shadow，且不在 transition 里）', () => {
    expect(css).not.toMatch(/transition:\s*all/)
    for (const m of css.matchAll(/transition:([^;]+);/g)) expect(m[1]).not.toMatch(/filter|box-shadow/)
  })

  it('卡片过渡只动 opacity / transform（减弱动效里的 transition: none 除外）', () => {
    for (const m of css.matchAll(/transition:([^;]+);/g)) {
      for (const part of m[1].split(',')) expect(part.trim()).toMatch(/^(none|opacity|transform)\b/)
    }
  })

  it('贴纸：contain 不裁切、固定宽高；卡片圆角 14px；基础态为透明（淡入起点）', () => {
    expect(css).toMatch(/\.card-sticker\s*\{[^}]*object-fit:\s*contain/)
    expect(css).toMatch(/\.card-sticker\s*\{[^}]*width:\s*56px;[^}]*height:\s*56px/)
    expect(css).toMatch(/\.style-conversation \.card-sticker\s*\{[^}]*width:\s*68px;[^}]*height:\s*68px/)
    expect(css).toMatch(/\.notice-card\s*\{[^}]*border-radius:\s*14px/)
    expect(css).toMatch(/\.notice-card\s*\{[^}]*opacity:\s*0/)
    expect(css).not.toContain('.card-avatar')
  })

  it('尊重 prefers-reduced-motion：去掉位移，只留极短的 opacity', () => {
    const rm = css.slice(css.indexOf('prefers-reduced-motion'))
    expect(rm).toMatch(/transform:\s*none/)
    expect(rm).toMatch(/transition:\s*opacity var\(--duration-instant\) linear/)
  })
})
