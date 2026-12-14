<script setup lang="ts">
import { reportStartupStage } from '@/api/startup'
import { ref, reactive, computed, onMounted, onUnmounted, nextTick } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { EVENT } from '@/types/events'
import { useAuxWindows, prewarmAuxWindows } from '@/composables/useAuxWindows'
import { runWhenIdle } from '@/core/idle'
import { convertFileSrc } from '@tauri-apps/api/core'
import { subscribeToTaskStatus, subscribeToTaskSession } from '@/core/orchestrator/delegation'
import { handleDelegationEvent, cancelActiveDelegation, inspectDelegation } from '@/core/persona/delegationBridge'
import { useDelegationStore } from '@/stores'
import { useRustConfig, clearConfigCache } from '@/composables/useRustConfig'
import { useConsole } from '@/composables/useConsole'
import { useLive2D } from '@/composables/useLive2D'
import type { Live2DManager } from '@/core/Live2DManager'
import type { ModelLoadState } from '@/live2d/index'
import { getErrorMessage } from '@/core/errors'
import { useChat } from '@/composables/useChat'
import { useMotion } from '@/composables/useMotion'
import { useEmotionExpression } from '@/composables/useEmotionExpression'
import { useTTS } from '@/composables/useTTS'
import { useVoiceInput } from '@/composables/useVoiceInput'
import { useDeskPet } from '@/composables/useDeskPet'
import { useAppInit } from '@/composables/useAppInit'
import { useDrag } from '@/composables/useDrag'
import { useVisibilityTicker } from '@/composables/useVisibilityTicker'
import { onDpiChanged } from '@/api/events'
import { toggleMouseTracking as toggleMouseTrackingApi } from '@/api/mouse'
import { isConfigDegradedError } from '@/api/rpc'
import { useAgentState } from '@/composables/useAgentState'
import { useDeskPetRelay } from '@/composables/useDeskPetRelay'
import { useBubbleDismiss } from '@/composables/useBubbleDismiss'

const rc = useRustConfig()
const appWindow = getCurrentWindow()

import MessageComposer from '@/components/MessageComposer.vue'
import WindowControls from '@/components/WindowControls.vue'
import StatusBar from './hub/StatusBar.vue'
import ModelStatusOverlay from './hub/ModelStatusOverlay.vue'
import ConfigDegradedBanner from '@/components/ConfigDegradedBanner.vue'
import ToolConfirmPopup from '@/components/ToolConfirmPopup.vue'
import AskQuestionPopup from '@/components/AskQuestionPopup.vue'
import StatusPanel from './hub/StatusPanel.vue'
import QuickActions from './hub/QuickActions.vue'
import ChatHistoryPanel from './hub/ChatHistoryPanel.vue'
import SpeechBubble from '@/components/SpeechBubble.vue'
import DelegationPanel from './hub/DelegationPanel.vue'
import HudToggle from './hub/HudToggle.vue'
import '@/styles/hud.css'

// 纯净模式：临时隐去 HUD 浮层，只剩壁纸 / Live2D / 窗口控制 / 恢复按钮。本次会话的视图状态，不写配置。
const hudPure = ref(false)

const { addLog } = useConsole()

// ── Live2D ──
const {
  live2dCanvas, activeModel,
  getManager, loadRegistry,
  onScaleChange: applyScaleChange, onPosChange: applyPosChange,
  initEngine, setupModelChangeListener
} = useLive2D()

// ── 模型缩放/位置变更（安全处理 activeModel 可能为空）──
function onScaleChange(v: number) {
  if (activeModel.value) {
    activeModel.value.defScale = v
  }
  applyScaleChange()
}
function onPosChange(axis: 'x' | 'y', v: number) {
  if (activeModel.value) {
    if (axis === 'x') activeModel.value.defX = v
    else activeModel.value.defY = v
  }
  applyPosChange()
}

// ── Chat ──
const chat = useChat()
const {
  isSpeaking, chatInputText, bubbleMessage, liveText, liveEntryId, clearBubbleMessage,
  triggerSpeechBubble, sendMessage, isThinking, cancelChat,
  character,
  chatHistory, isChatHistoryOpen,
  clearChatHistory, initSessionListener, destroySessionListener
} = chat
const deskPetRelay = useDeskPetRelay(chat, (m) => addLog('warning', 'DeskPet', m))
const hubBubble = useBubbleDismiss(computed(() => liveText.value || bubbleMessage.value), liveEntryId)

// ── Motion ──
const {
  currentMotions, savedAliases
} = useMotion()

// ── 情绪 → 表情/动作（唯一入口，2026-09-20 收口遗留 #2/#3）──
const emotionExpression = useEmotionExpression()

// ── TTS ──
const { loadTtsConfig, stopTTS, isPlayingTTS } = useTTS()

// ── Recorder ──
const { isAutoVoiceMode, isRecording, toggleVoice: toggleVoiceMode, stopAutoVoice } = useVoiceInput(async (text) => {
  chatInputText.value = text
  await sendMessage('voice')
})

// ── DesPet ──
const { isDeskPetActive, toggleDeskPet, restoreDeskPetOnStartup } = useDeskPet()

// ── Stores ──
const delegationStore = useDelegationStore()

// ── L3 agent 状态感知（状态栏指示）──
const agentState = useAgentState()

// ── 统计数据 ──
const { companionDays, memoryCount, currentMood, initialize } = useAppInit()

// ── UI 状态 ──
const quickMessage = ref('')
const showInput = ref(false)
// 主题不在组件里管：`.light-theme` 由 main.ts 挂在 <html> 上（锚见 scripts/theme-mount.test.mjs）
const mouseTrackingEnabled = ref(true)  // default: enabled
// 具身阶段 2 · PR3：屏幕观察常显指示（perception.screen.enabled，默认关）
const screenWatchEnabled = ref(false)
// 快捷输入框 ref：展开时自动聚焦，省一次点击
const quickInputRef = ref<InstanceType<typeof MessageComposer> | null>(null)

const handleShowInput = () => {
  showInput.value = !showInput.value
  if (showInput.value) nextTick(() => quickInputRef.value?.focus())
}

// ── 主界面背景 ──
interface HubBg { imagePath: string; bgColor: string; bgBlur: number; bgOpacity: number }
const defaultHubBg: HubBg = { imagePath: '', bgColor: '', bgBlur: 0, bgOpacity: 0.15 }
const hubBg = reactive<HubBg>({ ...defaultHubBg })
const hubBgSrc = ref('')

async function loadHubBg() {
  clearConfigCache('hub.background')
  const saved = await rc.get<HubBg>('hub.background')
  if (!saved) return
  const prevImage = hubBg.imagePath
  Object.assign(hubBg, saved)
  // 仅当背景图路径真的变化（选择/清除）时才重设 URL；模糊/透明度/颜色调整
  // 只经 reactive 更新样式属性，不触碰 backgroundImage —— 避免 WebView
  // 重新拉取同 URL 图片导致闪黑（像重新加载图片一样）。
  if (saved.imagePath !== prevImage) {
    hubBgSrc.value = saved.imagePath ? convertFileSrc(saved.imagePath) : ''
  }
}

// ── 事件监听 ──
/** 事件订阅登记器（R47）：onMounted 长链中逐条登记，onUnmounted 统一释放；
 *  竞态安全——卸载先于 listen resolve 时迟到的监听器立即释放 */
const listeners = createUnlistenRegistry()

// ── Live2D 加载状态机 ──
const modelState = ref<ModelLoadState>('idle')

// ── 鼠标追踪切换 ──
// Rust toggle_mouse_tracking 单一入口：启停 poller + 持久化 + 广播 toggle 事件，
// 前端不再重复 rc.set（双写会触发两次 CONFIG_CHANGED + 两次落盘）
const toggleMouseTracking = async () => {
  mouseTrackingEnabled.value = !mouseTrackingEnabled.value
  try {
    await toggleMouseTrackingApi(mouseTrackingEnabled.value)
    addLog('info', 'Mouse', mouseTrackingEnabled.value ? '鼠标追踪已开启' : '鼠标追踪已关闭')
  } catch (e) {
    if (isConfigDegradedError(e)) return  // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，保持乐观（本次运行生效）
    mouseTrackingEnabled.value = !mouseTrackingEnabled.value  // rollback
    addLog('error', 'Mouse', `鼠标追踪切换失败: ${e}`)
  }
}

// ── 动作数据加载 ──
const loadMotionsData = async (manager: Live2DManager | null) => {
  if (!manager) return
  try { currentMotions.value = manager.getMotionList() } catch (err) { console.error('❌ 加载动作数据失败:', err) }
}

// ── 模型加载重试 ──
const retryLoadModel = async () => {
  modelState.value = 'loading'
  try {
    const ok = await initEngine(triggerSpeechBubble)
    if (ok) {
      // 重试复用已有 manager（L3-2 修复）：确保渲染循环在跑，否则重试后模型渲染零帧黑屏
      getManager()?.startTicker()
      // 取景与首次加载同源（见 onMounted 内的说明）
      getManager()?.applyFraming('half')
      modelState.value = 'ready'
    } else {
      // L3-3: initEngine 返回 false = 无模型(empty)或加载失败(error 由 MODEL_LOAD_ERROR 事件驱动)
      modelState.value = 'empty'
    }
  } catch {
    modelState.value = 'error'
  }
}

// ── 快捷消息发送 ──
const sendQuickMessage = async () => {
  const text = quickMessage.value.trim()
  if (!text || isSpeaking.value) return
  chatInputText.value = text
  await sendMessage('text')
  quickMessage.value = ''
}

// ── 窗口拖拽 ──
const { startDrag } = useDrag()

// 可见性感知：仅隐藏/最小化时暂停 ticker（失焦不暂停，见 useVisibilityTicker 语义注释）
// NOTE: 必须在 setup 顶层调用（注册 onMounted/onUnmounted 钩子），
// 原在 onMounted 回调内调用导致钩子注册失败（Vue warn + 监听永不生效）
const unlistenVisibilityTicker = useVisibilityTicker(getManager)

// ── 窗口打开 ──
// 规格（尺寸/装饰/位置恢复）与启动期预创建共用 useAuxWindows 的单一真相源
const { settings, chatRoom, agent } = useAuxWindows()
// 启动后空闲预热三个常规窗口；卸载（含启动失败销毁 hub / 页面重载）后不许再触发迟到的预热
let disposed = false
let cancelPrewarm: (() => void) | null = null

// ── 生命周期 ──
// F-3: 外层 try/catch 兜底串行初始化链（任一 await reject 不再产生 unhandled rejection，记录后可诊断）。
// ⚠️ 订阅注册**不许在这条链上 await**（批 257）：`listeners.track()` 本来就收未 resolve 的注册（失败只 warn 一句、
// dispose 后迟到即释放）；await 把失败抢回直线控制流 ⇒ 一路 ACL 被拒就带走其后全部监听，还把整扇 hub 报成启动失败。
onMounted(async () => {
  try {
  await reportStartupStage('view')
  const perf = import.meta.env.DEV
  if (perf) performance.mark('hub-onmounted-start')

  // L3 agent 状态感知（agent://state → 状态栏指示）
  agentState.init().catch(e => console.warn('[hub] agent state init failed:', e))

  mouseTrackingEnabled.value = (await rc.get<boolean>('mouse_tracking.enabled')) ?? true
  // 具身阶段 2 · PR3：屏幕观察指示（L2 开启即常显——「被观察必须可见」）
  screenWatchEnabled.value = (await rc.get<boolean>('perception.screen.enabled')) ?? false
  listeners.track(listen<{ key: string }>('config://changed', async (e) => {
    if (e.payload.key === 'perception.screen.enabled') {
      screenWatchEnabled.value = (await rc.get<boolean>('perception.screen.enabled')) ?? false
    }
  }))
  if (perf) { performance.mark('hub-theme-end'); performance.measure('hub > theme load', 'hub-onmounted-start', 'hub-theme-end') }

  await loadHubBg()

  if (perf) performance.mark('hub-initialize-start')
  await initialize()
  if (perf) { performance.mark('hub-initialize-end'); performance.measure('hub > initialize()', 'hub-initialize-start', 'hub-initialize-end') }

  if (perf) performance.mark('hub-tts-start')
  await loadTtsConfig()
  if (perf) { performance.mark('hub-tts-end'); performance.measure('hub > loadTtsConfig', 'hub-tts-start', 'hub-tts-end') }

  if (perf) performance.mark('hub-registry-start')
  await loadRegistry()
  if (perf) { performance.mark('hub-registry-end'); performance.measure('hub > loadRegistry', 'hub-registry-start', 'hub-registry-end') }

  // ready 与模型加载解耦：hub 外壳（主题/背景/统计/TTS/注册表）此时已可用，
  // modelState 自带 loading/empty/error 展示；Live2D 冷启动加载（杀软扫描/磁盘慢）
  // 不再作为启动完成门——曾把 45s 前端启动超时整成「概率性启动失败」。
  await nextTick()
  await reportStartupStage('ready')

  // 标记放在 ready 之后：否则 'hub > initEngine' 会把上面这次 IPC 往返也算进去
  if (perf) performance.mark('hub-engine-start')
  modelState.value = 'loading'
  try {
    const ok = await initEngine(triggerSpeechBubble)
    // L3-3: initEngine 返回 false = 无模型(empty)或加载失败(error 由 MODEL_LOAD_ERROR 事件驱动)
    modelState.value = ok ? 'ready' : 'empty'
    // 首次加载的取景必须在监听器（下方 MODEL_LOADED）注册之前就位：
    // initEngine 内部发的 MODEL_LOADED 此刻尚无订阅者，不能只依赖事件回调用 applyFraming。
    if (ok) getManager()?.applyFraming('half')
  } catch (err: unknown) {
    console.error('[HubView] Model init failed:', err)
    modelState.value = 'error'
  }
  if (perf) { performance.mark('hub-engine-end'); performance.measure('hub > initEngine', 'hub-engine-start', 'hub-engine-end') }

  if (perf) performance.mark('hub-listeners-start')
  await setupModelChangeListener(listeners, triggerSpeechBubble)
  if (perf) { performance.mark('hub-listeners-end'); performance.measure('hub > setupModelChangeListener', 'hub-listeners-start', 'hub-listeners-end') }

  if (perf) performance.mark('hub-live2d-ready')

  // 启动 PixiJS ticker，30fps 驱动渲染——仅在模型已 ready 时起。无模型（empty）时根本没有 manager，
  // 不空转；之后导入并启用模型由 useLive2D 的 MODEL_CHANGED 懒加载路径自己补启。
  const mgr = getManager()
  if (modelState.value === 'ready') mgr?.startTicker()

  // 空闲期非阻塞预热（隐藏 + 入缓存）：只调度、不 await —— 绝不阻塞下方监听注册与桌宠恢复。
  // 预热进行中就被点击时，open() 会等同 label 的 in-flight 预热再激活，不会重复建窗。
  if (!disposed) cancelPrewarm = runWhenIdle(() => { if (!disposed) void prewarmAuxWindows() })
  // 批 262 刀三：此处原有「失焦/最小化 → isWindowHidden → 暂停 orb 动画与状态栏时钟」整段，已删。
  // 取证见 docs/polish/discussions/2026-10-23-可见性事件取证.md：
  //   ① `tauri://minimized` / `tauri://unminimized` **零生产者**——全仓 Rust 0 命中、cargo registry
  //      0 次、`tauri::WindowEvent` 枚举**没有 Minimized 变体** ⇒ 这两条监听从未触发过；
  //   ② 挂钟已在刀一与窗口可见性解耦，`isWindowHidden` 只剩赋值、无人读；
  //   ③ `.ambient-*` / `.orb*` 那族 CSS 在模板里零引用，且 `--ambient-orb-*` 两套主题都是 transparent。
  // 省耗不靠这里：由 `useVisibilityTicker` 的查询式 `isVisible() / isMinimized()` 承担（不依赖事件生产者）。
  // 保留：聚焦时轻量重载角色状态（聊天窗演化写盘后 hub 需取新值；useCharacter 是组件级实例，不跨窗同步）。
  const onHubFocus = () => { void character.refresh() }
  window.addEventListener('focus', onHubFocus)
  listeners.track(() => { window.removeEventListener('focus', onHubFocus) })

  // ── DPI 变更处理 (R1.1.5, R6.2.2) ──
  listeners.track(
    onDpiChanged((scaleFactor) => {
      const manager = getManager()
      if (manager) {
        manager.handleDpiChange(scaleFactor)
      }
    })
  )

  // 鼠标追踪开关跨窗口同步：设置中心切换时经 input://mouse-move-toggle 广播，
  // hub 菜单开关状态实时跟随（本窗口自身切换时事件回环无害——值一致）
  listeners.track(
    listen<boolean>(EVENT.MOUSE_MOVE_TOGGLE, (event) => {
      mouseTrackingEnabled.value = event.payload !== false
    })
  )

  // 同步动作列表
  listeners.track(
    listen(EVENT.REQUEST_CURRENT_MOTIONS, async () => {
      const manager = getManager()
      if (!manager) return
      if (!currentMotions.value || Object.keys(currentMotions.value).length === 0) {
        await loadMotionsData(manager)
        let retry = 0
        while (Object.keys(currentMotions.value).length === 0 && retry < 10) {
          await new Promise(resolve => setTimeout(resolve, 50)); retry++
        }
      }
      const { emit } = await import('@tauri-apps/api/event')
      await emit(EVENT.REPLY_CURRENT_MOTIONS, { motions: currentMotions.value || {}, aliases: savedAliases.value || {}, expressions: manager.getExpressionList(), ...(await import('@/live2d/pose-layer')).getParameterCatalogForReply(manager.getModel()) })
    })
  )

  // 情绪触发：统一走 useEmotionExpression（2026-09-20 收口遗留 #2）
  // 此前是内联实现（只走旧 emotionMotions/emotionExpressions，永远不碰 preset 通道），
  // 与 useTTS 直调 setExpressionPreset 并行 → 同一情绪打两处、两窗口行为不一致。
  // 现在：表情 preset 优先/旧绑定回退 + 动作绑定 + 词表归一化，全部在共享入口里。
  // 释放走下方 onUnmounted（与其它监听同生命周期，不在 onMounted 里注册 scope 钩子）
  await emotionExpression.init()

  listeners.track(
    listen<{ key: string; value: unknown }>(EVENT.CONFIG_CHANGED, async (event) => {
      if (event.payload.key === '*') {
        window.location.reload()
        return
      }
      if (event.payload.key === 'hub.background') {
        await loadHubBg()
      }
      const k = event.payload.key ?? ''
      if (k.startsWith('tts.') || k.startsWith('voice.')) {
        await loadTtsConfig()
      }
    })
  )

  addLog('system', 'Hub', '🏠 主控台已启动')

  if (perf) {
    // 修复：mark 名不一致（265 行打 'hub-live2d-ready'），引用 '...-end' 导致
    // performance.measure 抛 SyntaxError 中断 mounted 初始化链；再加 try/catch
    // 兜底 Live2D 初始化未完成（mark 未打）的情况
    try {
      performance.measure('hub > total (theme→live2dReady)', 'hub-onmounted-start', 'hub-live2d-ready')
    } catch {
      addLog('info', 'Hub', '跳过性能统计：mark 未打（Live2D 初始化未完成）')
    }
    setTimeout(() => {
      const measures = performance.getEntriesByType('measure')
      measures.sort((a, b) => b.duration - a.duration)
      console.table(measures.map(m => ({ name: m.name, duration: m.duration.toFixed(1) + 'ms' })))
    }, 5000)
  }

  // 恢复桌宠状态
  await restoreDeskPetOnStartup()

  // 订阅委托状态变更事件
  listeners.track(
    subscribeToTaskStatus(async (event) => {
      const { task_id, adapter_name, status, summary } = event
      const label = `[${adapter_name}] ${task_id}`
      switch (status) {
        case 'started':
          addLog('info', 'Delegation', `🚀 委托已启动: ${label}`)
          break
        case 'completed':
          addLog('success', 'Delegation', `✅ 委托完成: ${label}${summary ? ' — ' + summary.slice(0, 100) : ''}`)
          // 2026-08-14 收口：委托完成汇报由 SessionLoop NotificationDrainer 合成隐藏回合
          // （Rust 侧统一，不依赖窗口存活）；前端 auto-turn 注入路径已删除。
          // 本窗口派发的委托仅更新本地 store 状态（per-window 上下文）。
          const isLocalDispatch = delegationStore.activeDelegations.some(d => d.taskId === event.task_id)
          if (isLocalDispatch) {
            delegationStore.updateStatus(event.task_id, 'completed', event.summary || undefined)
          }
          break
        case 'failed':
          addLog('error', 'Delegation', `❌ 委托失败: ${label}${summary ? ' — ' + summary.slice(0, 100) : ''}`)
          break
        case 'timeout':
          addLog('warning', 'Delegation', `⏰ 委托超时: ${label}`)
          break
        case 'cancelled':
          addLog('warning', 'Delegation', `🚫 委托已取消: ${label}`)
          break
      }
      // Phase 4: 转发委托事件到 persona 桥接层，获取人设化响应
      const personaMsg = await handleDelegationEvent(event, delegationStore.updateStatus)
      if (personaMsg) {
        triggerSpeechBubble(personaMsg, 8000)
      }
    })
  )
  // 派发前失败只落档案、不发 task-status：按档案登记 failed 卡，面板可见、可点进详情
  listeners.track(subscribeToTaskSession(record => delegationStore.ingestDispatchFailure(record)))

  // ── 注册缺失的事件监听 (R22 审计修复) ──

  // A: shell://stdout, shell://stderr, shell://error, shell://close
  listeners.track(
    listen(EVENT.SHELL_STDOUT, (e) => addLog('info', 'Shell', `[PID ${(e.payload as { pid: number }).pid}] ${(e.payload as { data: string }).data}`))
  )
  listeners.track(
    listen(EVENT.SHELL_STDERR, (e) => addLog('error', 'Shell', `[PID ${(e.payload as { pid: number }).pid}] ${(e.payload as { data: string }).data}`))
  )
  listeners.track(
    listen(EVENT.SHELL_ERROR, (e) => addLog('error', 'Shell', `[PID ${(e.payload as { pid: number }).pid}] Error: ${(e.payload as { error: string }).error}`))
  )
  listeners.track(
    listen(EVENT.SHELL_CLOSE, (e) => addLog('info', 'Shell', `[PID ${(e.payload as { pid: number }).pid}] Closed (exit: ${(e.payload as { exitCode: number | null }).exitCode})`))
  )

  // D: live2d://model-load-error
  listeners.track(
    listen(EVENT.MODEL_LOAD_ERROR, (e) => {
      const payload = e.payload as { message: string; path?: string; source?: string }
      if (payload.source !== appWindow.label) return
      addLog('error', 'Live2D', `模型加载失败: ${payload.message}`)
      modelState.value = 'error'
    })
  )

  // D2: live2d://model-loaded — 换装成功即复位，避免一次失败后 modelState 永久卡在 'error'
  listeners.track(
    listen<{ source: string }>(EVENT.MODEL_LOADED, (event) => {
      if (event.payload.source !== appWindow.label) return
      modelState.value = 'ready'
      // 画幅适配（2026-09-20）：注册表的 defScale 是绝对倍率，乘的是 moc3 内部像素尺寸，
      // 对 4K 级画布模型（llny 实测内部 4165×6785）会严重溢出——画布仅 1225×850，
      // scale=0.26 后仍高 1764px，纵向溢出 208%，可见区只剩中间一条 → 看起来像没渲染。
      // 改为每次加载成功后按画布尺寸重算取景，与 AAAAGENT 的 framing 同语义。
      getManager()?.applyFraming('half')
    })
  )

  // E: deskpet://chat-message — 从桌宠窗口发来的聊天消息（转发执行 + 结果回流见 useDeskPetRelay）
  listeners.track(deskPetRelay.listenForwards())

  // chat-history 跨窗口同步：chat-room 发送消息后 hub 历史面板跟随刷新
  await initSessionListener()
  } catch (err: unknown) {
    addLog('error', 'Hub', `❌ 主控台初始化失败: ${getErrorMessage(err)}`)
    await reportStartupStage('failed', getErrorMessage(err)).catch(error => console.error('[startup] report failed:', error))
  }
})

onUnmounted(() => {
  disposed = true
  cancelPrewarm?.()
  getManager()?.stopTicker()
  unlistenVisibilityTicker?.()
  listeners.dispose()
  emotionExpression.dispose()
  destroySessionListener()
  agentState.destroy()
  // 麦克风流不随窗口销毁自动释放：VAD 循环与 MediaStream 需显式停止
  stopAutoVoice()
})
</script>

<template>
  <div class="hub-container window-root">
    <!-- 窗口拖拽区域 -->
    <div class="drag-region" @mousedown="startDrag"></div>

    <!-- 自定义背景层 -->
    <div class="hub-bg-layer" :style="{
      backgroundImage: hubBgSrc ? `url(${hubBgSrc})` : 'none',
      filter: `blur(${hubBg.bgBlur}px)`, opacity: hubBg.bgOpacity,
      backgroundColor: hubBg.bgColor || undefined,
    }"></div>

    <!-- 右上角：纯净模式开关在窗口控制左侧，不属于任何被隐去的浮层 -->
    <div class="hud-corner">
      <HudToggle :pure="hudPure" @toggle="hudPure = !hudPure" />
      <WindowControls maximizable close-action="close" />
    </div>

    <!-- 顶部状态栏（心情在左侧面板展示，这里不重复） -->
    <StatusBar
      class="hud-fade" :class="{ 'hud-off': hudPure }" :inert="hudPure"
      :model-state="modelState" :agent-state="agentState.agentState.value" :agent-tool-name="agentState.agentToolName.value" :screen-watch="screenWatchEnabled"
      @open-settings="settings.open" @open-agent="agent.open" />

    <!-- ConfigManager 降级 banner（R2.x：只读降级 + 一次呈现，避开顶部控件行） -->
    <ConfigDegradedBanner :top="48" />

    <!-- 工具确认弹窗（tool://confirm-required 消费者，Teleport 到 body） -->
    <ToolConfirmPopup />
    <!-- ask 结构化提问弹窗（askForm 载荷消费者，Claude Code 风格表单态） -->
    <AskQuestionPopup />

    <!-- 左侧信息面板 -->
    <StatusPanel
      class="hud-fade" :class="{ 'hud-off': hudPure }" :inert="hudPure"
      :companion-days="companionDays"
      :mood="currentMood || '开心'"
      :memory-count="memoryCount"
      :model="activeModel"
      :is-desk-pet-active="isDeskPetActive"
      :is-mouse-tracking-enabled="mouseTrackingEnabled"
      :affection-score="character.affectionScore.value"
      :affection-tier="character.affectionTier.value"
      @show-input="handleShowInput"
      @toggle-desk-pet="toggleDeskPet"
      @toggle-mouse-tracking="toggleMouseTracking"
      @scale-change="onScaleChange($event)"
      @pos-change="(axis, v) => onPosChange(axis, v)"
    />

    <!-- Live2D 模型区域 -->
    <div class="model-area">
      <div class="model-bg"></div>
      <canvas ref="live2dCanvas" class="live2d-canvas" :class="{ 'canvas-hidden': modelState !== 'ready' }"></canvas>

      <!-- 模型状态（加载中/失败）：无模型（empty）不覆盖画布，由顶部状态栏「无模型」表达 -->
      <ModelStatusOverlay
        :state="modelState"
        @retry="retryLoadModel"
      />

      <!-- 手动关闭：流式中关掉的这一轮不再被后续 chunk 顶开（useBubbleDismiss） -->
      <SpeechBubble :visible="hubBubble.visible.value" :message="liveText || bubbleMessage" @close="hubBubble.dismiss(); clearBubbleMessage()" />
      <!-- Live2D 名牌 -->
      <Transition name="badge-fade">
        <div v-if="isAutoVoiceMode" class="model-badge">
          <span class="badge-name">夜璃</span>
          <span class="badge-sep">·</span>
          <span class="badge-status">正在倾听</span>
        </div>
      </Transition>
    </div>

    <!-- 底部区域: 输入框(可折叠) + 功能栏(始终可见) -->
    <div class="bottom-area hud-fade" :class="{ 'hud-off': hudPure }" :inert="hudPure">
      <ChatHistoryPanel
        v-if="showInput"
        :is-chat-history-open="isChatHistoryOpen"
        :chat-history="chatHistory"
        :is-playing-tts="isPlayingTTS"
        @stop-tts="stopTTS"
        @toggle-history="isChatHistoryOpen = !isChatHistoryOpen"
        @open-chat-window="chatRoom.open"
        @clear-history="clearChatHistory"
      />
      <Transition name="input-fade">
        <MessageComposer v-if="showInput" ref="quickInputRef" v-model="quickMessage"
          class="hub-composer" :is-thinking="isThinking" :is-playing-tts="isPlayingTTS"
          placeholder="与夜璃说点什么…" @send="sendQuickMessage" @stop="cancelChat" @stop-tts="stopTTS">
          <template #tools>
          <button
            class="mic-btn"
            :class="{ recording: isRecording, 'auto-voice': isAutoVoiceMode }"
            @click="toggleVoiceMode"
            :title="isAutoVoiceMode ? '关闭语音' : '语音输入'"
            :aria-label="isAutoVoiceMode ? '关闭语音' : '语音输入'"
            :aria-pressed="isAutoVoiceMode"
          >
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="3.000 0.750 12.000 16.500" width="14" height="18">
              <path d="M9,0.75C7.343,0.75,6,2.093,6,3.75L6,8.25C6,9.907,7.343,11.25,9,11.25C10.657,11.25,12,9.907,12,8.25L12,3.75C12,2.093,10.657,0.75,9,0.75ZM9,2.25C9.828,2.25,10.5,2.922,10.5,3.75L10.5,8.25C10.5,9.078,9.828,9.75,9,9.75C8.172,9.75,7.5,9.078,7.5,8.25L7.5,3.75C7.5,2.922,8.172,2.25,9,2.25ZM3,9.75L4.5,9.75C4.914,12.237,6.746,14.25,9,14.25C11.254,14.25,13.086,12.237,13.5,9.75L15,9.75C14.574,12.848,12.332,15.335,9.75,15.699L9.75,17.25L8.25,17.25L8.25,15.699C5.668,15.335,3.426,12.848,3,9.75Z" :fill="`var(--icon-muted)`"/>
            </svg>
          </button>
          </template>
        </MessageComposer>
      </Transition>

      <QuickActions
        :chat-open="chatRoom.visible.value" :agent-open="agent.visible.value" :settings-open="settings.visible.value"
        @open-chat-room="chatRoom.open" @open-settings="settings.open" @open-agent="agent.open"
      />
    </div>

    <!-- 委托状态面板（右上） -->
    <DelegationPanel
      :hud-hidden="hudPure"
      :delegations="delegationStore.activeDelegations"
      @cancel="(taskId: string) => cancelActiveDelegation(taskId, (tid, status) => delegationStore.updateStatus(tid, status))"
      @inspect="(taskId: string) => inspectDelegation(taskId, agent.open, (msg: string) => triggerSpeechBubble(msg, 6000))"
      @clear="delegationStore.clearFinished"
    />
  </div>
</template>

<style scoped>
.hub-container {
  /* HubView-only tokens (not in global yeli-tokens.css) */
  --btn-send-bg:         var(--interactive-primary);
  --btn-send-border:     var(--border-focus);
  --send-icon-fill:      var(--clr-on-primary);

  width: 100vw;
  height: 100vh;
  position: relative;
  border-radius: 32px;
  background: var(--clr-surface);
  color: var(--text-primary);
  font-family: var(--font-family-primary);
  overflow: hidden;
}

/* ── 毛玻璃高光覆盖（颜色随主题 ambient token 联动，见 yeli-tokens.css） ── */
.hub-container::before {
  content: '';
  position: absolute;
  inset: 0;
  z-index: -1;
  background:
    radial-gradient(ellipse 80% 55% at 25% 15%, var(--ambient-halo-1) 0%, transparent 60%),
    radial-gradient(ellipse 55% 70% at 72% 55%, var(--ambient-halo-2) 0%, transparent 55%),
    radial-gradient(ellipse 50% 50% at 50% 80%, var(--ambient-halo-3) 0%, transparent 50%);
  pointer-events: none;
}

/* ── 窗口拖拽区域 ── */
.drag-region {
  position: absolute;
  top: 0;
  left: 0;
  right: 0;
  height: 48px;
  z-index: 25;
}

/* ── 自定义背景层 ── */
.hub-bg-layer {
  position: absolute;
  inset: 0;
  pointer-events: none;
  z-index: 0;
  background-size: cover;
  background-position: center;
  background-repeat: no-repeat;
}

/* 批 262 刀三：此处原有「环境光晕」整族样式（`.ambient-bg` / `.orb` / `.ambient-paused .orb` /
   `.orb-1..3` / `@keyframes orb-drift`，43 行）已删除。它不是"暂时没绑"，而是**一直没有元素**：
   模板里 `ambient|orb` 零引用，且 `--ambient-orb-1/2/3` 在暗亮两套主题里都是 `transparent`
   ⇒ 就算绑上也看不见。要恢复这层视觉请先设计（那是加功能，不是修 bug）。详见
   docs/polish/discussions/2026-10-23-可见性事件取证.md。 */

/* ── 右上角：纯净模式开关 + 窗口控制（按钮样式在 WindowControls 组件）──
   ❗ 老的 `.window-controls` 包裹层 14px + 子组件根节点同名被 scoped 重复命中，按钮实际距边 28px；
   flex 行不能再重叠匹配，故改类名并把有效位置显式写成 28px（与改前一致）。 */
.hud-corner {
  position: absolute;
  top: 28px;
  right: 28px;
  z-index: 30;
  display: flex;
  align-items: center;
  gap: 8px;
}

/* ── Live2D 模型区域 ── */
/* 容器铺满主界面（四周留 5px），画布本身透明（backgroundAlpha:0） */
.model-area {
  position: absolute;
  inset: 5px;
  z-index: 3;
  pointer-events: none;
  display: flex;
  align-items: center;
  justify-content: center;
}
.model-bg {
  position: absolute;
  inset: -15%;
  background: transparent;
  z-index: 0;
}
.live2d-canvas {
  width: 100%;
  height: 100%;
  display: block;
  position: relative;
  z-index: 1;
}

.canvas-hidden {
  visibility: hidden;
}

/* ── Live2D 名牌 ── */
.model-badge {
  position: absolute;
  bottom: 20%;
  left: 50%;
  transform: translateX(-50%);
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 5px 14px;
  background: var(--panel-bg);
  border: 0.5px solid var(--panel-border);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border-radius: var(--radius-full);
  z-index: 2;
  white-space: nowrap;
  box-shadow:
    var(--panel-shadow-in),
    0 0 10px rgba(255,255,255,0.03),
    var(--panel-shadow-out);
}
.badge-name {
  font-size: 11px;
  font-weight: 600;
  color: var(--text-primary);
  letter-spacing: -0.01em;
}
.badge-sep {
  font-size: 11px;
  color: var(--text-label);
}
.badge-status {
  font-size: 10px;
  font-weight: 400;
  color: var(--text-secondary);
}

/* ── 名牌淡入淡出 ── */
.badge-fade-enter-active,
.badge-fade-leave-active {
  transition: all 0.3s cubic-bezier(0.4, 0, 0.2, 1);
}
.badge-fade-enter-from,
.badge-fade-leave-to {
  opacity: 0;
  transform: translateX(-50%) translateY(6px);
}

/* ── 底部区域 ── */
.bottom-area {
  --hud-shift: 6px;   /* 纯净模式淡出时底部面板向下微移（顶部面板默认向上） */
  position: absolute;
  bottom: 2.5%;
  left: 22%;
  width: 56%;
  z-index: 10;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}

/* ── 输入框 ── */
.input-wrapper {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 440px;
  max-width: 100%;
  height: 42px;
  background: var(--glass-bg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: 0.5px solid var(--input-border);
  border-radius: var(--radius-full);
  box-shadow:
    var(--panel-shadow-in),
    0 0 12px rgba(255,255,255,0.02),
    var(--panel-shadow-out);
  padding: 3px 10px 3px 18px;
  transition: all 0.3s cubic-bezier(0.4, 0, 0.2, 1);
}
.input-wrapper:focus-within {
  border-color: var(--border-focus);
  background: var(--glass-bg);
  box-shadow:
    var(--panel-shadow-in),
    0 0 0 3px var(--interactive-focus),
    0 0 16px var(--focus-glow);
}
.quick-input {
  flex: 1;
  border: none;
  outline: none;
  background: transparent;
  color: var(--input-text);
  font-size: 13px;
  padding: 6px 0;
  font-family: inherit;
  letter-spacing: -0.01em;
  min-width: 0;
}
.quick-input::placeholder {
  color: var(--input-placeholder);
}

/* Shared composer adapts the Hub shell while retaining its placement. */
.hub-composer { width: 440px; max-width: 100%; }
.hub-composer :deep(.composer-tool) { width: 30px; height: 30px; }
.hub-composer :deep(.composer-send) { width: 32px; height: 32px; }

.mic-btn {
  width: 30px;
  height: 30px;
  border-radius: var(--radius-full);
  background: var(--btn-glass);
  border: none;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}
.mic-btn:hover {
  background: var(--btn-glass-hover);
}
.mic-btn.auto-voice {
  background: var(--settings-accent-bg);
}
.mic-btn.auto-voice svg path {
  fill: var(--interactive-primary);
}
.mic-btn.recording {
  background: color-mix(in srgb, var(--status-danger) 15%, transparent);
  animation: pulse-rec 1.5s ease-in-out infinite;
}
.mic-btn.recording svg path {
  fill: var(--status-danger);
}
@keyframes pulse-rec {
  0%, 100% { box-shadow: 0 0 0 0 color-mix(in srgb, var(--status-danger) 25%, transparent); }
  50% { box-shadow: 0 0 0 5px color-mix(in srgb, var(--status-danger) 0%, transparent); }
}

/* ── 发送按钮 ── */
.send-btn {
  width: 32px;
  height: 32px;
  border-radius: var(--radius-full);
  background: var(--btn-send-bg);
  border: 0.5px solid var(--btn-send-border);
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  flex-shrink: 0;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}
.send-btn.disabled {
  opacity: 0.35;
  cursor: not-allowed;
}
.send-btn:not(.disabled):hover {
  background: var(--btn-send-bg);
  transform: scale(1.06);
}
.send-btn:not(.disabled):active {
  transform: scale(0.96);
}

.input-fade-enter-active,
.input-fade-leave-active {
  transition: all 0.3s cubic-bezier(0.4, 0, 0.2, 1);
}
.input-fade-enter-from,
.input-fade-leave-to {
  opacity: 0;
  transform: translateY(10px);
}


/* Theme and keyboard adaptation only; preserve the original desktop geometry. */
.hub-container::before { content: none; }
.quick-input::placeholder { color: var(--text-secondary); opacity: 1; }
.hub-container :deep(:is(button, input):focus-visible) { outline: 2px solid var(--border-focus); outline-offset: 3px; }
</style>
