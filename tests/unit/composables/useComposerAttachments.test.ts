import { describe, it, expect, vi, beforeEach } from 'vitest'

const mocks = vi.hoisted(() => ({
  open: vi.fn(),
  imageAdmit: vi.fn(),
  imageAdmitBytes: vi.fn(),
  attachmentsCopy: vi.fn(),
  rememberImageRef: vi.fn(),
}))
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: mocks.open }))
vi.mock('@/api/fs', () => ({
  imageAdmit: mocks.imageAdmit,
  imageAdmitBytes: mocks.imageAdmitBytes,
  attachmentsCopy: mocks.attachmentsCopy,
}))
vi.mock('@/composables/useImageRefs', () => ({
  rememberImageRef: mocks.rememberImageRef,
  toAssetUrl: (p: string) => `asset://${p}`,
}))

import { composeMessageWithAttachments, useComposerAttachments } from '@/composables/useComposerAttachments'

const refResult = (id: string) => ({
  id: `sha256:${id}`,
  path: `C:/app/attachments/img/${id}.png`,
  mediaType: 'image/png',
  bytes: 10,
  width: 2,
  height: 2,
})

describe('useComposerAttachments', () => {
  beforeEach(() => {
    for (const fn of Object.values(mocks)) fn.mockReset()
  })

  it('粘贴图片：FileReader → base64 → imageAdmitBytes 并生成附件 token', async () => {
    mocks.imageAdmitBytes.mockResolvedValue(refResult('abc'))
    const { pendingAttachments, handlePasteFiles } = useComposerAttachments()
    const file = new File([new Uint8Array([1, 2, 3])], 'x.png', { type: 'image/png' })
    await handlePasteFiles([file])
    expect(mocks.imageAdmitBytes).toHaveBeenCalledTimes(1)
    expect(mocks.imageAdmitBytes.mock.calls[0][0]).toBe('AQID')
    expect(mocks.rememberImageRef).toHaveBeenCalledWith('sha256:abc', 'C:/app/attachments/img/abc.png')
    expect(pendingAttachments.value).toHaveLength(1)
    expect(pendingAttachments.value[0]).toMatchObject({
      kind: 'image',
      previewUrl: 'asset://C:/app/attachments/img/abc.png',
      token: '[image:sha256:abc]',
    })
  })

  it('选图：图片走 imageAdmit，视频走 attachmentsCopy', async () => {
    mocks.open.mockResolvedValueOnce('C:/tmp/a.png')
    mocks.imageAdmit.mockResolvedValueOnce(refResult('img'))
    const { pendingAttachments, handleAttachMedia } = useComposerAttachments()
    await handleAttachMedia()
    expect(pendingAttachments.value[0]).toMatchObject({
      kind: 'image',
      token: '[image:sha256:img]',
    })

    mocks.open.mockResolvedValueOnce('C:/tmp/b.mp4')
    mocks.attachmentsCopy.mockResolvedValueOnce('C:/app/attachments/b.mp4')
    await handleAttachMedia()
    expect(pendingAttachments.value[1]).toMatchObject({
      kind: 'video',
      previewUrl: 'asset://C:/app/attachments/b.mp4',
      token: '[video](asset://C:/app/attachments/b.mp4)',
    })
  })

  it('removeAttachment 按 id 移除，composeMessageWithAttachments 组合正文与 token', () => {
    const { pendingAttachments, removeAttachment } = useComposerAttachments()
    const att = { id: 'x', kind: 'image' as const, previewUrl: 'u', token: '[image:sha256:x]' }
    pendingAttachments.value = [att, { ...att, id: 'y' }]
    removeAttachment('x')
    expect(pendingAttachments.value.map(a => a.id)).toEqual(['y'])
    expect(composeMessageWithAttachments('  你好  ', [att])).toBe('你好\n[image:sha256:x]')
    expect(composeMessageWithAttachments('', [att])).toBe('[image:sha256:x]')
    expect(composeMessageWithAttachments('hi', [])).toBe('hi')
  })
})
