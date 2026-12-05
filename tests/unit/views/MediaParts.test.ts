// MediaParts 渲染契约：多图走网格、单图走单卡；尺寸/体积只报后端实际返回值；
// 点击开灯箱（本批资产内左右翻页 + 下载），失效引用显式降级，视频用 <video controls>。
import { describe, it, expect, vi, afterEach } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { nextTick } from 'vue'

vi.mock('@/composables/useImageRefs', () => ({
  useImageRefUrl: (id: string) => (id.includes('dead') ? null : `asset://media/${id.slice(7, 15)}`),
  rememberImageRef: vi.fn(),
}))

import MediaParts from '@/views/chat/MediaParts.vue'
import type { MediaAsset, MediaPart } from '@/core/chatFlow'

const asset = (over: Partial<MediaAsset> = {}): MediaAsset => ({
  id: `sha256:${'a'.repeat(64)}`,
  kind: 'image',
  mediaType: 'image/png',
  bytes: 4096,
  width: 1024,
  height: 768,
  ...over,
})

let wrapper: VueWrapper | null = null
const mountParts = (media: Partial<MediaPart> = {}) => {
  wrapper = mount(MediaParts, {
    props: { media: { capability: 'text_to_image', assets: [], ...media } as MediaPart },
  })
  return wrapper
}

afterEach(() => {
  wrapper?.unmount()
  wrapper = null
  document.body.innerHTML = ''
})

describe('MediaParts 布局', () => {
  it('单图 → media-single（无网格类），一张缩略图', () => {
    const w = mountParts({ assets: [asset()] })
    const body = w.find('.media-body')
    expect(body.classes()).toContain('media-single')
    expect(body.classes()).not.toContain('media-grid')
    expect(body.attributes('data-count')).toBe('1')
    expect(w.findAll('.media-img')).toHaveLength(1)
    expect(w.find('.media-batch').exists()).toBe(false)
  })

  it('多图 → media-grid 横向网格（不竖着堆一列），每张一个 tile', () => {
    const w = mountParts({
      assets: [
        asset({ id: `sha256:${'1'.repeat(64)}` }),
        asset({ id: `sha256:${'2'.repeat(64)}` }),
        asset({ id: `sha256:${'3'.repeat(64)}` }),
      ],
    })
    const body = w.find('.media-body')
    expect(body.classes()).toContain('media-grid')
    expect(body.attributes('data-count')).toBe('3')
    expect(w.findAll('.media-tile')).toHaveLength(3)
    expect(w.find('.media-batch').text()).toContain('3 张')
  })

  it('视频资产 → <video controls>，时长取自后端回报值', () => {
    const w = mountParts({
      assets: [asset({ kind: 'video', mediaType: 'video/mp4', durationSecs: 5.2, width: null, height: null })],
    })
    const video = w.find('video.media-video')
    expect(video.exists()).toBe(true)
    expect(video.attributes('controls')).toBeDefined()
    expect(w.find('.media-meta').text()).toContain('尺寸未知')
    expect(w.find('.media-meta').text()).toContain('5.2s')
  })

  it('尺寸/体积报的是载荷里的真实值（缺回报时说未知，不用 0 冒充）', () => {
    const w = mountParts({ assets: [asset({ width: 832, height: 1216, bytes: 1536 })] })
    const meta = w.find('.media-meta').text()
    expect(meta).toContain('832×1216')
    expect(meta).toContain('1.5 KB')
    const w2 = mountParts({ assets: [asset({ width: null, height: undefined })] })
    expect(w2.find('.media-meta').text()).toContain('尺寸未知')
  })

  it('解析失败的引用 → 图片已失效占位（不渲染破图标签）', () => {
    const w = mountParts({ assets: [asset({ id: `sha256:dead${'b'.repeat(60)}` })] })
    expect(w.find('.media-missing').text()).toContain('图片已失效')
    expect(w.find('img').exists()).toBe(false)
  })

  it('零资产 → 空态说明，不渲染网格', () => {
    const w = mountParts({ assets: [] })
    expect(w.find('.media-empty').exists()).toBe(true)
    expect(w.find('.media-body').exists()).toBe(false)
  })

  it('带 error 的 part → 失败说明可见（零资产时也留一行）', () => {
    const w = mountParts({ assets: [], error: '上游 503 queue_full' })
    expect(w.find('.media-error').text()).toContain('上游 503')
    expect(w.find('.media-empty').text()).toContain('生成失败')
  })
})

describe('MediaParts 灯箱', () => {
  it('点击缩略图开灯箱：可下载、可左右翻页、翻页在本批资产内循环', async () => {
    const w = mountParts({
      assets: [
        asset({ id: `sha256:${'a'.repeat(64)}`, mediaType: 'image/png' }),
        asset({ id: `sha256:${'b'.repeat(64)}`, mediaType: 'image/webp' }),
      ],
    })
    await w.findAll('.media-frame')[0].trigger('click')
    await flushPromises()
    const box = document.body.querySelector('.media-lightbox')
    expect(box).not.toBeNull()
    expect(box!.querySelector('.lb-counter')?.textContent).toBe('1 / 2')
    expect(box!.querySelector('img.lb-media')?.getAttribute('src')).toBe(`asset://media/${'a'.repeat(8)}`)
    const download = box!.querySelector('.lb-download')
    expect(download?.getAttribute('download')).toBe(`media-1-${'a'.repeat(8)}.png`)
    expect(download?.getAttribute('href')).toContain('asset://media/')

    box!.querySelector<HTMLButtonElement>('.lb-next')!.click()
    await nextTick()
    expect(document.body.querySelector('.lb-counter')?.textContent).toBe('2 / 2')
    expect(document.body.querySelector('.lb-download')?.getAttribute('download')).toBe(`media-2-${'b'.repeat(8)}.webp`)
    // 末尾再前进 → 回到第一张（本批循环，不出批）
    document.body.querySelector<HTMLButtonElement>('.lb-next')!.click()
    await nextTick()
    expect(document.body.querySelector('.lb-counter')?.textContent).toBe('1 / 2')
  })

  it('键盘 ←/→/Esc 控制灯箱，Esc 后节点从 body 移除', async () => {
    const w = mountParts({
      assets: [asset({ id: `sha256:${'a'.repeat(64)}` }), asset({ id: `sha256:${'b'.repeat(64)}` })],
    })
    await w.findAll('.media-frame')[0].trigger('click')
    await flushPromises()
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight' }))
    await nextTick()
    expect(document.body.querySelector('.lb-counter')?.textContent).toBe('2 / 2')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await nextTick()
    expect(document.body.querySelector('.media-lightbox')).toBeNull()
  })

  it('单图批：禁用翻页按钮但仍可打开与关闭', async () => {
    const w = mountParts({ assets: [asset()] })
    await w.find('.media-frame').trigger('click')
    await flushPromises()
    const box = document.body.querySelector('.media-lightbox')!
    expect(box.querySelector('.lb-counter')).toBeNull()
    expect(box.querySelector<HTMLButtonElement>('.lb-next')!.disabled).toBe(true)
    box.querySelector<HTMLButtonElement>('.lb-close')!.click()
    await nextTick()
    expect(document.body.querySelector('.media-lightbox')).toBeNull()
  })
})
