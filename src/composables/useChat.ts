// P2-1: split into useChat.ts (core orchestrator ~200 lines) + useChatDB.ts + useChatConfig.ts
// 2026-08-15 parts 消息模型（opencode Message.parts 语义）：
// chatHistory = ChatEntry[]（{ id, role, parts: ChatPart[] }）——流式事件直接映射 parts
// （TextDelta→text part 追加；ReasoningDelta→reasoning part；ToolCall/Result→tool part
// 状态机），**无 offset 切片**（旧「全文+offset」模型的全部衍生问题——空气泡/切片切坏
// markdown/双路径分歧——随模型删除）。固化只是「停止变化」，DB 存 parts + content 全文。
import { ref, shallowRef, computed, watch, onMounted, onUnmounted } from 'vue'
import { insertMessage } from '@/core/Database'
import { getErrorMessage } from '@/core/errors'
import { startChatStream, cancelChatStream } from '@/api/chat'
import { configGet } from '@/api/config'
import type { UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { useChatMessage } from '@/composables/useChatMessage'
import { useChatStream } from '@/composables/useChatStream'
import { useChatTool } from '@/composables/useChatTool'
import { useChatConfig } from '@/composables/useChatConfig'
import { useClaimedTurn } from '@/composables/useClaimedTurn'
import { useAgentState } from '@/composables/useAgentState'
import { useTTS } from '@/composables/useTTS'
import { getActiveManager } from '@/live2d/bridge'
import { useConsole } from '@/composables/useConsole'
import { buildChatRequest as buildRequest } from '@/core/chatRequest'
import { useCharacter } from '@/composables/useCharacter'
import type { ChatRequest } from '@/types/config'
import { entryText, type ChatPart } from '@/core/chatFlow'

// MessageList.vue 等消费方仍从 useChat 导入 ToolEntry —— 类型已迁至 core/chatFlow
// （单一真相源），此处 re-export 保持引用不断。
export type { ToolEntry, ChatPart, ChatEntry } from '@/core/chatFlow'

/** parts 快照（浅拷贝壳 + 共享字符串）：claimed 内部 parts 是非响应式累积，
 *  赋给 chatHistory（deep reactive）前必须换壳，渲染才能追踪每次变化。
 *  prev = 换壳前 entry 上的 parts：media part 由 ChatView 在收到 media://generated
 *  事件时注入渲染层（Rust 的 parts 状态机不产 media），换壳会把它一起抹掉——
 *  故按资产 id 比对补回，保持事件到达时的相对顺序。 */
function snapshotParts(parts: ChatPart[], prev?: ChatPart[]): ChatPart[] {
  const out = parts.map((p): ChatPart =>
    p.kind === 'text' ? { kind: 'text', text: p.text }
    : p.kind === 'reasoning' ? { kind: 'reasoning', text: p.text }
    : p.kind === 'media' ? { kind: 'media', media: { ...p.media, assets: p.media.assets.map(a => ({ ...a })) } }
    : p.kind === 'sticker' ? { kind: 'sticker', sticker: { ...p.sticker } }
    : { kind: 'tool', tool: { ...p.tool } }
  )
  if (!prev?.length) return out
  const seen = new Set<string>()
  for (const p of out) if (p.kind === 'media') for (const a of p.media.assets) seen.add(a.id)
  for (const p of prev) {
    if (p.kind !== 'media') continue
    const missing = p.media.assets.filter(a => !seen.has(a.id))
    if (missing.length) out.push({ kind: 'media', media: { ...p.media, assets: missing } })
  }
  return out
}

/**
 * 消息来源 —— **只有本窗输入框（'text'）才允许触发斜杠命令**（批 261 P0）：
 * - `'voice'`：ASR 是**有损**的，且自动语音模式下用户**没有"逐条发送"这个动作**；
 *   若语音也能命中命令，房间里的声音（或麦克风收到的相近发音）就能清空对话历史；
 * - `'forwarded'`：别窗（deskpet）转发来的文本，清的是**本窗**会话 ⇒ 同样不许当命令。
 *
 * ⚠️ **刻意不给默认值**：默认 `'text'` 是 fail-open —— 以后任何新的语音/转发路径只要
 * 漏传，就会**静默获得命令权限**。批 261 的第一次修复正是栽在"漏传"上（`ChatView` 的
 * 薄包装零参，把 `'voice'` 吞掉了，类型检查一红才发现）。必填后漏传 = 编译错。
 */
export type SendSource = 'text' | 'voice' | 'forwarded'

/**
 * 本窗口发起的用户回合终态（2026-12-10 桌宠转发回流用）：seq 单调递增，消费方记下发起时的 seq，
 * 只认大于它的那一条。涵盖正常完成、流错误、取消，以及发起前就失败的各条路径（message = 当时给用户的提示）。
 */
export interface TurnEnd {
  seq: number
  kind: 'done' | 'error' | 'cancelled'
  message: string
}

export function useChat() {
  const cfg = useChatConfig()
  const msg = useChatMessage()
  const stream = useChatStream()
  const tool = useChatTool()
  // L3：agent://state 状态感知（气泡驱动——用户能感知 agent 正在思考/调用工具）
  const agent = useAgentState()
  const { stopTTS, speakSentence, loadTtsConfig, stopTextLipsync, isPlayingTTS } = useTTS()
  const character = useCharacter()
  const { addLog } = useConsole()

  /** 隐藏回合 live 文本（claimed 路径，hub SpeechBubble 显示） */
  const claimedLiveText = ref('')
  /** 当前流式回合 id（claimed entry 的 id = turnId；MessageList raw 流式判断） */
  const claimedLiveId = ref<string | null>(null)
  /** hub SpeechBubble 实时文本：claimed 路径的完整当前文本 */
  const liveText = computed(() => claimedLiveText.value)

  /** 本窗口发起的用户回合 request_id（ownsTurn：user_message turn 只由发起窗口认领） */
  let ownTurnId: string | null = null
  // 回合代数：任何 await 之后都必须确认仍是当前回合，防止取消/新回合被旧结果覆盖。
  let turnGeneration = 0
  let destroyed = false
  // 与 claimed 使用同一显式会话，避免配置广播迟到时错误拒绝新会话交付。
  let explicitSessionId: string | null = null
  const currentSession = () => explicitSessionId ?? (cfg.sessionId.value || 'default')
  // 2b 响应侧去重：onCompletedText 可能因 retrofill + live 收尾 + poll 多路径竞态被
  // 多次回调（useClaimedTurn），按 turnId 保证一回合只产一条 Chat_Response_Body。
  const loggedResponseBodies = new Set<string>()

  // 1c 隐藏回合认领模式（turn://available → claim_turn → live/retrofill 静默渲染，不播 TTS）。
  // B4 收口后用户回合也走 SessionLoop 引擎 = claimed 路径——**claimed 是实时渲染通道**：
  // onLiveText 携带结构化 parts，直接把回合渲染进 chatHistory（entry.id = turnId），
  // 每个 part（文本/工具/思考）创建即渲染；onCompletedText 只收尾（防重复 push）。
  // 2026-08-16 用户回合实时渲染：Rust 为 UserMessage 回合也广播 turn://available，
  // ownsTurn 保证只有发起窗口认领（非发起窗口等 refetch，不抢 live 渲染权）。
  const claimed = useClaimedTurn({
    getSessionId: () => cfg.sessionId.value || 'default',
    windowLabel: getCurrentWindow().label,
    ownsTurn: (turnId) => ownTurnId === turnId,
    handlers: {
      // part 创建/变化 → 渲染 entry（不存在则创建；parts 快照替换 = 创建即渲染）
      onLiveText: (text, turnId, parts, sessionId) => {
        if (destroyed || sessionId !== currentSession()) return
        claimedLiveText.value = text
        claimedLiveId.value = turnId
        let entry = msg.chatHistory.value.find(e => e.id === turnId)
        if (!entry) {
          entry = { id: turnId, role: 'assistant', parts: [], timestamp: Date.now(), turnId } // P1: assistant 也记 turnId
          msg.chatHistory.value.push(entry)
        }
        entry.parts = snapshotParts(parts, entry.parts)
        // 竞态保护：进行中的 claimed entry 未落库，refetch 按会话匹配保留
        msg.setProtectedLive(entry, sessionId)
      },
      // 完整回复 → 收尾（2026-08-15 架构修正：落库已移回 Rust 侧 R3.1.3，此处只做
      // 渲染收尾——entry 校正 + 用户回合 TTS；DB 由 Rust turn_executor 统一写入，
      // 不依赖认领结果，emit HISTORY_UPDATED 后各窗口 refetch 接管）
      onCompletedText: (text, turnId, sessionId, parts, isSilent) => {
        if (destroyed || sessionId !== currentSession()) return
        const existing = msg.chatHistory.value.find(e => e.id === turnId)
        if (!existing) {
          // retrofill 路径（无 live 渲染）→ 补建 entry（Rust 已落库，随后 refetch 替换）
          msg.chatHistory.value.push({
            id: turnId,
            role: 'assistant',
            parts: parts ?? (text ? [{ kind: 'text', text }] : []),
            timestamp: Date.now(),
            turnId, // P1
          })
        } else if (parts && parts.length > 0) {
          existing.parts = snapshotParts(parts, existing.parts)
        }
        // 2b 响应侧全量体（2026-09-22，与请求侧 Chat_Request_Body 对称）：DEV-only 记录
        // 完整回复 + parts（含工具痕迹）。一回合只一条（见 loggedResponseBodies 去重）。
        // ⚠️ 内容含完整回复/工具痕迹，只进 console-room 内存 + AppLog 落地文件，勿外发
        // （与 Chat_Request_Body 同口径，2026-09-15 注释已说明）。
        if (import.meta.env.DEV && !loggedResponseBodies.has(turnId)) {
          loggedResponseBodies.add(turnId)
          addLog('info', 'Chat_Response_Body', JSON.stringify({ turnId, sessionId, text, parts, isSilent }, null, 2))
        }
        // 用户回合（非隐藏回合）→ 播 TTS；notification/goal 隐藏回合静默（D13）
        if (!isSilent && text.length > 20) {
          speakSentence(text, stream.currentEmotion.value).catch(e => addLog('error', 'TTS', getErrorMessage(e)))
        }
        // 人格演化（2026-08-24 接线）：此前 onAssistantResponse 无任何调用方——
        // 亲密度只随用户消息单向演化（promptForce=1），漂移/梦境/锚点/盲点周期
        // 整体休眠。用户会话回合（非隐藏回合）完成后驱动一次完整演化链。
        if (!isSilent && text && character.isInitialized.value) {
          character.onAssistantResponse({ content: text, role: 'assistant', timestamp: Date.now() })
            .catch(e => addLog('warning', 'Character_Evolve', getErrorMessage(e)))
        }
      },
      // live 流结束 → 清显示层与竞态保护（committed 已由 onCompletedText 落库，
      // 后续 refetch 直接拉 DB 行，不再保留本地 entry）
      onStreamEnded: (turnId) => {
        if (claimedLiveId.value === turnId) {
          claimedLiveText.value = ''
          claimedLiveId.value = null
          msg.setProtectedLive(null)
        }
        if (ownTurnId === turnId) ownTurnId = null
      },
    },
  })

  /** 1c：初始化认领监听 + mount 时拉未认领（retrofill 补渲染）。chat-room/hub 的 useChat 都调用。 */
  async function initClaimedTurn() {
    try {
      await claimed.init()
      await claimed.poll()
    } catch (e) {
      addLog('warning', 'Chat_Claim', getErrorMessage(e))
    }
  }

  /**
   * 1c：切会话时拉未认领 turns（D3/D11 未认领兜底）。
   * I-2：显式传 sessionId（切换点同步取，不等 cfg.sessionId 的 config://changed 异步同步），
   * 避免快速切会话后 poll 读到旧 session 造成跨会话污染。
   */
  function pollClaimedTurns(sessionId?: string) {
    if (sessionId) explicitSessionId = sessionId
    void claimed.poll(sessionId)
  }

  const chatInputText = ref('')
  const isChatInputOpen = ref(false)
  const isChatHistoryOpen = ref(false)

  const isSending = ref(false)
  let ready = false
  let emotionTimer: ReturnType<typeof setTimeout> | null = null
  let unlistenConfigChanged: UnlistenFn | null = null
  const turnEnd = shallowRef<TurnEnd | null>(null)
  let turnEndSeq = 0
  const markTurnEnd = (kind: TurnEnd['kind'], message = '') => {
    turnEnd.value = { seq: ++turnEndSeq, kind, message }
  }

  const buildChatRequest = async (text: string) => {
    const request = await buildRequest({
      sessionId: currentSession(),
      userText: text,
      aiList: cfg.aiList.value,
      activeAiId: cfg.activeAiId.value,
      persona: cfg.persona.value,
      workspacePath: cfg.workspacePath.value,
      agentSkills: cfg.agentSkills.value,
      includeTools: true,
      // Agent 模式：minimal=日常（Rust 侧收窄为安全工具集）；full=工作全量
      agentMode: cfg.agentMode.value,
    })
    if (!request) {
      addLog('error', 'Chat_Build', `找不到 AI 引擎配置 (activeId='${cfg.activeAiId.value}', listLen=${cfg.aiList.value.length})`)
      msg.showError('AI 未配置哦！请前往设置 → AI 引擎管理添加一个引擎。', 8000)
      return null
    }
    return request
  }

  // P2-12: encapsulate composable-internal ref mutations
  function clearBubbleMessage() { msg.bubbleMessage.value = '' }

  // L3：agent://state → 气泡状态驱动。thinking/tool_calling/recovering 仅发起回合的窗口
  // 生效（isSending 守卫，多窗口下只有正在发送的窗口显示「思考/执行工具」指示）；
  // speaking/idle 无条件清理状态气泡——覆盖取消路径（Rust 取消时也广播 idle），
  // 避免「正在思考…」残留。Rust 侧：stream.rs thinking/idle、tool_loop.rs tool_calling/speaking。
  watch(agent.agentState, (s) => {
    // 程序化驱动（方案3 C1）：思考/工具/重试 → thinking（头偏一侧）；idle 回落待机。
    // speaking 与 TTS 播放态由 useTTS 独占（避免回合结束事件过早压制说话微动）。
    if (s === 'thinking' || s === 'tool_calling' || s === 'recovering') {
      getActiveManager()?.setInteractionState('thinking')
    } else if (s === 'idle' && !isPlayingTTS.value) {
      getActiveManager()?.setInteractionState('idle')
    }
    if (s === 'thinking') {
      if (!isSending.value) return
      msg.triggerSpeechBubble('🤔 正在思考…', 99999)
    } else if (s === 'tool_calling') {
      if (!isSending.value) return
      const toolName = agent.agentToolName.value
      msg.triggerSpeechBubble(toolName ? `⚙️ 正在执行：${toolName}…` : '⚙️ 正在执行工具…', 99999)
    } else if (s === 'recovering') {
      if (!isSending.value) return
      msg.triggerSpeechBubble('🔄 正在重试…', 99999)
    } else if (s === 'speaking') {
      // speaking：**保留**工具/思考指示——快速工具（<1ms）时 tool_calling→speaking
      // 连续到达会瞬间清掉 ⚙️ 气泡，用户看不到任何工具显示。工具指示保持到 idle。
    } else if (s === 'idle') {
      // 仅清状态气泡（以状态图标开头，含工具失败 ⚠️），不清 showError/委托等业务气泡
      const b = msg.bubbleMessage.value
      if (b.startsWith('🤔') || b.startsWith('⚙️') || b.startsWith('🔄') || b.startsWith('⚠️')) {
        msg.bubbleMessage.value = ''
      }
    }
  })

  const handleStreamError = (_code: string, _message: string) => {
    // 引擎回合的错误由 claimed 处理（finalizeTurn）；此处仅恢复 UI 状态
    if (_code === 'Cancelled') {
      resetTurnState()
      markTurnEnd('cancelled')
      return
    }
    resetTurnState()
    // 2026-09-20：此前写的是 'shame'——既不在 Rust VALID_EMOTIONS 也不在前端
    // canonical 词表（src/live2d/emotion.ts），归一化为 null → 表情通道永不生效。
    // 语义取最接近的 canonical 'sad'。
    stream.currentEmotion.value = 'sad'
    // R3.5: log ALL errors with code + message for diagnostics
    addLog('error', 'Chat_Stream', `${_code}: ${_message}`)
    const bubbleText = _code === 'Authentication' ? 'API Key 好像失效了，去设置里看看吧？'
      : _code === 'RateLimit' ? '呼... 说得太快了，歇一会儿再聊吧。'
      : _code === 'InvalidRequest' ? `唔... 请求格式有问题（${_message.slice(0, 40)}）`
      : `唔... 感觉大脑断网了（${_code}）`
    msg.triggerSpeechBubble(bubbleText, 6000)
    markTurnEnd('error', bubbleText)
    if (emotionTimer) clearTimeout(emotionTimer)
  }

  const handleStreamFinish = () => {
    // 引擎回合的收尾由 claimed 处理（onCompletedText 落库）；此处仅恢复 UI 状态
    resetTurnState()
    markTurnEnd('done')
    stream.currentEmotion.value = 'normal'
    msg.isSpeaking.value = false
    emotionTimer = setTimeout(() => {
      if (stream.currentEmotion.value !== 'normal') {
        stream.currentEmotion.value = 'normal'
      }
      // 文字模式：情绪恢复后停止随机口型
      stopTextLipsync()
    }, 4000)
  }

  const sendMessage = async (source: SendSource) => {
    if (isSending.value) return
    if (!ready) return
    const text = chatInputText.value.trim()
    if (!text) return
    // 批 261 P0：删掉自然语言别名「清除记忆」——它是日常中文短语，用户打出它可能只是想
    // 讨论这件事，却会立刻清空历史；`/clear` 有斜杠前缀属显式命令约定，不会误触。
    if (source === 'text' && text === '/clear') {
      if (await msg.clearChatHistory() && chatInputText.value.trim() === text) chatInputText.value = ''
      return
    }
    await runTurn(text)
  }

  const runTurn = async (text: string) => {
    if (!cfg.activeAiId.value) {
      addLog('error', 'Chat_Send', '无法发送：未配置 AI 引擎，请前往设置 → AI 引擎管理配置')
      msg.showError('还没有配置 AI 引擎哦，去设置里添加一个吧？', 8000)
      markTurnEnd('error', '还没有配置 AI 引擎哦，去设置里添加一个吧？')
      return
    }
    stopTTS()
    const generation = ++turnGeneration
    stream.reasoningContent.value = ''
    stream.currentEmotion.value = 'thinking'
    msg.triggerSpeechBubble('正在思考...', 99999)
    const userTimestamp = Date.now()
    isSending.value = true

    // review 2026-08-03：buildChatRequest 放入 try/catch — 若其 reject，
    // isSending 会一直为 true 卡死所有回合与注入回合（M2）
    const sessionId = currentSession()
    const isCurrent = () => !destroyed && generation === turnGeneration && sessionId === currentSession()
    let request: ChatRequest | null
    try {
      request = await buildChatRequest(text)
    } catch (err: unknown) {
      if (!isCurrent()) return
      resetTurnState(generation)
      stream.currentEmotion.value = 'shame'
      addLog('error', 'Chat_Request', getErrorMessage(err))
      msg.triggerSpeechBubble('唔... 启动对话失败了，主人检查一下配置吧？', 6000)
      markTurnEnd('error', '唔... 启动对话失败了，主人检查一下配置吧？')
      return
    }
    if (!isCurrent()) return
    if (!request) {
      resetTurnState(generation)
      stream.currentEmotion.value = 'normal'
      addLog('error', 'Chat_Request', `AI config not found: activeId='${cfg.activeAiId.value}', list=[${cfg.aiList.value.map(a => a.id).join(',')}]`)
      msg.showError('未找到可用的 AI 引擎。请前往 设置 → AI 引擎管理 检查配置。', 6000)
      markTurnEnd('error', '未找到可用的 AI 引擎。请前往 设置 → AI 引擎管理 检查配置。')
      return
    }

    // B1: 发起前生成 request_id 并置为当前活动流（零窗口），Rust 侧 rpc.rs 保留非空值
    const requestId = crypto.randomUUID()
    request.request_id = requestId
    stream.setActiveRequestId(requestId)
    // 用户回合实时渲染：本窗口发起的 turn（Rust 广播 turn://available 后由本窗口认领）
    ownTurnId = requestId

    // 渲染模型：user 消息入历史（assistant 回合由 claimed 引擎实时渲染，不在此建）
    const userEntryId = crypto.randomUUID()
    const userEntry = {
      id: userEntryId,
      role: 'user' as const,
      parts: [{ kind: 'text' as const, text }],
      timestamp: userTimestamp,
      turnId: requestId,
    }
    try {
      await insertMessage('user', text, request.session_id, 'local', null, null, requestId)
    } catch (e) {
      addLog('error', 'Chat_Save', getErrorMessage(e))
      if (!isCurrent()) return
      resetTurnState(generation)
      stream.currentEmotion.value = 'shame'
      msg.triggerSpeechBubble('消息保存失败了，请重试。', 5000)
      markTurnEnd('error', '消息保存失败了，请重试。')
      return
    }
    // 旧会话落库可完成，但不得交付到新会话或启动已取消的回合。
    if (!isCurrent()) return
    if (chatInputText.value.trim() === text) chatInputText.value = ''
    msg.chatHistory.value.push(userEntry)

    if (character.isInitialized.value) {
      character.onUserMessage({ content: text, role: 'user', timestamp: userTimestamp })
    }

    const msgCount = request.messages.length
    const estTokens = msgCount * 256
    addLog('info', 'Chat_Request', `[${request.provider.name}][${request.provider.modelName}] ${msgCount}条消息 | 工具:${request.tools.length} | token预估:~${estTokens} | temp:${request.temperature ?? 'default'}`)
    if (import.meta.env.DEV) {
      // 全量打印（2026-09-15 去掉 200 字符截断）：原先每条 message 截到 200 字符，
      // persona / 记忆注入 / 技能 SOP 全被腰斩，排查提示词问题时看不到正文。
      // ⚠️ 只进 console-room 内存 + AppLog 落地文件（append），且 DEV 构建才打——
      // 内容含完整人设、长期记忆与历史，勿把日志文件外发。
      addLog('info', 'Chat_Request_Body', JSON.stringify(request, null, 2))
    } else {
      addLog('info', 'Chat_Request_Body', `Sending chat request (${msgCount} messages, ~${estTokens} tokens)`)
    }
    if (!isCurrent()) return
    try {
      const taskId = await startChatStream(request)
      if (!isCurrent()) {
        await cancelChatStream(taskId).catch(e => addLog('warning', 'Chat_LateTask', getErrorMessage(e)))
        return
      }
      currentTaskId = taskId
    } catch (err: unknown) {
      if (!isCurrent()) return
      resetTurnState(generation)
      addLog('error', 'Chat_Start', getErrorMessage(err))
      msg.triggerSpeechBubble('唔... 启动对话失败了，主人检查一下配置吧？', 6000)
      markTurnEnd('error', '唔... 启动对话失败了，主人检查一下配置吧？')
      stream.currentEmotion.value = 'shame'
    }
  }

  let currentTaskId = ''

  function resetTurnState(generation?: number) {
    if (generation !== undefined && generation !== turnGeneration) return
    isSending.value = false
    ownTurnId = null
    currentTaskId = ''
    stream.setActiveRequestId(null)
    stopTextLipsync()
  }

  const cancelChat = async () => {
    const taskId = currentTaskId
    turnGeneration++
    resetTurnState()
    claimed.cancel()
    markTurnEnd('cancelled')
    if (taskId) {
      try {
        await cancelChatStream(taskId)
      } catch (e) {
        addLog('warning', 'ChatCancel', getErrorMessage(e))
      }
    }
    // 取消 = 通知引擎取消（回合收尾由 claimed 处理）
    stream.currentEmotion.value = 'normal'
    msg.isSpeaking.value = false
  }

  onMounted(async () => {
    // Phase 1: Critical — must complete before user can chat
    try {
      const jumpConfig = await configGet<{ messageId: number; sessionId: string } | null>('chat.searchJump')
      const loadHistory = jumpConfig ? Promise.resolve() : msg.loadChatHistory()
      // 修复(2026-08-03)：Promise.all → allSettled。此前任一 init 抛错（如 DB 读失败）会
      // 整体 reject → loadConfig 的 activeAiId/aiList 结果一并丢失 → buildChatRequest 返回
      // null → 前端误报"未找到可用的 AI 引擎…检查配置"，且异常穿透 239 的 try（无 catch）
      // 变成 unhandled rejection 中断 mounted 钩子
      const initResults = await Promise.allSettled([
        cfg.loadMcpConfigs(),
        loadHistory,
        cfg.loadSkills(),
        cfg.initYukiFolders(),
        cfg.loadConfig(),
        cfg.loadAgentMode(),
        loadTtsConfig(),
      ])
      for (const r of initResults) {
        if (r.status === 'rejected') addLog('warning', 'Chat_Init', getErrorMessage(r.reason))
      }

      if (!cfg.activeAiId.value || cfg.aiList.value.length === 0) {
        setTimeout(() => {
          msg.showError('👋 欢迎！请先前往设置 → AI 引擎管理，添加一个 AI 服务提供商（如 DeepSeek）', 10000)
        }, 1500)
      }

      try {
        unlistenConfigChanged = await cfg.initConfigSync(character, addLog)
      } catch (e) { addLog('warning', 'ConfigSync', getErrorMessage(e)) }

      // 1c：先初始化隐藏回合认领监听（turn://available → claim），再初始化用户回合流监听。
      // 两者都挂 agent://stream，但按各自 request_id/activeClaimId 过滤互不干扰；
      // 顺序保证 useChatStream 的监听器最后注册（测试/单环语义以用户流监听为准）。
      await initClaimedTurn()

      // L3：agent://state 气泡状态驱动（thinking/tool_calling/speaking/recovering/idle）
      agent.init().catch(e => addLog('warning', 'Chat_AgentState', getErrorMessage(e)))

      // 引擎回合的实时渲染由 claimed 通道完成（parts 创建即渲染）；
      // 此处回调仅保留 UI 状态提示（isSending 门内），不重复渲染。
      await stream.init({
        onTextDelta: () => {},
        onToolCall: (_id, name, _args) => {
          msg.bubbleMessage.value = `⚙️ 正在执行：${name}...`
        },
        onToolResult: () => {},
        onDelegateRequest: (taskId, name, args) => {
          msg.bubbleMessage.value = `⚙️ 正在委托：${name}...`
          tool.handleDelegateRequest(taskId, name, args)
        },
        onUsage: (input, output) => addLog('info', 'Token_Usage', `输入: ${input}, 输出: ${output}`),
        onRetry: (attempt, maxRetries, message) => {
          msg.bubbleMessage.value = `🔄 ${message}`
          addLog('warning', 'Chat_Retry', `重试 ${attempt}/${maxRetries}`)
        },
        onError: handleStreamError,
        onToolError: (_id, name, error) => {
          addLog('error', 'AI_Tool', `${name}: ${error}`)
          // 工具失败 → 输入框气泡同步失败事实（此前停留「正在执行」，与聊天内
          // ToolBubble 的 ✕ 失败状态不符——严重事实不一致）。后续 thinking/
          // 下一批 ToolCall 事件会自然覆盖为准确状态。
          msg.bubbleMessage.value = `⚠️ ${name} 执行失败…`
        },
        onFinish: (reason) => {
          if (reason === 'tool_calls') return
          // 2b 响应侧摘要（2026-09-22，与 Chat_Request 那行对称，DEV-only）：
          // finish_reason + 回复长度，便于不刷屏地核对每回合是否收到完整回复。
          if (import.meta.env.DEV) {
            const lastEntry = msg.chatHistory.value[msg.chatHistory.value.length - 1]
            const len = lastEntry ? entryText(lastEntry).length : 0
            addLog('info', 'Chat_Response', `finish_reason=${reason} | 回复长度:${len}`)
          }
          handleStreamFinish()
        },
      }, isSending)
    } catch (e) {
      // 修复(2026-08-03)：此前 try 无 catch，初始化链任何错误（如 stream.init 失败）
      // 都会穿透 finally 变成 unhandled rejection 中断 mounted 钩子
      addLog('error', 'Chat_Init', `初始化失败: ${getErrorMessage(e)}`)
    } finally {
      ready = true  // ← Set early: user can now send messages
    }

    // Phase 2: Non-critical — runs in background, doesn't block chat
    character.initialize().catch(e => addLog('warning', 'Character_Init', getErrorMessage(e)))
  })

  onUnmounted(() => {
    destroyed = true
    turnGeneration++
    if (emotionTimer) clearTimeout(emotionTimer)
    // ponytail: cancel active stream on unmount — avoids orphaning Rust tokio task
    // 取消失败 = 后端 tokio 任务与 token 消耗仍在继续，必须留痕（规则 4：错误不静默吞）。
    // 此处是 onUnmounted 里的 fire-and-forget，无调用方承接 rejection ⇒ 记日志、不 rethrow。
    if (currentTaskId) { cancelChatStream(currentTaskId).catch(e => addLog('error', 'Chat_Cancel', getErrorMessage(e))) }
    claimed.destroy()
    stream.destroy()
    agent.destroy()
    unlistenConfigChanged?.()
  })

  return {
    chatInputText,
    isChatInputOpen, isChatHistoryOpen,
    isSending, cancelChat, sendMessage, turnEnd,
    isSpeaking: msg.isSpeaking, bubbleMessage: msg.bubbleMessage,
    chatHistory: msg.chatHistory, bubbleScrollRef: msg.bubbleScrollRef,
    historyScrollRef: msg.historyScrollRef,
    currentEmotion: stream.currentEmotion,
    isThinking: stream.isThinking,
    reasoningContent: stream.reasoningContent,
    mcpConfigs: cfg.mcpConfigs, saveMcpConfigs: cfg.saveMcpConfigs,
    agentSkills: cfg.agentSkills, saveSkills: cfg.saveSkills,
    // Skill/MCP 编辑入口迁入设置窗口后，聊天窗口经 config://changed 热同步内存态
    loadSkills: cfg.loadSkills, loadMcpConfigs: cfg.loadMcpConfigs,
    // Agent 模式（minimal=日常安全工具集 / full=工作全量），持久化于 chat.mode
    agentMode: cfg.agentMode, setAgentMode: cfg.setAgentMode,
    // parts 模型：claimedLiveId（MessageList raw 流式判断）+ liveText（hub SpeechBubble）
    liveEntryId: claimedLiveId, liveText,
    // 1c 隐藏回合认领（turn://available → claim_turn；poll 用于切会话补渲染）
    initClaimedTurn, pollClaimedTurns,
    clearChatHistory: msg.clearChatHistory, loadChatHistory: msg.loadChatHistory,
    initSessionListener: msg.initSessionListener,
    destroySessionListener: msg.destroySessionListener,
    character,
    triggerSpeechBubble: msg.triggerSpeechBubble,
    // P2-12: encapsulated methods for ChatView
    clearBubbleMessage,
  }
}
