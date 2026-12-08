// MediaGenSettings：密钥哨兵与预设的写入边界（回归锚）。
// ① 掩码 ● 只是「已存密钥」的显示态，任何出口都不得当成真实 key 发出去；
// ② mediaSetConfig 的 payload 里连 apiKey 字段都不该存在（密钥走独立命令）；
// ③ 选预设是纯本地动作——填地址/建议模型，不发送也不写入任何密钥。
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'

const mocks = vi.hoisted(() => ({
  mediaGetConfig: vi.fn(),
  mediaSetConfig: vi.fn(),
  mediaSetApiKey: vi.fn(),
  mediaTestImage: vi.fn(),
}))

vi.mock('@/api/media', () => mocks)

import MediaGenSettings from '@/views/settings/MediaGenSettings.vue'
import type { MediaConfigView } from '@/api/media'

const MASK = '●'.repeat(48)

const configView = (over: Partial<MediaConfigView> = {}): MediaConfigView => ({
  image: {
    baseUrl: 'https://apihub.agnes-ai.com/v1',
    model: 'agnes-image-2.5-flash',
    kind: 'agnes',
    presetId: 'agnes',
    enabled: true,
    apiKeyExists: true,
    budget: { maxCallsPerDay: 20, maxImagesPerCall: 4, maxVideoSecondsPerDay: 0 },
  },
  video: {
    baseUrl: '',
    model: null,
    kind: null,
    presetId: null,
    enabled: false,
    apiKeyExists: false,
    budget: { maxCallsPerDay: 0, maxImagesPerCall: 0, maxVideoSecondsPerDay: 0 },
  },
  presets: [
    {
      id: 'agnes',
      label: 'Agnes AI',
      kind: 'agnes',
      imageBaseUrl: 'https://apihub.agnes-ai.com/v1',
      imageModels: ['agnes-image-2.5-flash', 'agnes-image-2.1-flash'],
      videoBaseUrl: 'https://video.agnes-ai.com/v1',
      videoModels: ['agnes-video-2.5-flash'],
    },
  ],
  ...over,
})

let wrapper: VueWrapper | null = null
async function mountLoaded(cfg: MediaConfigView | null = configView()): Promise<VueWrapper> {
  mocks.mediaGetConfig.mockResolvedValue(cfg)
  wrapper = mount(MediaGenSettings)
  await (wrapper.vm as unknown as { loadMediaConfig: () => Promise<void> }).loadMediaConfig()
  await flushPromises()
  return wrapper
}

const cards = (w: VueWrapper) => w.findAll('.media-card')

beforeEach(() => {
  mocks.mediaGetConfig.mockReset()
  mocks.mediaSetConfig.mockReset().mockResolvedValue(undefined)
  mocks.mediaSetApiKey.mockReset().mockResolvedValue(undefined)
  mocks.mediaTestImage.mockReset()
  wrapper?.unmount()
  wrapper = null
})

describe('MediaGenSettings 读取与呈现', () => {
  it('载入配置：两组表单按 view 填充，已存密钥以掩码哨兵呈现（真实 key 不下发）', async () => {
    const w = await mountLoaded()
    expect(mocks.mediaGetConfig).toHaveBeenCalledTimes(1)
    const [imageCard, videoCard] = cards(w)
    const imageText = imageCard.findAll('input[type="text"]')
    expect((imageText[0].element as HTMLInputElement).value).toBe('https://apihub.agnes-ai.com/v1')
    expect((imageText[1].element as HTMLInputElement).value).toBe('agnes-image-2.5-flash')
    expect((imageCard.find('input[type="password"]').element as HTMLInputElement).value).toBe(MASK)
    expect(imageCard.findAll('input[type="number"]').map(i => (i.element as HTMLInputElement).value))
      .toEqual(['20', '4'])
    // 两组互不串台：video 组是空配置
    expect((videoCard.findAll('input[type="text"]')[0].element as HTMLInputElement).value).toBe('')
    expect((videoCard.find('input[type="password"]').element as HTMLInputElement).value).toBe('')
  })

  it('预算输入按组拆开：图像组「调用次数 / 出图张数」，视频组「调用次数 / 视频秒数」（调用次数两组都有：后端 check_budget 对任何能力都检查它）', async () => {
    const base = configView()
    const w = await mountLoaded(configView({
      video: { ...base.video, budget: { maxCallsPerDay: 0, maxImagesPerCall: 0, maxVideoSecondsPerDay: 45 } },
    }))
    const [imageCard, videoCard] = cards(w)
    const labels = (c: ReturnType<typeof cards>[number]) => c.findAll('.budget-field label').map(l => l.text())
    expect(labels(imageCard)).toEqual(['每日最多调用次数', '单次最多出图张数'])
    expect(labels(videoCard)).toEqual(['每日最多调用次数', '每日最多视频秒数'])
    expect(videoCard.findAll('input[type="number"]').map(i => (i.element as HTMLInputElement).value)).toEqual(['0', '45'])
  })

  it('测试说明紧贴按钮行（在结果条之前），不再沉到卡片最底边', async () => {
    mocks.mediaTestImage.mockResolvedValue({ ok: true, message: '端点可达' })
    const w = await mountLoaded()
    const card = cards(w)[0]
    await card.find('.test-btn').trigger('click')
    await flushPromises()
    const kids = Array.from(card.element.children).map(el => el.className)
    const noteAt = kids.findIndex(c => c.includes('media-test-note'))
    const sectionAt = kids.findIndex(c => c.includes('test-section'))
    const resultAt = kids.findIndex(c => c.includes('test-result'))
    expect(noteAt).toBe(sectionAt + 1)
    expect(resultAt).toBe(noteAt + 1)
  })

  it('读取失败/降级不阻断挂载：表单停在空态', async () => {
    mocks.mediaGetConfig.mockRejectedValue(new Error('boom'))
    wrapper = mount(MediaGenSettings)
    await (wrapper.vm as unknown as { loadMediaConfig: () => Promise<void> }).loadMediaConfig()
    await flushPromises()
    expect(cards(wrapper)).toHaveLength(2)
    expect(mocks.mediaSetConfig).not.toHaveBeenCalled()
  })
})

describe('MediaGenSettings 保存：密钥哨兵绝不外泄', () => {
  it('未改动密钥（输入框仍是 ● 哨兵）→ 只写配置，不发密钥命令，payload 里没有 ●', async () => {
    const w = await mountLoaded()
    await cards(w)[0].find('.primary-btn').trigger('click')
    await flushPromises()

    expect(mocks.mediaSetConfig).toHaveBeenCalledTimes(1)
    const [group, patch] = mocks.mediaSetConfig.mock.calls[0]
    expect(group).toBe('image')
    expect(Object.keys(patch as Record<string, unknown>)).not.toContain('apiKey')
    expect(JSON.stringify(patch)).not.toContain('●')
    expect(patch).toMatchObject({
      baseUrl: 'https://apihub.agnes-ai.com/v1',
      model: 'agnes-image-2.5-flash',
      presetId: 'agnes',
      enabled: true,
      budget: { maxCallsPerDay: 20, maxImagesPerCall: 4, maxVideoSecondsPerDay: 0 },
    })
    expect(mocks.mediaSetApiKey).not.toHaveBeenCalled()
  })

  it('用户新输入的密钥按原值走独立命令；配置 payload 依旧不含密钥', async () => {
    const w = await mountLoaded()
    const card = cards(w)[0]
    // 哨兵是全串 ●：用户直接输入不会混进半截掩码
    await card.find('input[type="password"]').setValue('')
    await card.find('input[type="password"]').setValue('  sk-typed-123  ')
    await card.find('.primary-btn').trigger('click')
    await flushPromises()

    expect(mocks.mediaSetApiKey).toHaveBeenCalledTimes(1)
    expect(mocks.mediaSetApiKey.mock.calls[0]).toEqual(['image', 'sk-typed-123'])
    expect(JSON.stringify(mocks.mediaSetConfig.mock.calls[0][1])).not.toContain('●')
    expect(JSON.stringify(mocks.mediaSetConfig.mock.calls[0][1])).not.toContain('sk-typed-123')
  })

  it('部分编辑过的掩码（长度变了但全是 ●）视为「未改动」，不会被写进密钥链', async () => {
    const w = await mountLoaded()
    const card = cards(w)[0]
    await card.find('input[type="password"]').setValue('●'.repeat(47))
    await card.find('.primary-btn').trigger('click')
    await flushPromises()
    expect(mocks.mediaSetApiKey).not.toHaveBeenCalled()
  })

  it('视频组保存：未渲染的预算项带着配置里的原值一起写回（不被默默清零）', async () => {
    const base = configView()
    const w = await mountLoaded(configView({
      video: {
        ...base.video,
        baseUrl: 'https://video.agnes-ai.com/v1',
        budget: { maxCallsPerDay: 7, maxImagesPerCall: 3, maxVideoSecondsPerDay: 45 },
      },
    }))
    await cards(w)[1].find('.primary-btn').trigger('click')
    await flushPromises()
    const [group, patch] = mocks.mediaSetConfig.mock.calls[0]
    expect(group).toBe('video')
    expect((patch as { budget: unknown }).budget).toEqual({ maxCallsPerDay: 7, maxImagesPerCall: 3, maxVideoSecondsPerDay: 45 })
  })

  it('保存成功给按钮短暂确认反馈（.is-confirmed + 「已保存 ✓」），只落在点击的那一组', async () => {
    const w = await mountLoaded()
    const [imageCard, videoCard] = cards(w)
    await imageCard.find('.primary-btn').trigger('click')
    await flushPromises()
    expect(imageCard.find('.primary-btn').classes()).toContain('is-confirmed')
    expect(imageCard.find('.primary-btn').text()).toBe('已保存 ✓')
    expect(videoCard.find('.primary-btn').classes()).not.toContain('is-confirmed')
  })

  it('保存失败（配置降级）不确认：绝不虚报成功', async () => {
    mocks.mediaSetConfig.mockRejectedValue({ code: 'CONFIG_UNAVAILABLE', message: '配置存储不可用' })
    const w = await mountLoaded()
    const card = cards(w)[0]
    await card.find('.primary-btn').trigger('click')
    await flushPromises()
    expect(card.find('.primary-btn').classes()).not.toContain('is-confirmed')
    expect(card.find('.primary-btn').text()).toBe('保存')
    expect(card.find('.test-result').text()).toContain('保存失败')
  })

  it('Base URL 为空 → 保存前拦下，不发任何写命令', async () => {
    const w = await mountLoaded(configView())
    const card = cards(w)[1]
    expect((card.findAll('input[type="text"]')[0].element as HTMLInputElement).value).toBe('')
    await card.find('.primary-btn').trigger('click')
    await flushPromises()
    expect(mocks.mediaSetConfig).not.toHaveBeenCalled()
    expect(card.find('.test-result').text()).toContain('Base URL')
  })

  it('预算非整数/负数 → 本地校验拦住，不发请求', async () => {
    const w = await mountLoaded()
    const card = cards(w)[0]
    await card.findAll('input[type="number"]')[1].setValue('-3')
    await card.find('.primary-btn').trigger('click')
    await flushPromises()
    expect(mocks.mediaSetConfig).not.toHaveBeenCalled()
    expect(card.find('.test-result').text()).toContain('单次最多出图张数')
  })

  it('删除已存密钥：mediaSetApiKey 收到空串（= 删除语义）', async () => {
    const w = await mountLoaded()
    const card = cards(w)[0]
    await card.find('.manual-link').trigger('click')
    await flushPromises()
    expect(mocks.mediaSetApiKey).toHaveBeenCalledWith('image', '')
    expect((card.find('input[type="password"]').element as HTMLInputElement).value).toBe('')
  })
})

describe('MediaGenSettings 预设（纯本地）', () => {
  it('选预设 → 填地址与建议模型，密钥留空，且不发出任何写命令', async () => {
    const w = await mountLoaded(configView({
      image: { ...configView().image, presetId: null, baseUrl: '', model: '', apiKeyExists: false },
    }))
    const card = cards(w)[0]
    expect((card.find('input[type="password"]').element as HTMLInputElement).value).toBe('')

    await card.find('select').setValue('agnes')
    await flushPromises()

    const text = card.findAll('input[type="text"]')
    expect((text[0].element as HTMLInputElement).value).toBe('https://apihub.agnes-ai.com/v1')
    expect((text[1].element as HTMLInputElement).value).toBe('agnes-image-2.5-flash')
    expect((card.find('input[type="password"]').element as HTMLInputElement).value).toBe('')
    expect(mocks.mediaSetConfig).not.toHaveBeenCalled()
    expect(mocks.mediaSetApiKey).not.toHaveBeenCalled()
    // 预设的 kind/presetId 随表单一起进下一次保存的 patch（仍不含密钥）
    await card.find('.primary-btn').trigger('click')
    await flushPromises()
    expect(mocks.mediaSetConfig.mock.calls[0][1]).toMatchObject({ kind: 'agnes', presetId: 'agnes' })
    expect(mocks.mediaSetApiKey).not.toHaveBeenCalled()
  })

  it('切到「自定义」只清 presetId，不抹已填地址与密钥', async () => {
    const w = await mountLoaded()
    const card = cards(w)[0]
    await card.find('input[type="password"]').setValue('sk-keep')
    await card.find('select').setValue('')
    await flushPromises()
    expect((card.findAll('input[type="text"]')[0].element as HTMLInputElement).value).toBe('https://apihub.agnes-ai.com/v1')
    expect((card.find('input[type="password"]').element as HTMLInputElement).value).toBe('sk-keep')
    expect(mocks.mediaSetApiKey).not.toHaveBeenCalled()
  })
})

describe('MediaGenSettings 测试按钮', () => {
  it('图像组「测试」真发探针并回报产物尺寸/体积（后端实际值）', async () => {
    mocks.mediaTestImage.mockResolvedValue({
      ok: true,
      message: '已生成 1 张',
      assets: [{ id: 'sha256:x', mediaType: 'image/png', bytes: 2048, width: 1024, height: 768 }],
    })
    const w = await mountLoaded()
    const card = cards(w)[0]
    expect(card.find('.test-btn').text()).toBe('测试')
    await card.find('.test-btn').trigger('click')
    await flushPromises()
    expect(mocks.mediaTestImage).toHaveBeenCalledWith('image')
    expect(card.find('.test-result').classes()).toContain('success')
    expect(card.find('.media-assets').text()).toContain('1024×768')
  })

  it('视频组按钮是「连通性测试」且探针按 group=video 发出', async () => {
    mocks.mediaTestImage.mockResolvedValue({ ok: true, message: '端点可达' })
    const w = await mountLoaded(configView({
      video: { ...configView().video, baseUrl: 'https://video.agnes-ai.com/v1' },
    }))
    const card = cards(w)[1]
    expect(card.find('.test-btn').text()).toBe('连通性测试')
    await card.find('.test-btn').trigger('click')
    await flushPromises()
    expect(mocks.mediaTestImage).toHaveBeenCalledWith('video')
    expect(card.find('.test-result').text()).toContain('端点可达')
  })

  it('Base URL 为空 → 不做任何请求，直接给出行内错误', async () => {
    const w = await mountLoaded(configView({
      image: { ...configView().image, baseUrl: '  ', apiKeyExists: false },
    }))
    const card = cards(w)[0]
    await card.find('.test-btn').trigger('click')
    await flushPromises()
    expect(mocks.mediaTestImage).not.toHaveBeenCalled()
    expect(card.find('.test-result').classes()).toContain('error')
  })

  it('探针失败按 ok=false 呈现 errorKind 对应的服务端原因', async () => {
    mocks.mediaTestImage.mockResolvedValue({ ok: false, message: '401 unauthorized', errorKind: 'api_key' })
    const w = await mountLoaded()
    const card = cards(w)[0]
    await card.find('.test-btn').trigger('click')
    await flushPromises()
    expect(card.find('.test-result').classes()).toContain('error')
    expect(card.find('.test-result').text()).toContain('401 unauthorized')
  })
})

// 评审批次 87 的 B1：后端把"有一层问不到"作为第三个结果返回，但弹窗当时无条件显示
// 「已从系统密钥链删除密钥」⇒ 谎被挪到了 UI 这一层。下面两条各钉一个方向：
// 有警告 ⇒ 不许出现"已删除"、也不许把 apiKeyExists 翻成 false；无警告 ⇒ 才走成功态。
describe('MediaGenSettings 撤销密钥：三值结果必须反映到界面', () => {
  it('后端回"问不到"的文案 → 显示 warning，不出现"已从系统密钥链删除密钥"，哨兵仍在', async () => {
    const w = await mountLoaded()
    const card = cards(w)[0]
    mocks.mediaSetApiKey.mockResolvedValue(
      '已从可确认的位置清除，但以下位置当前问不到，无法证明那里没有副本 [image]：keyring: 不可用')
    await card.find('a.manual-link').trigger('click')
    await flushPromises()

    expect(mocks.mediaSetApiKey).toHaveBeenCalledWith('image', '')
    const result = card.find('.test-result')
    expect(result.exists()).toBe(true)
    expect(result.classes()).toContain('warning')
    expect(result.text()).toContain('密钥未确认完全清除')
    expect(card.text()).not.toContain('已从系统密钥链删除密钥')
    // apiKeyExists 没被翻掉 ⇒ 提示语仍是"密钥已存入系统密钥链"，掩码也还在输入框里
    expect(card.text()).toContain('密钥已存入系统密钥链')
    expect((card.find('input[type="password"]').element as HTMLInputElement).value).toBe(MASK)
  })

  it('后端确认清干净（回 null）→ 才是 success，且哨兵/已存状态一起落下', async () => {
    const w = await mountLoaded()
    const card = cards(w)[0]
    mocks.mediaSetApiKey.mockResolvedValue(null)
    await card.find('a.manual-link').trigger('click')
    await flushPromises()

    const result = card.find('.test-result')
    expect(result.classes()).toContain('success')
    expect(result.text()).toContain('已从系统密钥链删除密钥')
    expect((card.find('input[type="password"]').element as HTMLInputElement).value).toBe('')
  })
})
