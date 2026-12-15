import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import MessageComposer from '@/components/MessageComposer.vue'
import type { ComposerAttachment } from '@/composables/useComposerAttachments'

const imageAttachment = (id = 'a1'): ComposerAttachment => ({
  id,
  kind: 'image',
  previewUrl: `asset://${id}.png`,
  token: '[image:sha256:0000000000000000000000000000000000000000000000000000000000000000]',
})

describe('MessageComposer 附件与粘贴', () => {
  it('有附件无文字也能发送（Enter 与按钮）', async () => {
    const w = mount(MessageComposer, { props: { modelValue: '', attachments: [imageAttachment()] } })
    const send = w.find('.composer-send')
    expect(send.attributes('disabled')).toBeUndefined()
    await w.find('textarea').trigger('keydown', { key: 'Enter' })
    expect(w.emitted('send')).toHaveLength(1)
  })

  it('无文字无附件时发送禁用且 Enter 不触发', async () => {
    const w = mount(MessageComposer, { props: { modelValue: '   ' } })
    expect(w.find('.composer-send').attributes('disabled')).toBeDefined()
    await w.find('textarea').trigger('keydown', { key: 'Enter' })
    expect(w.emitted('send')).toBeUndefined()
  })

  it('渲染图片缩略图与删除/预览事件', async () => {
    const att = imageAttachment()
    const w = mount(MessageComposer, { props: { modelValue: '', attachments: [att] } })
    const img = w.find('.attachment-thumb img')
    expect(img.exists()).toBe(true)
    expect(img.attributes('src')).toBe(att.previewUrl)
    await w.find('.attachment-thumb').trigger('click')
    expect(w.emitted('previewAttachment')).toEqual([[att.previewUrl]])
    await w.find('.attachment-remove').trigger('click')
    expect(w.emitted('removeAttachment')).toEqual([[att.id]])
  })

  it('渲染视频芯片与删除按钮', async () => {
    const att: ComposerAttachment = {
      id: 'v1',
      kind: 'video',
      previewUrl: 'asset://v1.mp4',
      token: '[video](asset://v1.mp4)',
    }
    const w = mount(MessageComposer, { props: { modelValue: '', attachments: [att] } })
    expect(w.find('.attachment-video').exists()).toBe(true)
    expect(w.find('.attachment-thumb').exists()).toBe(false)
    await w.find('.attachment-remove').trigger('click')
    expect(w.emitted('removeAttachment')).toEqual([['v1']])
  })

  it('粘贴剪贴板图片触发 pasteFiles，且无纯文本时阻止默认粘贴', async () => {
    const w = mount(MessageComposer, { props: { modelValue: '' } })
    const file = new File([new Uint8Array([1, 2, 3])], 'paste.png', { type: 'image/png' })
    const ev = new Event('paste', { bubbles: true, cancelable: true })
    Object.defineProperty(ev, 'clipboardData', {
      value: {
        items: [{ kind: 'file', type: 'image/png', getAsFile: () => file }],
        files: [],
        getData: () => '',
      },
    })
    w.find('textarea').element.dispatchEvent(ev)
    await w.vm.$nextTick()
    expect(w.emitted('pasteFiles')).toEqual([[[file]]])
    expect(ev.defaultPrevented).toBe(true)
  })

  it('剪贴板同时有纯文本时不阻止默认粘贴，但仍触发 pasteFiles', async () => {
    const w = mount(MessageComposer, { props: { modelValue: '' } })
    const file = new File([new Uint8Array([1])], 'paste.png', { type: 'image/png' })
    const ev = new Event('paste', { bubbles: true, cancelable: true })
    Object.defineProperty(ev, 'clipboardData', {
      value: {
        items: [],
        files: [file],
        getData: () => 'hello',
      },
    })
    w.find('textarea').element.dispatchEvent(ev)
    await w.vm.$nextTick()
    expect(w.emitted('pasteFiles')).toEqual([[[file]]])
    expect(ev.defaultPrevented).toBe(false)
  })
})
