<script setup lang="ts">
// L6 presentation: payload-driven float window; no config permission is required.
import { ref, nextTick, onMounted, onUnmounted } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { listen } from '@tauri-apps/api/event'
import { invoke, convertFileSrc } from '@tauri-apps/api/core'
import { applyTheme } from '@/core/theme'
import { EVENT, type FloatShowPayload } from '@/types/events'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'

const currentWindow = getCurrentWindow()
const visible = ref(false)
const content = ref('')
const style = ref<'notice' | 'conversation' | 'workspace' | 'presence' | 'sticker'>('notice')
const image = ref('')
const renderKey = ref(0)
let hideTimer: ReturnType<typeof setTimeout> | null = null
let transitionTimer: ReturnType<typeof setTimeout> | null = null
/** show() 代号：新弹窗到来时，上一次还在等图片/等 show() 的流程作废 */
let showSeq = 0
/** 最近一次显示的指纹：事件与 get_pending_float 在冷启动边缘可能各送来一次同一份载荷，只显示一次 */
let lastShown: { sig: string; at: number } | null = null

/** 等图片解码的上限：图片是同源静态资源，正常是缓存命中；超时只表示不再等，不阻塞弹窗 */
const IMAGE_WAIT_MS = 250
const DUPLICATE_WINDOW_MS = 2000

const sigOf = (p: FloatShowPayload) => `${p.style}|${p.content}|${p.image ?? ''}`

/** 内置表情 = 同源静态路径（/stickers/*.png）；用户表情 = app_data/stickers 绝对路径，
 *  经 asset 协议渲染（可读取范围由 float-overlay capability 的 fs:scope 限定）。
 *  带协议头的值（http:、asset: 等）一律不接受——image 只由 Rust 经 sticker 清单解析生成。 */
function resolveImage(p: FloatShowPayload): string {
  const raw = typeof p.image === 'string' ? p.image : ''
  if (/^\/stickers\/[\w-]+\.png$/.test(raw)) return raw
  if (raw && !/^[a-z][a-z0-9+.-]*:\/\//i.test(raw)) return convertFileSrc(raw)
  return ''
}

/** 预取并解码图片，让新卡片上屏时图片已就绪（不出现「文字先到、图后蹦出来」）。
 *  只靠 load/decode 事件 + 一个上限计时器：隐藏窗口里 rAF 可能永远不触发，绝不能等它。 */
function preloadImage(src: string): Promise<void> {
  if (!src || typeof Image === 'undefined') return Promise.resolve()
  return new Promise<void>((resolve) => {
    const img = new Image()
    const timer = setTimeout(resolve, IMAGE_WAIT_MS)
    const done = () => { clearTimeout(timer); resolve() }
    img.onload = done
    img.onerror = done
    img.src = src
    if (typeof img.decode === 'function') img.decode().then(done, done)
  })
}

/**
 * 显示一条浮窗。顺序是「先在隐藏的窗口里把新卡片提交完，再 show()，最后才淡入」：
 *   ① 写入新内容 + 图片，卡片以透明态（无 .shown）重建；
 *   ② await nextTick() 确认新卡片已提交到 DOM（再等图片解码，有上限）；
 *   ③ currentWindow.show()——此刻窗口里只有一张透明新卡片，不会露出旧内容或空白；
 *   ④ visible = true，卡片 opacity/transform 淡入。
 * Rust 在窗口就绪（已握手）时只发事件、不再自己 show()，窗口的显示权在这里。
 */
async function show(p: FloatShowPayload) {
  const seq = ++showSeq
  if (hideTimer) clearTimeout(hideTimer)
  if (transitionTimer) clearTimeout(transitionTimer)
  lastShown = { sig: sigOf(p), at: Date.now() }
  applyTheme(p.theme ?? 'dark')
  content.value = p.content
  image.value = resolveImage(p)
  style.value = (['notice', 'conversation', 'workspace', 'presence', 'sticker'].includes(p.style)
    ? p.style
    : 'notice') as typeof style.value
  visible.value = false
  renderKey.value += 1
  await nextTick()
  await preloadImage(image.value)
  if (seq !== showSeq) return
  try {
    await currentWindow.show()
  } catch (e) {
    console.warn('[FloatOverlay] show failed:', e)
  }
  if (seq !== showSeq) return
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

// 订阅 float://show（卸载必释放）。订阅**先于**握手：Rust 以 get_pending_float 被调用作为「监听已就绪」的信号，
// 之后的弹窗只发事件、不再暂存载荷。
const listeners = createUnlistenRegistry()

onMounted(async () => {
  // 定向监听本窗口 label：Rust 用 emit_to(slot_label) 投递，避免实例池其他浮窗串收同一事件。
  const registration = listen<FloatShowPayload>(
    EVENT.FLOAT_SHOW,
    (event) => { void show(event.payload) },
    { target: currentWindow.label },
  )
  listeners.track(registration)
  try {
    await registration
  } catch (e) {
    // 仍继续握手：让冷启动载荷走暂存路径（事件通道不可用时至少暂存的那一条能显示）
    console.warn('[FloatOverlay] float://show 订阅失败:', e)
  }
  // Recover a payload emitted before this webview finished loading（同时即就绪握手）。
  try {
    const pending = await invoke<FloatShowPayload | null>('get_pending_float')
    const duplicate = !!pending && !!lastShown && lastShown.sig === sigOf(pending)
      && Date.now() - lastShown.at < DUPLICATE_WINDOW_MS
    if (pending && !duplicate) void show(pending)
  } catch (e) {
    console.warn('[FloatOverlay] get_pending_float failed:', e)
  }
})

onUnmounted(() => {
  showSeq++
  listeners.dispose()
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
    <div v-else :key="renderKey" class="notice-card" :class="{ shown: visible, 'has-image': !!image }" role="status">
      <div class="card-body">
        <!-- 左图右文：图是装饰（文字已完整表达内容），固定宽高防布局抖动，加载失败直接收起 -->
        <img v-if="image" class="card-sticker" :src="image" alt="" aria-hidden="true" draggable="false" @error="image = ''" />
        <div class="card-text" :class="{ mono: style === 'workspace' }">{{ content }}</div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.float-root { width: 100%; height: 100%; box-sizing: border-box; padding: 20px; display: flex; align-items: center; justify-content: center; background: transparent; overflow: hidden; }

/* 卡片：退场（基础态）快、入场（.shown）慢且带轻微回弹；只动 opacity / transform，不用 transition: all */
.notice-card {
  width: 100%; height: 100%; box-sizing: border-box;
  border: 1px solid var(--border-default); border-radius: 14px;
  background: var(--clr-surface-container-lowest); box-shadow: var(--shadow-md);
  color: var(--text-primary); font-family: var(--font-family-primary);
  opacity: 0; transform: translateY(6px) scale(0.98);
  transition: opacity var(--duration-fast) var(--ease-in), transform var(--duration-fast) var(--ease-in);
}
.notice-card.shown {
  opacity: 1; transform: none;
  transition: opacity var(--duration-normal) var(--ease-out), transform var(--duration-normal) var(--ease-spring);
}

.card-body { display: flex; align-items: center; gap: 14px; height: 100%; padding: 14px 18px; box-sizing: border-box; }
.has-image .card-body { padding-left: 14px; }
.card-text { min-width: 0; flex: 1; color: var(--text-primary); font-size: 13px; line-height: 1.55; overflow: hidden; display: -webkit-box; -webkit-box-orient: vertical; word-break: break-word; letter-spacing: 0; }

/* 猫娘表情：固定宽高（不随图片加载抖动）、contain 不裁切、无方框，只有柔和投影；随卡片入场轻轻「落位」 */
.card-sticker {
  flex: none; width: 56px; height: 56px; object-fit: contain;
  filter: drop-shadow(var(--shadow-sm)); user-select: none;
  transform: scale(0.9);
  transition: transform var(--duration-normal) var(--ease-spring);
}
.notice-card.shown .card-sticker { transform: none; }

.style-notice .card-text { -webkit-line-clamp: 3; }
.style-conversation .card-body { align-items: flex-start; gap: 16px; padding: 18px 20px; }
.style-conversation .card-sticker { width: 68px; height: 68px; }
.style-conversation .card-text { -webkit-line-clamp: 8; font-size: 14px; line-height: 1.7; }
.style-workspace .card-body { align-items: flex-start; padding: 18px 20px; }
.style-workspace .card-sticker { align-self: flex-start; }
.style-workspace .card-text { -webkit-line-clamp: 14; font-family: var(--font-mono); white-space: pre-wrap; }

.sticker-card { width: 100%; height: 100%; display: grid; place-items: center; opacity: 0; transform: translateY(4px) scale(0.96); transition: opacity var(--duration-fast) var(--ease-in), transform var(--duration-fast) var(--ease-in); }
.sticker-card.shown { opacity: 1; transform: none; transition: opacity var(--duration-normal) var(--ease-out), transform var(--duration-normal) var(--ease-spring); }
.sticker-img { max-width: 100%; max-height: 100%; object-fit: contain; filter: drop-shadow(var(--shadow-md)); user-select: none; }

.presence-dot { position: relative; width: 20px; height: 20px; opacity: 0; transition: opacity var(--duration-fast) var(--ease-in); }
.presence-dot.shown { opacity: 1; transition: opacity var(--duration-normal) var(--ease-out); }
.presence-core { position: absolute; inset: 0; border-radius: 50%; background: var(--text-primary); border: 3px solid var(--clr-surface-container-lowest); box-shadow: var(--shadow-sm); }

@media (prefers-reduced-motion: reduce) {
  .notice-card, .notice-card.shown, .sticker-card, .sticker-card.shown { transform: none; transition: opacity var(--duration-instant) linear; }
  .card-sticker, .notice-card.shown .card-sticker { transform: none; transition: none; }
  .presence-dot, .presence-dot.shown { transition: opacity var(--duration-instant) linear; }
}
</style>
