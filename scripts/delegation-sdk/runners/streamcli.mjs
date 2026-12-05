// 通用 stream-json CLI runner —— qoder / trae / workbuddy(codebuddy)。
// 三家的 headless 事件流都是 NDJSON（Claude Code 系 stream-json 或 Codex 系 item.*），
// 这里用**容错映射**统一处理：识别就转成桥事件，不识别就忽略（绝不让一条陌生事件崩掉任务）。
// 权限说明：这些 CLI 没有桥侧权限回调，工作区边界依赖 CLI 自身权限模式与 cwd；
// 原生会话 id 从事件流中捕获，供 Rust 侧推导「打开原生界面」（qoder --session-id /
// codebuddy -r / traecli resume）。

import { createLineSplitter, launchCli, stopTree } from './cli_process.mjs'

const SPECS = {
  qoder: {
    command: 'qoder',
    args: prompt => ['-p', '--output-format', 'stream-json', '--verbose', prompt],
  },
  workbuddy: {
    command: 'codebuddy',
    args: prompt => ['-p', '--output-format', 'stream-json', '--verbose', prompt],
  },
  trae: {
    command: 'traecli',
    args: prompt => ['--permission-mode', 'auto', 'exec', '--json', prompt],
  },
}

function errorText(error) {
  if (error instanceof Error) return error.stack || error.message
  return error?.data?.message || error?.message || JSON.stringify(error)
}

function textOfBlocks(content) {
  if (typeof content === 'string') return content
  if (!Array.isArray(content)) return ''
  return content.map(block => block?.text || '').join('')
}

/**  tolerant NDJSON → 桥事件映射（qoder/workbuddy=Claude 系，trae 可能为 Codex 系）。 */
function mapEvent(event, state, context) {
  if (!event || typeof event !== 'object') return
  const sessionId = event.session_id || event.sessionId || event.thread_id
  if (sessionId && !state.sessionReported) {
    state.sessionReported = true
    context.session({ sessionId: String(sessionId) })
  }
  const type = event.type
  if (type === 'system' && event.session_id && !state.sessionReported) {
    state.sessionReported = true
    context.session({ sessionId: String(event.session_id) })
  }
  if (type === 'assistant') {
    for (const block of event.message?.content || []) {
      if (block.type === 'text' && block.text) {
        state.finalText += block.text
        context.emit({ type: 'text', text: block.text })
      }
      if (block.type === 'tool_use') {
        context.emit({ type: 'tool', id: block.id, title: block.name, status: 'running', input: block.input })
      }
    }
    return
  }
  if (type === 'user') {
    for (const block of event.message?.content || []) {
      if (block.type !== 'tool_result') continue
      context.emit({
        type: 'tool',
        id: block.tool_use_id,
        title: '工具结果',
        status: block.is_error ? 'error' : 'completed',
        output: textOfBlocks(block.content),
      })
    }
    return
  }
  if (type === 'item.completed' && event.item) {
    const item = event.item
    if (item.type === 'agent_message' && item.text) {
      state.finalText = item.text
      context.emit({ type: 'text', text: item.text })
    } else if (item.type) {
      context.emit({
        type: 'tool',
        id: item.id,
        title: item.command || item.type,
        status: item.status === 'failed' ? 'error' : 'completed',
        input: item.arguments,
        output: item.aggregated_output ?? item.output,
      })
    }
    return
  }
  if (type === 'result') {
    state.resultSeen = true
    if (event.subtype === 'success' && !event.is_error) {
      state.finalText = event.result || state.finalText
      state.stopReason = 'end_turn'
    } else {
      state.stopReason = 'unknown'
      state.error = (event.errors || []).join('\n') || event.result || event.subtype || 'unknown'
    }
    return
  }
  if (type === 'turn.failed' || type === 'error') {
    state.stopReason = 'unknown'
    state.error = event.error?.message || event.message || state.error
  }
}

export async function probe() {
  return { available: true, detail: 'stream-json CLI runner（qoder/trae/workbuddy）' }
}

export async function createRunner(config, context) {
  const spec = SPECS[config.agent]
  if (!spec) throw new Error(`streamcli 不支持 agent: ${config.agent}`)
  const command = config.cliPath || spec.command
  let child = null
  let cancelled = false

  return {
    async run(prompt) {
      const state = { finalText: '', stopReason: null, error: null, resultSeen: false, sessionReported: false }
      // 末尾换行不影响提示语义，并避免批处理二次解析吞掉结尾反斜杠。
      child = launchCli(command, spec.args(`${prompt}\n`), config.cwd)
      let stderr = ''
      child.stderr?.on('data', chunk => {
        if (stderr.length < 8192) stderr += chunk.toString()
      })
      const done = new Promise((resolve, reject) => {
        child.once('error', reject)
        child.once('close', resolve)
      })
      const lines = createLineSplitter(line => {
        try {
          mapEvent(JSON.parse(line), state, context)
        } catch {
          // 非 JSON 行（banner/进度条）不视为错误，忽略
        }
      })
      child.stdout?.on('data', chunk => lines.push(chunk))
      const exitCode = await done.catch(error => {
        state.error = errorText(error)
        return null
      })
      if (state.stopReason === 'unknown' || state.error || lines.overflowed()) {
        const error = lines.overflowed()
          ? `${config.agent} 单行输出超过 2MB，已丢弃，本次任务按失败处理`
          : state.error || stderr.slice(0, 2000)
        return { stopReason: 'unknown', error }
      }
      if (cancelled) return { stopReason: 'cancelled', text: state.finalText }
      if (exitCode !== 0 && !state.resultSeen) {
        return {
          stopReason: 'unknown',
          error: `${config.agent} 退出码 ${exitCode}：${stderr.slice(0, 2000) || '无 stderr 输出'}`,
        }
      }
      const remainder = lines.remainder().trim()
      if (!state.finalText && remainder) state.finalText = remainder
      return { stopReason: 'end_turn', text: state.finalText }
    },
    async cancel() {
      cancelled = true
      stopTree(child)
    },
    async close() {
      stopTree(child)
    },
  }
}
