<script setup lang="ts">
import { ref, reactive, computed, onMounted, onUnmounted } from 'vue'
import { clearHistoryDB } from '@/core/Database'
import { useRustConfig } from '@/composables/useRustConfig'
import { useChat, type SendSource } from '@/composables/useChat'
import type { AgentModeValue } from '@/composables/useChatConfig'
import { useTTS } from '@/composables/useTTS'
import { useAgentProgress } from '@/composables/useAgentProgress'
import { useForkSession } from '@/composables/useForkSession'
import { emit, listen } from '@tauri-apps/api/event'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { EVENT } from '@/types/events'
import type { ContextCompactedPayload, MediaGeneratedPayload, MediaTaskProgressPayload, StickerChatPayload } from '@/types/events'
import { readStickerPlacement, type ChatEntry, type ChatPart } from '@/core/chatFlow'

import { open } from '@tauri-apps/plugin-dialog'
import { attachmentsCopy, imageAdmit } from '@/api/fs'
import { rememberImageRef, toAssetUrl } from '@/composables/useImageRefs'
import { goalConfirm } from '@/api/goal'
import { isConfigDegradedError } from '@/api/rpc'
import { SKILLS_LIST_KEY } from '@/core/SkillManager'
import { useDrag } from '@/composables/useDrag'
import WindowControls from '@/components/WindowControls.vue'
import { useVoiceInput } from '@/composables/useVoiceInput'
import type { IMIncomingMessageEvent, IMStatusChangedEvent, SessionMeta, IMChannelStatus } from '@/types/session'

// ── 子组件 ──
import ConfigDegradedBanner from '@/components/ConfigDegradedBanner.vue'
import ToolConfirmPopup from '@/components/ToolConfirmPopup.vue'
import AskQuestionPopup from '@/components/AskQuestionPopup.vue'
// 批 262 刀二：确认弹窗改由窗口外壳 App.vue 统一挂载（此处不再挂，否则同窗口双弹窗）
import ChatStatusCard from '@/components/ChatStatusCard.vue'
import SessionSidebar from './chat/SessionSidebar.vue'
import MessageList from './chat/MessageList.vue'
import MediaTaskStrip from './chat/MediaTaskStrip.vue'
import { useMediaTasks } from '@/composables/useMediaTasks'
import ChatInput from './chat/ChatInput.vue'
import { useConfirm } from '@/composables/useConfirm'

// ── 应用内确认/通知对话框（替代原生 alert/confirm）──
const { confirm: confirmDialog, notify: notifyDialog } = useConfirm()

// ── 常量 ──
const UI_MENU = '<svg viewBox="0 0 256 256"><line x1="40" y1="128" x2="216" y2="128" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><line x1="40" y1="64" x2="216" y2="64" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><line x1="40" y1="192" x2="216" y2="192" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line></svg>'
const UI_TRASH = '<svg viewBox="0 0 256 256"><line x1="216" y1="56" x2="40" y2="56" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><line x1="104" y1="104" x2="104" y2="168" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><line x1="152" y1="104" x2="152" y2="168" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16"></line><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M200,56V208a8,8,0,0,1-8-8H64a8,8,0,0,1-8-8V56"></path><path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="16" d="M168,56V40a16,16,0,0,0-16-16H104A16,16,0,0,0,88,40V56"></path></svg>'

// ── 窗口控制 ──
const { startDrag } = useDrag()
// 按钮本体在 WindowControls 组件（close-action="hide"：重开秒开，保留会话状态）

// ── 中央状态 ──
const { stopTTS, isPlayingTTS, loadTtsConfig } = useTTS()
const { isAutoVoiceMode, isRecording, toggleVoice, stopAutoVoice } = useVoiceInput(async (text) => {
  inputText.value = text
  // 批 261 P0：语音来源不得解析斜杠命令（ASR 有损 + 自动语音模式下用户未逐条决策）
  await sendMessage('voice')
})
// Agent 任务进度（agent://progress 步骤/工具 + agent://state idle 清除）
const { step, tool, init: initAgentProgress, destroy: destroyAgentProgress, stepPercent } = useAgentProgress()
const {
  chatInputText: inputText, chatHistory,
  bubbleMessage,
  isSending, cancelChat,
  liveEntryId,
  sendMessage: coreSendMessage, clearChatHistory, loadChatHistory,
  loadSkills, loadMcpConfigs,
  agentMode, setAgentMode,
  initSessionListener, destroySessionListener,
  clearBubbleMessage,
  // 1c：切会话时拉未认领 turns（retrofill 补渲染，不播 TTS）
  pollClaimedTurns,
} = useChat()

// ── 侧边栏 & 会话管理 ──
// 展开状态持久化到 chat.sidebarOpen（跨窗口/重启保持用户偏好）
const isSidebarOpen = ref(true)
// 侧边栏挂载门控：持久化状态恢复完成前不渲染——避免先按默认 open 渲染、
// 再异步切到 closed 播放关闭动画（且恢复前有短暂展开闪烁）
const sidebarReady = ref(false)
const toggleSidebar = async () => {
  isSidebarOpen.value = !isSidebarOpen.value
  try {
    await useRustConfig().set('chat.sidebarOpen', isSidebarOpen.value)
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉避免未处理拒绝
  }
}
const sessions = ref<SessionMeta[]>([])

const imStatus = reactive<Record<string, IMChannelStatus>>({
  qq: 'disconnected',
  wechat: 'disconnected',
})

/** 事件订阅登记器（R47）：onMounted 链中逐条登记，onUnmounted 统一释放；
 *  竞态安全——卸载先于 listen resolve 时迟到的监听器立即释放 */
const listeners = createUnlistenRegistry()
let compactNoticeTimer: number | undefined

// ── 上下文压缩提示（agent://context-compacted → 状态卡 compact 层，6s 自动消隐）──
const compactNotice = ref<string | null>(null)
const activeSessionId = ref('default')

// ── 长媒体任务（视频）卡片：进度事件 + 冷启动补拉合并，见 composables/useMediaTasks ──
const { tasks: mediaTasks, applyProgress: applyMediaProgress, seed: seedMediaTasks, cancel: cancelMediaTask } =
  useMediaTasks(activeSessionId)
const mediaTaskError = ref<string | null>(null)
async function onMediaTaskCancel(taskId: string) {
  const message = await cancelMediaTask(taskId)
  mediaTaskError.value = message
  if (message) window.setTimeout(() => { mediaTaskError.value = null }, 8000)
}

const loadSessions = async () => {
  // P12: sessions 与 activeId 相互独立，并行拉取省一次 IPC 往返
  const [savedSessions, active] = await Promise.all([
    useRustConfig().get<SessionMeta[]>('chat.sessions'),
    useRustConfig().get<string>('session.activeId'),
  ])
  const sessionsVal = savedSessions ?? ([{ id: 'default', title: '新建对话', updatedAt: Date.now(), type: 'local' }] as SessionMeta[])
  sessions.value = sessionsVal.map((s) => ({ ...s, type: s.type || 'local' })).sort((a, b) => b.updatedAt - a.updatedAt)
  activeSessionId.value = active ?? 'default'
}
const saveSessions = async () => {
  try {
    await useRustConfig().set('chat.sessions', sessions.value)
    await useRustConfig().set('session.activeId', activeSessionId.value)
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉避免未处理拒绝（绝不虚报保存成功）
  }
}

// ── 会话分叉 ──
const { forkSession } = useForkSession({
  sessions,
  activeSessionId,
  isSending,
  pollClaimedTurns,
  clearBubbleMessage,
  saveSessions,
  loadChatHistory,
})

/** P1 消息级分叉：从指定回合分叉（through_turn 含该回合——含其 user 输入与 assistant 回复） */
const onForkTurn = (turnId: string) => {
  forkSession(activeSessionId.value, { kind: 'through_turn', turnId })
}
const createNewSession = async () => {
  await cancelChat()
  const id = 'session_' + Date.now()
  sessions.value.unshift({ id, title: '新建对话', updatedAt: Date.now(), type: 'local' })
  activeSessionId.value = id
  // N-1：新建会话重置显式 session（poll 内部同步写 explicitSessionId）——否则旧 explicitSessionId
  // 永久钉住：新会话 turn://available 漏认领、旧会话在飞事件被接受写入新会话历史（I-2 反方向污染）
  pollClaimedTurns(id)
  clearBubbleMessage()   // P2-12: encapsulated
  await saveSessions()
  await loadChatHistory()
  await emit(EVENT.SESSION_CHANGED, { sessionId: id })
}
const switchSession = async (id: string) => {
  if (activeSessionId.value === id) return
  await cancelChat()
  activeSessionId.value = id
  // I-2：切会话先同步设置显式 session（poll 内部同步写 explicitSessionId），
  // 使随后 turn://available 过滤与 poll 立即用新 session——不等 cfg.sessionId 的
  // config://changed 异步同步，避免跨会话污染/漏认领。
  pollClaimedTurns(id)
  clearBubbleMessage()   // P2-12: encapsulated
  await saveSessions()
  // loadChatHistory 由下方的 SESSION_CHANGED listener 驱动，避免重复加载
  await emit(EVENT.SESSION_CHANGED, { sessionId: id })
  stopTTS()
}
const deleteSession = async (id: string) => {
  if (sessions.value.length <= 1) {
    await notifyDialog({ title: '无法删除', message: '至少保留一个对话框哦！' })
    return
  }
  const ok = await confirmDialog({
    title: '删除对话',
    message: '确定要删除这个对话吗？删除后无法恢复。',
    confirmText: '删除',
    danger: true,
  })
  if (!ok) return
  if (activeSessionId.value === id) await cancelChat()
  try {
    await clearHistoryDB(id)
  } catch (e) {
    console.error('[ChatView] delete session history failed:', e)
    await notifyDialog({ title: '删除失败', message: '对话记录未能删除，请稍后重试。' })
    return
  }
  sessions.value = sessions.value.filter(s => s.id !== id)
  if (activeSessionId.value === id) {
    activeSessionId.value = sessions.value[0].id
    // N-1：删除当前会话后重置显式 session 到新的活跃会话（防旧 explicitSessionId 钉住过滤器）
    pollClaimedTurns(activeSessionId.value)
    await saveSessions()
    await loadChatHistory()
  } else {
    await saveSessions()
  }
}

// ── Agent 模式切换（minimal=日常·安全工具集 / full=工作·全量工具）──
// 分段控件（seg）两按钮直选；发送中禁切（本回合 request 已按旧模式构建并发出，
// 切换只影响下一回合，UI 状态与实际不符会误导，干脆锁住）
const selectAgentMode = (mode: AgentModeValue) => {
  if (isSending.value || agentMode.value === mode) return
  setAgentMode(mode)
}

// ── 顶栏会话标题 ──
const activeSessionTitle = computed(() =>
  sessions.value.find(s => s.id === activeSessionId.value)?.title ?? '夜璃',
)

// ── 消息操作 ──
const copiedId = ref<string | null>(null)
const previewImageUrl = ref<string | null>(null)

const copyToClipboard = async (text: string, id: string) => {
  await navigator.clipboard.writeText(text)
  copiedId.value = id
  setTimeout(() => { if (copiedId.value === id) copiedId.value = null }, 2000)
}

const clearChat = async () => {
  const ok = await confirmDialog({
    title: '清空对话',
    message: '确定要清空当前对话的所有记忆吗？',
    confirmText: '清空',
    danger: true,
  })
  if (!ok) return
  const sessionId = activeSessionId.value
  if (!await clearChatHistory()) return
  const current = sessions.value.find(s => s.id === sessionId)
  if (current) current.title = '新建对话'
  await saveSessions()
}

// source 必须透传给核心 —— 批 261 P0 第一次修复在这里翻车：包装零参，把 'voice' 吞掉，
// 语音仍走默认 'text' 从而保留命令权限（`vue-tsc` TS2554 才把它暴露出来）。
const sendMessage = async (source: SendSource) => {
  const text = inputText.value.trim()
  if (!text) return
  const currentSession = sessions.value.find(s => s.id === activeSessionId.value)
  if (currentSession && currentSession.title === '新建对话') {
    currentSession.title = text.length > 15 ? text.slice(0, 15) + '...' : text
    currentSession.updatedAt = Date.now()
    await saveSessions()
  }
  await coreSendMessage(source)
  if (currentSession) { currentSession.updatedAt = Date.now(); await saveSessions() }
}

// ── L2：GOAL_PROPOSAL 开始目标（确认「是否要做」→ 后端拆解）──
// sessionLoop.enabled 门控已移除（2026-08-26，随设置开关下线）——B4 收口后
// SessionLoop 是唯一对话驱动器，常开，goal 事件始终被 Rust actor 接收。
const handleStartGoal = async (goal: string) => {
  try {
    await goalConfirm(goal, activeSessionId.value)
  } catch (e) {
    console.error('[chat] goalConfirm failed:', e)
  }
}

// ── 媒体生成（media://generated → 当前 assistant 回合追加 media part）──
// 刻意不接 useAgentProgress：那条链一收到 agent://state idle 就清步骤/工具态，
// 而生成任务在回合内异步完成，进度卡会被提前清掉（且 payload 根本没有百分比）。
// 落点选择：优先 live entry（正在流式的回合），其次最后一条 assistant，都没有才新建——
// 新建条目只在本窗口的内存历史里（DB 由 Rust 写），refetch 后由 Rust 侧的 parts 承接。
const attachMediaPart = (payload: MediaGeneratedPayload) => {
  const assets = (payload.assets ?? []).filter(a => a && typeof a.id === 'string' && a.id)
  if (assets.length === 0) return
  const part: ChatPart = { kind: 'media', media: { capability: payload.capability ?? '', assets } }
  const live = liveEntryId.value
    ? chatHistory.value.find(e => e.id === liveEntryId.value && e.role === 'assistant')
    : undefined
  const target: ChatEntry | undefined = live
    ?? [...chatHistory.value].reverse().find(e => e.role === 'assistant')
  if (target) {
    // 整体换数组而非 push：MessageList 的分段缓存以 parts 引用为键，原地 push 不会重算
    target.parts = [...target.parts, part]
  } else {
    chatHistory.value.push({
      id: `media_${Date.now()}`,
      role: 'assistant',
      parts: [part],
      timestamp: Date.now(),
    })
  }
}

// ── 附件 ──
const handleAttachMedia = async () => {
  try {
    const selected = await open({ multiple: false, filters: [{ name: 'Media', extensions: ['png', 'jpg', 'jpeg', 'gif', 'webp', 'mp4', 'webm'] }] })
    if (selected && typeof selected === 'string') {
      if (selected.match(/\.(mp4|webm)$/i)) {
        // 视频：走 attachmentsCopy 旧链路（asset:// scope 已收窄到 $APPDATA/**，
        // 任意路径文件必须先复制进 attachments/ 再 convertFileSrc）
        const dest = await attachmentsCopy(selected)
        const url = toAssetUrl(dest)
        inputText.value += `\n[video](${url})\n`
      } else {
        // 图片（2026-08-22 统一附件链路）：imageAdmit 规范化（EXIF/长边≤2048px/
        // ≤2MiB）+ content-addressed 持久存储，返回 [image:sha256:...] 引用标记——
        // 与 vision action=read 工具同管线，请求构建期 Rust 侧展开为多模态 image 块，
        // 模型真正看到图片字节（旧链路只发 asset:// URL 文本，模型无法视觉理解）。
        // 渲染由 MessageBubble 经 useImageRefs 解析；此处预热缓存跳过 RPC 回查。
        const ref = await imageAdmit(selected)
        rememberImageRef(ref.id, ref.path)
        inputText.value += `\n[image:${ref.id}]\n`
      }
    }
  } catch (err) { console.error("选择文件失败:", err) }
}

// ── 生命周期 ──
// F-3: 外层 try/catch 兜底串行初始化链——任一 await reject 不再 unhandled rejection；已注册的 listener 仍由 onUnmounted 清理。
// ⚠️ 订阅注册**不许在这条链上 await**（批 258）：`listeners.track()` 本来就收未 resolve 的注册（失败只 warn、dispose 后迟到即释放）；await 把失败抢回直线控制流 ⇒ 一路被拒带走其后全部订阅与链尾的媒体台账补拉、搜索跳转，而聊天室看着完全正常，只剩一句 console。
onMounted(async () => {
  try {
    // 互不依赖的只读配置 / 会话列表并行拉取（原先三段串行：侧栏状态 → 会话列表 → ……链尾再读搜索跳转）。
    // 三路各自容错：任一路读挂不能带走其余两路，更不能中断后面的订阅注册（批 258）。
    const [savedSidebarOpen, jumpConfig] = await Promise.all([
      useRustConfig().get<boolean>('chat.sidebarOpen').catch(() => null),
      useRustConfig().get<{ messageId: number; sessionId: string } | null>('chat.searchJump')
        .catch((e) => { console.warn('[chat] 读取搜索跳转位失败:', e); return null }),
      loadSessions().catch((e) => { console.error('[chat] 会话列表加载失败:', e) }),
    ])
    // 恢复侧栏展开状态（持久化于 chat.sidebarOpen）：SessionSidebar 直接以最终状态渲染，不播关闭动画
    if (typeof savedSidebarOpen === 'boolean') isSidebarOpen.value = savedSidebarOpen
    sidebarReady.value = true

    // 搜索跳转要在 initSessionListener 之前把目标会话立为当前会话：监听器一旦就位，后续事件都按当前会话判断。
    // 目标会话的历史载入只发起一次（useChat 在有跳转位时不自己载入历史），与下面的订阅注册并行，链尾再收口。
    // 写配置失败（含降级）只影响下次打开时的会话指针，不该让用户点进来看不到搜到的那条消息。
    let jumpLoad: Promise<void> | null = null
    if (jumpConfig) {
      activeSessionId.value = jumpConfig.sessionId
      try {
        // P12: 两个 set 相互独立，并行执行
        await Promise.all([
          useRustConfig().set('chat.searchJump', null),
          useRustConfig().set('session.activeId', jumpConfig.sessionId),
        ])
      } catch (err) {
        // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉避免未处理拒绝（绝不虚报保存成功）
        if (!isConfigDegradedError(err)) console.error('[chat] 搜索跳转位写回失败:', err)
      }
      jumpLoad = loadChatHistory(jumpConfig.sessionId)
        .catch((e) => { console.warn('[chat] 搜索跳转会话历史载入失败:', e) })
    }
    await initSessionListener()
    // Agent 任务进度监听（agent://progress → 输入框上方进度条）
    initAgentProgress().catch(e => console.warn('[chat] agent progress init failed:', e))

    // 监听全局配置变化
    listeners.track(listen<{ key: string; value: unknown }>(EVENT.CONFIG_CHANGED, async (event) => {
      if (event.payload.key === '*') {
        window.location.reload()
        return
      }
      const k = event.payload.key ?? ''
      if (k.startsWith('tts.') || k.startsWith('voice.')) {
        await loadTtsConfig()
      }
      // Skill/MCP 编辑入口已迁入设置窗口：改动经 config://changed 广播，此处热同步
      // 内存态（发送消息时 buildChatRequest 读取的是内存 refs，不同步会用旧配置）
      if (k === SKILLS_LIST_KEY) await loadSkills()
      if (k === 'mcp.configs') await loadMcpConfigs()
    }))

    listeners.track(listen<IMIncomingMessageEvent>(EVENT.IM_MESSAGE, async (event) => {
      const { sessionId, channel, title, updatedAt } = event.payload
      const exists = sessions.value.find((s) => s.id === sessionId)
      if (exists) {
        exists.updatedAt = updatedAt
      } else {
        // 单用户口径（2026-11-02）：owner 消息统一进 im-owner 会话——
        // 不再按渠道定型，channel 仅留在元数据里
        const type = 'im-owner'
        sessions.value.unshift({
          id: sessionId,
          title,
          updatedAt,
          type,
          channel,
          externalUserId: title.replace(/^\[(QQ|微信)\] /, ''),
        })
      }
      await saveSessions()
      if (activeSessionId.value === sessionId) {
        await loadChatHistory()
      }
    }))

    listeners.track(listen<IMStatusChangedEvent>(EVENT.IM_STATUS_CHANGED, (event) => {
      imStatus[event.payload.channel] = event.payload.status
    }))

    // 上下文压缩完成提示（仅当前会话；压缩可能发生在任意窗口/任意线程，全局广播按 sessionId 过滤）
    listeners.track(listen<ContextCompactedPayload>(EVENT.CONTEXT_COMPACTED, (event) => {
      const p = event.payload
      if (p.sessionId !== activeSessionId.value) return
      compactNotice.value = `上下文已压缩 · 第 ${p.windowNumber} 次（摘要 ${p.summaryChars} 字，替换 ${p.replacedItems} 条历史）`
      window.clearTimeout(compactNoticeTimer)
      compactNoticeTimer = window.setTimeout(() => { compactNotice.value = null }, 6000)
    }))

    // 媒体生成完成 → 当前 assistant 回合追加 media part（渲染见 MessageList → MediaParts）
    listeners.track(listen<MediaGeneratedPayload>(EVENT.MEDIA_GENERATED, (event) => {
      attachMediaPart(event.payload)
    }))

    // 表情包（send_sticker chat 通道）→ 独立表情气泡。按 sessionId 过滤：
    // 回合属于哪个会话是 Rust 事件带来的，不做"落到最后一条 assistant"的猜测
    // （media://generated 在切会话时落错消息的缺陷不在此复刻）。DB 已由 Rust 落库，
    // 此处只做即时显示；回合结束的 HISTORY_UPDATED refetch 后由 DB 行承接。
    listeners.track(listen<StickerChatPayload>(EVENT.STICKER_CHAT, (event) => {
      const p = event.payload
      if (p.sessionId !== activeSessionId.value) return
      chatHistory.value.push({
        id: p.entryId != null ? `sticker_${p.entryId}` : `sticker_${Date.now()}`,
        role: 'assistant',
        parts: [{ kind: 'sticker', sticker: { label: p.label, url: p.url, userAdded: p.userAdded, placement: readStickerPlacement(p.placement) } }],
        timestamp: Date.now(),
      })
    }))

    // 长媒体任务进度（视频转后台后）→ 输入框上方的任务卡
    listeners.track(listen<MediaTaskProgressPayload>(EVENT.MEDIA_TASK_PROGRESS, (event) => {
      applyMediaProgress(event.payload)
    }))
    // 补一次台账：进度事件不补发，窗口重开后不拉就永远看不到那张卡
    void seedMediaTasks()

    // 搜索跳转的历史载入在链尾收口（已在上面与订阅注册并行发起；内部自带 catch，不会拒绝）
    await jumpLoad
  } catch (err) {
    console.error('[ChatView] onMounted init failed:', err)
  }
})
onUnmounted(() => { stopAutoVoice(); stopTTS(); destroySessionListener(); destroyAgentProgress(); listeners.dispose(); window.clearTimeout(compactNoticeTimer) })
</script>

<template>
<div class="chat-app window-root">
  <!-- 自定义标题栏（窗口拖拽 + 关闭） -->
  <header class="top-bar">
    <div class="drag-region" @mousedown="startDrag"></div>
    <div class="top-bar-left">
      <span class="top-bar-title">夜璃 聊天室</span>
    </div>
    <div class="top-bar-right">
      <WindowControls maximizable close-action="hide" />
    </div>
  </header>

  <!-- 配置存储降级提示（ConfigManager 初始化失败时全局 banner） -->
  <ConfigDegradedBanner :top="48" />

  <!-- 工具确认弹窗（tool://confirm-required 消费者，Teleport 到 body） -->
  <ToolConfirmPopup />
  <!-- ask 结构化提问弹窗（askForm 载荷消费者，Claude Code 风格表单态） -->
  <AskQuestionPopup />

  <!-- 应用内确认/通知对话框（useConfirm 渲染端，Teleport 到 body） -->


  <div class="layout-wrapper">
    <!-- 左侧栏（持久化状态恢复后挂载——初始即最终状态，不播动画） -->
    <SessionSidebar
      v-if="sidebarReady"
      :sessions="sessions"
      :active-session-id="activeSessionId"
      :is-open="isSidebarOpen"
      @create-session="createNewSession"
      @switch-session="switchSession"
      @delete-session="deleteSession"
      @fork-session="forkSession"
    />

    <!-- 主区域 -->
    <main class="main-content">
      <!-- 顶栏：菜单 + 会话标题 | 状态 chip | 日常/工作分段控件 + 取消 + 清空 -->
      <header class="chat-header">
        <div class="header-left">
          <button class="icon-btn" @click="toggleSidebar" title="收起/展开会话列表" aria-label="收起或展开会话列表">
            <span class="icon-wrap" v-html="UI_MENU"></span>
          </button>
          <h2 class="header-title" :title="activeSessionTitle">{{ activeSessionTitle }}</h2>
        </div>
        <div class="header-center">
          <!-- 回复进行中的显示已由输入框上方 ChatStatusCard 统一承担（2026-08-24 去重）；
               此处仅保留 TTS 状态（不属于"正在回复"范畴） -->
          <span v-if="isPlayingTTS" class="status-chip chip-running">
            <span class="chip-dot"></span>正在讲话
          </span>
        </div>
        <div class="header-right">
          <!-- 模式两档：minimal=日常（安全工具子集）/ full=工作（全量）。持久化键 chat.mode -->
          <div class="seg" role="group" aria-label="Agent 模式">
            <button
              class="seg-item"
              :class="{ active: agentMode === 'minimal' }"
              :disabled="isSending"
              :aria-pressed="agentMode === 'minimal'"
              title="日常模式：只用安全轻量工具（记忆/待办/搜索），适合日常聊天与陪伴"
              @click="selectAgentMode('minimal')"
            >日常</button>
            <button
              class="seg-item"
              :class="{ active: agentMode === 'full' }"
              :disabled="isSending"
              :aria-pressed="agentMode === 'full'"
              title="工作模式：可用文件、终端、联网等全部工具（可在设置「AI 工具权限」中关闭）"
              @click="selectAgentMode('full')"
            >工作</button>
          </div>
          <button v-if="isSending" class="icon-btn danger" @click="cancelChat" title="取消发送" aria-label="取消发送">
            <svg viewBox="0 0 16 16" width="13" height="13"><line x1="2" y1="2" x2="14" y2="14" stroke="currentColor" stroke-width="2" stroke-linecap="round"/><line x1="14" y1="2" x2="2" y2="14" stroke="currentColor" stroke-width="2" stroke-linecap="round"/></svg>
          </button>
          <button class="icon-btn danger" @click="clearChat" title="清空当前对话记忆" aria-label="清空当前对话记忆">
            <span class="icon-wrap" v-html="UI_TRASH"></span>
          </button>
        </div>
      </header>

      <!-- 消息列表（渲染模型：消息流含流式 live entry——文本与工具气泡统一交错渲染） -->
      <MessageList
        :messages="chatHistory"
        :is-thinking="isSending"
        :live-entry-id="liveEntryId"
        :copied-id="copiedId"
        @copy="copyToClipboard"
        @preview-image="(url: string) => previewImageUrl = url"
        @start-goal="handleStartGoal"
        @fork-turn="onForkTurn"
      />

      <!-- 状态卡（仅非消息性内容：错误提示/目标步骤进度/压缩提示；思考与工具调用已在消息流中实时呈现） -->
      <ChatStatusCard
        :bubble="bubbleMessage"
        :step="step"
        :tool="tool"
        :compact="compactNotice"
        :step-percent="stepPercent"
      />

      <!-- 长媒体任务卡（视频）：进度/取消。与状态卡分开——它按任务多条并存，
           而状态卡是单一互斥位（错误 > 步骤 > 压缩提示） -->
      <MediaTaskStrip :tasks="mediaTasks" :error="mediaTaskError" @cancel="onMediaTaskCancel" />

      <!-- 输入栏 -->
      <ChatInput
        v-model="inputText"
        :is-thinking="isSending"
        :is-playing-tts="isPlayingTTS"
        :is-voice-active="isAutoVoiceMode"
        :is-recording="isRecording"
        @send="() => sendMessage('text')"
        @stop="cancelChat"
        @stop-tts="stopTTS"
        @toggle-voice="toggleVoice"
        @attach-media="handleAttachMedia"
      />
    </main>
  </div>

  <!-- 图片预览 -->
  <transition name="fade">
    <div v-if="previewImageUrl" class="image-preview-overlay" @click="previewImageUrl = null">
      <button class="preview-close-btn" @click="previewImageUrl = null">✕</button>
      <img :src="previewImageUrl" class="preview-img-large" @click.stop />
    </div>
  </transition>
</div>
</template>

<style scoped>
/* ── 基础布局 ── */
.chat-app {
  position: relative; height: 100vh; width: 100vw;
  font-family: var(--font-family);
  color: var(--text-color); overflow: hidden;
  -webkit-font-smoothing: antialiased;
  border-radius: var(--radius-xl);
  /* 2026-08-24 移除三层品牌 radial 光圈（用户反馈难看）：保留纯底色 */
  background: var(--chat-bg);
}

/* ── 自定义标题栏 ── */
.top-bar {
  position: absolute; top: 0; left: 0; right: 0; z-index: 20;
  height: 36px;
  display: flex; align-items: center; justify-content: space-between;
  padding: 0 12px;
  flex-shrink: 0;
}

.drag-region {
  position: absolute; inset: 0; z-index: 0;
  -webkit-app-region: drag;
}

.top-bar-left { display: flex; align-items: center; gap: 8px; z-index: 1; }

.top-bar-title {
  font-size: 12px; font-weight: 500;
  color: var(--text-secondary);
}

.top-bar-right { display: flex; align-items: center; z-index: 1; }

/* 窗口控制按钮样式统一在 WindowControls 组件（主界面同款去边框） */
.layout-wrapper { position: relative; z-index: 1; display: flex; height: 100%; padding-top: 36px; box-sizing: border-box; }

/* ── 主内容区 ── */
.main-content { flex: 1; display: flex; flex-direction: column; min-width: 0; background: transparent; }
.chat-header {
  display: flex; align-items: center; gap: 12px;
  height: 48px; padding: 0 16px;
  /* 半透明玻璃底：透出底层氛围光，滚动内容经 backdrop blur 柔化 */
  background: color-mix(in srgb, var(--chat-bg) 72%, transparent);
  border-bottom: 0.5px solid var(--border-subtle);
  flex-shrink: 0;
  backdrop-filter: var(--header-blur);
}
.header-left { display: flex; align-items: center; gap: 10px; min-width: 0; }
.header-title {
  min-width: 0;
  font-size: 13px; font-weight: 600;
  color: var(--text-color);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  margin: 0;
}
.header-center { flex: 1; display: flex; justify-content: center; align-items: center; min-width: 0; }
.header-right { display: flex; align-items: center; gap: 8px; flex-shrink: 0; }
.icon-wrap { width: 20px; height: 20px; display: flex; }
.icon-wrap svg { width: 100%; height: 100%; }

/* ── 图标按钮（原型 icon-btn：30px 圆角方形，弱化态 hover 浮起）── */
.icon-btn {
  width: 30px; height: 30px; flex-shrink: 0;
  display: inline-flex; align-items: center; justify-content: center;
  border-radius: var(--radius-md);
  background: transparent; border: none;
  color: var(--text-tertiary); cursor: pointer;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}
.icon-btn:hover { background: var(--btn-glass-hover); color: var(--text-primary); }
.icon-btn:disabled { opacity: 0.3; cursor: not-allowed; background: transparent; }
.icon-btn.danger:hover { color: var(--status-danger); }
.icon-btn .icon-wrap { width: 15px; height: 15px; }

/* ── 状态 chip（原型 chip-running：accent pill + 脉冲指示）── */
.status-chip {
  display: inline-flex; align-items: center; gap: 5px;
  padding: 2px 9px; border-radius: var(--radius-full);
  font-size: 11px; font-weight: 500; line-height: 18px;
}
.chip-running {
  background: var(--chat-avatar-bg);
  color: var(--chat-avatar-color);
  border: 0.5px solid var(--chat-avatar-border);
}
.chip-dot {
  width: 5px; height: 5px; border-radius: 50%;
  background: currentColor;
  animation: chip-pulse 1.6s ease-in-out infinite;
}
@keyframes chip-pulse { 50% { opacity: 0.35; } }

/* 日常/工作 分段控件（原型 seg / seg-item）。选中态 = 品牌微光强调色实底 + --text-on-accent（对比度锁见 text-contrast.test.mjs） */
.seg {
  display: inline-flex; padding: 2px; gap: 2px;
  border-radius: var(--radius-full);
  background: var(--interactive-hover);
  border: 0.5px solid var(--border-subtle);
}
.seg-item {
  padding: 4px 14px; border-radius: var(--radius-full);
  font-size: 12px; font-weight: 500;
  color: var(--text-tertiary); cursor: pointer;
  border: none; background: transparent;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}
.seg-item:hover:not(:disabled):not(.active) { color: var(--text-secondary); }
.seg-item.active {
  background: var(--yeli-accent);
  color: var(--text-on-accent);
}
.seg-item:disabled { cursor: not-allowed; opacity: 0.45; }

/* 顶栏切换 / 操作按钮的统一按压微反馈（与设置窗同一个 --press-scale；禁用态不缩，reduce-motion 下 token 已置 1） */
.chat-header button:not(:disabled):active { transform: scale(var(--press-scale)); }

/* ── 图片预览 ── */
.image-preview-overlay {
  position: fixed; top: 0; left: 0; right: 0; bottom: 0;
  background: rgba(0,0,0,0.85); z-index: var(--z-lightbox);
  display: flex; justify-content: center; align-items: center; cursor: pointer;
}
.preview-close-btn {
  position: absolute; top: 20px; right: 20px;
  background: var(--btn-glass-bg); border: none; color: var(--text-primary);
  font-size: 24px; width: 40px; height: 40px; border-radius: var(--radius-full); cursor: pointer;
  display: flex; justify-content: center; align-items: center;
}
.preview-img-large { max-width: 90vw; max-height: 90vh; object-fit: contain; border-radius: var(--radius-lg); cursor: default; }
.fade-enter-active, .fade-leave-active { transition: opacity 0.2s; }
.fade-enter-from, .fade-leave-to { opacity: 0; }
.top-bar-title { color: var(--text-primary); }
.chat-app :deep(button:focus-visible) { outline: 2px solid var(--border-focus); outline-offset: 2px; }
</style>
