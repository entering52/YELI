<script setup lang="ts">
import { ref, watch, onMounted, onUnmounted } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { listen } from '@tauri-apps/api/event'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { useRustConfig } from '@/composables/useRustConfig'
import { EVENT } from '@/types/events'
import { useLive2D } from '@/composables/useLive2D'
import { useChat } from '@/composables/useChat'
import { useTTS } from '@/composables/useTTS'
import { useRecorder } from '@/composables/useRecorder'
import { useDrag } from '@/composables/useDrag'
import { useVisibilityTicker } from '@/composables/useVisibilityTicker'
import { getIpcBridge } from '@/core/ipc'
import { setClickThrough } from '@/api/window'
import { isConfigDegradedError } from '@/api/rpc'
import { WINDOW_LABELS } from '@/core/windowLabels'
import { activateWindowSafely } from '@/core/windowGuard'
import { testModelHitCss } from '@/live2d/hit-test'
import { useEmotionExpression } from '@/composables/useEmotionExpression'
import { broadcastEmotion } from '@/api/emotion'
import { onDpiChanged } from '@/api/events'
import type { ModelLoadState } from '@/live2d/index'
import ConfigDegradedBanner from '@/components/ConfigDegradedBanner.vue'
import SpeechBubble from '@/components/SpeechBubble.vue'
import { useDeskPetBubble } from '@/composables/useDeskPetBubble'
import { useClickThroughGate } from '@/composables/useClickThroughGate'

const appWindow = getCurrentWindow()

// ── Composables ──
const { live2dCanvas, getManager, loadRegistry, initEngine, setupModelChangeListener } = useLive2D()
const { chatInputText, sendMessage, triggerSpeechBubble, liveText, liveEntryId, bubbleMessage, clearBubbleMessage } = useChat()
// 气泡：本窗口提示/语音回合 + hub 转发回合的回流（正在思考 → 流式 → 终态自动收起）
const deskBubble = useDeskPetBubble({ liveText, liveEntryId, bubbleMessage, clearBubbleMessage })
// 点击穿透：命中模型或指针停在气泡上都临时接管鼠标；气泡隐藏时松开它占的那一份
const clickThrough = useClickThroughGate(setClickThrough)
watch(deskBubble.visible, (v) => { if (!v) clickThrough.setBubbleHover(false) })
const { loadTtsConfig } = useTTS()
const { isAutoVoiceMode, startAutoVoice, stopAutoVoice } = useRecorder()
// 情绪 → 表情/动作 唯一入口（2026-09-20 收口遗留 #2：桌宠此前完全不接 EMOTION_TRIGGER，
// LLM 情绪标签在本窗口无效；现在与 hub 行为一致）
const emotionExpression = useEmotionExpression()

// ── 状态 ──
const isAlwaysOnTop = ref(true)
const showChatInput = ref(false)
const chatText = ref('')
const modelState = ref<ModelLoadState>('idle')
let randomActionTimer: ReturnType<typeof setTimeout> | null = null
const listeners = createUnlistenRegistry()

// ── 位置持久化 ──
// L6-5: 拖拽时 onMoved 每秒触发多次 → 节流合并为最后一次位置（防抖 300ms，仅写最终值）
let savePositionTimer: ReturnType<typeof setTimeout> | null = null
const savePosition = async () => {
  if (savePositionTimer) return
  savePositionTimer = setTimeout(async () => {
    savePositionTimer = null
    try {
      const pos = await appWindow.outerPosition()
      await useRustConfig().set('deskpet.x', pos.x)
      await useRustConfig().set('deskpet.y', pos.y)
    } catch (err) {
      if (!isConfigDegradedError(err)) {
        console.error('[deskpet] 保存失败（非配置降级）:', err)
        return
      }
      // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）
    }
  }, 300)
}

// ── 拖拽窗口 ──
const { startDrag } = useDrag()

// 可见性感知：仅窗口隐藏/最小化时暂停 ticker（失焦不暂停，见 useVisibilityTicker 语义注释）
// NOTE: 必须在 setup 顶层调用（注册 onMounted/onUnmounted 钩子），
// 原在 onMounted 回调内调用导致钩子注册失败（Vue warn + 监听永不生效）
const unlistenVisibilityTicker = useVisibilityTicker(getManager)

// ── 点击/拖拽模型交互 ──
// 优先使用模型自带 hit area（Head/Body/Mouth 等命名区域）精确触发；
// 模型未定义 HitAreas 时回退到边界框内的上/中/下分区；完全未命中不响应。
const modelAreaEl = ref<HTMLElement | null>(null)
const onModelClick = async (event: MouseEvent) => {
  const manager = getManager()
  const model = manager?.getModel()
  if (!manager || !model) return

  const rect = modelAreaEl.value?.getBoundingClientRect()
  if (!rect) return
  const cssX = event.clientX - rect.left
  const cssY = event.clientY - rect.top

  const hit = testModelHitCss(model, cssX, cssY)

  if (hit.isHit) {
    // 命中模型命名区域：按区域名语义触发
    const area = (hit.hitAreaName || '').toLowerCase()
    if (area.includes('head') || area.includes('face') || area.includes('hair')) {
      manager.playRandomAction()
      triggerSpeechBubble('嗯~ 摸头会长不高的啦！', 4000)
    } else if (area.includes('mouth') || area.includes('eye')) {
      manager.playRandomAction()
      triggerSpeechBubble('唔...不要突然凑这么近啦！', 4000)
    } else {
      manager.playRandomAction()
      triggerSpeechBubble('肚子...不许戳！', 4000)
    }
    return
  }

  // 回退：模型未定义 HitAreas 时，按模型边界框内的相对高度分区
  const bounds = model.getBounds()
  if (cssX >= bounds.x && cssX <= bounds.x + bounds.width &&
      cssY >= bounds.y && cssY <= bounds.y + bounds.height) {
    const relY = (cssY - bounds.y) / bounds.height
    manager.playRandomAction()
    if (relY < 0.35) {
      triggerSpeechBubble('嗯~ 摸头会长不高的啦！', 4000)
    } else if (relY < 0.7) {
      triggerSpeechBubble('肚子...不许戳！', 4000)
    } else {
      triggerSpeechBubble('呀！要、要摔倒了啦！', 4000)
    }
  }
}

// ── 按住模型拖动移动窗口 ──
// 桌宠窗口唯一可靠的移动方式：点击穿透机制下空白区收不到事件，顶部拖拽条
// 常年被穿透锁死（模型居中后顶部 40px 多为空白），改为直接抓住模型拖动。
// 位移 < 5px 的按下-释放视为点击（保留摸头/戳肚子互动）；超过阈值交给
// startDragging() 进入 OS 拖拽循环，onMoved → 节流保存位置。
const DRAG_THRESHOLD_PX = 5
/** kind：model = 按在模型上（位移 < 阈值抬起 = 摸头/戳肚子互动）；bubble = 按在气泡文字区（只拖不互动） */
let pendingPress: { x: number; y: number; kind: 'model' | 'bubble' } | null = null

const cleanupPressListeners = (): void => {
  window.removeEventListener('mousemove', onPendingPressMove)
  window.removeEventListener('mouseup', onPendingPressUp)
  window.removeEventListener('blur', onPendingPressBlur)
}

const onPendingPressMove = (event: MouseEvent) => {
  if (!pendingPress) return
  const dx = event.clientX - pendingPress.x
  const dy = event.clientY - pendingPress.y
  if (Math.hypot(dx, dy) >= DRAG_THRESHOLD_PX) {
    cleanupPressListeners()
    pendingPress = null
    startDrag()
  }
}

const onPendingPressUp = (event: MouseEvent) => {
  cleanupPressListeners()
  const press = pendingPress
  pendingPress = null
  if (press?.kind === 'model') onModelClick(event)
}

// 按下后窗口失焦（Alt+Tab、系统弹窗抢焦点）收不到 mouseup：丢弃这次按下，不留悬空的监听
// （否则回来后第一次移动就会莫名其妙地开始拖窗）
const onPendingPressBlur = () => {
  cleanupPressListeners()
  pendingPress = null
}

const beginPress = (event: MouseEvent, kind: 'model' | 'bubble') => {
  if (event.button !== 0) return
  cleanupPressListeners()
  pendingPress = { x: event.clientX, y: event.clientY, kind }
  window.addEventListener('mousemove', onPendingPressMove)
  window.addEventListener('mouseup', onPendingPressUp)
  window.addEventListener('blur', onPendingPressBlur)
}
const onModelMouseDown = (event: MouseEvent) => beginPress(event, 'model')
// 气泡盖在角色头顶：按在气泡文字区同样能拖窗（关闭键 / 代码块 / 滚动条由 SpeechBubble 自己排除）
const onBubblePress = (event: MouseEvent) => beginPress(event, 'bubble')

// ── 随机动作定时器 ──
// R6.2.1: 窗口隐藏/最小化/失焦时不播随机动作（与 useVisibilityTicker 的 ticker 暂停一致）
let isWindowHidden = false
const scheduleRandomAction = () => {
  const delay = (30 + Math.random() * 30) * 1000
  randomActionTimer = setTimeout(() => {
    const manager = getManager()
    if (manager && !isWindowHidden && !document.hidden) manager.playRandomAction()
    scheduleRandomAction()
  }, delay)
}
const setWindowHidden = (hidden: boolean) => { isWindowHidden = hidden }

// ── 语音切换 ──
const toggleVoice = async () => {
  if (!isAutoVoiceMode.value) {
    await startAutoVoice(async (wavBytes) => {
      try {
        const { text, emotion } = await getIpcBridge().transcribeAudio(wavBytes)
        // B3：用户语音情绪（SenseVoice 标签）→ 经 Rust 全局广播落地（遗留 #4：此前只作用于
        // 本窗口的模型，另一个窗口不会响应；现在与 LLM 标签走同一条事件）。
        // 词表归一化（laugh→happy / fearful→surprised …）在 useEmotionExpression 内统一完成。
        if (emotion) void broadcastEmotion(emotion)
        const cleanText = text.trim()
        if (cleanText.length > 0) {
          chatInputText.value = cleanText
          sendMessage('voice')
        }
      } catch (e) { console.warn('[deskpet] 语音转文字失败，这条语音没进对话:', e); }
    })
  } else {
    stopAutoVoice()
  }
}

// ── 打开对话输入框 ──
const openChat = () => {
  showChatInput.value = !showChatInput.value
}

// ── 聚焦主窗口 ──
const showMainWindow = async () => {
  try {
    const hub = await WebviewWindow.getByLabel(WINDOW_LABELS.hub)
    // 统一恢复链（2026-08-26）：unminimize→show→focus——hub 被最小化时 show 是 no-op，
    // 不先 unminimize 点了就没反应。activateWindowSafely 把「hub 已销毁」转成 'gone'
    // 而不是抛错（window not found 竞态族，见 windowGuard）。
    if (hub) {
      const status = await activateWindowSafely(hub)
      if (status === 'gone') console.info('[deskpet] 聚焦主窗口跳过：hub 已销毁')
    }
  } catch (e) { console.warn('[deskpet] 聚焦主窗口失败，点桌宠图标没反应:', e); }
}

// ── 切换置顶 ──
const togglePin = async () => {
  isAlwaysOnTop.value = !isAlwaysOnTop.value
  try {
    await appWindow.setAlwaysOnTop(isAlwaysOnTop.value)
    await useRustConfig().set('deskpet.alwaysOnTop', isAlwaysOnTop.value)
  } catch (err) {
    if (!isConfigDegradedError(err)) {
      console.error('[deskpet] 保存失败（非配置降级）:', err)
      return
    }
    // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）
  }
}

// ── 简易对话发送（转发给 hub 执行；「正在思考...」与回流渲染在 useDeskPetBubble）──
const sendDeskPetChat = async () => {
  const text = chatText.value.trim()
  if (!text) return
  chatText.value = ''
  await deskBubble.send(text)
}

// ── 生命周期 ──
onMounted(async () => {
  isAlwaysOnTop.value = (await useRustConfig().get<boolean>('deskpet.alwaysOnTop')) ?? true
  await appWindow.setAlwaysOnTop(isAlwaysOnTop.value)

  await loadTtsConfig()
  await loadRegistry()

  // 情绪 → 表情/动作：监听全局 EMOTION_TRIGGER（LLM 标签 + 本窗口/其它窗口广播的语音情绪）
  await emotionExpression.init()

  // 桌宠模式：模型每次加载成功（含换装/WebGL 上下文恢复重载）后自适应缩放并居中。发起必须在 initEngine 之前，才捕得到首次加载的 MODEL_LOADED。
  // ⚠️ 订阅注册不许在这条链上 `await`（批 259）：`listeners.track()` 本来就收未 resolve 的注册（失败只 warn 一句、dispose 后迟到即释放）；`await` 把失败抢回直线控制流 ⇒ 一路被拒会带走其后全部监听 **和 `:260 initEngine()`**，而 canvas 的 .canvas-hidden 绑 `modelState !== 'ready'` ⇒ 桌宠只剩一片透明（此窗无标题栏、无边框、无兜底 catch，用户看不见任何"出错了"）。
  listeners.track(
    listen<{ source: string }>(EVENT.MODEL_LOADED, (event) => {
      if (event.payload.source !== appWindow.label) return
      // 复位 modelState：canvas 的 .canvas-hidden 绑定 modelState !== 'ready'（visibility:hidden）。
      // 此前只在 onMounted 里设过一次，导致「启动时无模型(empty) → 之后导入/换装」
      // 路径下模型已正常渲染但 canvas 永久处于 hidden → 画出来了却看不见（2026-09-20 桌宠黑屏）。
      // 与 HubView 的 MODEL_LOADED 复位（D2）保持同一语义。
      modelState.value = 'ready'
      getManager()?.fitAndCenterModel()
    })
  )
  // hub 转发回合的回流（同样不 await：注册失败只作废这一路，不带走下面的 initEngine）
  listeners.track(deskBubble.listenReplies())

  modelState.value = 'loading'
  try {
    const ok = await initEngine(triggerSpeechBubble)
    // L3-3: initEngine 返回 false = 无模型(empty)或加载失败(error 由 MODEL_LOAD_ERROR 事件驱动)
    modelState.value = ok ? 'ready' : 'empty'
  } catch (err: unknown) {
    console.error('[DeskPetView] Model init failed:', err)
    modelState.value = 'error'
  }
  await setupModelChangeListener(listeners, triggerSpeechBubble)

  const manager = getManager()
  manager?.startTicker()

  // R6.2.1: 同步维护窗口可见状态，供随机动作定时器判断
  const onVisibilityChange = () => setWindowHidden(document.hidden)
  const onBlur = () => setWindowHidden(true)
  const onFocus = () => setWindowHidden(false)
  document.addEventListener('visibilitychange', onVisibilityChange)
  window.addEventListener('blur', onBlur)
  window.addEventListener('focus', onFocus)
  listeners.track(
    listen('tauri://minimized', () => setWindowHidden(true)),
    listen('tauri://unminimized', () => setWindowHidden(false))
  )
  listeners.track(() => {
    document.removeEventListener('visibilitychange', onVisibilityChange)
    window.removeEventListener('blur', onBlur)
    window.removeEventListener('focus', onFocus)
  })

  listeners.track(appWindow.onMoved(() => { savePosition() }))

  scheduleRandomAction()

  // 确保窗口阴影已禁用（useDeskPet 创建窗口时已调用，此处兜底）
  try { await appWindow.setShadow(false) } catch (e) { console.warn('[deskpet] 兜底 setShadow(false) 失败，窗口可能残留阴影边框:', e); }

  // ── 点击穿透 Hit-Testing (R1.1.2, R6.5.2)：结果交给 clickThrough 闸门，与气泡悬停合并判断 ──
  let lastHitCheck = 0
  const modelArea = document.querySelector('.model-area') as HTMLElement | null
  /** 视口 CSS 坐标处是否需要接管鼠标：命中模型，或落在气泡上 */
  const hitAt = (clientX: number, clientY: number, withBubble: boolean): boolean | null => {
    const model = getManager()?.getModel()
    if (!model || !modelArea) return null
    if (withBubble) {
      const b = document.querySelector('.yeli-speech-bubble')?.getBoundingClientRect()
      if (b && clientX >= b.left && clientX < b.right && clientY >= b.top && clientY < b.bottom) return true
    }
    const rect = modelArea.getBoundingClientRect()
    return testModelHitCss(model, clientX - rect.left, clientY - rect.top).isHit
  }
  if (modelArea) {
    const onMouseMove = (event: MouseEvent) => {
      const now = performance.now()
      if (now - lastHitCheck < 50) return // 50ms 节流
      lastHitCheck = now
      // 命中模型 → 不穿透；未命中 → 穿透（气泡悬停期间闸门保持不穿透，变化才打 IPC，重开带 200ms 滞回）
      const hit = hitAt(event.clientX, event.clientY, false)
      if (hit !== null) clickThrough.setModelHit(hit)
    }
    modelArea.addEventListener('mousemove', onMouseMove, { passive: true })
    const removeMouseMove = (): void => { modelArea.removeEventListener('mousemove', onMouseMove) }
    listeners.track(removeMouseMove)
  }
  // 穿透期间窗口收不到 mousemove（Windows）：Rust 轮询光标。从窗外进入 ⇒ 已恢复接收鼠标，只对齐闸门；
  // 停在窗内 ⇒ 带来窗口内物理坐标，照常做命中测试（指针从透明区移回模型 / 气泡上也接得住）
  listeners.track(
    listen<{ clickThrough: boolean; x: number; y: number }>(EVENT.DESKPET_CLICK_THROUGH, (e) => {
      if (!e.payload.clickThrough) {
        clickThrough.syncFromBackend(false)
        return
      }
      const dpr = window.devicePixelRatio || 1
      const hit = hitAt(e.payload.x / dpr, e.payload.y / dpr, true)
      if (hit !== null) clickThrough.setModelHit(hit)
    })
  )

  // ── DPI 变更处理 (R1.1.5, R6.2.2) ──
  listeners.track(
    onDpiChanged((scaleFactor) => {
      const mgr = getManager()
      if (mgr) {
        mgr.handleDpiChange(scaleFactor)
      }
    })
  )
})

onUnmounted(() => {
  emotionExpression.dispose()
  getManager()?.stopTicker()
  unlistenVisibilityTicker?.()
  cleanupPressListeners()
  pendingPress = null
  if (randomActionTimer) clearTimeout(randomActionTimer)
  if (savePositionTimer) { clearTimeout(savePositionTimer); savePositionTimer = null }
  // 彻底释放 WebGL context，防止显存泄漏
  try { getManager()?.destroyApp() } catch (e) { console.warn('[deskpet] destroyApp 失败，WebGL 上下文未释放（显存会一直占着）:', e); }
  listeners.dispose()
})
</script>

<template>
  <!-- 禁用右键菜单：桌宠窗口不显示任何浏览器上下文菜单 -->
  <div class="glass-shell" @contextmenu.prevent>
    <!-- ConfigManager 降级 banner（避开顶部 40px drag-area 拖拽区） -->
    <ConfigDegradedBanner :top="48" />

    <!-- 拖拽区域（顶部） -->
    <div class="drag-area" @mousedown="startDrag"></div>

    <!-- Live2D 模型画布（mousedown 判定点击/拖拽：位移≥5px 拖动窗口，否则触发互动） -->
    <div ref="modelAreaEl" class="model-area" @mousedown="onModelMouseDown">
      <canvas ref="live2dCanvas" class="live2d-canvas" :class="{ 'canvas-hidden': modelState !== 'ready' }"></canvas>

      <!-- 加载/错误覆盖层 -->
      <div v-if="modelState === 'loading'" class="model-loading-hint">
        <div class="dp-spinner"></div>
      </div>
      <div v-if="modelState === 'error'" class="model-error-hint">
        <span class="dp-error-text">加载失败</span>
      </div>
    </div>

    <!-- 角色气泡（与 hub 共用）：悬停时临时关闭点击穿透；文字区按住移动 ≥5px 拖窗（不触发摸头互动），
         关闭键 / 代码块 / 滚动条不触发拖拽，滚轮照常翻看 -->
    <SpeechBubble
      :visible="deskBubble.visible.value"
      :message="deskBubble.message.value"
      draggable
      @close="deskBubble.close()"
      @hover="clickThrough.setBubbleHover"
      @press="onBubblePress"
    />

    <!-- 右侧悬浮按钮组 -->
    <div class="action-buttons">
      <button class="btn-glass" @click.stop="toggleVoice" title="语音">
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="18" height="18" :fill="isAutoVoiceMode ? '#f3b7c1' : 'currentColor'">
          <path d="M12,14c1.66,0,3-1.34,3-3V5c0-1.66-1.34-3-3-3S9,3.34,9,5v6C9,12.66,10.34,14,12,14z"/>
          <path d="M17,11c0,2.76-2.24,5-5,5s-5-2.24-5-5H5c0,3.53,2.61,6.43,6,6.92V21h2v-3.08c3.39-0.49,6-3.39,6-6.92H17z"/>
        </svg>
      </button>
      <button class="btn-glass" @click.stop="openChat" title="对话">
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="18" height="18" fill="currentColor">
          <path d="M20,2H4C2.9,2,2,2.9,2,4v18l4-4h14c1.1,0,2-0.9,2-2V4C22,2.9,21.1,2,20,2z"/>
        </svg>
      </button>
      <button class="btn-glass" @click.stop="showMainWindow" title="聚焦">
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="18" height="18" fill="currentColor">
          <path d="M15,3l2.3,2.3l-2.89,2.87l1.42,1.42L18.7,6.7L21,9V3H15z M3,9l2.3-2.3l2.87,2.89l1.42-1.42L6.7,5.3L9,3H3V9z M9,21l-2.3-2.3l2.89-2.87l-1.42-1.42L5.3,17.3L3,15v6H9z M21,15l-2.3,2.3l-2.87-2.89l-1.42,1.42l2.89,2.87L15,21h6V15z"/>
        </svg>
      </button>
      <button
        class="btn-glass"
        :class="{ pinned: isAlwaysOnTop }"
        @click.stop="togglePin"
        title="置顶"
      >
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="18" height="18" :fill="isAlwaysOnTop ? '#f3b7c1' : 'currentColor'">
          <path d="M16,12V4h1V2H7v2h1v8l-2,2v2h5.2v6h1.6v-6H18v-2L16,12z"/>
        </svg>
      </button>
    </div>

    <!-- 对话输入框 -->
    <Transition name="chat-fade">
      <div v-if="showChatInput" class="chat-input-area" @click.stop>
        <input
          v-model="chatText"
          type="text"
          class="chat-input"
          placeholder="和夜璃说..."
          @keydown.enter="sendDeskPetChat"
        />
        <button class="chat-send-btn" :disabled="!chatText.trim()" @click="sendDeskPetChat">
          <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="14" height="14">
            <path d="M2.01,21L23,12L2.01,3L2,10L17,12L2,14L2.01,21Z" fill="currentColor"/>
          </svg>
        </button>
      </div>
    </Transition>
  </div>
</template>

<style scoped>
/* ── 玻璃壳容器 ── */
/* 无边框/无圆角/无背景：桌宠窗口只显示模型本身，看不见任何窗口痕迹 */
.glass-shell {
  width: 100vw;
  height: 100vh;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  font-family: var(--font-family-primary);
  background: transparent;
  /* 默认鼠标穿透：空白区域点击直达下层窗口 */
  pointer-events: none;
}

/* ── 拖拽区域 ── */
.drag-area {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  height: 40px;
  z-index: 10;
  /* 拖拽手柄需要接收鼠标事件 */
  pointer-events: auto;
}

/* ── Live2D 模型区域 ── */
.model-area {
  position: absolute;
  inset: 0;
  z-index: 1;
  /* 模型区域接收点击互动 */
  pointer-events: auto;
}

.live2d-canvas {
  width: 100%;
  height: 100%;
  display: block;
}

.canvas-hidden {
  visibility: hidden;
}

/* ── 模型加载/错误提示 ── */
.model-loading-hint {
  position: absolute;
  bottom: 30%;
  left: 50%;
  transform: translateX(-50%);
  z-index: 5;
  pointer-events: none;
}

.dp-spinner {
  width: 16px;
  height: 16px;
  border: 1.5px solid var(--border-subtle);
  border-top-color: var(--interactive-primary);
  border-radius: var(--radius-full);
  animation: spin 0.8s linear infinite;
}

.model-error-hint {
  position: absolute;
  bottom: 30%;
  left: 50%;
  transform: translateX(-50%);
  z-index: 5;
  pointer-events: none;
}

.dp-error-text {
  font-size: 10px;
  color: var(--text-label);
  background: var(--panel-bg);
  padding: 3px 10px;
  border-radius: var(--radius-md);
}

/* ── 右侧按钮组 ── */
.action-buttons {
  position: absolute;
  right: 12px;
  bottom: 80px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  z-index: 25;
  opacity: 0;
  transform: translateX(4px);
  transition: all 0.5s cubic-bezier(0.4, 0, 0.2, 1);
  pointer-events: none;
}

.glass-shell:hover .action-buttons {
  opacity: 1;
  transform: translateX(0);
  /* hover 时按钮恢复可交互 */
  pointer-events: auto;
}

.btn-glass {
  width: 40px;
  height: 40px;
  border-radius: var(--radius-full);
  background: var(--btn-glass-bg);
  backdrop-filter: blur(var(--glass-blur));
  -webkit-backdrop-filter: blur(var(--glass-blur));
  border: 0.5px solid var(--border-subtle);
  color: var(--icon-primary);
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: all 0.3s cubic-bezier(0.4, 0, 0.2, 1);
}

.btn-glass:hover {
  background: var(--btn-glass-hover);
  border-color: var(--border-strong);
  transform: scale(1.05);
  color: var(--text-primary);
}

.btn-glass.pinned {
  background: var(--settings-accent-bg);
  border-color: var(--border-strong);
}

/* ── 对话输入框 ── */
.chat-input-area {
  position: absolute;
  bottom: 24px;
  left: 16px;
  right: 60px;
  z-index: 30;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 4px 8px 4px 14px;
  height: 38px;
  background: var(--interactive-hover);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: 0.5px solid var(--border-default);
  border-radius: var(--radius-full);
  /* 输入框需要接收键盘和鼠标事件 */
  pointer-events: auto;
}

.chat-input {
  flex: 1;
  border: none;
  outline: none;
  background: transparent;
  color: var(--input-text);
  font-size: 12px;
  font-family: inherit;
  min-width: 0;
}

.chat-input::placeholder {
  color: var(--input-placeholder);
}

.chat-send-btn {
  width: 28px;
  height: 28px;
  border-radius: var(--radius-full);
  background: var(--btn-glass-bg);
  border: 0.5px solid var(--border-strong);
  color: var(--icon-primary);
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
  transition: all 0.2s;
}

.chat-send-btn:hover:not(:disabled) {
  background: var(--btn-glass-hover);
  color: var(--text-primary);
}

.chat-send-btn:disabled {
  opacity: 0.3;
  cursor: default;
}

/* ── 过渡动画 ── */
.chat-fade-enter-active,
.chat-fade-leave-active {
  transition: all 0.3s cubic-bezier(0.4, 0, 0.2, 1);
}

.chat-fade-enter-from,
.chat-fade-leave-to {
  opacity: 0;
  transform: translateY(10px);
}
.btn-glass { width: 36px; height: 36px; border-radius: 8px; background: var(--clr-surface-container-lowest); border: 1px solid var(--border-default); box-shadow: var(--shadow-sm); backdrop-filter: none; }
.btn-glass:hover { transform: none; }
.glass-shell:focus-within .action-buttons { opacity: 1; transform: none; pointer-events: auto; }
.chat-input-area { min-height: 44px; box-sizing: border-box; border-radius: 8px; background: var(--clr-surface-container-lowest); border: 1px solid var(--border-default); backdrop-filter: none; }
.chat-input { min-width: 0; font-size: 13px; }
.glass-shell button:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }
.dp-error-text { font-size: 12px; display: block; max-width: 240px; background: var(--clr-surface-container-lowest); color: var(--text-primary); border: 1px solid var(--border-default); padding: 8px 12px; }
.btn-glass, .chat-input-area { -webkit-backdrop-filter: none; }
.chat-input-area:focus-within { border-color: var(--border-focus); }
.chat-send-btn { width: 32px; height: 32px; }
@media (prefers-reduced-motion: reduce) {
  .action-buttons, .btn-glass, .chat-send-btn, .chat-fade-enter-active, .chat-fade-leave-active { transition: none; }
}
</style>
