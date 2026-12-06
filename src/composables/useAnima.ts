import { ref, onUnmounted } from 'vue'
import {
  animaRemember,
  animaRecall,
  animaGetMood,
  animaReflect,
  animaWander,
  animaStats,
  animaGetEmbeddingStatus,
  animaStartReembed,
  animaStopReembed,
  animaSetEmbedder,
  onReembedProgress,
  onEmbedderStatus,
} from '@/api/anima'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import type {
  RecalledMemory,
  AnimaStats as AnimaStatsType,
  EmbeddingStatusResponse,
  ReembedProgressPayload,
  EmbedderStatusPayload,
} from '@/api/anima'

export function useAnima() {
  const mood = ref<{ valence: number; arousal: number; description: string }>({
    valence: 0,
    arousal: 0,
    description: '宁静',
  })
  const stats = ref<AnimaStatsType | null>(null)
  const lastRecall = ref<RecalledMemory[]>([])
  const loading = ref(false)
  const error = ref<string | null>(null)
  const embedStatus = ref<EmbeddingStatusResponse | null>(null)
  const reembedProgress = ref<ReembedProgressPayload | null>(null)
  const embedderLoading = ref(false)
  const embeddingStatusLoading = ref(false)
  const embedderError = ref<string | null>(null)

  let moodTimer: ReturnType<typeof setInterval> | null = null
  let statsTimer: ReturnType<typeof setInterval> | null = null
  /** 嵌入事件登记器（R47）：initEmbeddingEvents 登记，卸载统一释放；竞态安全 */
  let listeners = createUnlistenRegistry()

  async function remember(content: string, opts?: {
    memoryType?: 'Episodic' | 'Semantic' | 'Procedural' | 'Dream'
    valence?: number
    arousal?: number
    importance?: number
    tags?: string[]
  }) {
    loading.value = true
    error.value = null
    try {
      const mem = await animaRemember({
        content,
        memory_type: opts?.memoryType,
        valence: opts?.valence,
        arousal: opts?.arousal,
        importance: opts?.importance,
        tags: opts?.tags,
      })
      await refreshMood()
      return mem
    } catch (e) {
      error.value = String(e)
      throw e
    } finally {
      loading.value = false
    }
  }

  async function recall(query: string, topK?: number) {
    loading.value = true
    error.value = null
    try {
      lastRecall.value = await animaRecall(query, topK)
      await refreshMood()
      return lastRecall.value
    } catch (e) {
      error.value = String(e)
      throw e
    } finally {
      loading.value = false
    }
  }

  async function refreshMood() {
    try {
      mood.value = await animaGetMood()
    } catch (e) { console.warn('[anima] 取情绪失败，情绪面板保持上一次的值:', e); }
  }

  async function reflect() {
    loading.value = true
    error.value = null
    try {
      const text = await animaReflect()
      await refreshMood()
      return text
    } catch (e) {
      error.value = String(e)
      throw e
    } finally {
      loading.value = false
    }
  }

  async function wander(fromId: string, steps?: number) {
    loading.value = true
    error.value = null
    try {
      return await animaWander(fromId, steps)
    } catch (e) {
      error.value = String(e)
      throw e
    } finally {
      loading.value = false
    }
  }

  async function refreshStats() {
    try {
      stats.value = await animaStats()
    } catch (e) { console.warn('[anima] 取统计失败，统计面板保持上一次的值:', e); }
  }

  function startPolling() {
    stopPolling()
    refreshMood()
    refreshStats()
    refreshEmbeddingStatus()
    moodTimer = setInterval(refreshMood, 60000)
    statsTimer = setInterval(refreshStats, 120000)
  }

  function stopPolling() {
    if (moodTimer !== null) { clearInterval(moodTimer); moodTimer = null }
    if (statsTimer !== null) { clearInterval(statsTimer); statsTimer = null }
  }

  async function refreshEmbeddingStatus() {
    if (embeddingStatusLoading.value) return
    embeddingStatusLoading.value = true
    embedderError.value = null
    try {
      embedStatus.value = await animaGetEmbeddingStatus()
      // 刷新文件状态不应抹掉仍在运行的重嵌入进度。
      if (embedStatus.value.status !== 'reembedding') reembedProgress.value = null
    } catch (e) {
      embedderError.value = String(e)
    } finally {
      embeddingStatusLoading.value = false
    }
  }

  async function startReembed() {
    embedderLoading.value = true
    embedderError.value = null
    try {
      embedStatus.value = await animaStartReembed()
      return embedStatus.value
    } catch (e) {
      embedderError.value = String(e)
      throw e
    } finally {
      embedderLoading.value = false
    }
  }

  async function stopReembed() {
    try {
      const stopped = await animaStopReembed()
      if (stopped) await refreshEmbeddingStatus()
      return stopped
    } catch (e) {
      embedderError.value = String(e)
      throw e
    }
  }

  async function setEmbedder(model: string, sha256: string) {
    embedderLoading.value = true
    embedderError.value = null
    try {
      embedStatus.value = await animaSetEmbedder(model, sha256)
      return embedStatus.value
    } catch (e) {
      embedderError.value = String(e)
      throw e
    } finally {
      embedderLoading.value = false
    }
  }

  async function initEmbeddingEvents() {
    // 重入安全：释放上一轮登记（含尚未 resolve 的），再建新登记器
    listeners.dispose()
    listeners = createUnlistenRegistry()
    listeners.track(await onReembedProgress((p) => {
      reembedProgress.value = p
    }))
    listeners.track(await onEmbedderStatus((s: EmbedderStatusPayload) => {
      if (embedStatus.value) {
        embedStatus.value = { ...embedStatus.value, ...s, pending: embedStatus.value.pending, processed: embedStatus.value.processed }
      } else {
        // 事件不含目录/缺失文件，必须查询完整状态，不能伪造路径或就绪清单。
        void refreshEmbeddingStatus()
      }
    }))
  }

  onUnmounted(() => {
    stopPolling()
    listeners.dispose()
  })

  return {
    mood,
    stats,
    lastRecall,
    loading,
    error,
    embedStatus,
    reembedProgress,
    embedderLoading,
    embeddingStatusLoading,
    embedderError,
    remember,
    recall,
    reflect,
    wander,
    refreshMood,
    refreshStats,
    refreshEmbeddingStatus,
    startReembed,
    stopReembed,
    setEmbedder,
    initEmbeddingEvents,
    startPolling,
    stopPolling,
  }
}
