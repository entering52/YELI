// McpSettings：工具白名单编辑（批 228）——「全部工具」= tools null；
// 「仅白名单」= 数组（空数组 fail-closed 全禁用）；输入去空白/去重后落库。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'

const mocks = vi.hoisted(() => ({
  getMcpConfigs: vi.fn(),
  setMcpConfigs: vi.fn(),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({
    getMcpConfigs: mocks.getMcpConfigs,
    setMcpConfigs: mocks.setMcpConfigs,
  }),
}))

vi.mock('@/composables/useTauriEvents', () => ({
  useTauriEvents: () => {},
}))

import McpSettings from '@/views/settings/McpSettings.vue'
import { useConfirm } from '@/composables/useConfirm'
import type { McpConfig } from '@/types/config'

let unregisterRenderer: (() => void) | null = null

const baseConfig = (over: Partial<McpConfig> = {}): McpConfig => ({
  name: 'cua',
  command: 'node',
  args: ['server.js'],
  env: null,
  enabled: true,
  danger: 'safe',
  isExpanded: true,
  ...over,
})

let wrapper: VueWrapper | null = null

async function mountWith(config: McpConfig): Promise<VueWrapper> {
  mocks.getMcpConfigs.mockResolvedValue([config])
  wrapper = mount(McpSettings)
  await flushPromises()
  return wrapper
}

const scopeButtons = (w: VueWrapper) => w.findAll('.ms-scope-btn')

function lastSavedConfigs(): McpConfig[] {
  const calls = mocks.setMcpConfigs.mock.calls
  return calls.at(-1)?.[0] as McpConfig[]
}

beforeEach(() => {
  mocks.getMcpConfigs.mockReset()
  mocks.setMcpConfigs.mockReset().mockResolvedValue(undefined)
  wrapper?.unmount()
  wrapper = null
  // 批 262 刀二：`useConfirm` 现在要求「本窗口有渲染端」才接受请求；这些用例断言的是
  // 「用户真的看得到提示」，故先登记一个渲染端（无渲染端时它只留痕、不弹窗）。
  unregisterRenderer?.()
  unregisterRenderer = useConfirm().registerRenderer()
})

afterEach(() => {
  unregisterRenderer?.()
  unregisterRenderer = null
})

describe('McpSettings 工具白名单', () => {
  it('缺省 tools = 全部工具：两个范围按钮、无名单输入框', async () => {
    const w = await mountWith(baseConfig())
    const buttons = scopeButtons(w)
    expect(buttons).toHaveLength(2)
    expect(buttons[0].attributes('aria-checked')).toBe('true')
    expect(buttons[1].attributes('aria-checked')).toBe('false')
    expect(w.find('.ms-tools-input').exists()).toBe(false)
    expect(w.find('.ms-whitelist-badge').exists()).toBe(false)
  })

  it('开启仅白名单：立即落库空数组（fail-closed），并出现名单输入框', async () => {
    const w = await mountWith(baseConfig())
    await scopeButtons(w)[1].trigger('click')
    await flushPromises()
    expect(lastSavedConfigs()[0].tools).toEqual([])
    expect(w.find('.ms-tools-input').exists()).toBe(true)
    expect(w.text()).toContain('工具全禁用')
  })

  it('名单输入按逗号/换行切分，去空白去重后落库', async () => {
    const w = await mountWith(baseConfig({ tools: [] }))
    const ta = w.find('.ms-tools-input')
    const el = ta.element as HTMLTextAreaElement
    el.value = ' click, type_text\nclick ,, hotkey '
    await ta.trigger('change')
    await flushPromises()
    expect(lastSavedConfigs()[0].tools).toEqual(['click', 'type_text', 'hotkey'])
    expect(w.find('.ms-whitelist-badge').text()).toBe('3 工具')
  })

  it('已有白名单回显，切回全部工具写回 null', async () => {
    const w = await mountWith(baseConfig({ tools: ['click', 'type_text'] }))
    const ta = w.find('.ms-tools-input')
    expect((ta.element as HTMLTextAreaElement).value).toBe('click, type_text')
    expect(w.find('.ms-whitelist-badge').text()).toBe('2 工具')
    await scopeButtons(w)[0].trigger('click')
    await flushPromises()
    expect(lastSavedConfigs()[0].tools).toBeNull()
    expect(w.find('.ms-tools-input').exists()).toBe(false)
  })
})
