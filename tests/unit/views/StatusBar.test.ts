// hub 状态栏「当前语境」渲染 + 订阅生命周期（PR-12）
// 覆盖：① 给定 env://changed payload 渲染出「在写代码 · 42 分钟」
//      ② contextKind 为 null/unknown → 该行不渲染（其余状态栏内容照旧）
//      ③ blocked: true → 同一行含「忙碌中」（不弹窗、不变色告警）
//      ④ 组件卸载必须 unlisten（R47——订阅由 useEnvContext 在 onUnmounted 注销）
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { readFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const SRC = resolve(dirname(fileURLToPath(import.meta.url)), '../../..')

const mocks = vi.hoisted(() => ({
  onEnvChanged: vi.fn(),
}))

vi.mock('@/api/perception', () => ({
  onEnvChanged: mocks.onEnvChanged,
}))

import StatusBar from '@/views/hub/StatusBar.vue'
import type { ModelLoadState } from '@/live2d'
import type { EnvSnapshotPayload } from '@/types/events'

type EnvHandler = (payload: EnvSnapshotPayload) => void

function snapshot(overrides: Partial<EnvSnapshotPayload> = {}): EnvSnapshotPayload {
  return {
    idleSecs: null,
    fgApp: null,
    fgTitle: null,
    fgSensitive: false,
    fgSecs: null,
    onBattery: null,
    locked: null,
    screenSummary: null,
    sampledAt: 1_700_000_000,
    contextKind: null,
    category: null,
    sessionDurationSecs: null,
    fullscreenRatio: 0,
    blocked: false,
    ...overrides,
  }
}

/** 挂载状态栏并捕获 env://changed 处理器 + unlisten 探针 */
async function mountStatusBar(modelState: ModelLoadState = 'ready'): Promise<{
  wrapper: VueWrapper
  emitEnv: (payload: EnvSnapshotPayload) => Promise<void>
  unlisten: ReturnType<typeof vi.fn>
}> {
  let handler: EnvHandler | null = null
  const unlisten = vi.fn()
  mocks.onEnvChanged.mockImplementation((cb: EnvHandler) => {
    handler = cb
    return Promise.resolve(unlisten)
  })

  const wrapper = mount(StatusBar, {
    props: {
      modelState,
      agentState: '',
      agentToolName: '',
      screenWatch: false,
    },
  })
  await flushPromises()

  return {
    wrapper,
    emitEnv: async (payload: EnvSnapshotPayload) => {
      handler?.(payload)
      await flushPromises()
    },
    unlisten,
  }
}

describe('StatusBar 当前语境', () => {
  beforeEach(() => {
    mocks.onEnvChanged.mockReset()
  })

  it('订阅 env://changed 后按 contextKind + 时长渲染一行', async () => {
    const { wrapper, emitEnv } = await mountStatusBar()
    expect(mocks.onEnvChanged).toHaveBeenCalledTimes(1)
    expect(wrapper.text()).not.toContain('在写代码')

    await emitEnv(snapshot({ contextKind: 'programming', sessionDurationSecs: 2520 }))
    expect(wrapper.text()).toContain('在写代码 · 42 分钟')
  })

  it('contextKind 为 null / unknown → 不渲染该行（其他状态项不受影响）', async () => {
    const { wrapper, emitEnv } = await mountStatusBar()

    await emitEnv(snapshot({ contextKind: null, sessionDurationSecs: 2520 }))
    expect(wrapper.text()).not.toContain('42 分钟')

    await emitEnv(snapshot({ contextKind: 'unknown', sessionDurationSecs: 2520 }))
    expect(wrapper.text()).not.toContain('42 分钟')

    // 状态栏本体（运行中 / 时间）仍在；心情只在左侧 StatusPanel 展示（2026-12-08 去重），顶栏不再有这一项
    expect(wrapper.text()).toContain('运行中')
    expect(wrapper.find('.mood-label').exists()).toBe(false)
    expect(wrapper.find('.time-label').exists()).toBe(true)
  })

  it('blocked: true → 同一行追加「忙碌中」，不弹窗也不加告警色', async () => {
    const { wrapper, emitEnv } = await mountStatusBar()
    await emitEnv(snapshot({ contextKind: 'gaming', sessionDurationSecs: 600, blocked: true }))

    expect(wrapper.text()).toContain('在玩游戏 · 10 分钟 · 忙碌中')
    // 只是文本后缀：没有新增弹窗节点、没有 danger 类
    expect(wrapper.find('[role="alert"]').exists()).toBe(false)
    expect(wrapper.find('.status-bar').html()).not.toContain('danger')
  })

  it('快照更新为「无活动」后该行随之消失（全量快照覆盖，不做增量合并）', async () => {
    const { wrapper, emitEnv } = await mountStatusBar()
    await emitEnv(snapshot({ contextKind: 'programming', sessionDurationSecs: 60 }))
    expect(wrapper.text()).toContain('在写代码 · 1 分钟')

    await emitEnv(snapshot({ contextKind: null }))
    expect(wrapper.text()).not.toContain('在写代码')
  })

  it('R47：组件卸载时注销监听器', async () => {
    const { wrapper, unlisten } = await mountStatusBar()
    expect(unlisten).not.toHaveBeenCalled()

    wrapper.unmount()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })
})

// 模型状态不能只有「运行中 / 未启动」两态：空模型时用户看到「未启动」会误以为
// 需要手动启动或模型坏了，实际只需去设置导入模型。
describe('StatusBar 模型状态', () => {
  it.each([
    ['idle', '未启动', 'gray'],
    ['loading', '加载中…', 'yellow'],
    ['ready', '运行中', 'green'],
    ['empty', '无模型', 'gray'],
    ['error', '加载失败', 'red'],
  ] as const)('%s → %s（%s 点）', async (modelState, text, dot) => {
    const { wrapper } = await mountStatusBar(modelState)
    const firstItem = wrapper.findAll('.status-item')[0]
    expect(firstItem.text()).toContain(text)
    expect(firstItem.find('.dot').classes()).toContain(dot)
  })
})

// 批 262 P1：挂钟不得随窗口失焦冻结。
// 真机读数：hub 失焦时 a11y 树 `Text "00:28"`，同刻墙上时间 `00:47:04`（陈旧 19 分钟）。
// 根因：`paused` 由 HubView 的 `isWindowHidden` 驱动，而 hub 是常驻伴侣窗、绝大多数时间
// 不是焦点窗 ⇒ 定时器被 clearInterval，「当前时间」长期是说谎的状态读数。
describe('StatusBar 挂钟（批 262 P1：失焦不许冻结）', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date(2026, 9, 23, 10, 0, 30))
  })
  afterEach(() => {
    // 必须还原：否则同文件其余用例（env://changed / 模型状态）会被假定时器污染
    vi.useRealTimers()
    vi.restoreAllMocks()
  })

  it('窗口失焦（paused 置真）后挂钟必须继续走字', async () => {
    const { wrapper } = await mountStatusBar()
    const clock = () => wrapper.find('.time-label').text().trim()
    expect(clock()).toBe('10:00')

    await wrapper.setProps({ paused: true } as never)
    // 只推进假定时器：advanceTimersByTimeAsync 会把 Date 一起推进（不要再 setSystemTime，
    // 否则等于把钟推两次 ⇒ 5 分钟变成 10 分钟）
    await vi.advanceTimersByTimeAsync(5 * 60_000)
    await flushPromises()

    expect(clock()).toBe('10:05')
  })

  it('不得用 1 秒间隔刷分钟级时钟（60× 冗余）', async () => {
    const spy = vi.spyOn(globalThis, 'setInterval')
    await mountStatusBar()
    // 新实现在**分钟边界**才注册 60s 心跳，先推过边界再取读数
    await vi.advanceTimersByTimeAsync(61_000)
    const delays = spy.mock.calls.map(c => Number(c[1]))
    expect(delays.length).toBeGreaterThan(0)
    expect(delays.every(d => d >= 60_000)).toBe(true)
  })

  // 判别性断言（突变牙实测出来的一条）：只证明"最终会跳"不够，必须证明
  // **跨过整分立即刷新**。若边界回调不取时间、只靠 60s 心跳，本条会红。
  it('对齐分钟边界：跨过整分立即刷新，不等下一次 60s 心跳', async () => {
    const { wrapper } = await mountStatusBar()
    const clock = () => wrapper.find('.time-label').text().trim()
    expect(clock()).toBe('10:00')
    await vi.advanceTimersByTimeAsync(31_000) // 10:00:30 → 10:01:01
    await flushPromises()
    expect(clock()).toBe('10:01')
  })

  it('时间带 title 与 aria-label（a11y 树里不能是裸 Text）', async () => {    const { wrapper } = await mountStatusBar()
    const el = wrapper.find('.time-label')
    expect(el.attributes('title')).toBeTruthy()
    expect(el.attributes('aria-label')).toContain('10:00')
  })

  // 结构性守卫：修完「挂钟独立」之后，`paused` 在 StatusBar 里一个消费点都不剩。
  // 留着它就是零效应 prop（下一个人会以为它还管省耗），因此两条一起禁。
  it('StatusBar 不得再声明 paused，HubView 也不得再给它传', () => {
    const bar = readFileSync(resolve(SRC, 'src/views/hub/StatusBar.vue'), 'utf8')
    const hub = readFileSync(resolve(SRC, 'src/views/HubView.vue'), 'utf8')
    expect(bar).not.toMatch(/^\s*paused\??:/m)
    expect(hub).not.toMatch(/<StatusBar[^>]*:paused=/)
  })
})

// 2026-12-10 P2：状态项可点跳转——模型项去设置中心、Agent 运行项去 Agent 空间
describe('StatusBar 可点击跳转', () => {
  beforeEach(() => {
    mocks.onEnvChanged.mockReset()
  })

  it('模型状态项是 button，点击发出 openSettings', async () => {
    const { wrapper } = await mountStatusBar('ready')
    const btn = wrapper.findAll('.status-item')[0]
    expect(btn.element.tagName).toBe('BUTTON')
    expect(btn.attributes('type')).toBe('button')
    await btn.trigger('click')
    expect(wrapper.emitted('openSettings')).toHaveLength(1)
  })

  it.each([
    ['empty', '模型管理导入'],
    ['error', '检查或更换'],
  ] as const)('%s 态的悬停提示写明下一步（%s）', async (state, hint) => {
    const { wrapper } = await mountStatusBar(state)
    expect(wrapper.findAll('.status-item')[0].attributes('title')).toContain(hint)
  })

  it('Agent 运行项只在有状态时出现，点击发出 openAgent', async () => {
    const { wrapper } = await mountStatusBar('ready')
    expect(wrapper.text()).not.toContain('思考中')
    await wrapper.setProps({ agentState: 'tool_calling', agentToolName: 'search' })
    const btn = wrapper.findAll('button.status-link').find(b => b.text().includes('调用工具'))!
    expect(btn.text()).toContain('调用工具：search')
    await btn.trigger('click')
    expect(wrapper.emitted('openAgent')).toHaveLength(1)
    expect(wrapper.emitted('openSettings')).toBeUndefined()
  })

  it('可点项有 pointer / hover / focus-visible 样式；HubView 只绑定两个打开入口', () => {
    const bar = readFileSync(resolve(SRC, 'src/views/hub/StatusBar.vue'), 'utf8')
    expect(bar).toMatch(/\.status-link \{[^}]*cursor:\s*pointer/)
    expect(bar).toMatch(/\.status-link:hover/)
    expect(bar).toMatch(/\.status-link:focus-visible \{[^}]*outline/)
    const hub = readFileSync(resolve(SRC, 'src/views/HubView.vue'), 'utf8')
    const use = /<StatusBar[\s\S]*?\/>/.exec(hub)![0]
    expect(use).toContain('@open-settings="settings.open"')
    expect(use).toContain('@open-agent="agent.open"')
  })
})
