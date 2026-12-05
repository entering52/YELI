// Pi runner —— `pi --mode rpc` 长驻 JSONL（stdin command / stdout response+event）。
// 依据官方 rpc.md：命令 {"id","type":"prompt","message"}，事件 message_update(text_delta) → agent_settled。
// 会话：显式 --session-id <uuid>（官方 CLI 支持），因此原生会话 id 在启动即确定并可续接。

import { randomUUID } from 'node:crypto'
import { createLineSplitter, launchCli, stopTree } from './cli_process.mjs'

function errorText(error) {
  if (error instanceof Error) return error.stack || error.message
  return String(error)
}

export async function probe() {
  return { available: true, detail: 'Pi RPC runner（pi --mode rpc）' }
}

export async function createRunner(config, context) {
  const command = config.cliPath || 'pi'
  const sessionId = randomUUID()
  let child = null
  let cancelled = false

  return {
    async run(prompt) {
      child = launchCli(command, ['--mode', 'rpc', '--session-id', sessionId], config.cwd)
      context.session({ sessionId })
      let stderr = ''
      child.stderr?.on('data', chunk => {
        if (stderr.length < 8192) stderr += chunk.toString()
      })
      let finalText = ''
      let failure = null
      let settled = false
      const done = new Promise(resolve => {
        child.once('close', resolve)
        child.once('error', error => {
          failure = errorText(error)
          resolve(null)
        })
      })
      const lines = createLineSplitter(line => {
        let event
        try { event = JSON.parse(line) } catch { return }
        const type = event.type
        if (type === 'message_update') {
          const delta = event.text_delta || event.delta || event.text
          if (typeof delta === 'string' && delta) {
            finalText += delta
            context.emit({ type: 'text', text: delta })
          }
          const tool = event.tool_call || event.toolCall
          if (tool) {
            context.emit({
              type: 'tool',
              id: tool.id || tool.tool_call_id,
              title: tool.name || tool.title || 'tool',
              status: 'running',
              input: tool.arguments || tool.input,
            })
          }
        }
        if (type === 'tool_result' || type === 'tool_call_result') {
          context.emit({
            type: 'tool',
            id: event.tool_call_id || event.id,
            title: '工具结果',
            status: event.is_error ? 'error' : 'completed',
            output: typeof event.output === 'string' ? event.output : JSON.stringify(event.output ?? ''),
          })
        }
        if (type === 'error') failure = event.message || event.error || failure
        if (type === 'agent_settled') settled = true
      })
      child.stdout?.on('data', chunk => lines.push(chunk))
      child.stdin.write(`${JSON.stringify({ id: 'prompt-1', type: 'prompt', message: prompt })}\n`)
      child.stdin.end()
      await done
      if (lines.overflowed()) {
        return { stopReason: 'unknown', error: 'Pi 单行输出超过 2MB，已丢弃，本次任务按失败处理' }
      }
      if (failure) return { stopReason: 'unknown', error: failure }
      if (cancelled) return { stopReason: 'cancelled', text: finalText }
      if (!settled && !finalText) {
        return { stopReason: 'unknown', error: `Pi 未返回 agent_settled：${stderr.slice(0, 2000) || '无输出'}` }
      }
      return { stopReason: 'end_turn', text: finalText }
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
