// DeepSeek runner —— spawn 本机安装的 dsh CLI（--profile headless --json，无 SDK）。
// 协议已核：dsh --profile headless --help（本机 DeepSeek Harness 安装）与 dsh-headless 源码
// json-stream 投影一致：stdout NDJSON 事件 session/status/thinking/text/tool_call/tool_result/final，
// final 携带无损答案文本；status(turn_end).reason.kind 给出回合终态。
// headless 没有桥侧权限回调（事件流无 permission 请求），确认写入模式由 bridge fail-closed 拒绝；
// auto 模式传 --approval-policy never。任务经 stdin（`-`）写入，避免命令行元字符问题。

import { createLineSplitter, launchCli, stopTree } from './cli_process.mjs'

function stopReason(reason) {
  switch (reason?.kind) {
    case 'completed': return 'end_turn'
    case 'max-tokens': return 'max_tokens'
    case 'aborted': return 'cancelled'
    default: return 'unknown'
  }
}

function errorText(error) {
  if (error instanceof Error) return error.stack || error.message
  return String(error)
}

export async function probe() {
  return { available: true, detail: 'DeepSeek dsh --profile headless --json runner（无 SDK）' }
}

export async function createRunner(config, context) {
  const command = config.cliPath || 'dsh'
  let child = null
  let cancelled = false
  let reportedSession = false

  function reportSession(id) {
    if (reportedSession || !id || typeof id !== 'string') return
    reportedSession = true
    context.session({ sessionId: id })
  }

  return {
    async run(prompt) {
      const args = ['--profile', 'headless', '--json', '--approval-policy', 'never', '-']
      child = launchCli(command, args, config.cwd)
      child.stdin?.on('error', () => {})
      let stderr = ''
      child.stderr?.on('data', chunk => {
        if (stderr.length < 8192) stderr += chunk.toString()
      })
      const state = { finalText: '', lastReason: null, finalSeen: false, error: null }
      const mapEvent = event => {
        if (!event || typeof event !== 'object') return
        if (event.type === 'session') reportSession(event.sessionId)
        if (event.type === 'text' && typeof event.text === 'string' && event.text) {
          state.finalText += event.text
          context.emit({ type: 'text', text: event.text })
        }
        if (event.type === 'tool_call') {
          context.emit({ type: 'tool', id: event.callId, title: event.tool, status: 'running', input: event.input })
        }
        if (event.type === 'tool_result') {
          context.emit({
            type: 'tool',
            id: event.callId,
            title: '工具结果',
            status: event.status === 'error' ? 'error' : 'completed',
            output: event.result,
          })
        }
        if (event.type === 'status' && event.phase === 'turn_end') state.lastReason = event.reason
        if (event.type === 'final') {
          state.finalSeen = true
          if (typeof event.text === 'string') state.finalText = event.text
        }
      }
      const done = new Promise(resolve => {
        child.once('error', error => {
          state.error = errorText(error)
          resolve(null)
        })
        child.once('close', code => resolve(code))
      })
      const lines = createLineSplitter(line => {
        try {
          mapEvent(JSON.parse(line))
        } catch {
          // 非 JSON 行（banner/进度）不视为错误，忽略
        }
      })
      child.stdout?.on('data', chunk => lines.push(chunk))
      if (child.stdin?.writable) {
        child.stdin.write(prompt)
        child.stdin.end()
      }
      const exitCode = await done
      if (cancelled) return { stopReason: 'cancelled', text: state.finalText }
      if (lines.overflowed()) {
        return { stopReason: 'unknown', error: 'dsh 单行输出超过 2MB，已丢弃，本次任务按失败处理' }
      }
      if (state.error || !state.finalSeen) {
        return {
          stopReason: 'unknown',
          error: state.error || `dsh headless 未返回 final 即退出（退出码 ${exitCode}）：${stderr.slice(0, 2000) || '无 stderr 输出'}`,
        }
      }
      const reason = stopReason(state.lastReason)
      if (reason === 'unknown') {
        return { stopReason: reason, error: `DeepSeek 回合未成功完成：${state.lastReason?.kind || 'unknown'}` }
      }
      // final/turn_end 到手后仍可能非 0 退出：不得虚报成功。
      if (exitCode !== 0) {
        return {
          stopReason: 'unknown',
          error: `dsh 已返回 final 但进程异常退出（退出码 ${exitCode}）：${stderr.slice(0, 2000) || '无 stderr 输出'}`,
        }
      }
      return { stopReason: reason, text: state.finalText }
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