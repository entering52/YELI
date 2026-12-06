import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import SettingsView from '@/views/SettingsView.vue'
import type { EmbeddingStatusResponse } from '@/api/anima'
import { mockInvoke } from '../../mocks/tauri-core'

const notify = vi.hoisted(() => vi.fn().mockResolvedValue(undefined))
vi.mock('@/composables/useConfirm', () => ({
  useConfirm: () => ({ confirm: vi.fn(), notify }),
}))

// 仅桩掉无关子页面；嵌入区经过真实 useAnima / api/anima 到 invoke。
const loaderStub = {
  template: '<div />',
  methods: Object.fromEntries(['loadTheme', 'loadAiProviders', 'loadMediaConfig', 'loadPersona', 'loadModels',
    'loadTtsConfig', 'loadEnhancedScheduler', 'loadEmotionPrefix', 'loadEmotionBindings', 'fetchMotionsFromMain']
    .map((method) => [method, () => Promise.resolve()])),
}
const stubs = Object.fromEntries(['ThemeSettings', 'AiProviderSettings', 'MediaGenSettings', 'PersonaSettings',
  'ModelSettings', 'TtsSettings', 'EmotionLinkSettings'].map((name) => [name, loaderStub]))
const modelDir = 'D:/Yeli data/models/bge-small-zh'
const savedSha = 'a'.repeat(64)
const status = (overrides: Partial<EmbeddingStatusResponse> = {}): EmbeddingStatusResponse => ({
  kind: 'hash', dim: 512, status: 'degraded', degraded: true, reason: '缺少模型文件',
  pending: 4, processed: 0, model_dir: modelDir,
  missing_files: ['tokenizer.json', 'model.safetensors'], ...overrides,
})
const ready = () => status({ kind: 'bge-small-zh', status: 'ready', degraded: false, reason: null, missing_files: [] })

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason: Error) => void
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej })
  return { promise, resolve, reject }
}

describe('SettingsView embedding guidance', () => {
  let view: ReturnType<typeof mount>
  let config: Record<string, unknown>
  const readConfig = vi.fn()
  const getStatus = vi.fn()
  const openDir = vi.fn()
  const saveModel = vi.fn()

  const button = (text: string) => {
    const found = view.findAll('button').find((b) => b.text() === text)
    if (!found) throw new Error(`找不到按钮：${text}`)
    return found
  }
  const submit = () => view.get<HTMLButtonElement>('.modal-actions .embed-btn:not(.outline)')
  const fileStates = () => view.findAll('.embed-files li').map((row) => [row.get('code').text(), row.get('span').text()])
  const setCalls = () => mockInvoke.mock.calls.filter(([command]) => command === 'anima_set_embedder')
  async function openModal() {
    await button('切换模型').trigger('click')
    await flushPromises()
  }

  beforeEach(async () => {
    config = { 'anima.embedding.model': 'bge-small-zh', 'anima.embedding.modelSha256': savedSha }
    readConfig.mockReset().mockImplementation((key: string) => Promise.resolve(config[key] ?? null))
    getStatus.mockReset().mockResolvedValue(status())
    openDir.mockReset().mockResolvedValue(undefined)
    saveModel.mockReset().mockImplementation((input: { model: string; sha256: string }) => {
      config['anima.embedding.model'] = input.model
      config['anima.embedding.modelSha256'] = input.sha256
      return Promise.resolve(ready())
    })
    notify.mockClear()
    mockInvoke.mockImplementation((command: string, args?: { cmd?: { type: string; key?: string }; input?: unknown }) => {
      if (command === 'anima_get_embedding_status') return getStatus()
      if (command === 'anima_open_embedding_dir') return openDir()
      if (command === 'anima_set_embedder') return saveModel(args?.input)
      if (command === 'anima_start_reembed') return Promise.resolve({ ...ready(), status: 'reembedding' })
      if (command === 'anima_stats') return Promise.resolve(null)
      if (command === 'anima_get_mood') return Promise.resolve({ valence: 0, arousal: 0, description: '宁静' })
      if (command === 'rpc_handler' && args?.cmd?.type === 'configGetBatch') return Promise.resolve({})
      if (command === 'rpc_handler' && args?.cmd?.type === 'configGet') return readConfig(args.cmd.key)
      return Promise.resolve([])
    })
    view = mount(SettingsView, { shallow: true, global: { stubs: { ...stubs, EmbeddingSettings: false } } })
    await flushPromises()
    await button('记忆管理').trigger('click')
  })

  afterEach(() => {
    view.unmount()
    vi.restoreAllMocks()
  })

  it('shows the backend target directory and exactly the three required file states', () => {
    expect(view.get('.embed-model-dir code').text()).toBe(modelDir)
    expect(fileStates()).toEqual([
      ['config.json', '就绪'], ['tokenizer.json', '缺失'], ['model.safetensors', '缺失'],
    ])
    expect(view.get('.embed-card [role="status"]').text()).toBe('已降级为哈希嵌入。原因：缺少模型文件')
  })

  it('can show all three files ready while still displaying the actual fallback reason', async () => {
    getStatus.mockResolvedValue(status({ missing_files: [], reason: 'SHA-256 校验失败：期望值与实际值不符' }))
    await button('刷新状态').trigger('click')
    await flushPromises()
    expect(fileStates().map(([, state]) => state)).toEqual(['就绪', '就绪', '就绪'])
    expect(view.get('.embed-pill').text()).toBe('已降级')
    expect(view.get('.embed-card [role="status"]').text()).toBe('已降级为哈希嵌入。原因：SHA-256 校验失败：期望值与实际值不符')
    expect(view.get('.embed-hint').text()).toContain('文件就绪不代表模型加载成功')
  })

  it('opens the directory through a no-argument invoke and recovers from a visible error', async () => {
    const pending = deferred<void>()
    openDir.mockReturnValueOnce(pending.promise)
    await button('打开目录').trigger('click')
    expect(button('打开中...').attributes('disabled')).toBeDefined()
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === 'anima_open_embedding_dir')).toEqual([['anima_open_embedding_dir']])
    pending.reject(new Error('系统无法打开目录'))
    await flushPromises()
    expect(view.get('.embed-card [role="alert"]').text()).toBe('打开目录失败：系统无法打开目录')
    expect(button('打开目录').attributes('disabled')).toBeUndefined()
    await button('打开目录').trigger('click')
    await flushPromises()
    expect(openDir).toHaveBeenCalledTimes(2)
    expect(view.find('.embed-card [role="alert"]').exists()).toBe(false)
  })

  it('refreshes file states and restores the refresh button after the request', async () => {
    const initialCalls = getStatus.mock.calls.length
    const pending = deferred<EmbeddingStatusResponse>()
    getStatus.mockReturnValueOnce(pending.promise)
    await button('刷新状态').trigger('click')
    expect(button('刷新中...').attributes('disabled')).toBeDefined()
    expect(getStatus).toHaveBeenCalledTimes(initialCalls + 1)
    expect(fileStates().filter(([, state]) => state === '缺失')).toHaveLength(2)
    pending.resolve(ready())
    await flushPromises()
    expect(fileStates().map(([, state]) => state)).toEqual(['就绪', '就绪', '就绪'])
    expect(view.get('.embed-pill').text()).toBe('就绪')
    expect(button('刷新状态').attributes('disabled')).toBeUndefined()
  })

  it('blocks model switching during reembedding and restores it afterward', async () => {
    getStatus.mockResolvedValue({ ...ready(), status: 'reembedding' })
    await button('刷新状态').trigger('click')
    await flushPromises()
    expect(button('切换模型').attributes('disabled')).toBeDefined()
    await button('切换模型').trigger('click')
    await flushPromises()
    expect(view.find('.modal-overlay').exists()).toBe(false)
    expect(readConfig).not.toHaveBeenCalledWith('anima.embedding.model')
    expect(setCalls()).toHaveLength(0)

    getStatus.mockResolvedValue(ready())
    await button('刷新状态').trigger('click')
    await flushPromises()
    expect(button('切换模型').attributes('disabled')).toBeUndefined()
    await openModal()
    expect(submit().element.disabled).toBe(false)

    // 弹窗已打开时状态变化也不能绕过运行中禁用，且仍可取消。
    getStatus.mockResolvedValue({ ...ready(), status: 'reembedding' })
    await button('刷新状态').trigger('click')
    await flushPromises()
    expect(submit().element.disabled).toBe(true)
    await submit().trigger('click')
    expect(setCalls()).toHaveLength(0)
    expect(button('取消').attributes('disabled')).toBeUndefined()
    await button('取消').trigger('click')
    expect(view.find('.modal-overlay').exists()).toBe(false)
  })

  it('blocks manual reembedding while degraded and re-enables it after recovery', async () => {
    const reembed = view.findAll('button').find((b) => b.text().includes('重嵌入记忆'))!
    const startCalls = () => mockInvoke.mock.calls.filter(([command]) => command === 'anima_start_reembed')
    expect(reembed.attributes('disabled')).toBeDefined()
    await reembed.trigger('click')
    expect(startCalls()).toHaveLength(0)
    expect(button('切换模型').attributes('disabled')).toBeUndefined()

    // degraded 标志优先于 ready 文案，不能覆盖已有语义向量。
    getStatus.mockResolvedValue(status({ status: 'ready' }))
    await button('刷新状态').trigger('click')
    await flushPromises()
    expect(reembed.attributes('disabled')).toBeDefined()
    await reembed.trigger('click')
    expect(startCalls()).toHaveLength(0)

    getStatus.mockResolvedValue(ready())
    await button('刷新状态').trigger('click')
    await flushPromises()
    expect(reembed.attributes('disabled')).toBeUndefined()
    await reembed.trigger('click')
    await flushPromises()
    expect(startCalls()).toEqual([['anima_start_reembed']])
    expect(button('重嵌入中...').attributes('disabled')).toBeDefined()
  })

  it('prefills the configured model and nonempty SHA despite runtime hash fallback, then preserves SHA on save/reopen', async () => {
    await openModal()
    expect(readConfig).toHaveBeenCalledWith('anima.embedding.model')
    expect(readConfig).toHaveBeenCalledWith('anima.embedding.modelSha256')
    expect(view.get<HTMLSelectElement>('#embedder-model').element.value).toBe('bge-small-zh')
    expect(view.get<HTMLInputElement>('#embedder-sha256').element.value).toBe(savedSha)
    expect(view.findAll('#embedder-model option').map((option) => option.attributes('value'))).toEqual(['hash', 'bge-small-zh'])
    const updatedSha = 'b'.repeat(64)
    await view.get('#embedder-sha256').setValue(` ${updatedSha} `)
    await submit().trigger('click')
    await flushPromises()
    expect(setCalls()).toEqual([['anima_set_embedder', { input: { model: 'bge-small-zh', sha256: updatedSha } }]])
    expect(mockInvoke.mock.calls.some(([cmd]) => cmd === 'anima_start_reembed')).toBe(false)
    await openModal()
    expect(view.get<HTMLInputElement>('#embedder-sha256').element.value).toBe(updatedSha)
  })

  it('blocks submission while either saved field is loading and restores it only after both resolve', async () => {
    const model = deferred<string>()
    const sha = deferred<string>()
    readConfig.mockImplementation((key: string) => key === 'anima.embedding.model' ? model.promise : sha.promise)
    await button('切换模型').trigger('click')
    expect(submit().element.disabled).toBe(true)
    expect(view.get<HTMLSelectElement>('#embedder-model').element.disabled).toBe(true)
    await submit().trigger('click')
    expect(setCalls()).toHaveLength(0)
    model.resolve('bge-small-zh')
    await flushPromises()
    expect(submit().element.disabled).toBe(true)
    sha.resolve(savedSha)
    await flushPromises()
    expect(submit().element.disabled).toBe(false)
    expect(view.get<HTMLInputElement>('#embedder-sha256').element.value).toBe(savedSha)
  })

  it('disables saving in flight, shows errors and permits a successful retry', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => {})
    await openModal()
    const pending = deferred<EmbeddingStatusResponse>()
    saveModel.mockReturnValueOnce(pending.promise)
    await submit().trigger('click')
    expect(submit().element.disabled).toBe(true)
    expect(submit().text()).toBe('保存中...')
    await submit().trigger('click')
    expect(setCalls()).toHaveLength(1)
    pending.reject(new Error('模型配置保存失败'))
    await flushPromises()
    expect(submit().element.disabled).toBe(false)
    expect(view.get('.modal-box [role="alert"]').text()).toContain('模型配置保存失败')
    expect(view.get<HTMLInputElement>('#embedder-sha256').element.value).toBe(savedSha)
    await submit().trigger('click')
    await flushPromises()
    expect(setCalls()).toHaveLength(2)
    expect(view.find('.modal-overlay').exists()).toBe(false)
    expect(button('切换模型').attributes('disabled')).toBeUndefined()
  })

  it('does not allow saving after a configuration read failure; reopening reloads safely', async () => {
    readConfig.mockRejectedValueOnce(new Error('配置读取失败'))
    await openModal()
    expect(view.get('.modal-box [role="alert"]').text()).toContain('配置读取失败')
    expect(submit().element.disabled).toBe(true)
    await submit().trigger('click')
    expect(setCalls()).toHaveLength(0)
    await button('取消').trigger('click')
    await openModal()
    expect(submit().element.disabled).toBe(false)
    expect(view.get<HTMLInputElement>('#embedder-sha256').element.value).toBe(savedSha)
  })

  it('allows an explicitly empty SHA to skip validation', async () => {
    await openModal()
    expect(view.get('label[for="embedder-sha256"]').text()).toContain('可选，留空跳过校验')
    await view.get('#embedder-sha256').setValue('   ')
    await submit().trigger('click')
    await flushPromises()
    expect(setCalls()).toEqual([['anima_set_embedder', { input: { model: 'bge-small-zh', sha256: '' } }]])
  })
})
