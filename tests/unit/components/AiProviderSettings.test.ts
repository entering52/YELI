// AiProviderSettings：编辑页标题「新增引擎 / 编辑引擎」由显式 isNewAi 决定，不能靠 id 前缀猜。
// 回归：新建引擎的 id 本身就是 `ai_<timestamp>`，保存后再点「编辑」时旧实现
// （`id.startsWith('ai_')`）永远把已存在的引擎显示成「新增引擎」。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'

const config = vi.hoisted(() => ({
  getProviders: vi.fn(),
  get: vi.fn(),
  setProviders: vi.fn(),
  set: vi.fn(),
}))
vi.mock('@/composables/useRustConfig', () => ({ useRustConfig: () => config }))
vi.mock('@/api/rpc', () => ({ isConfigDegradedError: () => false }))
vi.mock('@/api/config', () => ({ setProviderApiKey: vi.fn().mockResolvedValue(undefined) }))
vi.mock('@/api/provider', () => ({ providerTestConnection: vi.fn(), providerListModels: vi.fn() }))

import AiProviderSettings from '@/views/settings/AiProviderSettings.vue'

const saved = (id: string, name: string) => ({
  id, name, provider: 'openai', baseUrl: 'https://api.openai.com/v1', modelName: 'gpt', apiKeyExists: false,
  temperature: null, thinkingLevel: null, maxTokens: null,
})

let wrapper: VueWrapper | null = null
async function mountLoaded(list: ReturnType<typeof saved>[]) {
  config.getProviders.mockResolvedValue(list)
  config.get.mockResolvedValue(list[0].id)
  wrapper = mount(AiProviderSettings)
  await (wrapper.vm as unknown as { loadAiProviders: () => Promise<void> }).loadAiProviders()
  await flushPromises()
  return wrapper
}
const title = (w: VueWrapper) => w.get('.sph-title').text()

beforeEach(() => {
  config.getProviders.mockReset()
  config.get.mockReset()
  config.setProviders.mockReset().mockResolvedValue(undefined)
  config.set.mockReset().mockResolvedValue(undefined)
})
afterEach(() => { wrapper?.unmount(); wrapper = null })

describe('AiProviderSettings · 编辑页标题', () => {
  it('编辑 id 以 ai_ 开头的已有引擎 → 「编辑引擎」（旧实现按前缀判断，这里会误显示「新增引擎」）', async () => {
    const w = await mountLoaded([saved('ai_1733000000000', '我的引擎'), saved('2', '另一个')])
    await w.get('.action-pill-btn.edit').trigger('click')
    expect(title(w)).toBe('编辑引擎')
  })

  it('编辑旧式 id（非 ai_ 前缀）的引擎 → 「编辑引擎」', async () => {
    const w = await mountLoaded([saved('1', '旧引擎'), saved('2', '另一个')])
    await w.get('.action-pill-btn.edit').trigger('click')
    expect(title(w)).toBe('编辑引擎')
  })

  it('点「新增」→「新增引擎」；保存写入列表后留在编辑页，标题随之变「编辑引擎」', async () => {
    const w = await mountLoaded([saved('1', '旧引擎')])
    await w.get('.ai-list-view .sph-actions .primary-btn').trigger('click')
    expect(title(w)).toBe('新增引擎')
    await w.get('.ai-edit-view .sph-actions .primary-btn').trigger('click')
    await flushPromises()
    expect(config.setProviders).toHaveBeenCalled()
    expect(title(w)).toBe('编辑引擎')
  })

  it('新建并保存后返回列表，再点该引擎的「编辑」→「编辑引擎」（真机复现路径）', async () => {
    const w = await mountLoaded([saved('1', '旧引擎')])
    await w.get('.ai-list-view .sph-actions .primary-btn').trigger('click')
    await w.get('.ai-edit-view .sph-actions .primary-btn').trigger('click')
    await flushPromises()
    await w.get('.back-btn').trigger('click')
    const edits = w.findAll('.action-pill-btn.edit')
    expect(edits).toHaveLength(2)
    await edits[1].trigger('click')
    expect(title(w)).toBe('编辑引擎')
  })

  it('先点「新增」未保存就返回，再编辑已有引擎 → 「编辑引擎」（标记不残留）', async () => {
    const w = await mountLoaded([saved('1', '旧引擎')])
    await w.get('.ai-list-view .sph-actions .primary-btn').trigger('click')
    expect(title(w)).toBe('新增引擎')
    await w.get('.back-btn').trigger('click')
    await w.get('.action-pill-btn.edit').trigger('click')
    expect(title(w)).toBe('编辑引擎')
  })
})
