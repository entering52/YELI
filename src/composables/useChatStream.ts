import { ref } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { startChatStream, cancelChatStream } from '@/api/chat'
import type { ChatRequest, StreamEvent } from '@/types/config'
import { EVENT } from '@/types/events'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'

// 模型兼容防御（2026-08-14）：部分模型（如 agnes）在工具失败时会把 tool_calls JSON
// dump 成正文文本（真实工具调用已由 ToolCall 事件处理，内容里的 JSON 是冗余噪音）。
// 工厂返回带独立缓冲的剥离器（每流一个，防并发流互相污染）；识别 {"tool_calls":[...]}
// 完整 JSON（跨 delta 片段缓冲）并移除，其余文本原样吐出。
// 2026-08-15 扩展：识别**工具定义数组** dump（[{"type":"function","function":{...}}]——
// 模型把内置工具 schema 当正文输出，特征 "type":"function"；缺 tool_calls 关键字旧逻辑漏剥）。
export function createToolJsonStripper(): (chunk: string) => string {
  let buf = ''
  const BUF_MAX = 8192

  // 尝试解析缓冲开头的一个完整 JSON 对象：闭合 → 返回（剥离后文本，tool_calls/工具定义则去掉）；未闭合 → null
  const resolve = (): string | null => {
    let depth = 0
    let inStr = false
    for (let i = 0; i < buf.length; i++) {
      const c = buf[i]
      if (inStr) {
        if (c === '\\') i++
        else if (c === '"') inStr = false
      } else if (c === '"') {
        inStr = true
      } else if (c === '{') {
        depth++
      } else if (c === '}') {
        depth--
        if (depth === 0) {
          const json = buf.slice(0, i + 1)
          let rest = buf.slice(i + 1)
          buf = ''
          const isTool = json.includes('tool_calls') || json.includes('"type": "function"')
          if (isTool) {
            // 数组形式 dump（[{"type":"function",...}]）：'[' 已含在 json 内，
            // 对象闭合后的 ']' 是数组尾，一并剥掉，不留孤立 ']'
            rest = rest.replace(/^\]/, '')
          }
          // tool_calls/工具定义 dump → 剥离；其余 JSON 原样吐回；rest 继续递归处理
          return (isTool ? '' : json) + (rest ? strip(rest) : '')
        }
      }
    }
    if (buf.length > BUF_MAX) {
      const out = buf
      buf = ''
      return out
    }
    return null
  }

  const strip = (chunk: string): string => {
    if (buf) {
      buf += chunk
      return resolve() ?? ''
    }
    // 优先识别数组形式 dump（[{"type":"function",...}]）——'[' 纳入缓冲，
    // 剥离时随 json 一起丢弃，避免残留孤立 '['；对象形式（{"tool_calls":...}）不变
    const arrOpen = chunk.indexOf('[{"')
    const objOpen = chunk.indexOf('{"')
    let open = objOpen
    if (arrOpen >= 0 && (objOpen < 0 || arrOpen < objOpen)) open = arrOpen
    if (open < 0) return chunk
    buf = chunk.slice(open)
    const resolved = resolve()
    return resolved === null ? chunk.slice(0, open) : chunk.slice(0, open) + resolved
  }

  return strip
}

// P1: shared stream→Promise adapter — used by TauriIpcBridge.llmChat
export function streamToPromise(request: ChatRequest, timeoutMs = 60000): Promise<{ text: string; truncated: boolean }> {
  // B1: 前端生成 request_id（零窗口——先于 listen/startChatStream），按它过滤归属流
  const requestId = request.request_id || crypto.randomUUID()
  request.request_id = requestId
  return new Promise<{ text: string; truncated: boolean }>((resolve, reject) => {
    let fullText = ''
    let unlistenFn: (() => void) | null = null
    let finished = false
    let taskId: string | null = null
    // 模型兼容防御：剥掉模型 dump 的 tool_calls JSON 正文（同 init 处理）
    const stripToolJson = createToolJsonStripper()
    const tid = setTimeout(() => {
      if (!finished) {
        finished = true
        unlistenFn?.()
        // P3: 超时后取消后端流，避免 orphan stream 继续占用 token
        // 取消失败 ⇒ orphan stream 仍在跑并继续烧 token，必须留痕（规则 4：错误不静默吞）。
        // 本文件不依赖 useConsole，走 console.error —— main.ts:52 的 hijackNativeConsole
        // 已把它接进应用内控制台（F12_Error）并落盘，不是吞掉。
        if (taskId) { cancelChatStream(taskId).catch(e => console.error('[useChatStream] 超时后取消后端流失败，orphan stream 可能仍在消耗 token:', e)) }
        resolve({ text: fullText, truncated: true })
      }
    }, timeoutMs)

    listen<StreamEvent>(EVENT.STREAM, (event) => {
      if (finished) return
      const p = event.payload
      // B1: 仅接收本请求事件（fail-closed），杜绝并发流（hub chat / IM / orchestrator llmChat）交叉污染
      if (p.request_id !== requestId) return
      if (p.type === 'TextDelta') {
        // R3.2.x: 首个 delta 剥离情绪标签被 Rust 剥离后残留的前导换行（[emotion:xxx] 与正文分属不同 SSE delta）
        const clean = stripToolJson(p.content)
        fullText += (fullText === '' ? clean.replace(/^\n+/, '') : clean)
      }
      else if (p.type === 'ToolResult') {
        // 第四批: 工具反馈文本（Rust 仅拼入 full_reply，不重发 TextDelta）—
        // 在此累积，让 streamToPromise 结果包含工具轮内容
        fullText += (fullText === '' ? p.result_value.replace(/^\n+/, '') : p.result_value)
      }
      else if (p.type === 'Finish') {
        // 第四批: Finish(tool_calls) 是工具循环前的中间态（P0-2），工具反馈文本还在路上；
        // 继续听流，仅最终 Finish(stop) 才 resolve
        if (p.finish_reason === 'tool_calls') return
        finished = true; clearTimeout(tid); unlistenFn?.(); resolve({ text: fullText, truncated: false })
      }
      else if (p.type === 'Error') { finished = true; clearTimeout(tid); unlistenFn?.(); reject(new Error(p.message)) }
    }).then(fn => {
      unlistenFn = fn
      startChatStream(request).then(result => {
        // startChatStream 返回 task_id，仅用于超时取消；归属过滤已由 request_id 承担
        taskId = result
        // 流已先结束、task_id 才回来 ⇒ 取消这个孤儿任务。取消失败 ⇒ 后端任务继续跑，
        // 而调用方早已拿到 resolve，没有任何人会再去看它 ⇒ 必须留痕（规则 4）。
        if (finished && taskId) { cancelChatStream(taskId).catch(e => console.error('[useChatStream] 孤儿任务取消失败，后端任务可能仍在运行:', e)) }
      }).catch(e => {
        if (!finished) { finished = true; clearTimeout(tid); fn(); reject(new Error(String(e))) }
      })
    })
  })
}

export interface StreamCallbacks {
  onTextDelta: (content: string) => void
  onToolCall: (toolCallId: string, name: string, args: string) => void
  onToolResult: (toolCallId: string, name: string, resultValue: string) => void
  onDelegateRequest: (taskId: string, name: string, args: string) => void
  onUsage: (inputTokens: number, outputTokens: number) => void
  onRetry: (attempt: number, maxRetries: number, message: string) => void
  onError: (code: string, message: string) => void
  onToolError: (toolCallId: string, name: string, error: string) => void
  onFinish: (finishReason: string) => void
}

export function useChatStream() {
  const currentEmotion = ref('normal')
  const isThinking = ref(false)
  const reasoningContent = ref('')
  // B1: 当前活动请求的 request_id — 监听器仅接收该请求的流事件（fail-closed）。
  // 由对话发送方（useChat.runTurn）在发起前 setActiveRequestId 置位。
  let activeRequestId: string | null = null
  let listeners = createUnlistenRegistry()

  function setActiveRequestId(id: string | null) {
    activeRequestId = id
  }

  // R3.5.3: 持续情绪状态 — 情绪强度随时间向 neutral 衰减（每分钟 10%），
  // 衰减到阈值以下回落到 neutral，供 TTS 音色 / 动画选择使用。
  // 新 Emotion 事件到达时重置强度与定时器，实现"随对话渐变"。
  let emotionIntensity = 0
  let decayTimer: ReturnType<typeof setTimeout> | null = null
  const EMOTION_DECAY_TICK_MS = 60_000
  const EMOTION_DECAY_FACTOR = 0.9
  const EMOTION_RESET_THRESHOLD = 0.05

  function resetEmotionDecay(emotion: string, intensity: number) {
    currentEmotion.value = emotion
    emotionIntensity = Math.max(0, Math.min(1, intensity))
    if (decayTimer) { clearTimeout(decayTimer); decayTimer = null }
    if (emotionIntensity <= EMOTION_RESET_THRESHOLD) return
    decayTimer = setTimeout(() => {
      decayTimer = null
      emotionIntensity *= EMOTION_DECAY_FACTOR
      if (emotionIntensity < EMOTION_RESET_THRESHOLD) {
        currentEmotion.value = 'normal'
      } else {
        resetEmotionDecay(currentEmotion.value, emotionIntensity)
      }
    }, EMOTION_DECAY_TICK_MS)
  }

  async function init(callbacks: StreamCallbacks, isSendingRef: { value: boolean }) {
    // 模型兼容防御：剥掉模型 dump 的 tool_calls JSON 正文（监听器共享，随请求切换重建）
    let stripToolJson = createToolJsonStripper()
    // 缓冲随请求切换重置：上一请求若截断在未闭合 JSON 中（超时/取消），
    // 残留缓冲会把下一请求的首段文本误判为续接 JSON 而吞掉
    let lastSeenRequestId: string | null = null
    // 清理旧 listener 防止 HMR / remount 泄漏（重入安全：先释放上一轮登记，
    // 含尚未 resolve 的——竞态下迟到的 unlisten 会被登记器立即释放，R47）
    listeners.dispose()
    listeners = createUnlistenRegistry()
    listeners.track(await listen<StreamEvent>(EVENT.STREAM, (event) => {
      if (!isSendingRef.value) return
      const p = event.payload
      // B1: 仅处理当前活动请求的事件；无活动请求或 request_id 不匹配一律丢弃
      //（同窗口 hub 聊天流与 IM 流并发时防止交叉拼接）
      if (!activeRequestId || p.request_id !== activeRequestId) return
      if (p.request_id !== lastSeenRequestId) {
        lastSeenRequestId = p.request_id
        stripToolJson = createToolJsonStripper()
      }
      switch (p.type) {
        case 'TextDelta': callbacks.onTextDelta(stripToolJson(p.content)); break
        case 'Emotion': resetEmotionDecay(p.emotion, p.intensity ?? 1); break
        case 'ReasoningStart': isThinking.value = true; break
        case 'ReasoningDelta': reasoningContent.value += p.content; break
        case 'ReasoningEnd': isThinking.value = false; break
        case 'ToolCall': callbacks.onToolCall(p.tool_call_id, p.name, p.args); break
        case 'ToolResult': callbacks.onToolResult(p.tool_call_id, p.name, p.result_value); break
        case 'DelegateRequest': callbacks.onDelegateRequest(p.task_id, p.name, p.args); break
        case 'Usage': callbacks.onUsage(p.input_tokens, p.output_tokens); break
        case 'Error': callbacks.onError(p.code, p.message); break
        case 'RetryStatus': callbacks.onRetry(p.attempt, p.max_retries, p.message); break
        case 'ToolError': callbacks.onToolError(p.tool_call_id, p.name, p.error); break
        case 'Finish': callbacks.onFinish(p.finish_reason); break
      }
    }))
  }

  function destroy() {
    listeners.dispose()
    if (decayTimer) { clearTimeout(decayTimer); decayTimer = null }
  }

  return { currentEmotion, isThinking, reasoningContent, init, destroy, setActiveRequestId }
}
