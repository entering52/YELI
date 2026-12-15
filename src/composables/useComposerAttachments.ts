// 输入框待发送附件（图片/视频）状态与入场（2026-12-15）：
// 选图/粘贴图片 → 统一入场（imageAdmit / imageAdmitBytes）→ pendingAttachments；
// 发送时由视图把正文与 token 组合，不再往输入框文本里拼 [image:...] / [video](...)。
import { ref } from 'vue'
import { open } from '@tauri-apps/plugin-dialog'
import { attachmentsCopy, imageAdmit, imageAdmitBytes } from '@/api/fs'
import { rememberImageRef, toAssetUrl } from '@/composables/useImageRefs'

export interface ComposerAttachment {
  id: string
  kind: 'image' | 'video'
  previewUrl: string
  token: string
}

/** 组合最终发送内容：正文 + 附件引用 token（各占一行；空正文时只发 token） */
export function composeMessageWithAttachments(body: string, attachments: ComposerAttachment[]): string {
  const text = body.trim()
  const tokens = attachments.map(a => a.token).filter(Boolean)
  return [text, ...tokens].filter(Boolean).join('\n')
}

function newAttachmentId(): string {
  return crypto.randomUUID()
}

function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => {
      const result = typeof reader.result === 'string' ? reader.result : ''
      const comma = result.indexOf(',')
      resolve(comma >= 0 ? result.slice(comma + 1) : result)
    }
    reader.onerror = () => reject(reader.error ?? new Error('读取图片文件失败'))
    reader.readAsDataURL(file)
  })
}

export function useComposerAttachments() {
  const pendingAttachments = ref<ComposerAttachment[]>([])

  const addImageRef = (refInfo: { id: string; path: string }) => {
    rememberImageRef(refInfo.id, refInfo.path)
    pendingAttachments.value.push({
      id: newAttachmentId(),
      kind: 'image',
      previewUrl: toAssetUrl(refInfo.path),
      token: `[image:${refInfo.id}]`,
    })
  }

  const handleAttachMedia = async () => {
    try {
      const selected = await open({
        multiple: false,
        filters: [{ name: 'Media', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'mp4', 'webm'] }],
      })
      if (!selected || typeof selected !== 'string') return
      if (/\.(mp4|webm)$/i.test(selected)) {
        const dest = await attachmentsCopy(selected)
        const url = toAssetUrl(dest)
        pendingAttachments.value.push({
          id: newAttachmentId(),
          kind: 'video',
          previewUrl: url,
          token: `[video](${url})`,
        })
      } else {
        addImageRef(await imageAdmit(selected))
      }
    } catch (err) {
      console.error('选择文件失败:', err)
    }
  }

  const handlePasteFiles = async (files: File[]) => {
    for (const file of files) {
      if (!file.type.startsWith('image/')) continue
      try {
        const dataBase64 = await fileToBase64(file)
        addImageRef(await imageAdmitBytes(dataBase64))
      } catch (err) {
        console.error('粘贴图片失败:', err)
      }
    }
  }

  const removeAttachment = (id: string) => {
    pendingAttachments.value = pendingAttachments.value.filter(a => a.id !== id)
  }

  const clearAttachments = () => {
    pendingAttachments.value = []
  }

  return {
    pendingAttachments,
    handleAttachMedia,
    handlePasteFiles,
    removeAttachment,
    clearAttachments,
  }
}
