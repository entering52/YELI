<script setup lang="ts">
// 生成媒体渲染（media part → 图墙/单图 + 灯箱）。
// 数据源是 media://generated 事件的载荷（宽高等为**供应商实际返回值**），
// URL 经 useImageRefs 按 id 解析——绝不手拼 asset:// 路径（asset scope 与
// 路径规整都在那边，见 composables/useImageRefs.ts）。
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import type { MediaAsset, MediaPart } from '@/core/chatFlow'
import { mediaCapabilityLabel } from '@/core/chatFlow'
import { useImageRefUrl } from '@/composables/useImageRefs'

const props = defineProps<{
  /** 一次生成产出的资产集合（同能力同批次） */
  media: MediaPart
}>()

/** 解析态 url：undefined=解析中 / null=资源已失效 / string=asset URL。
 *  不预热 rememberImageRef：事件载荷与 DB parts 都只有 id 没有路径，回查是唯一来源；
 *  而 Rust 侧先落盘再广播事件，所以按 id 查必命中（不存在「文件还没写就解析」的竞态）。 */
const items = computed(() =>
  props.media.assets.map(a => ({ asset: a, url: useImageRefUrl(a.id) })),
)

const batchLabel = computed(() => mediaCapabilityLabel(props.media.capability))
const unit = computed(() => (items.value.some(i => i.asset.kind === 'video') ? '个' : '张'))

const fmtBytes = (n: number): string => {
  if (!Number.isFinite(n) || n <= 0) return '0 B'
  if (n < 1024) return `${n} B`
  const kb = n / 1024
  if (kb < 1024) return `${kb < 10 ? kb.toFixed(1) : Math.round(kb)} KB`
  return `${(kb / 1024).toFixed(1)} MB`
}

/** 真实尺寸：后端回报缺失时只说「尺寸未知」，绝不用请求参数冒充结果 */
const dimsOf = (a: MediaAsset): string =>
  typeof a.width === 'number' && typeof a.height === 'number' && a.width > 0 && a.height > 0
    ? `${a.width}×${a.height}`
    : '尺寸未知'

const durationOf = (a: MediaAsset): string | null =>
  typeof a.durationSecs === 'number' && a.durationSecs > 0 ? `${a.durationSecs.toFixed(1)}s` : null

const extOf = (a: MediaAsset): string => {
  const sub = a.mediaType.split('/')[1] ?? ''
  return /^[A-Za-z0-9]{1,8}$/.test(sub) ? sub.toLowerCase() : 'bin'
}
const fileNameOf = (a: MediaAsset, i: number): string => {
  const hex = a.id.includes(':') ? a.id.split(':')[1] : a.id
  return `media-${i + 1}-${hex.slice(0, 8)}.${extOf(a)}`
}

// ── 灯箱：在本 part 的资产间左右翻页 ──
// 用 Teleport 到 body：消息行有 content-visibility:auto（含 contain:paint），
// 会把 fixed 定位的后代当包含块并随离屏跳过渲染——灯箱留在行内会跟着消息滚没。
const openIndex = ref<number | null>(null)
const isOpen = computed(() => openIndex.value !== null)
const current = computed(() =>
  openIndex.value === null ? null : items.value[openIndex.value] ?? null,
)
const openAt = (i: number) => { openIndex.value = i }
const closeLightbox = () => { openIndex.value = null }
const step = (d: number) => {
  const n = items.value.length
  if (openIndex.value === null || n < 2) return
  openIndex.value = (openIndex.value + d + n) % n
}
const onKeydown = (e: KeyboardEvent) => {
  if (e.key === 'Escape') closeLightbox()
  else if (e.key === 'ArrowRight') step(1)
  else if (e.key === 'ArrowLeft') step(-1)
}
watch(isOpen, (v) => {
  if (v) window.addEventListener('keydown', onKeydown)
  else window.removeEventListener('keydown', onKeydown)
})
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown)
  closeLightbox()
})
</script>

<template>
  <div class="media-part">
    <div v-if="!items.length" class="media-empty">
      {{ media.error ? '生成失败' : '本次生成没有可用资产' }}
    </div>

    <!-- >1 张走网格（横向铺，不竖着堆一列），1 张走单图 -->
    <div
      v-else
      class="media-body"
      :class="items.length > 1 ? 'media-grid' : 'media-single'"
      :data-count="items.length"
    >
      <p v-if="items.length > 1" class="media-batch">{{ batchLabel }} · {{ items.length }} {{ unit }}</p>
      <div v-for="(it, i) in items" :key="it.asset.id" class="media-tile">
        <button
          v-if="it.asset.kind === 'image' && it.url"
          class="media-frame"
          type="button"
          :aria-label="`放大第 ${i + 1} 张`"
          @click="openAt(i)"
        >
          <img :src="it.url" class="media-img" draggable="false" :alt="`${batchLabel} 第 ${i + 1} 张`" />
        </button>
        <video
          v-else-if="it.asset.kind === 'video' && it.url"
          :src="it.url"
          class="media-video"
          controls
          preload="metadata"
        ></video>
        <span v-else-if="it.url === null" class="media-missing">
          {{ it.asset.kind === 'video' ? '视频已失效' : '图片已失效' }}
        </span>
        <span v-else class="media-loading" role="status" aria-label="加载中"></span>

        <div class="media-meta">
          <span>{{ dimsOf(it.asset) }}</span>
          <span class="meta-dot">·</span>
          <span>{{ fmtBytes(it.asset.bytes) }}</span>
          <template v-if="durationOf(it.asset)">
            <span class="meta-dot">·</span>
            <span>{{ durationOf(it.asset) }}</span>
          </template>
          <button
            v-if="it.asset.kind === 'video' && it.url"
            class="media-zoom-btn"
            type="button"
            @click="openAt(i)"
          >放大</button>
        </div>
      </div>
    </div>

    <p v-if="media.error" class="media-error">{{ media.error }}</p>

    <Teleport to="body">
      <div v-if="current" class="media-lightbox" role="dialog" aria-modal="true" @click.self="closeLightbox">
        <span v-if="items.length > 1" class="lb-counter">{{ (openIndex ?? 0) + 1 }} / {{ items.length }}</span>
        <button class="lb-nav lb-prev" type="button" aria-label="上一张" :disabled="items.length < 2" @click="step(-1)">‹</button>
        <img
          v-if="current.asset.kind === 'image' && current.url"
          :src="current.url"
          class="lb-media"
          @click.stop
        />
        <video
          v-else-if="current.asset.kind === 'video' && current.url"
          :src="current.url"
          class="lb-media"
          controls
          autoplay
          @click.stop
        ></video>
        <span v-else class="lb-missing" @click.stop>资源已失效</span>
        <button class="lb-nav lb-next" type="button" aria-label="下一张" :disabled="items.length < 2" @click="step(1)">›</button>
        <div class="lb-bar" @click.stop>
          <span class="lb-name">{{ fileNameOf(current.asset, openIndex ?? 0) }}</span>
          <span class="lb-meta">{{ dimsOf(current.asset) }} · {{ fmtBytes(current.asset.bytes) }}</span>
          <a
            v-if="current.url"
            class="lb-download"
            :href="current.url"
            :download="fileNameOf(current.asset, openIndex ?? 0)"
          >下载</a>
        </div>
        <button class="lb-close" type="button" aria-label="关闭预览" @click="closeLightbox">✕</button>
      </div>
    </Teleport>
  </div>
</template>

<style scoped>
.media-part { display: flex; flex-direction: column; gap: 6px; max-width: 520px; }
.media-empty {
  font-size: 11.5px; color: var(--text-tertiary); font-style: italic;
  padding: 6px 10px;
  border: 0.5px dashed var(--border-subtle);
  border-radius: var(--radius-md);
}
.media-body { display: flex; flex-direction: column; gap: 8px; }
.media-batch {
  margin: 0; font-size: 10.5px; color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}

/* 多图网格：auto-fill 让窄窗自然掉到一列，不需要 JS 算列数 */
.media-grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(148px, 1fr)); gap: 8px; }
.media-grid .media-batch { grid-column: 1 / -1; }
.media-tile {
  display: flex; flex-direction: column; gap: 4px; min-width: 0;
  background: var(--clr-surface-container-low);
  border: 0.5px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  padding: 6px;
}
.media-frame {
  display: block; padding: 0; border: none; background: transparent;
  cursor: zoom-in; border-radius: var(--radius-md); overflow: hidden;
}
.media-img { width: 100%; height: 148px; object-fit: cover; display: block; border-radius: var(--radius-md); }
.media-single .media-img { height: auto; max-height: 340px; object-fit: contain; }
.media-video { width: 100%; max-height: 340px; border-radius: var(--radius-md); background: #000; display: block; }
.media-missing {
  display: flex; align-items: center; justify-content: center;
  min-height: 72px; font-size: 11.5px; font-style: italic; color: var(--text-tertiary);
}
.media-loading {
  display: block; height: 148px; border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--text-tertiary) 10%, transparent);
  animation: media-pulse 1.4s ease-in-out infinite;
}
@keyframes media-pulse { 50% { opacity: 0.45; } }

.media-meta {
  display: flex; align-items: center; gap: 4px; flex-wrap: wrap;
  font-size: 10px; color: var(--text-tertiary); font-variant-numeric: tabular-nums;
}
.meta-dot { opacity: 0.6; }
.media-zoom-btn {
  margin-left: auto; padding: 1px 7px; border-radius: var(--radius-full);
  border: 0.5px solid var(--border-subtle); background: transparent;
  color: var(--text-secondary); font-size: 10px; font-family: inherit; cursor: pointer;
}
.media-zoom-btn:hover { color: var(--text-primary); background: var(--interactive-hover); }

.media-error {
  margin: 0; padding: 6px 10px; font-size: 11.5px; line-height: 1.5;
  border: 0.5px solid color-mix(in srgb, var(--status-danger) 35%, transparent);
  background: color-mix(in srgb, var(--status-danger) 8%, transparent);
  color: var(--status-danger);
  border-radius: var(--radius-md);
}

/* ── 灯箱 ── */
.media-lightbox {
  position: fixed; inset: 0; z-index: var(--z-lightbox);
  display: flex; align-items: center; justify-content: center;
  background: rgba(0, 0, 0, 0.85); cursor: pointer;
}
.lb-media { max-width: 88vw; max-height: 82vh; object-fit: contain; border-radius: var(--radius-lg); cursor: default; }
.lb-missing { color: var(--text-tertiary); font-size: 13px; }
.lb-counter {
  position: absolute; top: 18px; left: 50%; transform: translateX(-50%);
  padding: 2px 10px; border-radius: var(--radius-full);
  background: var(--clr-surface-container-low); color: var(--text-secondary);
  font-size: 11px; font-variant-numeric: tabular-nums;
}
.lb-nav {
  position: absolute; top: 50%; transform: translateY(-50%);
  width: 38px; height: 38px; border-radius: var(--radius-full);
  display: flex; align-items: center; justify-content: center;
  background: var(--clr-surface-container-low); border: 0.5px solid var(--border-subtle);
  color: var(--text-primary); font-size: 22px; line-height: 1; cursor: pointer;
}
.lb-nav:hover:not(:disabled) { background: var(--clr-surface-container-high, var(--clr-surface-container-low)); }
.lb-nav:disabled { opacity: 0.3; cursor: not-allowed; }
.lb-prev { left: 16px; }
.lb-next { right: 16px; }
.lb-close {
  position: absolute; top: 16px; right: 16px;
  width: 34px; height: 34px; border-radius: var(--radius-full);
  display: flex; align-items: center; justify-content: center;
  background: var(--clr-surface-container-low); border: none;
  color: var(--text-primary); font-size: 15px; cursor: pointer;
}
.lb-bar {
  position: absolute; bottom: 18px; left: 50%; transform: translateX(-50%);
  display: flex; align-items: center; gap: 10px;
  padding: 6px 12px; border-radius: var(--radius-full);
  background: var(--clr-surface-container-low);
  font-size: 11px; color: var(--text-secondary); white-space: nowrap;
}
.lb-name { font-family: var(--font-mono); }
.lb-meta { color: var(--text-tertiary); font-variant-numeric: tabular-nums; }
.lb-download {
  padding: 2px 10px; border-radius: var(--radius-full);
  color: var(--text-on-accent, var(--text-primary)); background: var(--interactive-primary);
  text-decoration: none; font-size: 11px;
}
@media (prefers-reduced-motion: reduce) {
  .media-loading { animation: none; }
}
</style>
