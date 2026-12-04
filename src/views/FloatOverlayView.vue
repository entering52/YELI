<script setup lang="ts">
// L6 presentation: payload-driven float window; no config permission is required.
import { ref, onMounted, onUnmounted } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { listen } from '@tauri-apps/api/event'
import { invoke, convertFileSrc } from '@tauri-apps/api/core'
import { applyTheme } from '@/core/theme'
import { EVENT, type FloatShowPayload } from '@/types/events'
import { useTauriEvents } from '@/composables/useTauriEvents'

const currentWindow = getCurrentWindow()
const visible = ref(false)
const content = ref('')
const style = ref<'notice' | 'conversation' | 'workspace' | 'presence' | 'sticker'>('notice')
const image = ref('')
const renderKey = ref(0)
let hideTimer: ReturnType<typeof setTimeout> | null = null
let transitionTimer: ReturnType<typeof setTimeout> | null = null

function show(p: FloatShowPayload) {
  applyTheme(p.theme ?? 'dark')
  content.value = p.content
  // 内置表情 = 同源静态路径（/stickers/*.png）；用户表情 = app_data/stickers 绝对路径，
  // 经 asset 协议渲染（可读取范围由 float-overlay capability 的 fs:scope 限定）。
  // 带协议头的值（http:、asset: 等）一律不接受——image 只由 Rust send_sticker 生成。
  const raw = typeof p.image === 'string' ? p.image : ''
  if (/^\/stickers\/[\w-]+\.png$/.test(raw)) {
    image.value = raw
  } else if (raw && !/^[a-z][a-z0-9+.-]*:\/\//i.test(raw)) {
    image.value = convertFileSrc(raw)
  } else {
    image.value = ''
  }
  style.value = (['notice', 'conversation', 'workspace', 'presence', 'sticker'].includes(p.style)
    ? p.style
    : 'notice') as typeof style.value
  renderKey.value += 1
  visible.value = true
  scheduleHide(p.durationSecs)
}

function scheduleHide(durationSecs: number) {
  if (hideTimer) clearTimeout(hideTimer)
  if (transitionTimer) clearTimeout(transitionTimer)
  hideTimer = setTimeout(() => {
    visible.value = false
    transitionTimer = setTimeout(() => {
      void currentWindow.hide().catch(e => console.warn('[FloatOverlay] hide failed:', e))
    }, 260)
  }, Math.max(1, durationSecs) * 1000)
}

// 订阅 float://show（订阅生命周期经 useTauriEvents 收口，卸载必释放）
useTauriEvents(() => [
  listen<FloatShowPayload>(EVENT.FLOAT_SHOW, (event) => {
    show(event.payload)
  }),
])

onMounted(async () => {
  // Recover a payload emitted before this webview finished loading.
  try {
    const pending = await invoke<FloatShowPayload | null>('get_pending_float')
    if (pending) show(pending)
  } catch (e) {
    console.warn('[FloatOverlay] get_pending_float failed:', e)
  }
})

onUnmounted(() => {
  if (hideTimer) clearTimeout(hideTimer)
  if (transitionTimer) clearTimeout(transitionTimer)
})
</script>

<template>
  <div class="float-root" :class="`style-${style}`">
    <div v-if="style === 'presence'" class="presence-dot" :class="{ shown: visible }" aria-label="夜璃在线">
      <span class="presence-core"></span>
    </div>
    <div v-else-if="style === 'sticker' && image" :key="renderKey" class="sticker-card" :class="{ shown: visible }" role="img" :aria-label="content">
      <img class="sticker-img" :src="image" :alt="content" draggable="false" />
    </div>
    <div v-else :key="renderKey" class="notice-card" :class="{ shown: visible }" role="status">
      <div class="card-body">
        <div v-if="style !== 'notice'" class="card-avatar" aria-hidden="true">夜</div>
        <div class="card-text" :class="{ mono: style === 'workspace' }">{{ content }}</div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.float-root { width: 100%; height: 100%; box-sizing: border-box; padding: 20px; display: flex; align-items: center; justify-content: center; background: transparent; overflow: hidden; }
.notice-card { width: 100%; height: 100%; box-sizing: border-box; border: 1px solid var(--border-default); border-radius: 8px; background: var(--clr-surface-container-lowest); box-shadow: var(--shadow-md); color: var(--text-primary); font-family: var(--font-family-primary); opacity: 0; transform: translateY(4px); transition: opacity 180ms ease, transform 180ms ease; }
.notice-card.shown { opacity: 1; transform: none; }
.card-body { display: flex; align-items: flex-start; gap: 16px; height: 100%; padding: 20px; box-sizing: border-box; }
.card-avatar { display: grid; place-items: center; width: 32px; height: 32px; flex: none; border: 1px solid var(--border-subtle); border-radius: 8px; background: var(--clr-surface-container-low); color: var(--text-secondary); font-size: 13px; font-weight: 600; }
.card-text { min-width: 0; color: var(--text-primary); font-size: 13px; line-height: 1.7; overflow: hidden; display: -webkit-box; -webkit-box-orient: vertical; word-break: break-word; letter-spacing: 0; }
.style-notice .card-body { align-items: center; padding: 12px 16px; }
.style-notice .card-text { -webkit-line-clamp: 2; }
.style-conversation .card-text { -webkit-line-clamp: 8; }
.style-workspace .card-text { -webkit-line-clamp: 14; font-family: var(--font-mono); white-space: pre-wrap; }
.sticker-card { width: 100%; height: 100%; display: grid; place-items: center; opacity: 0; transform: translateY(4px) scale(0.96); transition: opacity 180ms ease, transform 180ms ease; }
.sticker-card.shown { opacity: 1; transform: none; }
.sticker-img { max-width: 100%; max-height: 100%; object-fit: contain; filter: drop-shadow(0 6px 14px rgb(0 0 0 / 0.25)); user-select: none; }
.presence-dot { position: relative; width: 20px; height: 20px; opacity: 0; transition: opacity 180ms ease; }
.presence-dot.shown { opacity: 1; }
.presence-core { position: absolute; inset: 0; border-radius: 50%; background: var(--text-primary); border: 3px solid var(--clr-surface-container-lowest); box-shadow: var(--shadow-sm); }
@media (prefers-reduced-motion: reduce) { .notice-card, .sticker-card { transform: none; transition: opacity 100ms ease; } }
</style>
